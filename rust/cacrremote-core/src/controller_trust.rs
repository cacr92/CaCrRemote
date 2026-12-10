//! Host-side trusted-controller gate, from `gui/runtime/device_trust_runtime.*`.
//!
//! A host that allows only trusted devices issues a fresh nonce challenge to
//! every admitted controller over the control stream, verifies the Ed25519
//! proof against the local trusted list, and admits the controller only after
//! that, replaying the host-information message it sent while pending. The
//! controller's view of the exchange is in `cacrremote-controller::device_trust`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::trusted_devices::TrustedDevices;
use cacrremote_wire::remote_action::ControlType;

const CHALLENGE_INTERVAL: Duration = Duration::from_secs(1);
const PROOF_DEADLINE: Duration = Duration::from_secs(10);
const REJECTION_CLOSE_DELAY: Duration = Duration::from_secs(2);
const MAX_TRUST_MESSAGE: usize = 4096;

/// What the host loop has to do for one controller this tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Challenge {
        controller: String,
        nonce: String,
    },
    Admit {
        controller: String,
        early_host_information: Option<(String, Vec<u8>)>,
    },
    Reject {
        controller: String,
        reason: &'static str,
        notify: bool,
    },
    Close {
        controller: String,
    },
}

struct State {
    nonce: String,
    pending: bool,
    /// Public key proven for the current challenge, once verified.
    public_key: Option<String>,
    invalid: Option<&'static str>,
    capable: bool,
    supports_rejection_notice: bool,
    deadline: Instant,
    next_challenge: Instant,
    /// Stream and bytes of the host-information message held until admission.
    early_host_information: Option<(String, Vec<u8>)>,
    closing: bool,
    rejection_close_at: Option<Instant>,
}

impl State {
    fn new(now: Instant, required: bool) -> Self {
        Self {
            nonce: String::new(),
            pending: required,
            public_key: None,
            invalid: None,
            capable: false,
            supports_rejection_notice: false,
            deadline: now + PROOF_DEADLINE,
            next_challenge: now,
            early_host_information: None,
            closing: false,
            rejection_close_at: None,
        }
    }

    fn trusted(&self, devices: Option<&TrustedDevices>) -> bool {
        let Some(public_key) = self.public_key.as_deref() else {
            return false;
        };
        devices.is_some_and(|devices| devices.contains(public_key))
    }
}

pub struct ControllerTrust {
    required: bool,
    devices: Option<TrustedDevices>,
    states: BTreeMap<String, State>,
}

impl ControllerTrust {
    pub fn new(required: bool, devices: Option<TrustedDevices>) -> Self {
        Self {
            required,
            devices,
            states: BTreeMap::new(),
        }
    }

    /// Called on a connected controller. `true` admits it immediately; `false`
    /// leaves it pending until `tick` admits or rejects it.
    pub fn begin(&mut self, controller: &str, now: Instant) -> bool {
        if let Some(state) = self.states.get_mut(controller) {
            // Duplicate Connected notifications must not restart the challenge.
            let allowed = !self.required || state.trusted(self.devices.as_ref());
            state.pending = !allowed;
            return allowed;
        }
        let mut state = State::new(now, self.required);
        match &self.devices {
            Some(_) => match TrustedDevices::nonce() {
                Ok(nonce) => state.nonce = nonce,
                Err(_) => state.invalid = Some("challenge_generation_failed"),
            },
            // Without the signing identity no challenge can be proven; only a
            // host that requires trust rejects on it.
            None => state.invalid = Some("identity_unavailable"),
        }
        self.states.insert(controller.to_string(), state);
        !self.required
    }

    /// Whether user data from this controller may reach the session yet.
    pub fn allows(&self, controller: &str) -> bool {
        if !self.required {
            return true;
        }
        self.states
            .get(controller)
            .is_some_and(|state| state.trusted(self.devices.as_ref()))
    }

    /// Handles one control-stream packet. Returns true when it was a trust
    /// message the host consumed; otherwise the caller forwards it normally.
    pub fn handle(&mut self, controller: &str, stream: &str, data: &[u8], now: Instant) -> bool {
        if data.is_empty() || data.len() > MAX_TRUST_MESSAGE {
            return false;
        }
        let Ok(message) = serde_json::from_slice::<Value>(data) else {
            return false;
        };
        if !message.is_object() {
            return false;
        }
        let Some(message_type) = message.get("type") else {
            return false;
        };
        let Some(state) = self.states.get_mut(controller) else {
            return false;
        };
        if message_type.as_i64() == Some(ControlType::HostInformation as i64) {
            // Advertised through an existing message so disabled restrictions
            // send no unfamiliar protocol messages to legacy clients.
            if message.get("device_trust_version").and_then(Value::as_i64) == Some(1) {
                state.capable = true;
            }
            if state.pending && state.invalid.is_none() {
                state.early_host_information = Some((stream.to_string(), data.to_vec()));
                return true;
            }
            return false;
        }
        let Some(kind) = message_type.as_str() else {
            return false;
        };
        if !kind.starts_with("device_trust_") {
            return false;
        }
        if kind == "device_trust_proof" {
            if state.invalid.is_some() || state.public_key.is_some() || now >= state.deadline {
                return true;
            }
            // Accept once per fresh challenge; malformed or replayed proofs
            // grant nothing.
            let (device, failure) = TrustedDevices::verify(&message, &state.nonce);
            match device {
                Some(device) => {
                    state.public_key = Some(device.public_key);
                    state.supports_rejection_notice = message
                        .get("supports_rejection_notice")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                }
                None => state.invalid = Some(TrustedDevices::proof_failure_reason(failure)),
            }
        }
        // `device_trust_challenge` and `device_trust_rejected` only matter to a
        // peer that is itself controlling this connection; a host consumes them.
        true
    }

    /// Per-tick challenge, admission and rejection, mirroring
    /// `TickControllerTrust`.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        let required = self.required;
        for (controller, state) in &mut self.states {
            if state.closing {
                if state.rejection_close_at.is_some_and(|at| now >= at) {
                    state.rejection_close_at = None;
                    actions.push(Action::Close {
                        controller: controller.clone(),
                    });
                }
                continue;
            }
            let trusted = state.trusted(self.devices.as_ref());
            if required
                && (state.invalid.is_some()
                    || (state.public_key.is_some() && !trusted)
                    || (state.public_key.is_none() && now >= state.deadline))
            {
                let reason = state.invalid.unwrap_or(if state.public_key.is_some() {
                    "public_key_not_trusted"
                } else {
                    "proof_timeout"
                });
                state.invalid = Some(reason);
                state.closing = true;
                // An unadmitted viewer that understands the notice leaves on
                // receipt; the wait is bounded if the notice or close is lost.
                let notify =
                    state.pending && state.public_key.is_some() && state.supports_rejection_notice;
                if notify {
                    state.rejection_close_at = Some(now + REJECTION_CLOSE_DELAY);
                }
                actions.push(Action::Reject {
                    controller: controller.clone(),
                    reason,
                    notify,
                });
            } else if state.pending && (!required || trusted) {
                state.pending = false;
                actions.push(Action::Admit {
                    controller: controller.clone(),
                    early_host_information: state.early_host_information.take(),
                });
            }
            if (required || state.capable)
                && state.invalid.is_none()
                && state.public_key.is_none()
                && now < state.deadline
                && now >= state.next_challenge
            {
                state.next_challenge = now + CHALLENGE_INTERVAL;
                actions.push(Action::Challenge {
                    controller: controller.clone(),
                    nonce: state.nonce.clone(),
                });
            }
        }
        actions
    }

    pub fn forget(&mut self, controller: &str) {
        self.states.remove(controller);
    }

    pub fn challenge_message(nonce: &str) -> String {
        serde_json::json!({
            "type": "device_trust_challenge",
            "version": 1,
            "nonce": nonce,
        })
        .to_string()
    }

    pub fn rejection_message(reason: &str) -> String {
        serde_json::json!({
            "type": "device_trust_rejected",
            "reason": reason,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trusted_devices::Device;
    fn directory(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-controller-trust-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before the epoch")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn identity(tag: &str) -> TrustedDevices {
        let root = directory(tag);
        TrustedDevices::open(&root.join("device"), &root.join("cache"), false)
            .expect("trusted device identity")
    }

    fn proof(controller: &TrustedDevices, nonce: &str, id: &str) -> Vec<u8> {
        controller
            .proof(nonce, id, "Controller")
            .expect("proof")
            .to_string()
            .into_bytes()
    }

    fn challenge(actions: &[Action]) -> Option<String> {
        actions.iter().rev().find_map(|action| match action {
            Action::Challenge { nonce, .. } => Some(nonce.clone()),
            _ => None,
        })
    }

    #[test]
    fn an_unrestricted_host_admits_every_controller() {
        let mut trust = ControllerTrust::new(false, Some(identity("open-host")));
        let now = Instant::now();
        assert!(trust.begin("controller", now));
        assert!(trust.allows("controller"));
        assert!(trust.tick(now).is_empty());
        // Capability is learned from the host-information message the host
        // normally forwards, and then the challenge still goes out.
        assert!(!trust.handle(
            "controller",
            "control_data",
            br#"{"type":3,"device_trust_version":1}"#,
            now
        ));
        assert!(challenge(&trust.tick(now + CHALLENGE_INTERVAL)).is_some());
    }

    #[test]
    fn a_trusted_proof_admits_and_replays_early_host_information() {
        let host = identity("trusted-host");
        let controller = identity("trusted-controller");
        host.add(Device {
            public_key: controller.public_key().to_string(),
            name: "Controller".to_string(),
            device_id: "111111111".to_string(),
        })
        .expect("trusted device");
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, Some(host));
        assert!(!trust.begin("111111111", start));
        assert!(!trust.allows("111111111"));
        let nonce = challenge(&trust.tick(start)).expect("challenge before the first proof");
        let early: &[u8] = br#"{"type":3,"host_name":"Desk"}"#;
        assert!(trust.handle("111111111", "control_data", early, start));
        assert!(trust.handle(
            "111111111",
            "control_data",
            &proof(&controller, &nonce, "111111111"),
            start
        ));
        let actions = trust.tick(start);
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Admit { early_host_information: Some((stream, data)), .. }
                if stream == "control_data" && data.as_slice() == early
        )));
        assert!(trust.allows("111111111"));
    }

    #[test]
    fn an_unlisted_key_is_rejected_with_a_notice() {
        let host = identity("unlisted-host");
        let controller = identity("unlisted-controller");
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, Some(host));
        assert!(!trust.begin("222222222", start));
        let nonce = challenge(&trust.tick(start)).expect("challenge");
        let mut message: Value =
            serde_json::from_slice(&proof(&controller, &nonce, "222222222")).expect("proof");
        message["supports_rejection_notice"] = Value::Bool(true);
        assert!(trust.handle(
            "222222222",
            "control_data",
            message.to_string().as_bytes(),
            start
        ));
        let actions = trust.tick(start);
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Reject {
                reason: "public_key_not_trusted",
                notify: true,
                ..
            }
        )));
        assert!(trust.tick(start).is_empty());
        assert!(trust
            .tick(start + REJECTION_CLOSE_DELAY)
            .iter()
            .any(|action| matches!(action, Action::Close { .. })));
    }

    #[test]
    fn a_missing_proof_times_out() {
        let host = identity("timeout-host");
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, Some(host));
        assert!(!trust.begin("333333333", start));
        let actions = trust.tick(start + PROOF_DEADLINE);
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Reject {
                reason: "proof_timeout",
                notify: false,
                ..
            }
        )));
    }

    #[test]
    fn a_malformed_proof_is_invalid_immediately() {
        let host = identity("malformed-host");
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, Some(host));
        assert!(!trust.begin("444444444", start));
        assert!(trust.handle(
            "444444444",
            "control_data",
            br#"{"type":"device_trust_proof"}"#,
            start
        ));
        let actions = trust.tick(start);
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Reject {
                reason: "malformed_proof",
                ..
            }
        )));
    }

    #[test]
    fn an_unavailable_identity_rejects_at_once() {
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, None);
        assert!(!trust.begin("555555555", start));
        let actions = trust.tick(start);
        assert!(actions.iter().any(|action| matches!(
            action,
            Action::Reject {
                reason: "identity_unavailable",
                ..
            }
        )));
    }

    #[test]
    fn forgetting_a_controller_drops_its_challenge_state() {
        let host = identity("forget-host");
        let start = Instant::now();
        let mut trust = ControllerTrust::new(true, Some(host));
        assert!(!trust.begin("666666666", start));
        trust.forget("666666666");
        assert!(trust.tick(start).is_empty());
        // A reconnect gets a fresh challenge rather than the old nonce.
        assert!(!trust.begin("666666666", start));
        assert!(challenge(&trust.tick(start)).is_some());
    }
}
