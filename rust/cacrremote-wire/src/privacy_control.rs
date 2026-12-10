//! `gui/runtime/privacy_control_state.h`: the controller-side privacy button
//! state derived from the host's latest status report.

use crate::remote_action::{PrivacyState, PrivacyStatus};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
