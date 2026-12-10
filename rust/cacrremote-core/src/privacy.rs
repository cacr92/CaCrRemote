//! `gui/runtime/privacy_control_state.h` and `privacy_session_policy.h`.
//!
//! Presentation and command admission use the same host-confirmed state; every
//! connected controller must support privacy before it can be enabled.

use std::collections::BTreeMap;

pub use cacrremote_wire::privacy_control::{privacy_control_state, PrivacyControlState};

/// Privacy covers the local displays, so every connected controller must
/// explicitly support its controls.
#[derive(Default)]
pub struct PrivacySessionPolicy {
    controllers: BTreeMap<String, bool>,
    early_support: BTreeMap<String, bool>,
    automatic_controller: Option<String>,
}

impl PrivacySessionPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// Web controllers render through the browser and expose no privacy UI.
    pub fn is_web_controller(remote_id: &str) -> bool {
        remote_id.contains("web")
    }

    pub fn connected(&mut self, remote_id: &str, automatic_privacy: bool) -> bool {
        let inserted = !self.controllers.contains_key(remote_id);
        self.controllers
            .entry(remote_id.to_string())
            .or_insert(false);
        if inserted
            && self.controllers.len() == 1
            && automatic_privacy
            && !Self::is_web_controller(remote_id)
        {
            self.automatic_controller = Some(remote_id.to_string());
        }
        match self.early_support.remove(remote_id) {
            Some(supported) => self.set_supported(remote_id, supported),
            None => false,
        }
    }

    /// Cache transport-authenticated metadata; it grants no control until
    /// `connected` admits that session.
    pub fn remember_support(&mut self, remote_id: &str, supported: bool) {
        self.early_support.insert(remote_id.to_string(), supported);
    }

    pub fn disconnected(&mut self, remote_id: &str) {
        self.controllers.remove(remote_id);
        self.early_support.remove(remote_id);
        if self.automatic_controller.as_deref() == Some(remote_id) {
            self.automatic_controller = None;
        }
    }

    /// Consume automatic activation once, on the first controller's host info.
    pub fn set_supported(&mut self, remote_id: &str, supported: bool) -> bool {
        let Some(entry) = self.controllers.get_mut(remote_id) else {
            return false;
        };
        *entry = supported && !Self::is_web_controller(remote_id);
        if self.automatic_controller.as_deref() != Some(remote_id) {
            return false;
        }
        self.automatic_controller = None;
        self.can_enable()
    }

    pub fn supports(&self, remote_id: &str) -> bool {
        self.controllers.get(remote_id).copied().unwrap_or(false)
    }

    pub fn can_enable(&self) -> bool {
        !self.controllers.is_empty() && self.controllers.values().all(|supported| *supported)
    }
}

#[cfg(test)]
mod tests {
    use super::PrivacySessionPolicy;

    #[test]
    fn every_controller_must_support_privacy() {
        let mut policy = PrivacySessionPolicy::new();
        policy.remember_support("peer-a", true);
        // Without automatic activation the call only records support.
        assert!(!policy.connected("peer-a", false));
        assert!(policy.can_enable());
        assert!(policy.supports("peer-a"));

        policy.remember_support("peer-b", false);
        assert!(!policy.connected("peer-b", false));
        assert!(!policy.can_enable());
        assert!(!policy.supports("peer-b"));

        policy.disconnected("peer-b");
        assert!(policy.can_enable());
        policy.disconnected("peer-a");
        assert!(!policy.can_enable());
    }

    #[test]
    fn automatic_privacy_activates_once_for_the_first_controller() {
        let mut policy = PrivacySessionPolicy::new();
        policy.remember_support("peer-a", true);
        policy.remember_support("peer-b", true);
        assert!(policy.connected("peer-a", true));
        // The second controller joins after automatic activation was consumed.
        assert!(!policy.connected("peer-b", false));
        // Repeated metadata cannot re-enable an explicit exit.
        assert!(!policy.set_supported("peer-a", true));

        let mut web_first = PrivacySessionPolicy::new();
        web_first.remember_support("web-1", true);
        assert!(!web_first.connected("web-1", true));
        assert!(!web_first.can_enable());
        assert!(!PrivacySessionPolicy::is_web_controller("peer-a"));
        assert!(PrivacySessionPolicy::is_web_controller("tab-web"));
    }
}
