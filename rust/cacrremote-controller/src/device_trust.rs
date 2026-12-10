//! Port of `libs/controller/src/mobile_device_trust.cpp`.
//!
//! Ed25519 signing identity used by mobile pairing. Ed25519 signatures are
//! deterministic (RFC 8032), so the RustCrypto implementation produces exactly
//! the bytes OpenSSL does; the differential harness pins that.

use cacrremote_wire::nlohmann_float::to_json_string;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

pub struct DeviceTrustIdentity {
    key: SigningKey,
    public_key: String,
    fingerprint: String,
}

impl DeviceTrustIdentity {
    /// `None` when the seed is not 64 lowercase hex characters.
    pub fn from_seed(seed: &str) -> Option<Self> {
        if !is_hex(seed, 32) {
            return None;
        }
        let bytes = seed.as_bytes();
        let mut seed_bytes = [0u8; 32];
        for (index, byte) in seed_bytes.iter_mut().enumerate() {
            *byte = (digit(bytes[2 * index]) << 4) | digit(bytes[2 * index + 1]);
        }
        let key = SigningKey::from_bytes(&seed_bytes);
        let public = key.verifying_key().to_bytes();
        let fingerprint = hex(&Sha256::digest(public));
        Some(Self {
            key,
            public_key: hex(&public),
            fingerprint,
        })
    }

    /// A fresh 32-byte Ed25519 seed in the same encoding `from_seed` accepts.
    pub fn generate_private_key() -> String {
        let key = SigningKey::generate(&mut rand_core::OsRng);
        hex(&key.to_bytes())
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// `None` mirrors the C++ exception for labels the peer could not display.
    pub fn pairing_info(&self, device_id: &str, name: &str) -> Option<String> {
        if !label(device_id) || !label(name) {
            return None;
        }
        Some(to_json_string(&object([
            ("type", "cacrremote-pairing".into()),
            ("version", 1.into()),
            ("public_key", self.public_key.clone().into()),
            ("device_id", device_id.into()),
            ("name", name.into()),
        ])))
    }

    /// `None`: ordinary control message. `Some("")`: malformed challenge.
    pub fn challenge_response(&self, data: &str, device_id: &str, name: &str) -> Option<String> {
        if data.is_empty() || data.len() > 2048 {
            return None;
        }
        let message: serde_json::Value = serde_json::from_str(data).ok()?;
        if message.get("type").and_then(serde_json::Value::as_str) != Some("device_trust_challenge")
        {
            return None;
        }
        let Some(version) = message.get("version") else {
            return Some(String::new());
        };
        let version_ok = version.as_i64() == Some(1) || version.as_u64() == Some(1);
        let Some(nonce) = message.get("nonce").and_then(serde_json::Value::as_str) else {
            return Some(String::new());
        };
        if !version_ok || !is_hex(nonce, 32) || !label(device_id) || !label(name) {
            return Some(String::new());
        }
        let transcript = to_json_string(&serde_json::Value::Array(vec![
            "cacrremote.device-trust.v1".into(),
            nonce.into(),
            self.public_key.clone().into(),
            device_id.into(),
            name.into(),
        ]));
        let signature = self.key.sign(transcript.as_bytes());
        Some(to_json_string(&object([
            ("type", "device_trust_proof".into()),
            ("version", 1.into()),
            ("nonce", nonce.into()),
            ("public_key", self.public_key.clone().into()),
            ("device_id", device_id.into()),
            ("name", name.into()),
            ("signature", hex(&signature.to_bytes()).into()),
        ])))
    }

    /// Adds `device_trust_version` to an advertised host-information object.
    /// `None` when the input is not JSON or not an object-like value.
    pub fn advertise(host_information: &str) -> Option<String> {
        let mut value: serde_json::Value = serde_json::from_str(host_information).ok()?;
        match &mut value {
            serde_json::Value::Object(object) => {
                object.insert("device_trust_version".to_string(), 1.into());
            }
            serde_json::Value::Null => {
                value = object([("device_trust_version", 1.into())]);
            }
            _ => return None,
        }
        Some(to_json_string(&value))
    }

    pub fn is_challenge(data: &str) -> bool {
        if data.is_empty() || data.len() > 2048 {
            return false;
        }
        serde_json::from_str::<serde_json::Value>(data)
            .ok()
            .and_then(|value| {
                value
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .map(|kind| kind == "device_trust_challenge")
            })
            .unwrap_or(false)
    }

    /// Overwrites the buffer before clearing it, mirroring `OPENSSL_cleanse`.
    /// Zero bytes are valid UTF-8, so the string stays valid during the wipe.
    pub fn clear_secret(value: &mut String) {
        // SAFETY: zero bytes keep the buffer valid UTF-8, and it is cleared
        // immediately below.
        unsafe { value.as_bytes_mut().fill(0) };
        value.clear();
    }
}

fn object<const N: usize>(entries: [(&str, serde_json::Value); N]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    serde_json::Value::Object(map)
}

fn digit(byte: u8) -> u8 {
    if byte <= b'9' {
        byte - b'0'
    } else {
        byte - b'a' + 10
    }
}

fn is_hex(value: &str, bytes: usize) -> bool {
    value.len() == bytes * 2
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 15) as usize] as char);
    }
    out
}

fn label(value: &str) -> bool {
    value.len() <= 128 && value.bytes().all(|byte| byte >= 32 && byte != 127)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    const SEED: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const NONCE: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn identity() -> DeviceTrustIdentity {
        DeviceTrustIdentity::from_seed(SEED).expect("valid seed")
    }

    fn bytes(value: &str) -> Vec<u8> {
        (0..value.len() / 2)
            .map(|index| {
                let text = &value.as_bytes()[2 * index..2 * index + 2];
                (digit(text[0]) << 4) | digit(text[1])
            })
            .collect()
    }

    #[test]
    fn rejects_seeds_that_are_not_32_lowercase_hex_bytes() {
        assert!(DeviceTrustIdentity::from_seed("").is_none());
        assert!(DeviceTrustIdentity::from_seed(&"0".repeat(63)).is_none());
        assert!(DeviceTrustIdentity::from_seed(&"0".repeat(65)).is_none());
        assert!(DeviceTrustIdentity::from_seed(&"A".repeat(64)).is_none());
        assert!(DeviceTrustIdentity::from_seed(&"g".repeat(64)).is_none());
        assert!(DeviceTrustIdentity::from_seed(&"0".repeat(64)).is_some());
    }

    #[test]
    fn exposes_a_sha256_fingerprint_of_the_public_key() {
        let identity = identity();
        let pairing: serde_json::Value =
            serde_json::from_str(&identity.pairing_info("device-1", "Phone").unwrap()).unwrap();
        assert_eq!(pairing["type"], "cacrremote-pairing");
        assert_eq!(pairing["version"], 1);
        assert_eq!(pairing["public_key"], identity.public_key);
        assert_eq!(
            identity.fingerprint(),
            hex(&Sha256::digest(bytes(&identity.public_key)))
        );
    }

    #[test]
    fn signs_a_challenge_transcript() {
        let identity = identity();
        let challenge =
            format!(r#"{{"type":"device_trust_challenge","version":1,"nonce":"{NONCE}"}}"#);
        let proof: serde_json::Value = serde_json::from_str(
            &identity
                .challenge_response(&challenge, "id", "Name")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(proof["type"], "device_trust_proof");
        assert_eq!(proof["nonce"], NONCE);
        let transcript = format!(
            r#"["cacrremote.device-trust.v1","{NONCE}","{}","id","Name"]"#,
            identity.public_key
        );
        let public = VerifyingKey::from_bytes(&bytes(&identity.public_key).try_into().unwrap())
            .expect("public key");
        let signature = Signature::from_bytes(
            &bytes(proof["signature"].as_str().unwrap())
                .try_into()
                .unwrap(),
        );
        assert!(public.verify(transcript.as_bytes(), &signature).is_ok());
    }

    #[test]
    fn distinguishes_malformed_from_ordinary_messages() {
        let identity = identity();
        let valid_nonce =
            format!(r#"{{"type":"device_trust_challenge","version":1,"nonce":"{NONCE}"}}"#);
        assert!(identity
            .challenge_response(&valid_nonce, "id", "n")
            .is_some());
        assert_eq!(
            identity.challenge_response("{\"type\":\"other\"}", "id", "n"),
            None
        );
        assert_eq!(identity.challenge_response("not json", "id", "n"), None);
        assert_eq!(
            identity.challenge_response(r#"{"type":"device_trust_challenge"}"#, "id", "n"),
            Some(String::new())
        );
        assert_eq!(
            identity.challenge_response(
                r#"{"type":"device_trust_challenge","version":2,"nonce":"0011"}"#,
                "id",
                "n"
            ),
            Some(String::new())
        );
        assert_eq!(
            identity.challenge_response(
                &format!(r#"{{"type":"device_trust_challenge","version":1,"nonce":"{NONCE}"}}"#),
                "id\n",
                "n"
            ),
            Some(String::new())
        );
        assert!(DeviceTrustIdentity::is_challenge(&valid_nonce));
        assert!(!DeviceTrustIdentity::is_challenge("{\"type\":\"other\"}"));
        assert!(!DeviceTrustIdentity::is_challenge(&"x".repeat(2049)));
    }

    #[test]
    fn advertises_the_device_trust_version() {
        assert_eq!(
            DeviceTrustIdentity::advertise(r#"{"a":1}"#).unwrap(),
            r#"{"a":1,"device_trust_version":1}"#
        );
        assert_eq!(
            DeviceTrustIdentity::advertise("null").unwrap(),
            r#"{"device_trust_version":1}"#
        );
        assert!(DeviceTrustIdentity::advertise("[]").is_none());
        assert!(DeviceTrustIdentity::advertise("not json").is_none());
    }

    #[test]
    fn clears_the_secret_buffer() {
        let mut secret = String::from("super-secret");
        DeviceTrustIdentity::clear_secret(&mut secret);
        assert!(secret.is_empty());
    }

    #[test]
    fn generated_keys_are_usable_seeds() {
        let seed = DeviceTrustIdentity::generate_private_key();
        assert_eq!(seed.len(), 64);
        assert!(DeviceTrustIdentity::from_seed(&seed).is_some());
    }
}
