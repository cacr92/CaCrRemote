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

    #[test]
    fn unsupported_covers_unsupported_host_and_failed_state() {
        // An out-of-range wire value normalizes to Failed; both it and a host
        // that says "not supported" must surface as unsupported, skipping the
        // active/enabled table below entirely.
        let unsupported_host = PrivacyStatus {
            state: PrivacyState::On,
            supported: false,
            overlay_active: true,
            ..PrivacyStatus::default()
        };
        let unsupported = privacy_control_state(&unsupported_host, true, false, 100, 0);
        assert!(unsupported.unsupported);
        assert!(!unsupported.active);
        assert!(!unsupported.can_toggle);

        let failed = privacy_control_state(&status(PrivacyState::Failed), true, false, 100, 0);
        assert!(failed.unsupported);
        assert!(!failed.active);
    }

    #[test]
    fn age_thresholds_are_exclusive() {
        // Exactly at the threshold: still supported, and a pending command is
        // merely gated, not timed out.
        let st = privacy_control_state(&status(PrivacyState::On), true, false, 5_000, 0);
        assert!(!st.unsupported);
        assert!(st.enabled);

        let st = privacy_control_state(&status(PrivacyState::On), true, true, 100, 15_000);
        assert!(!st.unsupported);
        assert!(!st.can_toggle);
    }

    #[test]
    fn active_and_enabled_follow_overlay_and_pause_flags() {
        // Overlay active while the state is Off: active wins, off does not.
        let overlay = PrivacyStatus {
            state: PrivacyState::Off,
            supported: true,
            overlay_active: true,
            ..PrivacyStatus::default()
        };
        let st = privacy_control_state(&overlay, true, false, 100, 0);
        assert!(st.active);
        assert!(!st.off);

        // Remote pause suppresses enabled even when On and the overlay is up.
        let paused = PrivacyStatus {
            state: PrivacyState::On,
            supported: true,
            overlay_active: true,
            remote_paused: true,
            ..PrivacyStatus::default()
        };
        let st = privacy_control_state(&paused, true, false, 100, 0);
        assert!(st.active);
        assert!(!st.enabled);
    }

    #[test]
    fn default_unknown_state_falls_back_safely() {
        // Wire value 0 / unknown normalizes to Unsupported: no display state is
        // claimed, only that a toggle is possible once a status arrived.
        let st = privacy_control_state(&status(PrivacyState::Unsupported), true, false, 100, 0);
        assert!(!st.unsupported);
        assert!(!st.active);
        assert!(!st.enabled);
        assert!(!st.off);
        assert!(st.can_toggle);

        // Without a received status nothing is claimable at all.
        let st = privacy_control_state(&status(PrivacyState::Unsupported), false, false, 0, 0);
        assert!(!st.can_toggle);
        assert!(!st.off);
    }
}
