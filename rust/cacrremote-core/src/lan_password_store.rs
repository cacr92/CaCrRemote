//! Encrypted LAN credential storage, from `network/lan/lan_identity.cpp`.
//!
//! The credential sits in `identity.json` as AES-256-GCM ciphertext under an
//! independent owner-only key file. This protects against plaintext leakage,
//! not against an attacker who can already read both files.

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use serde_json::{json, Value};

use crate::lan_identity::valid_password;
use crate::private_file;

pub const PASSWORD_ALGORITHM: &str = "aes-256-gcm";
pub const PASSWORD_KEY_FILE: &str = "password-key";
pub const PASSWORD_RECORD_VERSION: u32 = 1;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const PLAINTEXT_BYTES: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordRecord {
    pub nonce: Vec<u8>,
    pub data: Vec<u8>,
    pub tag: Vec<u8>,
}

fn hex(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len() * 2);
    for byte in data {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn unhex(text: &str, size: usize) -> Option<Vec<u8>> {
    if text.len() != size * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    };
    let bytes = text.as_bytes();
    (0..size)
        .map(|index| Some((digit(bytes[index * 2]) << 4) | digit(bytes[index * 2 + 1])))
        .collect()
}

impl PasswordRecord {
    pub fn to_json(&self) -> Value {
        json!({
            "version": PASSWORD_RECORD_VERSION,
            "algorithm": PASSWORD_ALGORITHM,
            "nonce": hex(&self.nonce),
            "data": hex(&self.data),
            "tag": hex(&self.tag),
        })
    }

    pub fn from_json(record: &Value) -> Result<Self, String> {
        const INVALID: &str = "Invalid saved LAN password";
        if record.get("version").and_then(Value::as_u64) != Some(PASSWORD_RECORD_VERSION.into())
            || record.get("algorithm").and_then(Value::as_str) != Some(PASSWORD_ALGORITHM)
        {
            return Err(INVALID.into());
        }
        let field = |name: &str, size: usize| {
            record
                .get(name)
                .and_then(Value::as_str)
                .and_then(|text| unhex(text, size))
                .ok_or_else(|| INVALID.to_string())
        };
        Ok(Self {
            nonce: field("nonce", NONCE_BYTES)?,
            data: field("data", PLAINTEXT_BYTES)?,
            tag: field("tag", TAG_BYTES)?,
        })
    }
}

pub fn encrypt_password(
    password: &str,
    key: &[u8; 32],
    context: &str,
) -> Result<PasswordRecord, String> {
    let mut nonce = [0u8; NONCE_BYTES];
    getrandom::getrandom(&mut nonce).map_err(|_| "Cannot save LAN password")?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "Cannot save LAN password")?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: password.as_bytes(),
                aad: context.as_bytes(),
            },
        )
        .map_err(|_| "Cannot save LAN password")?;
    let split = sealed
        .len()
        .checked_sub(TAG_BYTES)
        .ok_or_else(|| "Cannot save LAN password".to_string())?;
    Ok(PasswordRecord {
        nonce: nonce.to_vec(),
        data: sealed[..split].to_vec(),
        tag: sealed[split..].to_vec(),
    })
}

pub fn decrypt_password(
    record: &PasswordRecord,
    key: &[u8; 32],
    context: &str,
) -> Result<String, String> {
    const INVALID: &str = "Cannot read saved LAN password";
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| INVALID.to_string())?;
    let mut sealed = record.data.clone();
    sealed.extend_from_slice(&record.tag);
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&record.nonce),
            Payload {
                msg: &sealed,
                aad: context.as_bytes(),
            },
        )
        .map_err(|_| INVALID.to_string())?;
    let password = std::str::from_utf8(&plain).map_err(|_| INVALID.to_string())?;
    if plain.len() != PLAINTEXT_BYTES || !valid_password(password) {
        return Err("Invalid saved LAN password".into());
    }
    Ok(password.to_string())
}

/// Reads the owner-only key file, creating it with 32 random bytes when asked.
pub fn load_password_key(directory: &Path, create: bool) -> Result<[u8; 32], String> {
    let path = directory.join(PASSWORD_KEY_FILE);
    if create && !path.exists() {
        let mut key = [0u8; 32];
        getrandom::getrandom(&mut key).map_err(|_| "Cannot generate LAN password storage key")?;
        private_file::write_bytes(&path, &key)
            .map_err(|_| "Cannot generate LAN password storage key")?;
    }
    let bytes = private_file::read_bytes(&path)
        .map_err(|_| "Invalid LAN password storage key".to_string())?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Invalid LAN password storage key".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> [u8; 32] {
        [7u8; 32]
    }

    #[test]
    fn record_round_trips_through_json() {
        let password = "Ab3d9Z";
        let record = encrypt_password(password, &key(), "device-1").expect("encrypt");
        let json = record.to_json();
        assert_eq!(json["version"], 1);
        assert_eq!(json["algorithm"], "aes-256-gcm");
        assert_eq!(json["nonce"].as_str().map(str::len), Some(24));
        assert_eq!(json["data"].as_str().map(str::len), Some(12));
        assert_eq!(json["tag"].as_str().map(str::len), Some(32));

        let parsed = PasswordRecord::from_json(&json).expect("parse");
        assert_eq!(parsed, record);
        assert_eq!(
            decrypt_password(&parsed, &key(), "device-1").expect("decrypt"),
            password
        );
    }

    #[test]
    fn wrong_key_context_or_tampering_is_rejected() {
        let record = encrypt_password("Ab3d9Z", &key(), "device-1").expect("encrypt");
        assert!(decrypt_password(&record, &[8u8; 32], "device-1").is_err());
        assert!(decrypt_password(&record, &key(), "device-2").is_err());
        let mut tampered = record.clone();
        tampered.tag[0] ^= 1;
        assert!(decrypt_password(&tampered, &key(), "device-1").is_err());
    }

    #[test]
    fn malformed_records_are_rejected() {
        let record = encrypt_password("Ab3d9Z", &key(), "ctx").expect("encrypt");
        let json = record.to_json();
        for (field, value) in [
            ("version", json!(2)),
            ("algorithm", json!("aes-128-gcm")),
            ("nonce", json!("00")),
            ("data", json!("zz")),
            ("tag", json!(null)),
        ] {
            let mut bad = json.clone();
            bad[field] = value;
            assert!(PasswordRecord::from_json(&bad).is_err(), "{field}");
        }
        let mut unknown = record;
        unknown.data[0] = 0xff;
        assert!(decrypt_password(&unknown, &key(), "ctx").is_err());
    }

    #[test]
    fn key_file_is_created_once_with_owner_only_mode() {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-lan-key-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("directory");
        let first = load_password_key(&directory, true).expect("create");
        let second = load_password_key(&directory, true).expect("reload");
        assert_eq!(first, second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(directory.join(PASSWORD_KEY_FILE))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&directory);
    }
}
