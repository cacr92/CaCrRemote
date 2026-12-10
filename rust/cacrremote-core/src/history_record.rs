//! Recent-connection record JSON, from `apps/desktop/src/thumbnail/thumbnail.cpp`.
//!
//! Version 4 stores credentials in the system vault, keyed by [`remote_id`].
//! Older records kept a hex AES block in the JSON. Parsing validates the native
//! identity and the file's stem so a renamed or edited record never imports
//! under the wrong device.

use cacrremote_wire::cursor::HostPlatform;
use serde_json::{json, Value};

use crate::lan_identity::{is_dns_name, is_ip_address, parse_dial_endpoint, valid_fingerprint};
use crate::recent_connection_ids::{
    digest, incoming_record_id, is_incoming_record_id, is_lan_record_id, is_remote_id,
    lan_record_id,
};

pub const RECORD_VERSION: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadMode {
    Load,
    List,
    Metadata,
    Edit,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordKind {
    CloudId,
    LanDirect,
    IncomingLan,
    IncomingCloud,
}

impl RecordKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::CloudId => "cloud_id",
            Self::LanDirect => "lan_direct",
            Self::IncomingLan => "incoming_lan",
            Self::IncomingCloud => "incoming_cloud",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanTarget {
    pub address: String,
    pub port: u32,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRecord {
    pub version: u32,
    pub remote_id: String,
    pub kind: RecordKind,
    pub host_name: String,
    pub platform: HostPlatform,
    pub controller_id: String,
    pub connected_at: i64,
    pub lan: LanTarget,
    /// `system`, `forget`, `delete`, or empty.
    pub credential_store: String,
    /// Version 3 and older kept the encrypted password here.
    pub legacy_password_hex: String,
}

/// `ReadRecord` without the credential store: validates the record and returns
/// its metadata, including the legacy hex block for the caller to decrypt.
pub fn parse(stem: &str, value: &Value, mode: ReadMode) -> Option<HistoryRecord> {
    let object = value.as_object()?;
    let remote_id = object.get("remote_id")?.as_str()?.to_string();
    if stem != remote_id {
        return None;
    }
    let credential_store = match object.get("credential_store") {
        None => String::new(),
        Some(store) => store.as_str()?.to_string(),
    };
    if credential_store == "delete" {
        if !is_remote_id(&remote_id) && !is_lan_record_id(&remote_id) {
            return None;
        }
        let _ = mode;
        return Some(HistoryRecord {
            version: RECORD_VERSION,
            remote_id,
            kind: RecordKind::CloudId,
            host_name: String::new(),
            platform: HostPlatform::Unknown,
            controller_id: String::new(),
            connected_at: 0,
            lan: LanTarget::default(),
            credential_store,
            legacy_password_hex: String::new(),
        });
    }

    let kind_name = match object.get("kind") {
        None => "cloud_id",
        Some(kind) => kind.as_str()?,
    };
    let host_name = match object.get("host_name") {
        None => String::new(),
        Some(name) => name.as_str()?.to_string(),
    };
    let platform = object
        .get("platform")
        .map_or(HostPlatform::Unknown, |name| {
            HostPlatform::parse(name.as_str().unwrap_or("unknown"))
        });
    let version = object.get("version").and_then(Value::as_u64).unwrap_or(0) as u32;
    let mut record = HistoryRecord {
        version,
        remote_id,
        kind: RecordKind::CloudId,
        host_name,
        platform,
        controller_id: String::new(),
        connected_at: 0,
        lan: LanTarget::default(),
        credential_store,
        legacy_password_hex: String::new(),
    };

    if kind_name == "incoming_lan" || kind_name == "incoming_cloud" {
        record.kind = if kind_name == "incoming_lan" {
            RecordKind::IncomingLan
        } else {
            RecordKind::IncomingCloud
        };
        record.controller_id = object.get("controller_id")?.as_str()?.to_string();
        record.connected_at = object.get("connected_at")?.as_i64()?;
        if record.connected_at <= 0 || !is_incoming_record_id(&record.remote_id) {
            return None;
        }
        return (record.remote_id
            == incoming_record_id(
                &record.controller_id,
                record.kind == RecordKind::IncomingLan,
            ))
        .then_some(record);
    }

    if kind_name == "lan_direct" {
        record.kind = RecordKind::LanDirect;
        let target = object.get("lan")?.as_object()?;
        record.lan.address = target.get("address")?.as_str()?.to_string();
        record.lan.port = u32::try_from(target.get("port")?.as_u64()?).ok()?;
        let legacy_device = match target.get("device_id") {
            None => "",
            Some(value) => value.as_str()?,
        };
        let legacy_id = legacy_device.len() == 32
            && record.remote_id
                == format!("lan-{}", digest(&format!("lan_direct/{legacy_device}")));
        let address = record.lan.address.as_str();
        if !is_lan_record_id(&record.remote_id)
            || (!legacy_id && record.remote_id != lan_record_id(address, record.lan.port))
            || record.lan.port == 0
            || record.lan.port > 65535
            || address.is_empty()
            || (!is_dns_name(address) && !is_ip_address(address))
            || (is_dns_name(address)
                && parse_dial_endpoint(address, record.lan.port)
                    .map(|endpoint| endpoint.host != address)
                    .unwrap_or(true))
        {
            return None;
        }
    } else if kind_name != "cloud_id" || !is_remote_id(&record.remote_id) {
        return None;
    }

    let domain = is_dns_name(&record.lan.address);
    if version >= RECORD_VERSION {
        if domain {
            record.lan.fingerprint = match object.get("spki_sha256") {
                None => String::new(),
                Some(value) => value.as_str()?.to_string(),
            };
        }
    } else {
        let mut encrypted = match object.get("password") {
            None => String::new(),
            Some(value) => value.as_str()?.to_string(),
        };
        if domain {
            encrypted.clear();
            match object.get("domain_credential") {
                Some(credential)
                    if credential.get("version").and_then(Value::as_u64) == Some(1)
                        && credential.get("target").and_then(Value::as_str)
                            == Some(record.remote_id.as_str())
                        && credential
                            .get("spki_sha256")
                            .and_then(Value::as_str)
                            .is_some_and(valid_fingerprint) =>
                {
                    record.lan.fingerprint = credential
                        .get("spki_sha256")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    encrypted = match credential.get("password") {
                        None => String::new(),
                        Some(value) => value.as_str()?.to_string(),
                    };
                }
                Some(_) if mode == ReadMode::Import => return None,
                _ => {}
            }
        }
        // A plaintext password is never read here; only the encrypted block
        // travels to the caller for decryption and verification.
        record.legacy_password_hex = encrypted;
    }
    Some(record)
}

/// `WriteRecord`'s metadata, without credential-store side effects.
pub fn to_json(record: &HistoryRecord) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("version".into(), json!(RECORD_VERSION));
    object.insert("remote_id".into(), json!(record.remote_id));
    object.insert("host_name".into(), json!(record.host_name));
    object.insert("platform".into(), json!(record.platform.name()));
    if !record.controller_id.is_empty() {
        object.insert("kind".into(), json!(record.kind.name()));
        object.insert("controller_id".into(), json!(record.controller_id));
        object.insert("connected_at".into(), json!(record.connected_at));
        return Value::Object(object);
    }
    object.insert(
        "kind".into(),
        json!(if record.lan.address.is_empty() {
            "cloud_id"
        } else {
            "lan_direct"
        }),
    );
    object.insert(
        "lan".into(),
        json!({"address": record.lan.address, "port": record.lan.port}),
    );
    if !record.lan.fingerprint.is_empty() && is_dns_name(&record.lan.address) {
        object.insert("spki_sha256".into(), json!(record.lan.fingerprint));
    }
    if !record.credential_store.is_empty() {
        object.insert("credential_store".into(), json!(record.credential_store));
    }
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incoming_record() -> (Value, String) {
        let controller = "123456789";
        let id = incoming_record_id(controller, false);
        (
            json!({
                "version": 4,
                "remote_id": id,
                "kind": "incoming_cloud",
                "controller_id": controller,
                "connected_at": 1_700_000_000_i64,
                "host_name": "Host",
                "platform": "macos",
            }),
            id,
        )
    }

    #[test]
    fn parses_and_rebuilds_an_incoming_record() {
        let (value, id) = incoming_record();
        let record = parse(&id, &value, ReadMode::Load).expect("valid");
        assert_eq!(record.kind, RecordKind::IncomingCloud);
        assert_eq!(record.controller_id, "123456789");
        assert_eq!(record.connected_at, 1_700_000_000);
        assert_eq!(record.platform, HostPlatform::MacOS);
        assert_eq!(record.host_name, "Host");
        let rebuilt = to_json(&record);
        assert_eq!(rebuilt["kind"], "incoming_cloud");
        assert_eq!(rebuilt["controller_id"], "123456789");
        assert_eq!(rebuilt["connected_at"], 1_700_000_000_i64);
    }

    #[test]
    fn record_stem_and_identity_must_match() {
        let (value, id) = incoming_record();
        assert!(parse("other", &value, ReadMode::Load).is_none());
        let mut wrong = value.clone();
        wrong["controller_id"] = json!("987654321");
        assert!(parse(&id, &wrong, ReadMode::Load).is_none());
        let mut negative = value.clone();
        negative["connected_at"] = json!(0);
        assert!(parse(&id, &negative, ReadMode::Load).is_none());
        let mut not_number = value;
        not_number["connected_at"] = json!("now");
        assert!(parse(&id, &not_number, ReadMode::Load).is_none());
    }

    #[test]
    fn version_four_dns_records_keep_the_pin_without_a_credential_store() {
        let id = lan_record_id("host.example", 52888);
        let fingerprint = "c".repeat(64);
        let value = json!({
            "version": 4,
            "remote_id": id,
            "kind": "lan_direct",
            "lan": {"address": "host.example", "port": 52888},
            "spki_sha256": fingerprint,
        });
        let record = parse(&id, &value, ReadMode::Load).expect("valid");
        assert_eq!(record.lan.fingerprint, fingerprint);
        assert_eq!(to_json(&record)["spki_sha256"], fingerprint);
    }

    #[test]
    fn parses_lan_direct_records_by_native_endpoint_or_legacy_device_id() {
        let id = lan_record_id("192.168.1.5", 52888);
        let value = json!({
            "version": 4,
            "remote_id": id,
            "kind": "lan_direct",
            "lan": {"address": "192.168.1.5", "port": 52888},
        });
        let record = parse(&id, &value, ReadMode::Load).expect("valid");
        assert_eq!(record.kind, RecordKind::LanDirect);
        assert_eq!(record.lan.address, "192.168.1.5");
        assert_eq!(record.lan.port, 52888);

        let legacy_device = "a".repeat(32);
        let legacy_id = format!("lan-{}", digest(&format!("lan_direct/{legacy_device}")));
        let legacy = json!({
            "version": 3,
            "remote_id": legacy_id,
            "kind": "lan_direct",
            "lan": {"address": "192.168.1.5", "port": 52888, "device_id": legacy_device},
        });
        assert!(parse(&legacy_id, &legacy, ReadMode::Load).is_some());

        for (address, port) in [
            ("192.168.1.5", 0u32),
            ("192.168.1.5", 65536),
            ("", 52888),
            ("example.com", 52888),
        ] {
            let mut bad = value.clone();
            bad["lan"] = json!({"address": address, "port": port});
            assert!(
                parse(&id, &bad, ReadMode::Load).is_none(),
                "{address}:{port}"
            );
        }
    }

    #[test]
    fn cloud_records_require_a_remote_id() {
        let value = json!({"version": 4, "remote_id": "123456789", "kind": "cloud_id"});
        assert!(parse("123456789", &value, ReadMode::Load).is_some());
        let value = json!({"remote_id": "peer-0123456789ab"});
        assert!(parse("peer-0123456789ab", &value, ReadMode::Load).is_none());
    }

    #[test]
    fn delete_markers_only_accept_known_record_ids() {
        let delete = json!({"remote_id": "123456789", "credential_store": "delete"});
        assert_eq!(
            parse("123456789", &delete, ReadMode::Metadata)
                .expect("valid")
                .credential_store,
            "delete"
        );
        let bad = json!({"remote_id": "not-an-id", "credential_store": "delete"});
        assert!(parse("not-an-id", &bad, ReadMode::Metadata).is_none());
    }

    #[test]
    fn legacy_domain_credentials_are_structurally_validated() {
        let id = lan_record_id("host.example", 52888);
        let fingerprint = "a".repeat(64);
        let mut value = json!({
            "version": 3,
            "remote_id": id,
            "kind": "lan_direct",
            "lan": {"address": "host.example", "port": 52888},
            "domain_credential": {
                "version": 1,
                "target": id,
                "spki_sha256": fingerprint,
                "password": "00ff",
            },
        });
        let record = parse(&id, &value, ReadMode::Load).expect("valid");
        assert_eq!(record.lan.fingerprint, fingerprint);
        assert_eq!(record.legacy_password_hex, "00ff");

        value["domain_credential"]["target"] = json!("other");
        assert!(parse(&id, &value, ReadMode::Import).is_none());
        assert!(parse(&id, &value, ReadMode::Load).is_some());
    }

    #[test]
    fn version_four_system_records_carry_the_pin_for_dns_endpoints() {
        let id = lan_record_id("host.example", 52888);
        let fingerprint = "b".repeat(64);
        let value = json!({
            "version": 4,
            "remote_id": id,
            "kind": "lan_direct",
            "lan": {"address": "host.example", "port": 52888},
            "credential_store": "system",
            "spki_sha256": fingerprint,
        });
        let record = parse(&id, &value, ReadMode::Load).expect("valid");
        assert_eq!(record.credential_store, "system");
        assert_eq!(record.lan.fingerprint, fingerprint);
        let rebuilt = to_json(&record);
        assert_eq!(rebuilt["spki_sha256"], fingerprint);
        assert_eq!(rebuilt["credential_store"], "system");
    }
}
