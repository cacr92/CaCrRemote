//! `gui/runtime/trusted_devices.*`: the local device signing key and trusted
//! peer list.
//!
//! `devices.json` holds the list in the trusted-devices directory; the Ed25519
//! signing key lives in the private `identity.json` store. Opening migrates the
//! legacy v1 key without ever silently replacing a key, because replacing it
//! invalidates every pairing.
//!
//! shortcut: the signing-key hex cannot be zeroized (no zeroize dependency);
//! the raw 32 bytes are cleared after loading.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::identity_store;
use crate::private_file;

const MAX_DEVICES: usize = 128;
const MAX_PAIRING_INFO: usize = 2048;
const MAX_FILE_BYTES: usize = 64 * 1024;
const GENERIC_ERROR: &str = "Invalid or unavailable trusted device identity";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub public_key: String,
    pub name: String,
    pub device_id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProofFailure {
    #[default]
    None,
    Malformed,
    UnsupportedVersion,
    NonceMismatch,
    InvalidSignature,
    CryptoUnavailable,
}

pub struct TrustedDevices {
    path: PathBuf,
    signing_key: SigningKey,
    public_key: String,
    devices: Mutex<BTreeMap<String, Device>>,
}

impl TrustedDevices {
    pub fn open(directory: &Path, cache: &Path, require_existing: bool) -> Result<Self, String> {
        private_file::ensure_directory(directory, true).map_err(|_| GENERIC_ERROR.to_string())?;
        let path = directory.join("devices.json");
        let exists = match std::fs::symlink_metadata(&path) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => return Err(GENERIC_ERROR.to_string()),
        };
        if !exists && require_existing {
            return Err(
                "Trusted device list is missing while restrictions are enabled; restore the original configuration"
                    .to_string(),
            );
        }
        let mut devices = BTreeMap::new();
        let mut legacy_key = String::new();
        if exists {
            let text = private_file::read(&path).map_err(|_| GENERIC_ERROR.to_string())?;
            let saved: Value =
                serde_json::from_str(&text).map_err(|_| GENERIC_ERROR.to_string())?;
            let version = saved.get("version").and_then(Value::as_i64);
            let rows = saved.get("devices").and_then(Value::as_array);
            let (Some(version), Some(rows)) = (version, rows) else {
                return Err(GENERIC_ERROR.to_string());
            };
            if !matches!(version, 1 | 2) || rows.len() > MAX_DEVICES {
                return Err(GENERIC_ERROR.to_string());
            }
            if version == 1 {
                legacy_key = saved
                    .get("private_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| GENERIC_ERROR.to_string())?
                    .to_string();
                if !is_hex(&legacy_key, 32) {
                    return Err(GENERIC_ERROR.to_string());
                }
            } else if saved.get("private_key").is_some() {
                return Err(GENERIC_ERROR.to_string());
            }
            for row in rows {
                let device = Device {
                    public_key: field(row, "public_key")?,
                    name: field(row, "name")?,
                    device_id: field(row, "device_id")?,
                };
                if !is_hex(&device.public_key, 32)
                    || !label(&device.name)
                    || !label(&device.device_id)
                    || devices.insert(device.public_key.clone(), device).is_some()
                {
                    return Err(GENERIC_ERROR.to_string());
                }
            }
        }

        let mut signing_key = None;
        let mut failure: Option<String> = None;
        identity_store::update(directory, |identity, identity_exists| {
            if failure.is_some() {
                return;
            }
            let mut legacy_identity_exists = false;
            if !identity_exists {
                // The persistent copy is authoritative once migration completes.
                if let Ok(Some(previous)) = identity_store::read(cache) {
                    *identity = previous;
                    legacy_identity_exists = true;
                }
            } else if identity.get("trust_private_key").is_none() {
                failure = Some(
                    "Persistent device signing key is missing; restore the original identity"
                        .to_string(),
                );
                return;
            }
            // Only a never-completed first initialization may create an empty list.
            let initialized = identity
                .get("trusted_devices_initialized")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !(exists || (!legacy_identity_exists && (!identity_exists || !initialized))) {
                failure = Some(
                    "Trusted device list is missing from an existing installation; restore the original list"
                        .to_string(),
                );
                return;
            }
            if identity.get("trust_private_key").is_none() && !legacy_key.is_empty() {
                identity["trust_private_key"] = json!(legacy_key);
            }
            if let Some(encoded) = identity.get("trust_private_key") {
                let Some(encoded) = encoded.as_str() else {
                    failure = Some(GENERIC_ERROR.to_string());
                    return;
                };
                // Never replace either key on a mismatch: that would silently
                // invalidate existing pairings.
                if !legacy_key.is_empty() && legacy_key != encoded {
                    failure = Some(GENERIC_ERROR.to_string());
                    return;
                }
                let Some(mut secret) = unhex(encoded, 32) else {
                    failure = Some(GENERIC_ERROR.to_string());
                    return;
                };
                let mut bytes = [0u8; 32];
                bytes.copy_from_slice(&secret);
                secret.fill(0);
                signing_key = Some(SigningKey::from_bytes(&bytes));
                bytes.fill(0);
            } else {
                if exists || legacy_identity_exists {
                    failure = Some(
                        "Device signing key is missing from an existing installation; restore the original identity"
                            .to_string(),
                    );
                    return;
                }
                let mut secret = [0u8; 32];
                if getrandom::getrandom(&mut secret).is_err() {
                    failure = Some(GENERIC_ERROR.to_string());
                    return;
                }
                let key = SigningKey::from_bytes(&secret);
                secret.fill(0);
                identity["trust_private_key"] = json!(hex(&key.to_bytes()));
                signing_key = Some(key);
            }
            identity["trusted_devices_initialized"] = json!(exists);
        })
        .map_err(|_| GENERIC_ERROR.to_string())?;
        if let Some(error) = failure {
            return Err(error);
        }
        let Some(signing_key) = signing_key else {
            return Err(GENERIC_ERROR.to_string());
        };
        let public_key = hex(&signing_key.verifying_key().to_bytes());
        let trusted = Self {
            path,
            signing_key,
            public_key,
            devices: Mutex::new(devices),
        };
        if !exists || !legacy_key.is_empty() {
            trusted.save(&trusted.devices.lock().map_err(|_| GENERIC_ERROR)?.clone())?;
        }
        if !exists {
            let mut disappeared = false;
            identity_store::update(directory, |identity, present| {
                if !present || identity.get("trust_private_key").is_none() {
                    disappeared = true;
                    return;
                }
                identity["trusted_devices_initialized"] = json!(true);
            })
            .map_err(|_| GENERIC_ERROR.to_string())?;
            if disappeared {
                return Err("Device identity disappeared during initialization".to_string());
            }
        }
        Ok(trusted)
    }

    pub fn fingerprint_of(public_key: &str) -> Result<String, String> {
        let bytes = unhex(public_key, 32).ok_or_else(|| GENERIC_ERROR.to_string())?;
        Ok(hex(Sha256::digest(bytes).as_slice()))
    }

    pub fn fingerprint(&self) -> String {
        hex(Sha256::digest(unhex_unchecked(&self.public_key, 32)).as_slice())
    }

    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    pub fn sign(&self, transcript: &str) -> Result<String, String> {
        Ok(hex(&self
            .signing_key
            .sign(transcript.as_bytes())
            .to_bytes()))
    }

    pub fn verify_signature(public_key: &str, transcript: &str, signature: &str) -> bool {
        check_signature(public_key, transcript, signature) == ProofFailure::None
    }

    pub fn proof(&self, nonce: &str, device_id: &str, name: &str) -> Result<Value, String> {
        if !is_hex(nonce, 32) || !label(device_id) || !label(name) {
            return Err(GENERIC_ERROR.to_string());
        }
        let device = Device {
            public_key: self.public_key.clone(),
            name: name.to_string(),
            device_id: device_id.to_string(),
        };
        Ok(json!({
            "type": "device_trust_proof",
            "version": 1,
            "nonce": nonce,
            "public_key": self.public_key,
            "device_id": device_id,
            "name": name,
            "signature": self.sign(&transcript(nonce, &device))?,
        }))
    }

    pub fn verify(proof: &Value, nonce: &str) -> (Option<Device>, ProofFailure) {
        let reject = |failure| (None, failure);
        let Some(object) = proof.as_object() else {
            return reject(ProofFailure::Malformed);
        };
        let Some(version) = object.get("version") else {
            return reject(ProofFailure::Malformed);
        };
        if version.as_i64() != Some(1) {
            return reject(ProofFailure::UnsupportedVersion);
        }
        if !is_hex(nonce, 32) {
            return reject(ProofFailure::Malformed);
        }
        let Some(proof_nonce) = object.get("nonce") else {
            return reject(ProofFailure::Malformed);
        };
        if proof_nonce.as_str() != Some(nonce) {
            return reject(ProofFailure::NonceMismatch);
        }
        let (Some(public_key), Some(name), Some(device_id), Some(signature)) = (
            object.get("public_key").and_then(Value::as_str),
            object.get("name").and_then(Value::as_str),
            object.get("device_id").and_then(Value::as_str),
            object.get("signature").and_then(Value::as_str),
        ) else {
            return reject(ProofFailure::Malformed);
        };
        if !label(name) || !label(device_id) {
            return reject(ProofFailure::Malformed);
        }
        let device = Device {
            public_key: public_key.to_string(),
            name: name.to_string(),
            device_id: device_id.to_string(),
        };
        match check_signature(public_key, &transcript(nonce, &device), signature) {
            ProofFailure::None => (Some(device), ProofFailure::None),
            failure => reject(failure),
        }
    }

    pub fn proof_failure_reason(failure: ProofFailure) -> &'static str {
        match failure {
            ProofFailure::None => "none",
            ProofFailure::Malformed => "malformed_proof",
            ProofFailure::UnsupportedVersion => "unsupported_proof_version",
            ProofFailure::NonceMismatch => "nonce_mismatch",
            ProofFailure::InvalidSignature => "invalid_signature",
            ProofFailure::CryptoUnavailable => "crypto_unavailable",
        }
    }

    pub fn pairing_info(&self, device_id: &str, name: &str) -> Result<String, String> {
        if !label(device_id) || !label(name) {
            return Err(GENERIC_ERROR.to_string());
        }
        Ok(json!({
            "type": "cacrremote-pairing",
            "version": 1,
            "public_key": self.public_key,
            "device_id": device_id,
            "name": name,
        })
        .to_string())
    }

    pub fn parse_pairing_info(text: &str) -> Option<Device> {
        if text.is_empty() || text.len() > MAX_PAIRING_INFO {
            return None;
        }
        let info: Value = serde_json::from_str(text).ok()?;
        let object = info.as_object()?;
        if object.len() != 5
            || object.get("type")?.as_str()? != "cacrremote-pairing"
            || object.get("version")?.as_i64()? != 1
        {
            return None;
        }
        let device = Device {
            public_key: object.get("public_key")?.as_str()?.to_string(),
            name: object.get("name")?.as_str()?.to_string(),
            device_id: object.get("device_id")?.as_str()?.to_string(),
        };
        if is_hex(&device.public_key, 32) && label(&device.name) && label(&device.device_id) {
            Some(device)
        } else {
            None
        }
    }

    pub fn nonce() -> Result<String, String> {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes).map_err(|_| GENERIC_ERROR.to_string())?;
        Ok(hex(&bytes))
    }

    pub fn contains(&self, public_key: &str) -> bool {
        self.devices
            .lock()
            .map(|devices| devices.contains_key(public_key))
            .unwrap_or(false)
    }

    pub fn list(&self) -> Vec<Device> {
        self.devices
            .lock()
            .map(|devices| devices.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn add(&self, device: Device) -> Result<(), String> {
        if !is_hex(&device.public_key, 32) || !label(&device.name) || !label(&device.device_id) {
            return Err(GENERIC_ERROR.to_string());
        }
        let mut devices = self.devices.lock().map_err(|_| GENERIC_ERROR.to_string())?;
        let existing = devices.get(&device.public_key);
        if existing == Some(&device) {
            return Ok(());
        }
        if existing.is_none() && devices.len() >= MAX_DEVICES {
            return Err(GENERIC_ERROR.to_string());
        }
        let mut next = devices.clone();
        next.insert(device.public_key.clone(), device);
        self.save(&next)?;
        *devices = next;
        Ok(())
    }

    pub fn remove(&self, public_key: &str) -> Result<(), String> {
        let mut devices = self.devices.lock().map_err(|_| GENERIC_ERROR.to_string())?;
        if !devices.contains_key(public_key) {
            return Ok(());
        }
        let mut next = devices.clone();
        next.remove(public_key);
        self.save(&next)?;
        *devices = next;
        Ok(())
    }

    pub fn replace(&self, replacements: Vec<Device>) -> Result<(), String> {
        if replacements.len() > MAX_DEVICES {
            return Err(GENERIC_ERROR.to_string());
        }
        let mut next = BTreeMap::new();
        for device in replacements {
            if !is_hex(&device.public_key, 32)
                || !label(&device.name)
                || !label(&device.device_id)
                || next.insert(device.public_key.clone(), device).is_some()
            {
                return Err(GENERIC_ERROR.to_string());
            }
        }
        let mut devices = self.devices.lock().map_err(|_| GENERIC_ERROR.to_string())?;
        if *devices == next {
            return Ok(());
        }
        self.save(&next)?;
        *devices = next;
        Ok(())
    }

    fn save(&self, devices: &BTreeMap<String, Device>) -> Result<(), String> {
        let mut rows = Vec::with_capacity(devices.len());
        for (key, device) in devices {
            rows.push(json!({
                "public_key": key,
                "name": device.name,
                "device_id": device.device_id,
            }));
        }
        let text = serde_json::to_string_pretty(&json!({
            "version": 2,
            "devices": rows,
        }))
        .map_err(|_| GENERIC_ERROR.to_string())?;
        if text.len() > MAX_FILE_BYTES {
            return Err(GENERIC_ERROR.to_string());
        }
        private_file::write(&self.path, &text).map_err(|_| GENERIC_ERROR.to_string())
    }
}

fn field(row: &Value, key: &str) -> Result<String, String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| GENERIC_ERROR.to_string())
}

fn transcript(nonce: &str, device: &Device) -> String {
    json!([
        "cacrremote.device-trust.v1",
        nonce,
        device.public_key,
        device.device_id,
        device.name
    ])
    .to_string()
}

fn check_signature(public_key: &str, transcript: &str, signature: &str) -> ProofFailure {
    let Some(raw_key) = unhex(public_key, 32) else {
        return ProofFailure::Malformed;
    };
    let Some(raw_signature) = unhex(signature, 64) else {
        return ProofFailure::Malformed;
    };
    let Ok(key_bytes) = <[u8; 32]>::try_from(raw_key.as_slice()) else {
        return ProofFailure::Malformed;
    };
    let Ok(signature_bytes) = <[u8; 64]>::try_from(raw_signature.as_slice()) else {
        return ProofFailure::Malformed;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key_bytes) else {
        return ProofFailure::CryptoUnavailable;
    };
    let signature = Signature::from_bytes(&signature_bytes);
    match key.verify_strict(transcript.as_bytes(), &signature) {
        Ok(()) => ProofFailure::None,
        Err(_) => ProofFailure::InvalidSignature,
    }
}

fn label(value: &str) -> bool {
    value.len() <= 128 && !value.bytes().any(|byte| byte < 32 || byte == 127)
}

fn is_hex(value: &str, bytes: usize) -> bool {
    value.len() == bytes * 2
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn unhex(text: &str, bytes: usize) -> Option<Vec<u8>> {
    if !is_hex(text, bytes) {
        return None;
    }
    let digit = |byte: u8| -> u8 {
        if byte.is_ascii_digit() {
            byte - b'0'
        } else {
            byte - b'a' + 10
        }
    };
    let raw = text.as_bytes();
    Some(
        (0..bytes)
            .map(|index| (digit(raw[2 * index]) << 4) | digit(raw[2 * index + 1]))
            .collect(),
    )
}

fn unhex_unchecked(text: &str, bytes: usize) -> Vec<u8> {
    unhex(text, bytes).unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push_str(&format!("{byte:02x}"));
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Device, ProofFailure, TrustedDevices};
    use crate::identity_store;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-trusted-{name}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_private(path: &std::path::Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn first_open_creates_the_identity_and_an_empty_list() {
        let directory = temporary("init");
        let cache = temporary("init-cache");
        let trusted = TrustedDevices::open(&directory, &cache, false).unwrap();
        assert_eq!(trusted.public_key().len(), 64);
        assert!(trusted.list().is_empty());
        let identity = identity_store::read(&directory).unwrap().unwrap();
        assert!(identity.get("trust_private_key").is_some());
        assert_eq!(identity["trusted_devices_initialized"], json!(true));
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(directory.join("devices.json")).unwrap())
                .unwrap();
        assert_eq!(saved["version"], json!(2));
        assert_eq!(saved["devices"], json!([]));
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn proofs_sign_the_canonical_transcript() {
        let directory = temporary("proof");
        let cache = temporary("proof-cache");
        let trusted = TrustedDevices::open(&directory, &cache, false).unwrap();
        let nonce = TrustedDevices::nonce().unwrap();
        assert_eq!(nonce.len(), 64);
        let proof = trusted.proof(&nonce, "device-1", "Laptop").unwrap();
        assert_eq!(proof["type"], "device_trust_proof");
        let (device, failure) = TrustedDevices::verify(&proof, &nonce);
        assert_eq!(failure, ProofFailure::None);
        let device = device.unwrap();
        assert_eq!(device.public_key, trusted.public_key());
        assert_eq!(device.device_id, "device-1");
        assert_eq!(device.name, "Laptop");

        let other = TrustedDevices::nonce().unwrap();
        assert_eq!(
            TrustedDevices::verify(&proof, &other).1,
            ProofFailure::NonceMismatch
        );
        let mut wrong_version = proof.clone();
        wrong_version["version"] = json!(2);
        assert_eq!(
            TrustedDevices::verify(&wrong_version, &nonce).1,
            ProofFailure::UnsupportedVersion
        );
        let mut tampered = proof.clone();
        let signature = tampered["signature"].as_str().unwrap().to_string();
        let replacement = if signature.starts_with('0') { "1" } else { "0" };
        tampered["signature"] = json!(format!("{replacement}{}", &signature[1..]));
        assert_eq!(
            TrustedDevices::verify(&tampered, &nonce).1,
            ProofFailure::InvalidSignature
        );
        assert_eq!(
            TrustedDevices::verify(&json!([]), &nonce).1,
            ProofFailure::Malformed
        );
        assert_eq!(
            TrustedDevices::verify(&json!({"nonce": nonce}), &nonce).1,
            ProofFailure::Malformed
        );

        let transcript = "canonical transcript";
        let signature = trusted.sign(transcript).unwrap();
        assert!(TrustedDevices::verify_signature(
            trusted.public_key(),
            transcript,
            &signature
        ));
        assert!(!TrustedDevices::verify_signature(
            trusted.public_key(),
            "other",
            &signature
        ));
        assert_eq!(
            TrustedDevices::proof_failure_reason(ProofFailure::InvalidSignature),
            "invalid_signature"
        );
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn pairing_info_carries_only_public_fields() {
        let directory = temporary("pairing");
        let cache = temporary("pairing-cache");
        let trusted = TrustedDevices::open(&directory, &cache, false).unwrap();
        let info = trusted.pairing_info("device-1", "Phone").unwrap();
        let parsed = TrustedDevices::parse_pairing_info(&info).unwrap();
        assert_eq!(parsed.public_key, trusted.public_key());
        assert_eq!(parsed.device_id, "device-1");
        assert_eq!(parsed.name, "Phone");
        assert!(TrustedDevices::parse_pairing_info(&"x".repeat(2049)).is_none());
        let mut extra: Value = serde_json::from_str(&info).unwrap();
        extra["extra"] = json!(true);
        assert!(TrustedDevices::parse_pairing_info(&extra.to_string()).is_none());
        let mut broken: Value = serde_json::from_str(&info).unwrap();
        broken["public_key"] = json!(trusted.public_key().to_uppercase());
        assert!(TrustedDevices::parse_pairing_info(&broken.to_string()).is_none());
        assert!(trusted.pairing_info("device-1", "bad\nname").is_err());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn additions_removals_and_snapshots_survive_reopening() {
        let directory = temporary("list");
        let cache = temporary("list-cache");
        let trusted = TrustedDevices::open(&directory, &cache, false).unwrap();
        let key = trusted.public_key().to_string();
        let device = Device {
            public_key: key.clone(),
            name: "Peer".into(),
            device_id: "peer-1".into(),
        };
        trusted.add(device.clone()).unwrap();
        assert!(trusted.contains(&key));
        assert_eq!(trusted.list(), vec![device.clone()]);
        assert_eq!(
            TrustedDevices::fingerprint_of(&key).unwrap(),
            trusted.fingerprint()
        );

        let reopened = TrustedDevices::open(&directory, &cache, false).unwrap();
        assert_eq!(reopened.public_key(), key);
        assert_eq!(reopened.list(), vec![device]);
        assert_eq!(reopened.fingerprint(), trusted.fingerprint());

        reopened.remove(&key).unwrap();
        assert!(!reopened.contains(&key));
        let reopened = TrustedDevices::open(&directory, &cache, false).unwrap();
        assert!(reopened.list().is_empty());

        let replacement = Device {
            public_key: key.clone(),
            name: "Renamed".into(),
            device_id: "peer-2".into(),
        };
        reopened.replace(vec![replacement.clone()]).unwrap();
        assert_eq!(reopened.list(), vec![replacement]);
        assert!(reopened
            .add(Device {
                public_key: "not-hex".into(),
                name: "Bad".into(),
                device_id: "bad".into(),
            })
            .is_err());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn a_legacy_list_key_migrates_into_the_identity_store() {
        let directory = temporary("legacy");
        let cache = temporary("legacy-cache");
        let secret = [7u8; 32];
        let signing = ed25519_dalek::SigningKey::from_bytes(&secret);
        let public_key = super::hex(&signing.verifying_key().to_bytes());
        let legacy_key = super::hex(&secret);
        let legacy = json!({
            "version": 1,
            "private_key": legacy_key,
            "devices": [{"public_key": public_key, "name": "Old", "device_id": "old-1"}],
        });
        write_private(
            &directory.join("devices.json"),
            &serde_json::to_string(&legacy).unwrap(),
        );
        let trusted = TrustedDevices::open(&directory, &cache, false).unwrap();
        assert_eq!(trusted.public_key(), public_key);
        assert_eq!(trusted.list().len(), 1);
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(directory.join("devices.json")).unwrap())
                .unwrap();
        assert_eq!(saved["version"], json!(2));
        assert!(saved.get("private_key").is_none());
        let identity = identity_store::read(&directory).unwrap().unwrap();
        assert_eq!(identity["trust_private_key"], json!(legacy_key));
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn restrictions_refuse_a_missing_list_and_incomplete_installations() {
        let directory = temporary("missing");
        let cache = temporary("missing-cache");
        let error = TrustedDevices::open(&directory, &cache, true)
            .err()
            .unwrap();
        assert!(error.contains("Trusted device list is missing"));

        // An identity without the initialization marker and without a list is
        // an existing installation, not a first run.
        identity_store::update(&directory, |identity, _| {
            identity["trust_private_key"] = json!("11".repeat(32));
        })
        .unwrap();
        let error = TrustedDevices::open(&directory, &cache, false)
            .err()
            .unwrap();
        assert!(error.contains("restore the original list"));
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn a_mismatched_legacy_key_is_never_replaced() {
        let directory = temporary("mismatch");
        let cache = temporary("mismatch-cache");
        let secret = [9u8; 32];
        let legacy = json!({
            "version": 1,
            "private_key": super::hex(&secret),
            "devices": [],
        });
        write_private(
            &directory.join("devices.json"),
            &serde_json::to_string(&legacy).unwrap(),
        );
        identity_store::update(&directory, |identity, _| {
            identity["trust_private_key"] = json!("22".repeat(32));
            identity["trusted_devices_initialized"] = json!(true);
        })
        .unwrap();
        assert!(TrustedDevices::open(&directory, &cache, false).is_err());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }
}
