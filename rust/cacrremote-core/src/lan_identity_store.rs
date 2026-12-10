//! LAN identity store, from `network/lan/lan_identity.cpp`.
//!
//! `identity.json` holds the device id, credential verifier and listener
//! settings; the certificate and private key sit beside it. A corrupt store is
//! never replaced with a newly generated identity. Certificate creation and
//! verification are a hook so this stays platform-free until the TLS unit
//! supplies the OpenSSL/rustls implementation.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::lan_identity::{
    hash_device_password, is_current_verifier, random_hex, valid_password, verify_device_password,
    DevicePasswordRecord, DialEndpoint, ALL_INTERFACES, DEFAULT_PORT,
};
use crate::lan_password_store::{
    decrypt_password, encrypt_password, load_password_key, PasswordRecord,
};
use crate::private_file;

pub const IDENTITY_FILE: &str = "identity.json";
pub const CERTIFICATE_FILE: &str = "certificate.pem";
pub const PRIVATE_KEY_FILE: &str = "private-key.pem";
const STORE_VERSION: u64 = 1;
const SETTINGS_VERSION: u64 = 2;

/// Certificate/key generation and validation for the directory.
pub trait IdentityFiles {
    fn create(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String>;
    fn verify(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String>;
}

fn is_lower_hex(text: &str, size: usize) -> bool {
    text.len() == size
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_port(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|port| (1..=65535).contains(&port))
}

fn is_address(value: &str) -> bool {
    crate::lan_identity::is_ip_address(value)
}

/// `Identity`. `state` mirrors the JSON document; unknown keys are preserved.
pub struct LanIdentity {
    directory: PathBuf,
    id: String,
    state: Value,
}

impl LanIdentity {
    /// Loads with the bundled OpenSSL certificate implementation.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, String> {
        let mut files = crate::lan_certificate::OpenSslIdentityFiles;
        Self::load(directory, &mut files)
    }

    pub fn load(
        directory: impl Into<PathBuf>,
        files: &mut dyn IdentityFiles,
    ) -> Result<Self, String> {
        let directory = directory.into();
        private_file::ensure_directory(&directory, false)
            .map_err(|_| "Cannot prepare LAN identity directory".to_string())?;
        let store = directory.join(IDENTITY_FILE);
        let certificate = directory.join(CERTIFICATE_FILE);
        let private_key = directory.join(PRIVATE_KEY_FILE);
        let mut state = if !store.exists() {
            if private_key.exists() || certificate.exists() {
                return Err("Incomplete LAN identity; manual recovery required".into());
            }
            files.create(&private_key, &certificate)?;
            let state = json!({
                "version": STORE_VERSION,
                "device_id": random_hex(16)?,
                "verifier": Value::Null,
            });
            write_state(&store, &state)?;
            state
        } else {
            let text =
                private_file::read(&store).map_err(|_| "Invalid LAN identity store".to_string())?;
            serde_json::from_str(&text).map_err(|_| "Invalid LAN identity store".to_string())?
        };
        let Some(object) = state.as_object_mut() else {
            return Err("Invalid LAN identity store".into());
        };
        if object.get("version").and_then(Value::as_u64) != Some(STORE_VERSION)
            || !object
                .get("device_id")
                .and_then(Value::as_str)
                .is_some_and(|id| is_lower_hex(id, 32))
        {
            return Err("Invalid LAN identity store".into());
        }
        // Legacy trust records no longer affect connections.
        object.remove("trust");
        let settings = object
            .entry("settings")
            .or_insert_with(|| Value::Object(Map::new()));
        if settings.is_null() {
            *settings = Value::Object(Map::new());
        }
        let Some(settings) = settings.as_object_mut() else {
            return Err("Invalid LAN settings".into());
        };
        if settings
            .get("listen_all")
            .is_some_and(|value| !value.is_boolean())
        {
            return Err("Invalid LAN listener mode".into());
        }
        let address = settings
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !address.is_empty() && !is_address(&address) {
            return Err("Invalid LAN listener address".into());
        }
        if !settings.contains_key("ports") {
            let mut ports = Map::new();
            if !address.is_empty() {
                let port = settings.get("port").cloned().unwrap_or(json!(DEFAULT_PORT));
                ports.insert(address.clone(), port);
            }
            settings.insert("ports".into(), Value::Object(ports));
        }
        let ports = settings
            .get_mut("ports")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "Invalid LAN port settings".to_string())?;
        // Preserve the shared port when upgrading IPv4 wildcard to dual stack.
        if let Some(port) = ports.get("0.0.0.0").cloned() {
            ports.entry(ALL_INTERFACES.to_string()).or_insert(port);
            ports.remove("0.0.0.0");
        }
        if ports
            .iter()
            .any(|(ip, port)| !(is_address(ip) || ip == ALL_INTERFACES) || !is_port(port))
        {
            return Err("Invalid LAN port settings".into());
        }
        settings.insert("address".into(), Value::String(address));
        settings.insert("version".into(), json!(SETTINGS_VERSION));
        settings.remove("enabled");
        settings.remove("interface");
        settings.remove("port");
        let id = object["device_id"].as_str().unwrap_or_default().to_string();
        files.verify(&private_key, &certificate)?;
        let verifier = object.get("verifier").cloned().unwrap_or(Value::Null);
        if !verifier.is_null() && !verifier_supported(&verifier) {
            return Err("Invalid LAN password verifier".into());
        }
        // Lifetime lockouts are obsolete; keep only in-memory cooldowns.
        object.remove("password_attempts");
        Ok(Self {
            directory,
            id,
            state,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn certificate(&self) -> PathBuf {
        self.directory.join(CERTIFICATE_FILE)
    }

    pub fn private_key(&self) -> PathBuf {
        self.directory.join(PRIVATE_KEY_FILE)
    }

    pub fn verifier(&self) -> &Value {
        self.state.get("verifier").unwrap_or(&Value::Null)
    }

    pub fn settings(&self) -> &Value {
        self.state.get("settings").unwrap_or(&Value::Null)
    }

    pub fn listen_all(&self) -> bool {
        self.settings()
            .get("listen_all")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// A fresh random password plus its verifier record.
    pub fn generate_password() -> Result<(String, Value), String> {
        let password = crate::lan_identity::generate_password()?;
        let verifier = Self::register_password(&password)?;
        Ok((password, verifier))
    }

    pub fn register_password(password: &str) -> Result<Value, String> {
        if !valid_password(password) {
            return Err("LAN password must contain exactly 6 ASCII letters or digits".into());
        }
        let record = hash_device_password(password)?;
        Ok(json!({
            "version": 3,
            "salt": record.salt,
            "hash": record.hash,
        }))
    }

    pub fn current_verifier(verifier: &Value) -> bool {
        verifier
            .get("version")
            .and_then(Value::as_u64)
            .is_some_and(|version| version == 3)
            && verifier
                .get("salt")
                .and_then(Value::as_str)
                .zip(verifier.get("hash").and_then(Value::as_str))
                .is_some_and(|(salt, hash)| {
                    is_current_verifier(&DevicePasswordRecord {
                        salt: salt.to_string(),
                        hash: hash.to_string(),
                    })
                })
    }

    pub fn verify_password(verifier: &Value, password: &str) -> bool {
        if !valid_password(password) || !Self::current_verifier(verifier) {
            return false;
        }
        let record = DevicePasswordRecord {
            salt: verifier["salt"].as_str().unwrap_or_default().to_string(),
            hash: verifier["hash"].as_str().unwrap_or_default().to_string(),
        };
        verify_device_password(&record, password)
    }

    pub fn set_password(&mut self, password: &str, verifier: &Value) -> Result<(), String> {
        if !valid_password(password) {
            return Err("LAN password must contain exactly 6 ASCII letters or digits".into());
        }
        if !Self::current_verifier(verifier) {
            return Err("Invalid LAN password verifier".into());
        }
        let create = self.state.get("password").is_none();
        let key = load_password_key(&self.directory, create)?;
        let record = encrypt_password(password, &key, &self.store_context(verifier))?;
        let mut next = self.state.clone();
        next["verifier"] = verifier.clone();
        next["password"] = record.to_json();
        self.save(&next)?;
        self.state = next;
        Ok(())
    }

    /// Only a v3 verifier can be verified locally; legacy records return an
    /// error when re-reading the encrypted password.
    pub fn read_password(&self) -> Result<String, String> {
        let Some(record) = self.state.get("password") else {
            return Ok(String::new());
        };
        let key = load_password_key(&self.directory, false)?;
        let record = PasswordRecord::from_json(record)?;
        decrypt_password(&record, &key, &self.store_context(self.verifier()))
    }

    pub fn save_settings(
        &mut self,
        address: &str,
        port: u32,
        interfaces: &[String],
    ) -> Result<(), String> {
        if !(is_address(address) || address == ALL_INTERFACES) || !(1..=65535).contains(&port) {
            return Err("Invalid LAN listener address".into());
        }
        if address != ALL_INTERFACES && !interfaces.iter().any(|found| found == address) {
            return Err("Selected LAN interface is unavailable".into());
        }
        let mut next = self.state.clone();
        next["settings"]["ports"][address] = json!(port);
        self.save(&next)?;
        self.state = next;
        Ok(())
    }

    /// An unconfigured address uses the default port.
    pub fn port_for(&self, address: &str) -> u32 {
        self.settings()
            .get("ports")
            .and_then(|ports| ports.get(address))
            .and_then(Value::as_u64)
            .map_or(DEFAULT_PORT, |port| port as u32)
    }

    pub fn has_port_for(&self, address: &str) -> bool {
        self.settings()
            .get("ports")
            .is_some_and(|ports| ports.get(address).is_some())
    }

    pub fn select_address(&mut self, address: &str, interfaces: &[String]) -> Result<(), String> {
        if !interfaces.iter().any(|found| found == address) {
            return Err("Selected LAN interface is unavailable".into());
        }
        if self.settings().get("address").and_then(Value::as_str) == Some(address) {
            return Ok(());
        }
        let mut next = self.state.clone();
        next["settings"]["address"] = Value::String(address.to_string());
        self.save(&next)?;
        self.state = next;
        Ok(())
    }

    pub fn save_listener_mode(
        &mut self,
        listen_all: bool,
        ports: &[(&str, u32)],
    ) -> Result<(), String> {
        let mut next = self.state.clone();
        next["settings"]["listen_all"] = Value::Bool(listen_all);
        for (address, port) in ports {
            if !(is_address(address) || *address == ALL_INTERFACES) || !(1..=65535).contains(port) {
                return Err("Invalid LAN listener address".into());
            }
            next["settings"]["ports"][*address] = json!(port);
        }
        self.save(&next)?;
        self.state = next;
        Ok(())
    }

    fn store_context(&self, verifier: &Value) -> String {
        format!("cacrremote.lan.password.v1:{}:{}", self.id, verifier)
    }

    fn save(&self, state: &Value) -> Result<(), String> {
        write_state(&self.directory.join(IDENTITY_FILE), state)
    }
}

fn write_state(store: &Path, state: &Value) -> Result<(), String> {
    private_file::write(
        store,
        &serde_json::to_string_pretty(state).map_err(|_| "Invalid LAN identity store")?,
    )
    .map_err(|_| "Cannot save LAN identity".to_string())
}

/// Legacy verifiers are accepted only to recover the encrypted password.
fn verifier_supported(verifier: &Value) -> bool {
    match verifier.get("version").and_then(Value::as_u64) {
        Some(1) => {
            verifier.get("algorithm").and_then(Value::as_str) == Some("scrypt-32768-8-1")
                && verifier
                    .get("salt")
                    .and_then(Value::as_str)
                    .is_some_and(|salt| is_lower_hex(salt, 32))
                && verifier
                    .get("hash")
                    .and_then(Value::as_str)
                    .is_some_and(|hash| is_lower_hex(hash, 64))
        }
        Some(2) => {
            verifier.get("algorithm").and_then(Value::as_str)
                == Some("spake2p-p256-scrypt-32768-8-1")
                && verifier
                    .get("salt")
                    .and_then(Value::as_str)
                    .is_some_and(|salt| is_lower_hex(salt, 32))
                && verifier
                    .get("w0")
                    .and_then(Value::as_str)
                    .is_some_and(|w0| is_lower_hex(w0, 64))
                && verifier
                    .get("L")
                    .and_then(Value::as_str)
                    .is_some_and(|l| is_lower_hex(l, 130))
        }
        Some(_) => LanIdentity::current_verifier(verifier),
        None => false,
    }
}

// Kept for callers that parse a target before connecting.
pub fn dial_endpoint(text: &str) -> Result<DialEndpoint, String> {
    crate::lan_identity::parse_dial_endpoint(text, DEFAULT_PORT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Files {
        verifies: AtomicU32,
    }

    impl IdentityFiles for Files {
        fn create(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String> {
            std::fs::write(private_key, b"key").map_err(|error| error.to_string())?;
            std::fs::write(certificate, b"cert").map_err(|error| error.to_string())
        }

        fn verify(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String> {
            self.verifies.fetch_add(1, Ordering::Relaxed);
            let key = std::fs::read(private_key).map_err(|_| "key")?;
            let cert = std::fs::read(certificate).map_err(|_| "cert")?;
            if key == b"key" && cert == b"cert" {
                Ok(())
            } else {
                Err("LAN certificate invalid or expired".into())
            }
        }
    }

    fn directory(name: &str) -> PathBuf {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-lan-identity-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn files() -> Files {
        Files {
            verifies: AtomicU32::new(0),
        }
    }

    #[test]
    fn fresh_directory_creates_certificate_state_and_settings() {
        let path = directory("fresh");
        let identity = LanIdentity::load(&path, &mut files()).expect("load");
        assert_eq!(identity.id().len(), 32);
        assert!(identity
            .id()
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(identity.certificate().exists());
        assert!(identity.private_key().exists());
        assert!(identity.verifier().is_null());
        assert!(identity.listen_all());
        assert_eq!(identity.port_for("192.0.2.10"), DEFAULT_PORT);
        assert!(!identity.has_port_for("192.0.2.10"));
        assert_eq!(identity.settings()["version"], 2);
        assert_eq!(identity.settings()["address"], "");

        let reloaded = LanIdentity::load(&path, &mut files()).expect("reload");
        assert_eq!(reloaded.id(), identity.id());
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn corrupt_or_incomplete_store_is_not_replaced() {
        let path = directory("corrupt");
        private_file::write(&path.join(IDENTITY_FILE), "{not json").unwrap();
        assert!(LanIdentity::load(&path, &mut files()).is_err());

        let incomplete = directory("incomplete");
        std::fs::write(incomplete.join(PRIVATE_KEY_FILE), b"key").unwrap();
        assert!(LanIdentity::load(&incomplete, &mut files()).is_err());
        assert!(!incomplete.join(IDENTITY_FILE).exists());

        let bad_id = directory("bad-id");
        private_file::write(
            &bad_id.join(IDENTITY_FILE),
            &json!({"version": 1, "device_id": "A".repeat(32)}).to_string(),
        )
        .unwrap();
        std::fs::write(bad_id.join(PRIVATE_KEY_FILE), b"key").unwrap();
        std::fs::write(bad_id.join(CERTIFICATE_FILE), b"cert").unwrap();
        assert!(LanIdentity::load(&bad_id, &mut files()).is_err());
        for path in [&path, &incomplete, &bad_id] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[test]
    fn legacy_settings_are_migrated_in_memory() {
        let path = directory("migrate");
        private_file::write(
            &path.join(IDENTITY_FILE),
            &json!({
                "version": 1,
                "device_id": "a".repeat(32),
                "verifier": null,
                "trust": [{"id": "x"}],
                "password_attempts": 3,
                "settings": {
                    "address": "192.0.2.10",
                    "port": 53000,
                    "enabled": true,
                    "interface": "eth0",
                    "ports": {"0.0.0.0": 52888},
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(path.join(PRIVATE_KEY_FILE), b"key").unwrap();
        std::fs::write(path.join(CERTIFICATE_FILE), b"cert").unwrap();
        let identity = LanIdentity::load(&path, &mut files()).expect("load");
        let settings = identity.settings();
        assert_eq!(settings["address"], "192.0.2.10");
        assert_eq!(settings["version"], 2);
        assert_eq!(settings["ports"][ALL_INTERFACES], 52888);
        assert!(settings["ports"].get("0.0.0.0").is_none());
        assert!(settings.get("enabled").is_none());
        assert!(settings.get("interface").is_none());
        assert!(settings.get("port").is_none());
        assert!(identity.verifier().is_null());
        // The migration is in memory; the file keeps its legacy shape.
        let text = std::fs::read_to_string(path.join(IDENTITY_FILE)).unwrap();
        assert!(text.contains("0.0.0.0"));
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn legacy_endpoint_without_ports_becomes_a_port_entry() {
        let path = directory("legacy-port");
        private_file::write(
            &path.join(IDENTITY_FILE),
            &json!({
                "version": 1,
                "device_id": "b".repeat(32),
                "verifier": null,
                "settings": {"address": "2001:db8::5", "port": 52900},
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(path.join(PRIVATE_KEY_FILE), b"key").unwrap();
        std::fs::write(path.join(CERTIFICATE_FILE), b"cert").unwrap();
        let identity = LanIdentity::load(&path, &mut files()).expect("load");
        assert_eq!(identity.port_for("2001:db8::5"), 52900);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn password_lifecycle_round_trips_and_verifies() {
        let path = directory("password");
        let mut identity = LanIdentity::load(&path, &mut files()).expect("load");
        let (password, verifier) = LanIdentity::generate_password().expect("generate");
        assert!(LanIdentity::current_verifier(&verifier));
        assert_eq!(identity.read_password().expect("empty"), "");
        identity.set_password(&password, &verifier).expect("set");
        assert_eq!(identity.read_password().expect("read"), password);
        assert!(LanIdentity::verify_password(&verifier, &password));
        assert!(!LanIdentity::verify_password(&verifier, "AAAAAA"));
        assert!(identity.set_password("bad", &verifier).is_err());
        assert!(identity
            .set_password("Ab3d9Z", &json!({"version": 3}))
            .is_err());

        // The reload decrypts with the persisted key and context.
        let reloaded = LanIdentity::load(&path, &mut files()).expect("reload");
        assert_eq!(reloaded.read_password().expect("read"), password);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn settings_require_available_interfaces_and_valid_ports() {
        let path = directory("settings");
        let mut identity = LanIdentity::load(&path, &mut files()).expect("load");
        let interfaces = vec!["192.0.2.10".to_string()];
        assert!(identity
            .save_settings("192.0.2.11", 52888, &interfaces)
            .is_err());
        assert!(identity
            .save_settings("192.0.2.10", 0, &interfaces)
            .is_err());
        assert!(identity
            .save_settings("192.0.2.10", 65536, &interfaces)
            .is_err());
        identity
            .save_settings("192.0.2.10", 53000, &interfaces)
            .expect("save");
        assert_eq!(identity.port_for("192.0.2.10"), 53000);
        assert!(identity.has_port_for("192.0.2.10"));
        identity
            .select_address("192.0.2.10", &interfaces)
            .expect("select");
        assert_eq!(identity.settings()["address"], "192.0.2.10");
        assert!(identity.select_address("192.0.2.11", &interfaces).is_err());
        identity
            .save_listener_mode(false, &[("198.51.100.7", 54000)])
            .expect("listener mode");
        assert!(!identity.listen_all());
        assert!(identity.save_listener_mode(true, &[("bad", 1)]).is_err());
        assert!(identity
            .save_listener_mode(true, &[("198.51.100.7", 70000)])
            .is_err());
        let _ = std::fs::remove_dir_all(&path);
    }
}
