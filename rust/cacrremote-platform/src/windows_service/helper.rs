//! Session helper protocol and interactive-state policies, ported from
//! `platform/windows/service/{session_helper_shared.h,interactive_desktop.h,
//! session_ui_processes.h}` and the status builders in `session_helper_main.cpp`.
//!
//! The helper runs inside the interactive session and reports its desktop
//! stage; the service polls the same pipe. The decisions are pure so the
//! stage matrix stays testable without a Windows desktop.

use crate::windows_capture::SecureDesktopCursorSnapshot;

pub const SESSION_HELPER_PIPE_PREFIX: &str = r"\\.\pipe\CaCrRemoteSessionHelper-";
pub const SECURE_INPUT_HELPER_PIPE_PREFIX: &str = r"\\.\pipe\CaCrRemoteSecureInputHelper-";
pub const SECURE_DESKTOP_FRAME_MAPPING_PREFIX: &str = r"Global\CaCrRemoteSecureDesktopFrame-";
pub const SECURE_DESKTOP_FRAME_READY_EVENT_PREFIX: &str =
    r"Global\CaCrRemoteSecureDesktopFrameReady-";
pub const SESSION_HELPER_STATUS_COMMAND: &str = "status";
pub const SECURE_INPUT_KEYBOARD_PREFIX: &str = "keyboard:";
pub const SECURE_INPUT_MOUSE_PREFIX: &str = "mouse:";
pub const SECURE_INPUT_RELATIVE_MOUSE_PREFIX: &str = "relative-mouse:";
/// Local IPC flags following legacy mouse flags 0..8. Older helpers reject
/// these instead of interpreting a high-resolution delta as notches.
pub const SERVICE_PRECISE_WHEEL_VERTICAL: i32 = 9;
pub const SERVICE_PRECISE_WHEEL_HORIZONTAL: i32 = 10;
pub const SECURE_INPUT_CAPTURE_PREFIX: &str = "capture:";
pub const SECURE_INPUT_CAPTURE_START_PREFIX: &str = "capture-start:";
pub const SECURE_INPUT_CAPTURE_STOP_COMMAND: &str = "capture-stop";
pub const SECURE_INPUT_PIPE_BUFFER_BYTES: u32 = 16 * 1024 * 1024;
pub const SECURE_DESKTOP_FRAME_MAGIC: u32 = 0x5044_4358;
/// Version 3 distinguishes embedded, hidden and unavailable cursor states.
/// The GUI and local session helper must be deployed together.
pub const SECURE_DESKTOP_FRAME_VERSION: u32 = 3;

/// Session helper IPC sub-protocol for the virtual display, from
/// `usbmmidd_policy.h`. Plug/unplug run asynchronously in the helper; the
/// caller polls the status command until `busy` clears.
pub const VIRTUAL_DISPLAY_STATUS_COMMAND: &str = "virtual-display-status";
pub const VIRTUAL_DISPLAY_PLUG_PREFIX: &str = "virtual-display-plug:";
pub const PRIVACY_DISPLAY_PLUG_COMMAND: &str = "virtual-display-plug:privacy";
pub const VIRTUAL_DISPLAY_UNPLUG_COMMAND: &str = "virtual-display-unplug";
pub const PRIVACY_DISPLAY_UNPLUG_COMMAND: &str = "virtual-display-unplug:privacy";
const VIRTUAL_DISPLAY_MAX_EDGE: i64 = 16384;

/// Plug/unplug install a driver and change the desktop topology as SYSTEM, so
/// only these commands need the client-identity check every poll skips.
pub fn is_virtual_display_mutation(command: &str) -> bool {
    command == VIRTUAL_DISPLAY_UNPLUG_COMMAND
        || command == PRIVACY_DISPLAY_UNPLUG_COMMAND
        || command.starts_with(VIRTUAL_DISPLAY_PLUG_PREFIX)
}

pub fn build_virtual_display_plug_command(width: i32, height: i32, for_privacy: bool) -> String {
    let prefix = if for_privacy {
        "virtual-display-plug:privacy:"
    } else {
        VIRTUAL_DISPLAY_PLUG_PREFIX
    };
    format!("{prefix}{width}x{height}")
}

/// `ParseVirtualDisplayPlugCommand`: both numbers must consume the whole
/// payload, and the size stays inside the driver's 16384-pixel limit.
pub fn parse_virtual_display_plug_command(command: &str, for_privacy: bool) -> Option<(i32, i32)> {
    let prefix = if for_privacy {
        "virtual-display-plug:privacy:"
    } else {
        VIRTUAL_DISPLAY_PLUG_PREFIX
    };
    let payload = command.strip_prefix(prefix)?;
    let separator = payload.find('x')?;
    if separator == 0 || separator + 1 >= payload.len() {
        return None;
    }
    let (width, width_end) = super::secure_input::parse_long_prefix(payload)?;
    if width_end != separator {
        return None;
    }
    let (height, height_end) = super::secure_input::parse_long_prefix(&payload[separator + 1..])?;
    if height_end != payload.len() - separator - 1 {
        return None;
    }
    if width <= 0
        || height <= 0
        || width > VIRTUAL_DISPLAY_MAX_EDGE
        || height > VIRTUAL_DISPLAY_MAX_EDGE
    {
        return None;
    }
    Some((width as i32, height as i32))
}

/// `QueryUsbmmiddStatus` fields; the helper adds the job's own state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualDisplayStatus {
    pub package_available: bool,
    pub package_directory: String,
    pub driver_installed: bool,
    pub plugged_monitors: u32,
}

pub fn virtual_display_status_json(
    status: &VirtualDisplayStatus,
    busy: bool,
    last_action: &str,
    last_error: &str,
) -> String {
    format!(
        "{{\"busy\":{},\"driver_installed\":{},\"last_action\":{},\"last_error\":{},\
         \"ok\":true,\"package_available\":{},\"package_directory\":{},\"plugged_monitors\":{}}}",
        busy,
        status.driver_installed,
        json_string(last_action),
        json_string(last_error),
        status.package_available,
        json_string(&status.package_directory),
        status.plugged_monitors,
    )
}

pub fn session_helper_pipe(session_id: u32) -> String {
    format!("{SESSION_HELPER_PIPE_PREFIX}{session_id}")
}

pub fn secure_input_helper_pipe(session_id: u32) -> String {
    format!("{SECURE_INPUT_HELPER_PIPE_PREFIX}{session_id}")
}

pub fn secure_desktop_frame_mapping(session_id: u32) -> String {
    format!("{SECURE_DESKTOP_FRAME_MAPPING_PREFIX}{session_id}")
}

pub fn secure_desktop_frame_ready_event(session_id: u32) -> String {
    format!("{SECURE_DESKTOP_FRAME_READY_EVENT_PREFIX}{session_id}")
}

/// One captured secure-desktop frame; `payload_size` is the NV12 byte count.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecureDesktopFrameHeader {
    pub magic: u32,
    pub version: u32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub payload_size: u32,
    pub cursor: SecureDesktopCursorSnapshot,
}

/// Shared-memory ring: `writing` guards a producer write, `sequence` orders
/// frames, `buffer_size` caps the payload the consumer may read.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecureDesktopSharedFrameHeader {
    pub magic: u32,
    pub version: u32,
    pub writing: u32,
    pub sequence: u32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub payload_size: u32,
    pub buffer_size: u32,
    pub cursor: SecureDesktopCursorSnapshot,
}

const _: () = assert!(std::mem::size_of::<SecureDesktopFrameHeader>() == 56);
const _: () = assert!(std::mem::size_of::<SecureDesktopSharedFrameHeader>() == 68);

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION: u32 = 1459;

/// Injection can fail while a desktop transition is in flight; the caller
/// retries after the interactive state settles instead of replaying blindly.
pub fn is_desktop_transition_input_error(error: u32) -> bool {
    error == ERROR_ACCESS_DENIED || error == ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION
}

/// Only call with an observation from the interactive session, never Session
/// 0. Process presence (including LogonUI) cannot prove that Default is
/// accessible: shutdown blocking UI may be active while WTS still reports an
/// unlocked user.
pub fn is_secure_input_desktop(available: bool, name: &str, error: u32) -> bool {
    if !available {
        return error == ERROR_ACCESS_DENIED;
    }
    !name.is_empty() && !name.eq_ignore_ascii_case("Default")
}

pub fn determine_interactive_stage(
    lock_app_visible: bool,
    credential_ui_visible: bool,
    secure_desktop_active: bool,
) -> &'static str {
    if credential_ui_visible {
        "credential-ui"
    } else if lock_app_visible {
        "lock-screen"
    } else if secure_desktop_active {
        "secure-desktop"
    } else {
        "user-desktop"
    }
}

pub fn is_credential_ui_visible(
    session_locked: bool,
    logon_ui_running: bool,
    consent_ui_visible: bool,
    input_desktop_available: bool,
    secure_desktop_active: bool,
) -> bool {
    consent_ui_visible
        || ((session_locked || secure_desktop_active)
            && (logon_ui_running || !input_desktop_available))
}

/// UI processes the helper watches; only those inside the helper's session
/// count. `complete` lets the enumeration stop early.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionUiProcesses {
    pub logon: bool,
    pub consent: bool,
    pub lock_app: bool,
}

impl SessionUiProcesses {
    /// Records one process; returns true when every watched process is found.
    pub fn observe(&mut self, exe_name: &str, same_session: bool) -> bool {
        if !same_session {
            return false;
        }
        if exe_name.eq_ignore_ascii_case("LogonUI.exe") {
            self.logon = true;
        } else if exe_name.eq_ignore_ascii_case("Consent.exe") {
            self.consent = true;
        } else if exe_name.eq_ignore_ascii_case("LockApp.exe") {
            self.lock_app = true;
        } else {
            return false;
        }
        self.complete()
    }

    pub fn complete(&self) -> bool {
        self.logon && self.consent && self.lock_app
    }
}

/// WTS can lag a lock; fall back to the observed UI when it has no answer.
pub fn session_locked_or_fallback(
    reported: Option<bool>,
    processes: SessionUiProcesses,
    secure_desktop_active: bool,
) -> bool {
    reported.unwrap_or(processes.lock_app || processes.logon || secure_desktop_active)
}

/// LockApp can linger on Default for a moment after the session unlocks.
pub fn lock_app_visible(session_locked: bool, processes: SessionUiProcesses) -> bool {
    session_locked && processes.lock_app
}

/// One observed helper state; ticks are `GetTickCount64` milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HelperStatus {
    pub session_id: u32,
    pub process_id: u32,
    pub session_locked: bool,
    pub sample_started_tick: u64,
    pub input_desktop_available: bool,
    pub input_desktop_error_code: u32,
    pub input_desktop: String,
    pub lock_app_visible: bool,
    pub logon_ui_visible: bool,
    pub consent_ui_visible: bool,
    pub secure_desktop_active: bool,
    pub started_at_tick: u64,
    pub now_tick: u64,
}

pub(super) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Same fields and alphabetical key order as the nlohmann dump the service
/// parses today.
pub fn helper_status_json(status: &HelperStatus) -> String {
    let credential_ui_visible = is_credential_ui_visible(
        status.session_locked,
        status.logon_ui_visible,
        status.consent_ui_visible,
        status.input_desktop_available,
        status.secure_desktop_active,
    );
    let unlock_ui_visible = credential_ui_visible || status.secure_desktop_active;
    let interactive_stage = determine_interactive_stage(
        status.lock_app_visible,
        credential_ui_visible,
        status.secure_desktop_active,
    );
    let uptime = status.now_tick.saturating_sub(status.started_at_tick);
    let state_age = status.now_tick.saturating_sub(status.sample_started_tick);
    format!(
        "{{\"consent_ui_visible\":{},\"credential_ui_visible\":{},\"input_desktop\":{},\
         \"input_desktop_available\":{},\"input_desktop_error_code\":{},\
         \"interactive_stage\":\"{}\",\"lock_app_visible\":{},\"logon_ui_visible\":{},\
         \"ok\":true,\"process_id\":{},\"sample_started_tick\":{},\
         \"secure_desktop_active\":{},\"session_id\":{},\"session_locked\":{},\
         \"state_age_ms\":{},\"unlock_ui_visible\":{},\"uptime_ms\":{}}}",
        status.consent_ui_visible,
        credential_ui_visible,
        json_string(&status.input_desktop),
        status.input_desktop_available,
        status.input_desktop_error_code,
        interactive_stage,
        status.lock_app_visible,
        status.logon_ui_visible,
        status.process_id,
        status.sample_started_tick,
        status.secure_desktop_active,
        status.session_id,
        status.session_locked,
        state_age,
        unlock_ui_visible,
        uptime,
    )
}

pub fn helper_error_json(error: &str, error_code: u32) -> String {
    if error_code == 0 {
        format!("{{\"error\":{},\"ok\":false}}", json_string(error))
    } else {
        format!(
            "{{\"code\":{},\"error\":{},\"ok\":false}}",
            error_code,
            json_string(error)
        )
    }
}

#[cfg(target_os = "windows")]
mod windows_imp {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, BOOL, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx,
        WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    };

    use super::SessionUiProcesses;

    pub struct InputDesktopInfo {
        pub available: bool,
        pub error_code: u32,
        pub name: String,
    }

    /// `OpenInputDesktop` only; the helper never passes its own `HDESK` in.
    pub fn input_desktop_info() -> InputDesktopInfo {
        let unavailable = |error_code| InputDesktopInfo {
            available: false,
            error_code,
            name: String::new(),
        };
        // SAFETY: no inherited handle; the returned desktop is closed below.
        let desktop =
            unsafe { OpenInputDesktop(0, 0, windows_sys::Win32::Foundation::GENERIC_READ) };
        if desktop.is_null() {
            return unavailable(unsafe { GetLastError() });
        }
        let mut bytes_needed = 0u32;
        // SAFETY: a size query against a live desktop handle.
        unsafe {
            GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                std::ptr::null_mut(),
                0,
                &mut bytes_needed,
            )
        };
        if bytes_needed == 0 {
            let error = unsafe { GetLastError() };
            unsafe { CloseDesktop(desktop) };
            return unavailable(error);
        }
        let mut name = vec![0u16; bytes_needed as usize / 2];
        // SAFETY: the buffer is exactly the size the query asked for.
        let queried = unsafe {
            GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                bytes_needed,
                &mut bytes_needed,
            )
        };
        let error = if queried == 0 {
            Some(unsafe { GetLastError() })
        } else {
            None
        };
        unsafe { CloseDesktop(desktop) };
        if let Some(error) = error {
            return unavailable(error);
        }
        while name.last() == Some(&0) {
            name.pop();
        }
        InputDesktopInfo {
            available: true,
            error_code: 0,
            name: String::from_utf16_lossy(&name),
        }
    }

    /// `None` when WTS cannot say (query failure or unknown flags).
    pub fn query_session_lock_state(session_id: u32) -> Option<bool> {
        let mut buffer: *mut u16 = std::ptr::null_mut();
        let mut bytes = 0u32;
        // SAFETY: WTS allocates the buffer, freed below with WTSFreeMemory.
        let queried = unsafe {
            WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session_id,
                WTSSessionInfoEx,
                &mut buffer,
                &mut bytes,
            )
        };
        if queried == 0 {
            return None;
        }
        let valid = !buffer.is_null() && bytes as usize >= std::mem::size_of::<WTSINFOEXW>();
        let flags = if valid {
            // SAFETY: the buffer is at least WTSINFOEXW-sized and Level 1
            // selects the level-1 union member.
            let info = unsafe { &*(buffer as *const WTSINFOEXW) };
            if info.Level == 1 {
                Some(unsafe { info.Data.WTSInfoExLevel1.SessionFlags })
            } else {
                None
            }
        } else {
            None
        };
        if !buffer.is_null() {
            // SAFETY: the buffer came from WTSQuerySessionInformationW.
            unsafe { WTSFreeMemory(buffer.cast()) };
        }
        match flags? {
            value if value == WTS_SESSIONSTATE_LOCK as i32 => Some(true),
            value if value == WTS_SESSIONSTATE_UNLOCK as i32 => Some(false),
            _ => None,
        }
    }

    fn exe_name(entry: &PROCESSENTRY32W) -> String {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        String::from_utf16_lossy(&entry.szExeFile[..end])
    }

    pub fn query_session_ui_processes(session_id: u32) -> SessionUiProcesses {
        let mut result = SessionUiProcesses::default();
        if session_id == 0xFFFF_FFFF {
            return result;
        }
        // SAFETY: the snapshot handle is closed below.
        let snapshot: HANDLE = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return result;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `entry` is sized and the snapshot is live.
        let mut more: BOOL = unsafe { Process32FirstW(snapshot, &mut entry) };
        while more != 0 {
            let name = exe_name(&entry);
            let watched = name.eq_ignore_ascii_case("LogonUI.exe")
                || name.eq_ignore_ascii_case("Consent.exe")
                || name.eq_ignore_ascii_case("LockApp.exe");
            if watched {
                let mut session = 0u32;
                // SAFETY: plain out-parameter query.
                let same_session =
                    unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut session) } != 0
                        && session == session_id;
                if result.observe(&name, same_session) {
                    break;
                }
            }
            // SAFETY: `entry` stays sized; the snapshot is live.
            more = unsafe { Process32NextW(snapshot, &mut entry) };
        }
        // SAFETY: the snapshot handle is owned by this call.
        unsafe { CloseHandle(snapshot) };
        result
    }
}

#[cfg(target_os = "windows")]
pub use windows_imp::{
    input_desktop_info, query_session_lock_state, query_session_ui_processes, InputDesktopInfo,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> HelperStatus {
        HelperStatus {
            session_id: 3,
            process_id: 4242,
            session_locked: true,
            sample_started_tick: 1_000,
            input_desktop_available: false,
            input_desktop_error_code: 5,
            input_desktop: "Winlogon".to_string(),
            lock_app_visible: false,
            logon_ui_visible: true,
            consent_ui_visible: false,
            secure_desktop_active: true,
            started_at_tick: 500,
            now_tick: 1_750,
        }
    }

    #[test]
    fn pipe_names_carry_the_session_id() {
        assert_eq!(
            session_helper_pipe(3),
            r"\\.\pipe\CaCrRemoteSessionHelper-3"
        );
        assert_eq!(
            secure_input_helper_pipe(12),
            r"\\.\pipe\CaCrRemoteSecureInputHelper-12"
        );
        assert_eq!(
            secure_desktop_frame_mapping(7),
            r"Global\CaCrRemoteSecureDesktopFrame-7"
        );
        assert_eq!(
            secure_desktop_frame_ready_event(7),
            r"Global\CaCrRemoteSecureDesktopFrameReady-7"
        );
    }

    #[test]
    fn frame_headers_match_the_packed_c_layout() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<SecureDesktopFrameHeader>(), 56);
        assert_eq!(offset_of!(SecureDesktopFrameHeader, cursor), 28);
        assert_eq!(size_of::<SecureDesktopSharedFrameHeader>(), 68);
        assert_eq!(offset_of!(SecureDesktopSharedFrameHeader, cursor), 40);
        assert_eq!(SECURE_DESKTOP_FRAME_MAGIC, 0x5044_4358);
        assert_eq!(SECURE_DESKTOP_FRAME_VERSION, 3);
        assert_eq!(SECURE_INPUT_PIPE_BUFFER_BYTES, 16 * 1024 * 1024);
    }

    #[test]
    fn desktop_transition_errors_are_narrow() {
        assert!(is_desktop_transition_input_error(5));
        assert!(is_desktop_transition_input_error(1459));
        assert!(!is_desktop_transition_input_error(6));
        assert!(!is_desktop_transition_input_error(0));
    }

    #[test]
    fn any_non_default_desktop_is_secure() {
        assert!(is_secure_input_desktop(false, "", 5));
        assert!(is_secure_input_desktop(true, "Winlogon", 0));
        assert!(is_secure_input_desktop(true, "Winlogon", 5));
        assert!(!is_secure_input_desktop(true, "", 0));
        assert!(!is_secure_input_desktop(true, "Default", 0));
        assert!(!is_secure_input_desktop(true, "default", 0));
        assert!(!is_secure_input_desktop(false, "", 6));
    }

    #[test]
    fn stage_prefers_the_strongest_ui() {
        assert_eq!(
            determine_interactive_stage(true, true, true),
            "credential-ui"
        );
        assert_eq!(
            determine_interactive_stage(true, false, true),
            "lock-screen"
        );
        assert_eq!(
            determine_interactive_stage(false, false, true),
            "secure-desktop"
        );
        assert_eq!(
            determine_interactive_stage(false, false, false),
            "user-desktop"
        );
    }

    #[test]
    fn credential_ui_needs_a_locked_or_secure_session() {
        let ui = |session_locked, logon, consent, desktop, secure| {
            is_credential_ui_visible(session_locked, logon, consent, desktop, secure)
        };
        assert!(ui(false, false, true, true, false));
        assert!(ui(true, true, false, true, false));
        assert!(ui(true, false, false, false, false));
        assert!(ui(false, false, false, false, true));
        assert!(!ui(false, true, false, true, false));
        assert!(!ui(true, false, false, true, false));
    }

    #[test]
    fn ui_processes_only_count_inside_the_session() {
        let mut processes = SessionUiProcesses::default();
        assert!(!processes.observe("LogonUI.exe", false));
        assert!(!processes.observe("Explorer.exe", true));
        assert!(!processes.observe("LockApp.exe", true));
        assert!(processes.lock_app);
        assert!(!processes.complete());
        assert!(!processes.observe("logonui.exe", true));
        assert!(processes.observe("CONSENT.EXE", true));
        assert!(processes.complete());
    }

    #[test]
    fn lock_state_falls_back_to_the_observed_ui() {
        assert!(session_locked_or_fallback(
            Some(true),
            SessionUiProcesses::default(),
            false
        ));
        assert!(!session_locked_or_fallback(
            Some(false),
            SessionUiProcesses {
                lock_app: true,
                ..Default::default()
            },
            true
        ));
        assert!(session_locked_or_fallback(
            None,
            SessionUiProcesses::default(),
            true
        ));
        assert!(session_locked_or_fallback(
            None,
            SessionUiProcesses {
                logon: true,
                ..Default::default()
            },
            false
        ));
        assert!(!session_locked_or_fallback(
            None,
            SessionUiProcesses::default(),
            false
        ));
        assert!(lock_app_visible(
            true,
            SessionUiProcesses {
                lock_app: true,
                ..Default::default()
            }
        ));
        assert!(!lock_app_visible(
            false,
            SessionUiProcesses {
                lock_app: true,
                ..Default::default()
            }
        ));
    }

    #[test]
    fn status_json_matches_the_service_contract() {
        assert_eq!(
            helper_status_json(&status()),
            "{\"consent_ui_visible\":false,\"credential_ui_visible\":true,\
             \"input_desktop\":\"Winlogon\",\"input_desktop_available\":false,\
             \"input_desktop_error_code\":5,\"interactive_stage\":\"credential-ui\",\
             \"lock_app_visible\":false,\"logon_ui_visible\":true,\"ok\":true,\
             \"process_id\":4242,\"sample_started_tick\":1000,\
             \"secure_desktop_active\":true,\"session_id\":3,\"session_locked\":true,\
             \"state_age_ms\":750,\"unlock_ui_visible\":true,\"uptime_ms\":1250}"
        );
    }

    #[test]
    fn status_json_escapes_quotes() {
        let mut status = status();
        status.input_desktop = "Weird\"Name\\".to_string();
        assert!(helper_status_json(&status).contains("\"input_desktop\":\"Weird\\\"Name\\\\\""));
    }

    #[test]
    fn error_json_omits_a_zero_code() {
        assert_eq!(
            helper_error_json("invalid_state", 0),
            "{\"error\":\"invalid_state\",\"ok\":false}"
        );
        assert_eq!(
            helper_error_json("open_failed", 5),
            "{\"code\":5,\"error\":\"open_failed\",\"ok\":false}"
        );
    }

    #[test]
    fn virtual_display_plug_commands_round_trip() {
        assert_eq!(
            build_virtual_display_plug_command(1920, 1080, false),
            "virtual-display-plug:1920x1080"
        );
        assert_eq!(
            build_virtual_display_plug_command(1920, 1080, true),
            "virtual-display-plug:privacy:1920x1080"
        );
        assert_eq!(
            parse_virtual_display_plug_command("virtual-display-plug:1920x1080", false),
            Some((1920, 1080))
        );
        assert_eq!(
            parse_virtual_display_plug_command("virtual-display-plug:privacy:800x600", true),
            Some((800, 600))
        );
        // strtol semantics: leading space and sign, digits stop at the edges.
        assert_eq!(
            parse_virtual_display_plug_command("virtual-display-plug: 1920x+1080", false),
            Some((1920, 1080))
        );
        for invalid in [
            "virtual-display-plug:",
            "virtual-display-plug:1920",
            "virtual-display-plug:x1080",
            "virtual-display-plug:1920x",
            "virtual-display-plug:1920x1080x2",
            "virtual-display-plug:1920m1080",
            "virtual-display-plug:0x1080",
            "virtual-display-plug:1920x0",
            "virtual-display-plug:16385x1080",
            "virtual-display-plug:-1920x1080",
            "virtual-display-plug:privacy",
            "virtual-display-plug:privacy:",
            "virtual-display-plug:privacy:800x600 ",
            "virtual-display-plug:privacy:800x600x",
        ] {
            assert_eq!(
                parse_virtual_display_plug_command(invalid, false),
                None,
                "{invalid}"
            );
        }
        assert!(is_virtual_display_mutation("virtual-display-plug:800x600"));
        assert!(is_virtual_display_mutation(
            "virtual-display-plug:privacy:800x600"
        ));
        assert!(is_virtual_display_mutation("virtual-display-unplug"));
        assert!(is_virtual_display_mutation(
            "virtual-display-unplug:privacy"
        ));
        assert!(!is_virtual_display_mutation("virtual-display-status"));
        assert!(!is_virtual_display_mutation("status"));
        // The privacy prefix is not a valid normal plug and vice versa.
        assert_eq!(
            parse_virtual_display_plug_command("virtual-display-plug:privacy:800x600", false),
            None
        );
        assert_eq!(
            parse_virtual_display_plug_command("virtual-display-plug:800x600", true),
            None
        );
    }

    #[test]
    fn virtual_display_status_json_matches_the_service_contract() {
        let status = VirtualDisplayStatus {
            package_available: true,
            package_directory: r"C:\Program Files\CaCrRemote\usbmmidd_v2".to_string(),
            driver_installed: true,
            plugged_monitors: 1,
        };
        assert_eq!(
            virtual_display_status_json(&status, false, "", ""),
            "{\"busy\":false,\"driver_installed\":true,\"last_action\":\"\",\
             \"last_error\":\"\",\"ok\":true,\"package_available\":true,\
             \"package_directory\":\"C:\\\\Program Files\\\\CaCrRemote\\\\usbmmidd_v2\",\
             \"plugged_monitors\":1}"
        );
        assert_eq!(
            virtual_display_status_json(&VirtualDisplayStatus::default(), true, "plug", "x"),
            "{\"busy\":true,\"driver_installed\":false,\"last_action\":\"plug\",\
             \"last_error\":\"x\",\"ok\":true,\"package_available\":false,\
             \"package_directory\":\"\",\"plugged_monitors\":0}"
        );
    }
}
