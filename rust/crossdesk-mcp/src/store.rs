//! Port of `apps/mcp/src/store.ts` (config half).
//!
//! The device book is a strict version-1 JSON file under `~/.config/crossdesk/mcp`.
//! Credentials live in the system keyring or an environment variable and are
//! never written here; the keyring half follows in a later unit.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::common::{self, Failure};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Panel {
    #[default]
    Auto,
    Apps,
    Browser,
    Terminal,
    Off,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DecodePath {
    #[default]
    Browser,
    Minirtc,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Decoder {
    #[default]
    Auto,
    Software,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VideoOptions {
    #[serde(default)]
    pub decode_path: DecodePath,
    #[serde(default)]
    pub decoder: Decoder,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Authorization {
    Observe,
    Control,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Credential {
    Keyring,
    Environment,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub alias: String,
    pub device_id: String,
    pub server: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<Authorization>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_variable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock_credential: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock_environment_variable: Option<String>,
}

impl Device {
    fn valid(&self) -> bool {
        common::is_alias(&self.alias)
            && common::is_device_id(&self.device_id)
            && common::is_host(&self.server)
            && self.port >= 1
            && self
                .environment_variable
                .as_deref()
                .map_or(true, common::is_environment_variable)
            && self
                .unlock_environment_variable
                .as_deref()
                .map_or(true, common::is_environment_variable)
    }

    fn credential_provider(credential: Option<Credential>) -> &'static str {
        match credential {
            Some(Credential::Keyring) => "keyring",
            Some(Credential::Environment) => "environment",
            None => "none",
        }
    }

    pub fn summary(&self) -> Value {
        json!({
            "device_alias": self.alias,
            "device_id": self.device_id,
            "server": self.server,
            "port": self.port,
            "authorization": match self.authorization {
                Some(Authorization::Observe) => "observe",
                Some(Authorization::Control) => "control",
                None => "none",
            },
            "credential_provider": Self::credential_provider(self.credential),
            "unlock_credential_provider": Self::credential_provider(self.unlock_credential),
        })
    }
}

fn default_server() -> String {
    "api.crossdesk.cn".to_string()
}

fn default_port() -> u16 {
    9099
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub panel: Panel,
    #[serde(default)]
    pub video: VideoOptions,
    #[serde(default = "default_server")]
    pub server: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub devices: Vec<Device>,
}

impl Config {
    pub fn fresh() -> Self {
        Self {
            version: 1,
            panel: Panel::Auto,
            video: VideoOptions::default(),
            server: default_server(),
            port: default_port(),
            devices: Vec::new(),
        }
    }

    pub fn parse(value: &Value) -> Result<Self, Failure> {
        let config: Config =
            serde_json::from_value(value.clone()).map_err(|_| Failure::new("CONFIG_INVALID"))?;
        if config.version != 1
            || !common::is_host(&config.server)
            || config.port < 1
            || config.devices.len() > 256
            || !config.devices.iter().all(Device::valid)
        {
            return Err(Failure::new("CONFIG_INVALID"));
        }
        Ok(config)
    }
}

#[derive(Clone, Debug)]
pub struct DeviceStore {
    pub directory: PathBuf,
    pub file: PathBuf,
}

fn home_directory() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn normalize(directory: &str) -> PathBuf {
    let path = Path::new(directory);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn is_not_found(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
}

impl DeviceStore {
    pub fn new(directory: Option<&str>) -> Self {
        let directory = match directory {
            Some(directory) => normalize(directory),
            None => home_directory()
                .join(".config")
                .join("crossdesk")
                .join("mcp"),
        };
        let file = directory.join("devices.json");
        Self { directory, file }
    }

    #[cfg(unix)]
    fn private_directory(path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }

    #[cfg(not(unix))]
    fn private_directory(path: &Path) -> std::io::Result<()> {
        fs::create_dir_all(path)
    }

    pub fn initialize(&self) -> Result<(), Failure> {
        Self::private_directory(&self.directory)
            .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))?;
        Self::private_directory(&self.directory.join("logs"))
            .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))
    }

    pub fn config(&self) -> Result<Config, Failure> {
        match fs::read(&self.file) {
            Ok(bytes) => {
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(|_| Failure::new("CONFIG_INVALID"))?;
                Config::parse(&value)
            }
            Err(error) if is_not_found(&error) => Ok(Config::fresh()),
            Err(_) => Err(Failure::new("CONFIG_INVALID")),
        }
    }

    pub fn list(&self) -> Result<Vec<Value>, Failure> {
        Ok(self.config()?.devices.iter().map(Device::summary).collect())
    }

    pub fn device(&self, name: &str) -> Result<Device, Failure> {
        self.config()?
            .devices
            .into_iter()
            .find(|device| device.alias == name)
            .ok_or_else(|| Failure::new("DEVICE_NOT_FOUND"))
    }

    /// Keyring account: `sha256(JSON.stringify([directory, server, port, device_id]))`,
    /// with `"unlock"` appended for the unlock credential.
    pub fn account(&self, device: &Device, unlock: bool) -> String {
        let mut identity = vec![
            json!(self.directory.to_string_lossy()),
            json!(device.server),
            json!(device.port),
            json!(device.device_id),
        ];
        if unlock {
            identity.push(json!("unlock"));
        }
        let digest = Sha256::digest(serde_json::to_vec(&identity).unwrap_or_default());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Where connection and unlock secrets live. The keyring is the production
/// store; tests substitute an in-memory one.
pub trait CredentialStore {
    fn get(&self, account: &str) -> Result<Option<String>, Failure>;
    fn set(&self, account: &str, secret: &str) -> Result<(), Failure>;
    fn delete(&self, account: &str) -> Result<(), Failure>;
}

/// System keyring entries under the `crossdesk-mcp` service.
pub struct KeyringCredentials;

impl KeyringCredentials {
    fn entry(account: &str) -> Result<keyring::Entry, Failure> {
        keyring::Entry::new("crossdesk-mcp", account)
            .map_err(|_| Failure::new("CREDENTIAL_STORE_UNAVAILABLE"))
    }
}

impl CredentialStore for KeyringCredentials {
    fn get(&self, account: &str) -> Result<Option<String>, Failure> {
        match Self::entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(Failure::new("CREDENTIAL_STORE_UNAVAILABLE")),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), Failure> {
        Self::entry(account)?
            .set_password(secret)
            .map_err(|_| Failure::new("CREDENTIAL_STORE_UNAVAILABLE"))
    }

    fn delete(&self, account: &str) -> Result<(), Failure> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(Failure::new("CREDENTIAL_STORE_UNAVAILABLE")),
        }
    }
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    // SAFETY: kill(pid, 0) performs only an existence and permission check.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn process_alive(_pid: i32) -> bool {
    // shortcut: no Windows probe yet; a live owner answers "busy" rather than
    // being reaped, which never corrupts the config.
    true
}

/// An exclusive `lock-<hash>` file; removing it on drop releases the lock.
#[derive(Debug)]
pub struct Lock {
    path: PathBuf,
    released: bool,
}

impl Lock {
    pub fn release(mut self) {
        self.release_inner();
    }

    fn release_inner(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.release_inner();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Device,
    Unlock,
}

impl DeviceStore {
    /// Read the connection or unlock secret for `device`.
    pub fn secret(
        &self,
        device: &Device,
        unlock: bool,
        env: &std::collections::BTreeMap<String, String>,
        credentials: &dyn CredentialStore,
    ) -> Result<String, Failure> {
        let provider = if unlock {
            device.unlock_credential
        } else {
            device.credential
        };
        let variable = if unlock {
            &device.unlock_environment_variable
        } else {
            &device.environment_variable
        };
        if provider == Some(Credential::Environment) {
            if let Some(name) = variable {
                if let Some(secret) = env.get(name) {
                    return Ok(secret.clone());
                }
            }
        } else if provider == Some(Credential::Keyring) {
            if let Some(secret) = credentials
                .get(&self.account(device, unlock))
                .map_err(|_| Failure::new("CREDENTIAL_STORE_UNAVAILABLE"))?
            {
                return Ok(secret);
            }
        }
        Err(Failure::new(if unlock {
            "UNLOCK_CREDENTIAL_REQUIRED"
        } else {
            "AUTH_REQUIRED"
        }))
    }

    pub fn save(
        &self,
        mut device: Device,
        password: Option<&str>,
        unlock_secret: Option<&str>,
        update: Update,
        credentials: &dyn CredentialStore,
    ) -> Result<(), Failure> {
        if !device.valid() {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        if let Some(secret) = unlock_secret {
            if !common::is_unlock_password(secret) {
                return Err(Failure::new("INVALID_ARGUMENT"));
            }
        }
        let guard = self.lock("config")?;
        let mut restore: Vec<(String, Option<String>)> = Vec::new();
        let outcome = self.save_locked(
            &mut device,
            password,
            unlock_secret,
            update,
            credentials,
            &mut restore,
        );
        guard.release();
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => {
                let mut restored = true;
                for (account, previous) in restore.iter().rev() {
                    let result = match previous {
                        Some(secret) => credentials.set(account, secret),
                        None => credentials.delete(account),
                    };
                    if result.is_err() {
                        restored = false;
                    }
                }
                Err(if restored {
                    error
                } else {
                    Failure::new("CREDENTIAL_ROLLBACK_FAILED")
                })
            }
        }
    }

    pub fn save_unlock(&self, device: Device, unlock_secret: &str) -> Result<(), Failure> {
        self.save(
            device,
            None,
            Some(unlock_secret),
            Update::Unlock,
            &KeyringCredentials,
        )
    }

    fn save_locked(
        &self,
        device: &mut Device,
        password: Option<&str>,
        unlock_secret: Option<&str>,
        update: Update,
        credentials: &dyn CredentialStore,
        restore: &mut Vec<(String, Option<String>)>,
    ) -> Result<(), Failure> {
        let mut config = self.config()?;
        let previous = config
            .devices
            .iter()
            .find(|item| item.alias == device.alias)
            .cloned();
        if let Some(previous) = &previous {
            if previous.device_id != device.device_id
                || previous.server != device.server
                || previous.port != device.port
            {
                return Err(Failure::new("DEVICE_ALIAS_CONFLICT"));
            }
        }
        if update == Update::Unlock {
            *device = previous
                .clone()
                .ok_or_else(|| Failure::new("SAVE_DEVICE_REQUIRED"))?;
        }
        if password.is_some() {
            device.credential = Some(Credential::Keyring);
            device.environment_variable = None;
        }
        // Keep separately configured system credentials when updating connection settings.
        if let Some(previous) = &previous {
            if device.unlock_credential.is_none() {
                device.unlock_credential = previous.unlock_credential;
                device.unlock_environment_variable = previous.unlock_environment_variable.clone();
            }
        }
        if unlock_secret.is_some() {
            device.unlock_credential = Some(Credential::Keyring);
            device.unlock_environment_variable = None;
        }
        config.devices.retain(|item| item.alias != device.alias);
        config.devices.push(device.clone());
        Config::parse(&serde_json::to_value(&config).map_err(|_| Failure::new("CONFIG_INVALID"))?)?;
        let mut save_secret = |unlock: bool, secret: &str| -> Result<(), Failure> {
            let account = self.account(device, unlock);
            let previous = credentials
                .get(&account)
                .map_err(|_| Failure::new("CREDENTIAL_STORE_UNAVAILABLE"))?;
            restore.push((account.clone(), previous));
            credentials
                .set(&account, secret)
                .map_err(|_| Failure::new("CREDENTIAL_STORE_UNAVAILABLE"))
        };
        if let Some(secret) = password {
            save_secret(false, secret)?;
        }
        if let Some(secret) = unlock_secret {
            save_secret(true, secret)?;
        }
        let temporary = PathBuf::from(format!(
            "{}.{}.tmp",
            self.file.to_string_lossy(),
            common::token()
        ));
        let written = (|| -> std::io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            let mut bytes = serde_json::to_vec_pretty(&config).map_err(std::io::Error::other)?;
            bytes.push(b'\n');
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, &self.file)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
            return Err(Failure::new("INTERNAL_ERROR"));
        }
        Ok(())
    }

    /// Take the `lock-<hash>` file for `name`, or fail with `DEVICE_BUSY`.
    pub fn lock(&self, name: &str) -> Result<Lock, Failure> {
        let digest = Sha256::digest(name.as_bytes());
        let hash: String = digest[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = self.directory.join(format!("lock-{hash}"));
        for _ in 0..2 {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut handle) => {
                    let _ = write!(handle, "{}", std::process::id());
                    let _ = handle.sync_all();
                    return Ok(Lock {
                        path,
                        released: false,
                    });
                }
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(Failure::new("CONFIG_WRITE_FAILED"));
                }
                Err(_) => {}
            }
            let pid = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .filter(|pid| *pid >= 1)
                .ok_or_else(|| Failure::new("DEVICE_BUSY"))?;
            if process_alive(pid) {
                return Err(Failure::new("DEVICE_BUSY"));
            }
            let _ = fs::remove_file(&path);
        }
        Err(Failure::new("DEVICE_BUSY"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(alias: &str) -> Device {
        Device {
            alias: alias.to_string(),
            device_id: "123456789".to_string(),
            server: "api.crossdesk.cn".to_string(),
            port: 9099,
            authorization: Some(Authorization::Control),
            credential: Some(Credential::Keyring),
            environment_variable: None,
            unlock_credential: None,
            unlock_environment_variable: None,
        }
    }

    #[test]
    fn defaults_match_the_schema() {
        let config = Config::parse(&json!({"version": 1, "devices": []})).unwrap();
        assert_eq!(config.panel, Panel::Auto);
        assert_eq!(config.video.decode_path, DecodePath::Browser);
        assert_eq!(config.video.decoder, Decoder::Auto);
        assert_eq!(config.server, "api.crossdesk.cn");
        assert_eq!(config.port, 9099);
    }

    #[test]
    fn strict_schema_rejects_unknown_and_bad_values() {
        assert!(Config::parse(&json!({"version": 2, "devices": []})).is_err());
        assert!(Config::parse(&json!({"version": 1})).is_err());
        assert!(Config::parse(&json!({"version": 1, "devices": [], "extra": 1})).is_err());
        assert!(Config::parse(&json!({"version": 1, "panel": "sideways", "devices": []})).is_err());
        assert!(Config::parse(&json!({"version": 1, "port": 0, "devices": []})).is_err());
        let mut bad = json!({"version": 1, "devices": [device("客厅")]});
        bad["devices"][0]["device_id"] = json!("1234");
        assert!(Config::parse(&bad).is_err());
        bad["devices"][0]["device_id"] = json!("123456789");
        bad["devices"][0]["port"] = json!(70000);
        assert!(Config::parse(&bad).is_err());
        bad["devices"][0]["port"] = json!(9099);
        bad["devices"][0]["environment_variable"] = json!("lower");
        assert!(Config::parse(&bad).is_err());
    }

    #[test]
    fn summaries_use_none_for_absent_providers() {
        let mut bare = device("Mac");
        bare.authorization = None;
        bare.credential = None;
        let summary = bare.summary();
        assert_eq!(summary["authorization"], "none");
        assert_eq!(summary["credential_provider"], "none");
        assert_eq!(summary["unlock_credential_provider"], "none");
        let full = device("Mac").summary();
        assert_eq!(full["authorization"], "control");
        assert_eq!(full["credential_provider"], "keyring");
    }

    #[test]
    fn account_is_stable_and_purpose_scoped() {
        let store = DeviceStore::new(Some("/tmp/crossdesk-test"));
        let device = device("Mac");
        let connection = store.account(&device, false);
        assert_eq!(connection.len(), 64);
        assert_eq!(connection, store.account(&device, false));
        assert_ne!(connection, store.account(&device, true));
        let other = DeviceStore::new(Some("/tmp/other"));
        assert_ne!(connection, other.account(&device, false));
    }

    #[test]
    fn missing_config_file_is_a_fresh_book() {
        let directory = std::env::temp_dir().join(format!("crossdesk-store-{}", common::token()));
        let store = DeviceStore::new(Some(&directory.to_string_lossy()));
        store.initialize().unwrap();
        let config = store.config().unwrap();
        assert_eq!(config.version, 1);
        assert!(config.devices.is_empty());
        assert!(store.list().unwrap().is_empty());
        assert_eq!(store.device("absent").unwrap_err().code, "DEVICE_NOT_FOUND");
        fs::write(&store.file, b"{").unwrap();
        assert_eq!(store.config().unwrap_err().code, "CONFIG_INVALID");
        let _ = fs::remove_dir_all(&directory);
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Fake {
        secrets: RefCell<BTreeMap<String, String>>,
        fail: RefCell<Option<String>>,
    }

    impl CredentialStore for Fake {
        fn get(&self, account: &str) -> Result<Option<String>, Failure> {
            Ok(self.secrets.borrow().get(account).cloned())
        }

        fn set(&self, account: &str, secret: &str) -> Result<(), Failure> {
            if self.fail.borrow().as_deref() == Some(account) {
                return Err(Failure::new("CREDENTIAL_STORE_UNAVAILABLE"));
            }
            self.secrets
                .borrow_mut()
                .insert(account.to_string(), secret.to_string());
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), Failure> {
            self.secrets.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn store() -> (DeviceStore, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!("crossdesk-cred-{}", common::token()));
        let store = DeviceStore::new(Some(&directory.to_string_lossy()));
        store.initialize().unwrap();
        (store, directory)
    }

    fn device(alias: &str) -> Device {
        Device {
            alias: alias.to_string(),
            device_id: "123456789".to_string(),
            server: "api.crossdesk.cn".to_string(),
            port: 9099,
            authorization: Some(Authorization::Control),
            credential: None,
            environment_variable: None,
            unlock_credential: None,
            unlock_environment_variable: None,
        }
    }

    #[test]
    fn saved_connection_secrets_round_trip() {
        let (store, directory) = store();
        let fake = Fake::default();
        store
            .save(device("Mac"), Some("pässwörd"), None, Update::Device, &fake)
            .unwrap();
        let saved = store.device("Mac").unwrap();
        assert_eq!(saved.credential, Some(Credential::Keyring));
        let env = BTreeMap::new();
        assert_eq!(
            store.secret(&saved, false, &env, &fake).unwrap(),
            "pässwörd"
        );
        assert_eq!(
            store.device("Mac").unwrap().summary()["credential_provider"],
            "keyring"
        );

        let mut environment = device("Linux");
        environment.credential = Some(Credential::Environment);
        environment.environment_variable = Some("CROSSDESK_PASSWORD".into());
        store
            .save(environment.clone(), None, None, Update::Device, &fake)
            .unwrap();
        let mut env = BTreeMap::new();
        assert_eq!(
            store
                .secret(&environment, false, &env, &fake)
                .unwrap_err()
                .code,
            "AUTH_REQUIRED"
        );
        env.insert("CROSSDESK_PASSWORD".into(), "env-secret".into());
        assert_eq!(
            store.secret(&environment, false, &env, &fake).unwrap(),
            "env-secret"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn conflicting_aliases_are_rejected() {
        let (store, directory) = store();
        let fake = Fake::default();
        store
            .save(device("Mac"), None, None, Update::Device, &fake)
            .unwrap();
        let mut moved = device("Mac");
        moved.port = 9100;
        assert_eq!(
            store
                .save(moved, None, None, Update::Device, &fake)
                .unwrap_err()
                .code,
            "DEVICE_ALIAS_CONFLICT"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn unlock_updates_require_a_saved_device() {
        let (store, directory) = store();
        let fake = Fake::default();
        assert_eq!(
            store
                .save(device("Mac"), None, Some("unlock"), Update::Unlock, &fake)
                .unwrap_err()
                .code,
            "SAVE_DEVICE_REQUIRED"
        );
        store
            .save(
                device("Mac"),
                Some("connection"),
                None,
                Update::Device,
                &fake,
            )
            .unwrap();
        store
            .save(device("Mac"), None, Some("unlock"), Update::Unlock, &fake)
            .unwrap();
        let saved = store.device("Mac").unwrap();
        assert_eq!(saved.unlock_credential, Some(Credential::Keyring));
        let env = BTreeMap::new();
        assert_eq!(store.secret(&saved, true, &env, &fake).unwrap(), "unlock");
        assert_eq!(
            store.secret(&saved, false, &env, &fake).unwrap(),
            "connection"
        );
        assert_eq!(
            store
                .save(
                    device("Mac"),
                    None,
                    Some("bad\nsecret"),
                    Update::Unlock,
                    &fake
                )
                .unwrap_err()
                .code,
            "INVALID_ARGUMENT"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_failed_secret_write_restores_the_previous_one() {
        let (store, directory) = store();
        let fake = Fake::default();
        store
            .save(device("Mac"), Some("old"), None, Update::Device, &fake)
            .unwrap();
        let saved = store.device("Mac").unwrap();
        let unlock_account = store.account(&saved, true);
        *fake.fail.borrow_mut() = Some(unlock_account);
        let error = store
            .save(
                device("Mac"),
                Some("new"),
                Some("unlock"),
                Update::Device,
                &fake,
            )
            .unwrap_err();
        assert_eq!(error.code, "CREDENTIAL_STORE_UNAVAILABLE");
        let env = BTreeMap::new();
        assert_eq!(store.secret(&saved, false, &env, &fake).unwrap(), "old");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn locks_exclude_each_other_and_reap_stale_owners() {
        let (store, directory) = store();
        let guard = store.lock("config").unwrap();
        assert_eq!(store.lock("config").unwrap_err().code, "DEVICE_BUSY");
        guard.release();
        let hash: String = Sha256::digest(b"config")[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        std::fs::write(store.directory.join(format!("lock-{hash}")), "999999999").unwrap();
        assert!(store.lock("config").is_ok());
        let _ = std::fs::remove_dir_all(directory);
    }
}
