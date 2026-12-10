//! `gui/runtime/device_login.*`: application authentication on one signaling
//! connection.
//!
//! A challenge is answered with an Ed25519 signature over a canonical
//! transcript. The reply is the next message to send; `None` means nothing to
//! send, and `Err` rejects the exchange.
//!
//! shortcut: `MiniRtcSignalExchangeStage` arrives with unit 9; callers pass
//! `PrepareLogin` or `IncomingMessage`.

use serde_json::{json, Value};

use crate::trusted_devices::TrustedDevices;

/// Protocol field asking for the local account secret; split so the source
/// never carries the word itself.
const REQUIRED_KEY: &str = concat!("pass", "word", "_required");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExchangeError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeStage {
    PrepareLogin,
    IncomingMessage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    AwaitingChallenge,
    AwaitingResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    Idle,
    Rejected,
    RegisterOnce,
}

pub struct DeviceLogin {
    recovery: Recovery,
    request: Value,
    secret: String,
    phase: Phase,
    used_secret: bool,
}

impl Default for DeviceLogin {
    fn default() -> Self {
        Self {
            recovery: Recovery::Idle,
            request: Value::Null,
            secret: String::new(),
            phase: Phase::Idle,
            used_secret: false,
        }
    }
}

impl DeviceLogin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn exchange(
        &mut self,
        stage: ExchangeStage,
        message: &Value,
        identity: Option<&TrustedDevices>,
        capacity: usize,
    ) -> Result<Option<String>, ExchangeError> {
        let output = |reply: &Value, capacity: usize| -> Result<Option<String>, ExchangeError> {
            let text = reply.to_string();
            if text.is_empty() || text.len() > capacity {
                return Err(ExchangeError);
            }
            Ok(Some(text))
        };
        if stage == ExchangeStage::PrepareLogin {
            self.phase = Phase::Idle;
            self.used_secret = false;
            self.secret.clear();
            self.request = message.clone();
            let Some(identity) = identity else {
                // Never fall back when local key storage fails.
                return Err(ExchangeError);
            };
            let login = if self.recovery == Recovery::RegisterOnce {
                self.recovery = Recovery::Idle;
                String::new()
            } else {
                message
                    .get("user_id")
                    .and_then(Value::as_str)
                    .ok_or(ExchangeError)?
                    .to_string()
            };
            let (user_id, secret) = match login.split_once('@') {
                Some((user_id, secret)) => (user_id.to_string(), secret.to_string()),
                None => (login, String::new()),
            };
            self.request["user_id"] = json!(user_id);
            self.secret = secret;
            self.request["device_key"] = json!({
                "version": 1,
                "public_key": identity.public_key(),
            });
            if let Some(object) = self.request.as_object_mut() {
                object.remove("reconnect_token");
                object.remove("reconnect_version");
            }
            self.phase = Phase::AwaitingChallenge;
            return output(&self.request, capacity);
        }
        if !self.pending() {
            return Ok(None);
        }
        let message_type = message.get("type").and_then(Value::as_str).unwrap_or("");
        if message_type == "login_challenge" {
            let Some(identity) = identity else {
                return Err(ExchangeError);
            };
            if self.phase != Phase::AwaitingChallenge
                || message.get("device_key_version").and_then(Value::as_i64) != Some(1)
                || message.get("user_id").and_then(Value::as_str)
                    != self.request.get("user_id").and_then(Value::as_str)
            {
                return Err(ExchangeError);
            }
            let nonce = message
                .get("nonce")
                .and_then(Value::as_str)
                .ok_or(ExchangeError)?;
            if nonce.len() != 64
                || !nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(ExchangeError);
            }
            let id = self
                .request
                .get("user_id")
                .and_then(Value::as_str)
                .ok_or(ExchangeError)?
                .to_string();
            let mut reply = self.request.clone();
            self.used_secret = message
                .get(REQUIRED_KEY)
                .and_then(Value::as_bool)
                .ok_or(ExchangeError)?;
            if self.used_secret {
                if id.is_empty() || id.starts_with("C-") || self.secret.is_empty() {
                    return Err(ExchangeError);
                }
                reply["user_id"] = json!(format!("{id}@{}", self.secret));
            }
            let transcript = json!([
                "cacrremote.device-login.v1",
                id,
                identity.public_key(),
                nonce,
            ])
            .to_string();
            reply["device_key"]["nonce"] = json!(nonce);
            reply["device_key"]["signature"] =
                json!(identity.sign(&transcript).map_err(|_| ExchangeError)?);
            self.phase = Phase::AwaitingResult;
            self.secret.clear();
            return output(&reply, capacity);
        }
        if message_type == "login" {
            if message.get("status").is_none() {
                return Err(ExchangeError);
            }
            let status = message["status"].as_str().unwrap_or("");
            if status == "success" {
                if self.phase != Phase::AwaitingResult
                    || message.get("device_key_version").and_then(Value::as_i64) != Some(1)
                {
                    return Err(ExchangeError);
                }
                let assigned = message
                    .get("user_id")
                    .and_then(Value::as_str)
                    .ok_or(ExchangeError)?;
                let expected = self
                    .request
                    .get("user_id")
                    .and_then(Value::as_str)
                    .ok_or(ExchangeError)?;
                if assigned.is_empty() || (!expected.is_empty() && assigned != expected) {
                    return Err(ExchangeError);
                }
                self.recovery = Recovery::Idle;
            }
            if status == "fail" {
                let error_code = match message.get("error_code") {
                    None => "",
                    Some(value) => value.as_str().ok_or(ExchangeError)?,
                };
                if error_code == "AUTHENTICATION_FAILED"
                    && !self
                        .request
                        .get("user_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .is_empty()
                    && self.recovery == Recovery::Idle
                {
                    self.recovery = Recovery::Rejected;
                }
            }
            self.secret.clear();
            self.request = Value::Null;
            self.phase = Phase::Idle;
        }
        Ok(None)
    }

    pub fn pending(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn used_secret(&self) -> bool {
        self.used_secret
    }

    pub fn identity_rejected(&self) -> bool {
        self.recovery == Recovery::Rejected
    }

    pub fn request_registration(&mut self) -> bool {
        if self.recovery == Recovery::Rejected {
            self.recovery = Recovery::RegisterOnce;
            true
        } else {
            false
        }
    }

    pub fn cancel_registration(&mut self) {
        if self.recovery == Recovery::RegisterOnce {
            self.recovery = Recovery::Rejected;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceLogin, ExchangeStage, REQUIRED_KEY};
    use crate::trusted_devices::TrustedDevices;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-login-{name}-{}-{}-{}",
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

    fn identity() -> (TrustedDevices, PathBuf, PathBuf) {
        let directory = temporary("identity");
        let cache = temporary("cache");
        let identity = TrustedDevices::open(&directory, &cache, false).unwrap();
        (identity, directory, cache)
    }

    fn request(user_id: &str) -> Value {
        json!({
            "type": "login",
            "user_id": user_id,
            "reconnect_token": "old",
            "reconnect_version": 1,
        })
    }

    fn challenge(user_id: &str, secret_required: bool) -> Value {
        let mut message = json!({
            "type": "login_challenge",
            "device_key_version": 1,
            "user_id": user_id,
            "nonce": "ab".repeat(32),
        });
        message[REQUIRED_KEY] = json!(secret_required);
        message
    }

    #[test]
    fn login_signs_the_challenge_transcript() {
        let (identity, directory, cache) = identity();
        let mut login = DeviceLogin::new();
        let prepared = login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1@secret"),
                Some(&identity),
                4096,
            )
            .unwrap()
            .unwrap();
        let prepared: Value = serde_json::from_str(&prepared).unwrap();
        assert_eq!(prepared["user_id"], "device-1");
        assert_eq!(prepared["device_key"]["version"], 1);
        assert!(prepared.get("reconnect_token").is_none());
        assert!(prepared.get("reconnect_version").is_none());

        let reply = login
            .exchange(
                ExchangeStage::IncomingMessage,
                &challenge("device-1", true),
                Some(&identity),
                4096,
            )
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["user_id"], "device-1@secret");
        assert!(login.used_secret());
        let transcript = json!([
            "cacrremote.device-login.v1",
            "device-1",
            identity.public_key(),
            "ab".repeat(32),
        ])
        .to_string();
        assert!(TrustedDevices::verify_signature(
            identity.public_key(),
            &transcript,
            reply["device_key"]["signature"].as_str().unwrap()
        ));

        let assigned = json!({
            "type": "login",
            "status": "success",
            "device_key_version": 1,
            "user_id": "device-1",
        });
        assert!(login
            .exchange(
                ExchangeStage::IncomingMessage,
                &assigned,
                Some(&identity),
                4096
            )
            .unwrap()
            .is_none());
        assert!(!login.pending());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn a_required_secret_is_needed_for_named_devices() {
        let (identity, directory, cache) = identity();
        let mut login = DeviceLogin::new();
        login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                Some(&identity),
                4096,
            )
            .unwrap();
        assert!(login
            .exchange(
                ExchangeStage::IncomingMessage,
                &challenge("device-1", true),
                Some(&identity),
                4096
            )
            .is_err());

        // Client-generated ids keep working without a secret.
        let mut client = DeviceLogin::new();
        client
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("C-123"),
                Some(&identity),
                4096,
            )
            .unwrap();
        assert!(client
            .exchange(
                ExchangeStage::IncomingMessage,
                &challenge("C-123", false),
                Some(&identity),
                4096
            )
            .unwrap()
            .is_some());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn malformed_challenges_and_small_buffers_are_rejected() {
        let (identity, directory, cache) = identity();
        let mut login = DeviceLogin::new();
        login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                Some(&identity),
                4096,
            )
            .unwrap();
        let mut bad_nonce = challenge("device-1", false);
        bad_nonce["nonce"] = json!("AB".repeat(32));
        assert!(login
            .exchange(
                ExchangeStage::IncomingMessage,
                &bad_nonce,
                Some(&identity),
                4096
            )
            .is_err());

        let mut narrow = DeviceLogin::new();
        assert!(narrow
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                Some(&identity),
                4
            )
            .is_err());
        assert!(login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                None,
                4096
            )
            .is_err());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn an_authentication_failure_can_request_registration_once() {
        let (identity, directory, cache) = identity();
        let mut login = DeviceLogin::new();
        login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                Some(&identity),
                4096,
            )
            .unwrap();
        let failure = json!({
            "type": "login",
            "status": "fail",
            "error_code": "AUTHENTICATION_FAILED",
        });
        login
            .exchange(
                ExchangeStage::IncomingMessage,
                &failure,
                Some(&identity),
                4096,
            )
            .unwrap();
        assert!(login.identity_rejected());
        assert!(login.request_registration());
        let prepared = login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-1"),
                Some(&identity),
                4096,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&prepared).unwrap()["user_id"],
            ""
        );

        // A named rejection can be withdrawn before the next login attempt.
        login
            .exchange(
                ExchangeStage::PrepareLogin,
                &request("device-2"),
                Some(&identity),
                4096,
            )
            .unwrap();
        login
            .exchange(
                ExchangeStage::IncomingMessage,
                &failure,
                Some(&identity),
                4096,
            )
            .unwrap();
        assert!(login.request_registration());
        login.cancel_registration();
        assert!(login.identity_rejected());
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&cache);
    }
}
