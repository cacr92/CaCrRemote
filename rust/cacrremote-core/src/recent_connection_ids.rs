//! Recent-connection record identity and generation, from
//! `apps/desktop/src/thumbnail/thumbnail.cpp`.
//!
//! History records are keyed by a digest of the native endpoint or controller
//! identity, never by the slot they happened to occupy. A generation number
//! lets a closing session publish its preview without overwriting a newer
//! connection's record for the same device.

use std::collections::HashMap;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::lan_identity::{is_ip_address, normalize_address};

/// Hex-encoded SHA-256 used for every history key.
pub fn digest(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Stable history key for a LAN endpoint.
pub fn lan_record_id(address: &str, port: u32) -> String {
    format!("lan-{}", digest(&format!("lan_endpoint/{address}/{port}")))
}

/// `lan-` followed by a full SHA-256 digest.
pub fn is_lan_record_id(id: &str) -> bool {
    id.len() == 68
        && id.starts_with("lan-")
        && id[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// A nine-digit CaCrRemote remote id.
pub fn is_remote_id(id: &str) -> bool {
    id.len() == 9 && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Cloud ids the history may key directly: legacy remote ids and
/// `cli-`/`web-` client ids.
pub fn is_public_controller_id(id: &str) -> bool {
    is_remote_id(id)
        || (id.len() == 13
            && (id.starts_with("cli-") || id.starts_with("web-"))
            && is_remote_id(&id[4..]))
}

/// Strips the signalling suffix and maps private wire ids to a stable
/// anonymized id. Empty wire ids have no history.
pub fn incoming_cloud_controller_id(wire_id: &str) -> String {
    let id = wire_id.split('@').next().unwrap_or("");
    if id.is_empty() {
        return String::new();
    }
    if let Some(remote) = id.strip_prefix("C-") {
        if is_remote_id(remote) {
            return remote.to_string();
        }
    }
    if is_public_controller_id(id) {
        return id.to_string();
    }
    format!("peer-{}", &digest(id)[..12])
}

/// History key for a controller that connected to this host. LAN ids must be
/// an already-normalized IP address; cloud ids must be public or anonymized.
/// Empty means the id is not storable.
pub fn incoming_record_id(controller_id: &str, lan: bool) -> String {
    if lan {
        if !is_ip_address(controller_id)
            || normalize_address(controller_id).as_deref() != Some(controller_id)
        {
            return String::new();
        }
    } else {
        let anonymized = controller_id.len() == 17
            && controller_id.starts_with("peer-")
            && controller_id[5..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
        if !is_public_controller_id(controller_id) && !anonymized {
            return String::new();
        }
    }
    format!(
        "incoming-{}",
        digest(&format!(
            "{}{controller_id}",
            if lan {
                "lan_controller/"
            } else {
                "cloud_controller/"
            }
        ))
    )
}

pub fn is_incoming_record_id(id: &str) -> bool {
    id.len() == 73
        && id.starts_with("incoming-")
        && id[9..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Legacy nine-digit file name with a remembered-password flag (`Y`/`N`).
pub fn is_legacy_filename(name: &str) -> bool {
    name.len() >= 10 && is_remote_id(&name[..9]) && matches!(name.as_bytes()[9], b'Y' | b'N')
}

/// Per-record counters. Admission callbacks claim a record without waiting for
/// filesystem I/O.
#[derive(Default)]
pub struct RecordGenerations {
    generations: Mutex<HashMap<String, u64>>,
}

impl RecordGenerations {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, id: &str) -> u64 {
        lock(&self.generations).get(id).copied().unwrap_or(0)
    }

    /// Claims the next generation for `id`.
    pub fn claim(&self, id: &str) -> u64 {
        let mut generations = lock(&self.generations);
        let next = generations.get(id).copied().unwrap_or(0) + 1;
        generations.insert(id.to_string(), next);
        next
    }

    /// Advances only when the caller still owns `expected`; otherwise returns
    /// `expected` unchanged, so a stale writer never bumps the live record.
    pub fn claim_if(&self, id: &str, expected: u64) -> u64 {
        let mut generations = lock(&self.generations);
        let current = generations.entry(id.to_string()).or_insert(0);
        if *current == expected {
            *current += 1;
            *current
        } else {
            expected
        }
    }
}

fn lock(
    generations: &Mutex<HashMap<String, u64>>,
) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
    // INFALLIBLE: no code panics while holding this lock.
    generations
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_lowercase_sha256_hex() {
        assert_eq!(
            digest("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(digest("abc").len(), 64);
    }

    #[test]
    fn lan_record_ids_are_stable_and_well_formed() {
        let id = lan_record_id("192.168.1.5", 52888);
        assert_eq!(id, lan_record_id("192.168.1.5", 52888));
        assert_ne!(id, lan_record_id("192.168.1.5", 52889));
        assert!(is_lan_record_id(&id));
        assert!(!is_lan_record_id("lan-XYZ"));
        assert!(!is_lan_record_id(&id.to_uppercase()));
        assert_eq!(
            id,
            format!("lan-{}", digest("lan_endpoint/192.168.1.5/52888"))
        );
    }

    #[test]
    fn cloud_wire_ids_map_to_public_or_anonymized_ids() {
        assert_eq!(incoming_cloud_controller_id(""), "");
        assert_eq!(incoming_cloud_controller_id("@cluster"), "");
        assert_eq!(incoming_cloud_controller_id("C-123456789@x"), "123456789");
        assert_eq!(incoming_cloud_controller_id("123456789"), "123456789");
        assert_eq!(
            incoming_cloud_controller_id("cli-123456789@x"),
            "cli-123456789"
        );
        assert_eq!(
            incoming_cloud_controller_id("web-123456789"),
            "web-123456789"
        );
        // Anything else is hashed so the raw private id never reaches disk.
        let anonymized = incoming_cloud_controller_id("secret-controller@x");
        assert_eq!(anonymized.len(), 17);
        assert!(is_public_controller_id(&anonymized[..]) || anonymized.starts_with("peer-"));
        assert_eq!(
            anonymized,
            format!("peer-{}", &digest("secret-controller")[..12])
        );
        // The suffix after `@` never changes the record key.
        assert_eq!(
            incoming_cloud_controller_id("secret-controller@other"),
            anonymized
        );
    }

    #[test]
    fn incoming_record_ids_require_normalized_lan_and_public_cloud_ids() {
        let lan = incoming_record_id("192.168.1.5", true);
        assert!(is_incoming_record_id(&lan));
        assert_eq!(
            lan,
            format!("incoming-{}", digest("lan_controller/192.168.1.5"))
        );
        // LAN ids must already be in the transport's canonical text form.
        let canonical_v6 = normalize_address("2001:db8::1").expect("valid v6");
        assert_eq!(incoming_record_id(&canonical_v6, true).len(), 73);
        if canonical_v6 != "2001:db8::1" {
            assert!(incoming_record_id("2001:db8::1", true).is_empty());
        }
        assert!(incoming_record_id("example.com", true).is_empty());
        assert!(incoming_record_id("192.168.001.5", true).is_empty());

        assert!(is_incoming_record_id(&incoming_record_id(
            "123456789",
            false
        )));
        assert!(is_incoming_record_id(&incoming_record_id(
            "peer-0123456789ab",
            false
        )));
        assert!(incoming_record_id("peer-XYZ", false).is_empty());
        assert!(incoming_record_id("controller", false).is_empty());
        assert!(incoming_record_id("cli-12345", false).is_empty());
    }

    #[test]
    fn legacy_file_names_match_remote_id_and_flag() {
        assert!(is_legacy_filename("123456789Y.json"));
        assert!(is_legacy_filename("123456789N"));
        assert!(!is_legacy_filename("12345678Y"));
        assert!(!is_legacy_filename("12345678XY"));
        assert!(!is_legacy_filename("123456789Z"));
        assert!(!is_legacy_filename("12345678aY"));
    }

    #[test]
    fn generations_advance_claims_and_ignore_stale_writers() {
        let generations = RecordGenerations::new();
        assert_eq!(generations.record("a"), 0);
        assert_eq!(generations.claim("a"), 1);
        assert_eq!(generations.claim("a"), 2);
        assert_eq!(generations.record("a"), 2);
        // A stale claim keeps its expected generation without bumping the live one.
        assert_eq!(generations.claim_if("a", 1), 1);
        assert_eq!(generations.record("a"), 2);
        assert_eq!(generations.claim_if("a", 2), 3);
        assert_eq!(generations.record("a"), 3);
        // A brand new id starts at one.
        assert_eq!(generations.claim_if("b", 0), 1);
    }
}
