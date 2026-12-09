//! `gui/runtime/privacy_control_state.h` and `privacy_session_policy.h`.
//!
//! Presentation and command admission use the same host-confirmed state; every
//! connected controller must support privacy before it can be enabled.

use std::collections::BTreeMap;

use crossdesk_wire::remote_action::{PrivacyState, PrivacyStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivacyControlState {
    pub active: bool,
    pub enabled: bool,
    pub off: bool,
    pub unsupported: bool,
    pub can_toggle: bool,
}

pub fn privacy_control_state(
    status: &PrivacyStatus,
    received: bool,
    command_pending: bool,
    status_age_ms: u64,
    command_age_ms: u64,
) -> PrivacyControlState {
    let mut result = PrivacyControlState::default();
    let timeout = command_pending && command_age_ms > 15_000;
    result.unsupported = timeout
        || (received
            && (status_age_ms > 5_000
                || !status.supported
                || status.state == PrivacyState::Failed));
    if result.unsupported {
        return result;
    }
    result.active = status.overlay_active
        || status.remote_paused
        || matches!(
            status.state,
            PrivacyState::On
                | PrivacyState::Starting
                | PrivacyState::Stopping
                | PrivacyState::Failed
        );
    // A command in flight only gates repeated clicks; it adds no display state.
    result.enabled = received
        && status.state == PrivacyState::On
        && status.overlay_active
        && !status.remote_paused;
    result.off = received && status.state == PrivacyState::Off && !result.active;
    result.can_toggle = !command_pending && (result.active || received);
    result
}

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
    use super::{privacy_control_state, PrivacySessionPolicy};
    use crossdesk_wire::remote_action::{PrivacyState, PrivacyStatus};

    fn status(state: PrivacyState) -> PrivacyStatus {
        PrivacyStatus {
            state,
            supported: true,
            overlay_active: state == PrivacyState::On,
            ..PrivacyStatus::default()
        }
    }

    #[test]
    fn control_state_reflects_the_host_confirmation() {
        let on = privacy_control_state(&status(PrivacyState::On), true, false, 100, 0);
        assert!(on.active);
        assert!(on.enabled);
        assert!(!on.off);
        assert!(on.can_toggle);

        let off = privacy_control_state(&status(PrivacyState::Off), true, false, 100, 0);
        assert!(!off.active);
        assert!(off.off);
        assert!(off.can_toggle);

        let pending = privacy_control_state(&status(PrivacyState::On), true, true, 100, 0);
        assert!(!pending.can_toggle);

        let unsupported = privacy_control_state(&status(PrivacyState::On), true, false, 5_001, 0);
        assert!(unsupported.unsupported);
        assert!(!unsupported.active);
        assert!(!unsupported.can_toggle);

        let timed_out = privacy_control_state(&status(PrivacyState::On), true, true, 100, 15_001);
        assert!(timed_out.unsupported);
        let unreceived = privacy_control_state(&status(PrivacyState::On), false, false, 0, 0);
        assert!(!unreceived.off);
        assert!(!unreceived.enabled);
    }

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
