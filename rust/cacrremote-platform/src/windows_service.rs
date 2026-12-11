//! Windows service session policies, ported from
//! `platform/windows/service/{unattended_policy,desktop_transition_policy,
//! interactive_state,shutdown_order}.h`.
//!
//! The Win32 service host and session helpers use these decisions to pick an
//! input path, keep the unattended host alive and order shutdown. They are
//! pure so the rules stay testable without a Windows desktop.

mod helper;
mod registration;
mod secure_capture;
pub mod secure_input;
mod session_helper;
mod shared_capture;

pub use shared_capture::{
    prepare_shared_frame, SecureDesktopNv12Cache, SecureDesktopSharedFrameWriter,
    SharedCaptureConfiguration, SharedCaptureLifecycle, StartResult,
};

pub use secure_capture::{
    crop_nv12, secure_capture_error_bytes, secure_capture_start_response,
    secure_capture_stop_response, SecureDesktopDxgiCursorState, SECURE_CAPTURE_GPU_RETRY_MS,
    SECURE_CAPTURE_GPU_WARMUP_MS, SECURE_CAPTURE_OWNER_LEASE_MS,
};

#[cfg(windows)]
pub use secure_capture::{capture_secure_desktop_frame, secure_input_helper_ipc_server_loop};

pub use secure_input::{
    build_secure_text_input_command, desktop_name_for_interactive_stage, desktop_switch_details,
    mouse_plan, parse_interaction_tail, parse_secure_input_capture,
    parse_secure_input_capture_start, parse_secure_input_keyboard, parse_secure_input_mouse,
    secure_input_failure_json, secure_keyboard_response_json, secure_mouse_response_json,
    secure_text_command_fits, validate_secure_text_input, DesktopSwitchDetails, MouseAction,
    MousePlan, SecureCaptureRequest, SecureInputResult, SecureKeyboardCommand, SecureMouseRequest,
    SecureTextInputRequest, SECURE_INPUT_COMMAND_BUFFER_BYTES, SECURE_INPUT_PING_RESPONSE,
    SECURE_TEXT_INPUT_PREFIX, SECURE_TEXT_INPUT_RESPONSE,
};

#[cfg(windows)]
pub use secure_input::{inject_keyboard, inject_mouse, inject_text, ScopedInteractiveDesktop};

#[cfg(windows)]
pub use session_helper::run as run_session_helper;
pub use session_helper::{
    apply_helper_observation, HelperArguments, HelperObservation, VirtualDisplayJob,
    VirtualDisplayOperations, SESSION_HELPER_STATE_POLL_MS, SESSION_HELPER_USAGE,
};

pub use helper::{
    build_virtual_display_plug_command, determine_interactive_stage, helper_error_json,
    helper_status_json, is_credential_ui_visible, is_desktop_transition_input_error,
    is_secure_input_desktop, is_virtual_display_mutation, lock_app_visible,
    parse_virtual_display_plug_command, secure_desktop_frame_mapping,
    secure_desktop_frame_ready_event, secure_input_helper_pipe, session_helper_pipe,
    session_locked_or_fallback, virtual_display_status_json, HelperStatus,
    SecureDesktopFrameHeader, SecureDesktopSharedFrameHeader, SessionUiProcesses,
    VirtualDisplayStatus, PRIVACY_DISPLAY_PLUG_COMMAND, PRIVACY_DISPLAY_UNPLUG_COMMAND,
    SECURE_DESKTOP_FRAME_MAGIC, SECURE_DESKTOP_FRAME_MAPPING_PREFIX,
    SECURE_DESKTOP_FRAME_READY_EVENT_PREFIX, SECURE_DESKTOP_FRAME_VERSION,
    SECURE_INPUT_CAPTURE_PREFIX, SECURE_INPUT_CAPTURE_START_PREFIX,
    SECURE_INPUT_CAPTURE_STOP_COMMAND, SECURE_INPUT_HELPER_PIPE_PREFIX,
    SECURE_INPUT_KEYBOARD_PREFIX, SECURE_INPUT_MOUSE_PREFIX, SECURE_INPUT_PIPE_BUFFER_BYTES,
    SECURE_INPUT_RELATIVE_MOUSE_PREFIX, SERVICE_PRECISE_WHEEL_HORIZONTAL,
    SERVICE_PRECISE_WHEEL_VERTICAL, SESSION_HELPER_PIPE_PREFIX, SESSION_HELPER_STATUS_COMMAND,
    VIRTUAL_DISPLAY_PLUG_PREFIX, VIRTUAL_DISPLAY_STATUS_COMMAND, VIRTUAL_DISPLAY_UNPLUG_COMMAND,
};
#[cfg(windows)]
pub use helper::{
    input_desktop_info, query_session_lock_state, query_session_ui_processes, InputDesktopInfo,
};

pub mod host;
#[cfg(windows)]
mod pipe;
pub mod rdp_handoff;
#[cfg(windows)]
mod sas;
pub mod unattended;
#[cfg(windows)]
pub use pipe::{query_named_pipe, PipeError};

#[cfg(windows)]
pub use registration::{
    install, query_registration, repair, set_start_type, start, stop, uninstall,
};
pub use registration::{
    is_current_service_command, registration_state, service_command, session_helper_path,
    start_type_for_unattended, ServiceRegistration, ServiceRegistrationState, SERVICE_AUTO_START,
    SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_DISPLAY_NAME, SERVICE_NAME,
    SESSION_HELPER_FILE,
};

/// No logged-in-user condition: a console at the sign-in screen is a valid
/// target. Lock/unlock and GUI presence must not interrupt an existing host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnattendedProcessAction {
    Keep,
    Start,
    Stop,
}

const UNAVAILABLE_SESSION: u32 = 0xFFFF_FFFF;

pub fn unattended_action(
    enabled: bool,
    console_session: u32,
    running: bool,
    process_session: u32,
) -> UnattendedProcessAction {
    let target = enabled && console_session != UNAVAILABLE_SESSION && console_session != 0;
    if running {
        if target && process_session == console_session {
            UnattendedProcessAction::Keep
        } else {
            UnattendedProcessAction::Stop
        }
    } else if target {
        UnattendedProcessAction::Start
    } else {
        UnattendedProcessAction::Keep
    }
}

/// Count completed monitor intervals, excluding time spent suspended.
pub struct UnattendedHeartbeat {
    remaining_ms: u32,
}

impl Default for UnattendedHeartbeat {
    fn default() -> Self {
        // Allow for initial capture/device setup.
        Self {
            remaining_ms: 120_000,
        }
    }
}

impl UnattendedHeartbeat {
    pub fn expired(&mut self, progressed: bool, interval_ms: u32) -> bool {
        if progressed {
            self.remaining_ms = 30_000;
        } else if self.remaining_ms <= interval_ms {
            return true;
        } else {
            self.remaining_ms -= interval_ms;
        }
        false
    }
}

/// Windows can display an elevated UAC dialog on Default when secure-desktop
/// prompting is disabled. Preserve its authorized SYSTEM input path.
///
/// An elevated application still lives on Default. SendInput only reports
/// insertion into the input stream, not delivery to that application's UI.
/// Use the authorized service proactively for an unelevated host, including
/// clicks on an elevated window that has not become the foreground window.
pub fn prefer_user_desktop_input(
    user_desktop_active: bool,
    consent_ui_visible: bool,
    service_available: bool,
    process_elevated: bool,
) -> bool {
    user_desktop_active && !consent_ui_visible && (process_elevated || !service_available)
}

/// These failures explicitly precede injection; timeouts remain ambiguous.
pub fn is_desktop_input_setup_pending(error: &str) -> bool {
    matches!(
        error,
        "interactive_state_pending" | "secure_input_helper_not_ready" | "secure_input_not_active"
    )
}

/// A reply received after a notification can still contain a pre-event sample.
pub fn is_current_desktop_sample(
    sample_started: u64,
    event_tick: u64,
    lock_known: bool,
    session_locked: bool,
    sample_locked: bool,
) -> bool {
    (event_tick == 0 || sample_started > event_tick)
        && (!lock_known || session_locked == sample_locked)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopInputResult {
    pub delivered: bool,
    /// True only when the path explicitly refused the input before injection.
    /// A pipe timeout may have happened after a click/key was applied: never
    /// replay it.
    pub not_injected: bool,
    /// The ordinary desktop injector rejected its single input event (for
    /// example UIPI). The authorized service can retry even on the same
    /// desktop.
    pub retry_with_service: bool,
}

pub fn dispatch_desktop_input<ProbeUser, SendUser, SendSecure>(
    mut probe_user: ProbeUser,
    mut send_user: SendUser,
    mut send_secure: SendSecure,
) -> bool
where
    ProbeUser: FnMut() -> bool,
    SendUser: FnMut() -> DesktopInputResult,
    SendSecure: FnMut() -> DesktopInputResult,
{
    let user = probe_user();
    let result = if user { send_user() } else { send_secure() };
    if result.delivered {
        return true;
    }
    if !result.not_injected {
        return false;
    }
    if user && result.retry_with_service {
        // Do not replay a failed/ambiguous service request through another
        // path.
        return send_secure().delivered;
    }
    let current_user = probe_user();
    if current_user == user {
        return false;
    }
    // Handle a switch between the probe and injection exactly once. Ordering
    // is synchronous, so button/key releases cannot overtake their
    // corresponding downs.
    if current_user {
        send_user().delivered
    } else {
        send_secure().delivered
    }
}

pub fn is_secure_desktop_interaction_required(interactive_stage: &str) -> bool {
    matches!(
        interactive_stage,
        "lock-screen" | "credential-ui" | "secure-desktop"
    )
}

#[allow(clippy::too_many_arguments)]
pub fn should_normalize_unlock_to_user_desktop(
    interactive_lock_screen_visible: bool,
    interactive_stage: &str,
    session_locked: bool,
    interactive_logon_ui_visible: bool,
    interactive_secure_desktop_active: bool,
    credential_ui_visible: bool,
    credential_box_visible: bool,
    unlock_ui_visible: bool,
    last_session_event: &str,
) -> bool {
    if !interactive_lock_screen_visible && interactive_stage != "lock-screen" {
        return false;
    }
    if session_locked
        || interactive_logon_ui_visible
        || interactive_secure_desktop_active
        || credential_ui_visible
        || credential_box_visible
        || unlock_ui_visible
    {
        return false;
    }
    last_session_event != "session-lock"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsShutdownRole {
    Host,
    Helper,
}

/// Windows shuts processes down from high to low (the default is 0x280).
/// Keep the remote host alive while ordinary applications ask the user to
/// resolve a blocked shutdown. The helpers must outlive the host. Stay inside
/// the application range; 0x000-0x0ff is reserved for the operating system.
pub fn windows_shutdown_level(role: WindowsShutdownRole) -> u32 {
    match role {
        WindowsShutdownRole::Host => 0x101,
        WindowsShutdownRole::Helper => 0x100,
    }
}

/// `ConfigureWindowsShutdownOrder`: change only the order, without vetoing
/// shutdown or extending its timeout.
#[cfg(windows)]
pub fn configure_windows_shutdown_order(role: WindowsShutdownRole) -> u32 {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_GEN_FAILURE};
    use windows_sys::Win32::System::Threading::SetProcessShutdownParameters;
    // SAFETY: the flags only select the shutdown order.
    if unsafe { SetProcessShutdownParameters(windows_shutdown_level(role), 0) } != 0 {
        return 0;
    }
    let error = unsafe { GetLastError() };
    if error != 0 {
        error
    } else {
        ERROR_GEN_FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn heartbeat_uses_a_long_startup_budget_and_resets_after_progress() {
        let mut heartbeat = UnattendedHeartbeat::default();
        for _ in 0..3 {
            assert!(!heartbeat.expired(false, 30_000));
        }
        assert!(heartbeat.expired(false, 30_000));

        assert!(!heartbeat.expired(true, 30_000));
        assert!(heartbeat.expired(false, 30_000));
    }

    #[test]
    fn unattended_action_follows_the_console_session() {
        use UnattendedProcessAction::{Keep, Start, Stop};
        assert_eq!(unattended_action(false, 1, false, 0), Keep);
        assert_eq!(unattended_action(true, 0, false, 0), Keep);
        assert_eq!(unattended_action(true, UNAVAILABLE_SESSION, false, 0), Keep);
        assert_eq!(unattended_action(true, 1, false, 0), Start);
        assert_eq!(unattended_action(true, 1, true, 1), Keep);
        assert_eq!(unattended_action(true, 1, true, 2), Stop);
        assert_eq!(unattended_action(false, 1, true, 1), Stop);
    }

    #[test]
    fn user_desktop_input_is_preferred_only_when_authorized() {
        assert!(prefer_user_desktop_input(true, false, true, true));
        assert!(prefer_user_desktop_input(true, false, false, false));
        assert!(!prefer_user_desktop_input(true, false, true, false));
        assert!(!prefer_user_desktop_input(true, true, true, true));
        assert!(!prefer_user_desktop_input(false, false, false, false));
    }

    #[test]
    fn only_explicit_pre_injection_failures_are_pending() {
        for error in [
            "interactive_state_pending",
            "secure_input_helper_not_ready",
            "secure_input_not_active",
        ] {
            assert!(is_desktop_input_setup_pending(error));
        }
        assert!(!is_desktop_input_setup_pending("pipe_read_failed"));
        assert!(!is_desktop_input_setup_pending(""));
    }

    #[test]
    fn desktop_samples_must_be_newer_than_known_lock_events() {
        assert!(is_current_desktop_sample(10, 0, false, false, false));
        assert!(is_current_desktop_sample(10, 9, true, true, true));
        assert!(!is_current_desktop_sample(9, 10, false, false, false));
        assert!(!is_current_desktop_sample(10, 9, true, true, false));
        assert!(is_current_desktop_sample(10, 9, false, false, true));
    }

    fn result(delivered: bool, not_injected: bool, retry: bool) -> DesktopInputResult {
        DesktopInputResult {
            delivered,
            not_injected,
            retry_with_service: retry,
        }
    }

    #[test]
    fn dispatch_stops_after_delivery() {
        let secure_calls = Cell::new(0);
        let delivered = dispatch_desktop_input(
            || true,
            || result(true, false, false),
            || {
                secure_calls.set(secure_calls.get() + 1);
                result(true, false, false)
            },
        );
        assert!(delivered);
        assert_eq!(secure_calls.get(), 0);
    }

    #[test]
    fn dispatch_does_not_replay_an_ambiguous_service_failure() {
        let secure_calls = Cell::new(0);
        let delivered = dispatch_desktop_input(
            || false,
            || result(true, false, false),
            || {
                secure_calls.set(secure_calls.get() + 1);
                result(false, false, false)
            },
        );
        assert!(!delivered);
        assert_eq!(secure_calls.get(), 1);
    }

    #[test]
    fn dispatch_retries_user_injection_through_the_service() {
        let secure_calls = Cell::new(0);
        let delivered = dispatch_desktop_input(
            || true,
            || result(false, true, true),
            || {
                secure_calls.set(secure_calls.get() + 1);
                result(true, true, false)
            },
        );
        assert!(delivered);
        assert_eq!(secure_calls.get(), 1);
    }

    #[test]
    fn dispatch_switches_desktop_between_probe_and_injection() {
        let probes = Cell::new(0);
        let delivered = dispatch_desktop_input(
            || {
                probes.set(probes.get() + 1);
                probes.get() > 1
            },
            || result(false, true, false),
            || result(false, true, false),
        );
        assert!(!delivered);
        assert_eq!(probes.get(), 2);

        let probes = Cell::new(0);
        let delivered = dispatch_desktop_input(
            || {
                probes.set(probes.get() + 1);
                probes.get() == 1
            },
            || result(false, true, false),
            || result(true, true, false),
        );
        assert!(delivered);
        assert_eq!(probes.get(), 2);
    }

    #[test]
    fn secure_desktop_stages_require_the_helper() {
        for stage in ["lock-screen", "credential-ui", "secure-desktop"] {
            assert!(is_secure_desktop_interaction_required(stage));
        }
        assert!(!is_secure_desktop_interaction_required("user-desktop"));
        assert!(!is_secure_desktop_interaction_required(""));
    }

    #[test]
    fn unlock_normalization_needs_a_bare_lock_screen() {
        assert!(should_normalize_unlock_to_user_desktop(
            true, "", false, false, false, false, false, false, "unlock"
        ));
        assert!(should_normalize_unlock_to_user_desktop(
            false,
            "lock-screen",
            false,
            false,
            false,
            false,
            false,
            false,
            ""
        ));
        assert!(!should_normalize_unlock_to_user_desktop(
            false,
            "user-desktop",
            false,
            false,
            false,
            false,
            false,
            false,
            ""
        ));
        for flag in 0..6 {
            let mut args = [false; 6];
            args[flag] = true;
            assert!(!should_normalize_unlock_to_user_desktop(
                true, "", args[0], args[1], args[2], args[3], args[4], args[5], ""
            ));
        }
        assert!(!should_normalize_unlock_to_user_desktop(
            true,
            "",
            false,
            false,
            false,
            false,
            false,
            false,
            "session-lock"
        ));
    }

    #[test]
    fn helpers_shut_down_before_the_remote_host() {
        assert_eq!(windows_shutdown_level(WindowsShutdownRole::Host), 0x101);
        assert_eq!(windows_shutdown_level(WindowsShutdownRole::Helper), 0x100);
    }
}
