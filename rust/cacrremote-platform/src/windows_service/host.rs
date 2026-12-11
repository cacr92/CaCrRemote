//! Windows service host, ported from
//! `platform/windows/service/service_host.cpp`.
//!
//! The SCM handler, the service pipe and the session-state loop share one
//! state machine. A per-console-session helper reports the interactive stage
//! and a SYSTEM secure-input helper injects into Winlogon; the service never
//! takes a caller's word for the desktop it should control.

use super::{is_current_desktop_sample, is_secure_desktop_interaction_required, SERVICE_NAME};

pub const SERVICE_PIPE_NAME: &str = r"\\.\pipe\CaCrRemoteService";
pub const SESSION_HELPER_STOP_EVENT_PREFIX: &str = r"Global\CaCrRemoteSessionHelperStop-";
pub const SECURE_INPUT_HELPER_STOP_EVENT_PREFIX: &str = r"Global\CaCrRemoteSecureInputHelperStop-";
pub const SECURE_INPUT_KEY_IPC_PREFIX: &str = "secure-input-key:";
pub const SECURE_INPUT_MOUSE_IPC_PREFIX: &str = "secure-input-mouse:";
pub const SECURE_INPUT_RELATIVE_MOUSE_IPC_PREFIX: &str = "secure-input-relative-mouse:";
pub const RDP_HANDOFF_COMMAND: &str = "resume-rdp-session";

const PIPE_BUFFER_BYTES: usize = 6 * 16 * 1024 + 1024;
// The Win32 host consumes these; the cross-platform test pins their values.
#[cfg_attr(not(windows), allow(dead_code))]
const ACTIVE_SESSION_POLL_MS: u32 = 250;
#[cfg_attr(not(windows), allow(dead_code))]
const IDLE_SESSION_POLL_MS: u32 = 2000;
const INTERACTIVE_ACTIVITY_MS: u64 = 2000;
#[cfg_attr(not(windows), allow(dead_code))]
const SAS_SECURE_DESKTOP_GRACE_MS: u64 = 15_000;
#[cfg_attr(not(windows), allow(dead_code))]
const USER_DESKTOP_INPUT_IDLE_MS: u64 = 5_000;
#[cfg_attr(not(windows), allow(dead_code))]
const CLIENT_MONITOR_INTERVAL_MS: u32 = 1000;
#[cfg_attr(not(windows), allow(dead_code))]
const CLIENT_MONITOR_STARTUP_GRACE_MS: u64 = 5_000;
#[cfg_attr(not(windows), allow(dead_code))]
const HELPER_STATUS_TIMEOUT_MS: u32 = 300;
#[cfg_attr(not(windows), allow(dead_code))]
const HELPER_COMMAND_TIMEOUT_MS: u32 = 1000;
#[cfg_attr(not(windows), allow(dead_code))]
const SAMPLE_WAIT_MS: u64 = 350;
const NO_SESSION: u32 = 0xFFFF_FFFF;

/// `WTS_SESSION_*` notifications, in the numeric order the SCM delivers.
pub const WTS_CONSOLE_CONNECT: u32 = 1;
pub const WTS_CONSOLE_DISCONNECT: u32 = 2;
pub const WTS_REMOTE_CONNECT: u32 = 3;
pub const WTS_REMOTE_DISCONNECT: u32 = 4;
pub const WTS_SESSION_LOGON: u32 = 5;
pub const WTS_SESSION_LOGOFF: u32 = 6;
pub const WTS_SESSION_LOCK: u32 = 7;
pub const WTS_SESSION_UNLOCK: u32 = 8;

/// `Extract each helper status field`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HelperReport {
    pub status_ok: bool,
    pub status_error: String,
    pub status_error_code: u32,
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
    pub credential_ui_visible: bool,
    pub unlock_ui_visible: bool,
    pub interactive_stage: String,
    pub state_age_ms: u64,
    pub uptime_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperReply {
    Report(HelperReport),
    Rejected { error: String, code: u32 },
    Invalid,
}

fn string_field(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn bool_field(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    object
        .get(key)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn u32_field(object: &serde_json::Map<String, serde_json::Value>, key: &str, default: u32) -> u32 {
    object
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .map_or(default, |value| value as u32)
}

fn u64_field(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> u64 {
    object
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}

/// `RefreshSessionHelperReportedState`: parse the helper's status JSON. The
/// ok flag decides between a report and the helper's own error name.
pub fn parse_helper_reply(bytes: &[u8]) -> HelperReply {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(_) => return HelperReply::Invalid,
    };
    let Some(object) = value.as_object() else {
        return HelperReply::Invalid;
    };
    if !bool_field(object, "ok") {
        return HelperReply::Rejected {
            error: object
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("helper_status_failed")
                .to_string(),
            code: u32_field(object, "code", 0),
        };
    }
    HelperReply::Report(HelperReport {
        session_id: u32_field(object, "session_id", NO_SESSION),
        process_id: u32_field(object, "process_id", 0),
        session_locked: bool_field(object, "session_locked"),
        sample_started_tick: u64_field(object, "sample_started_tick"),
        input_desktop_available: bool_field(object, "input_desktop_available"),
        input_desktop_error_code: u32_field(object, "input_desktop_error_code", 0),
        input_desktop: string_field(object, "input_desktop"),
        lock_app_visible: bool_field(object, "lock_app_visible"),
        logon_ui_visible: bool_field(object, "logon_ui_visible"),
        consent_ui_visible: bool_field(object, "consent_ui_visible"),
        secure_desktop_active: bool_field(object, "secure_desktop_active"),
        credential_ui_visible: bool_field(object, "credential_ui_visible"),
        unlock_ui_visible: bool_field(object, "unlock_ui_visible"),
        interactive_stage: string_field(object, "interactive_stage"),
        state_age_ms: u64_field(object, "state_age_ms"),
        uptime_ms: u64_field(object, "uptime_ms"),
        ..Default::default()
    })
}

/// Fields the service keeps for one helper process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildReport {
    pub running: bool,
    pub pid: u32,
    pub session: u32,
    pub exit_code: u32,
    pub last_error: String,
    pub last_error_code: u32,
    pub stage: String,
    pub desktop: String,
}

impl Default for ChildReport {
    fn default() -> Self {
        Self {
            running: false,
            pid: 0,
            session: NO_SESSION,
            exit_code: 0,
            last_error: String::new(),
            last_error_code: 0,
            stage: String::new(),
            desktop: String::new(),
        }
    }
}

/// Everything `RefreshSessionState`, the SCM handler and the pipe answer from.
/// Only the Windows layer touches handles and threads; the decisions here are
/// pure so the stage matrix is testable without a desktop.
#[derive(Clone, Debug)]
pub struct HostSessionState {
    pub started_at: u64,
    pub active_session: u32,
    pub process_session: u32,
    pub session_locked: bool,
    pub lock_known: bool,
    pub logon_ui: bool,
    pub consent_ui: bool,
    pub prelogin: bool,
    pub secure_desktop_active: bool,
    pub input_available: bool,
    pub input_error: u32,
    pub input_desktop: String,
    pub username: String,
    pub generation: u64,
    pub last_sample: u64,
    pub fast_poll_until: u64,
    pub last_transition: u64,
    pub user_desktop_input_until: u64,
    pub sas_until: u64,
    pub sas_seen: bool,
    pub last_sas_success: bool,
    pub last_sas_error: String,
    pub last_sas_error_code: u32,
    pub last_sas_tick: u64,
    pub last_event_type: u32,
    pub last_event_session: u32,
    pub rdp_sessions: std::collections::BTreeSet<u32>,
    pub helper: HelperReport,
    pub session_helper: ChildReport,
    pub secure_helper: ChildReport,
    pub session_helper_started: u64,
    pub secure_helper_started: u64,
}

impl HostSessionState {
    pub fn new(started_at: u64, active_session: u32) -> Self {
        Self {
            started_at,
            active_session,
            process_session: NO_SESSION,
            session_locked: false,
            lock_known: false,
            logon_ui: false,
            consent_ui: false,
            prelogin: false,
            secure_desktop_active: false,
            input_available: false,
            input_error: 0,
            input_desktop: String::new(),
            username: String::new(),
            generation: 0,
            last_sample: 0,
            fast_poll_until: 0,
            last_transition: 0,
            user_desktop_input_until: 0,
            sas_until: 0,
            sas_seen: false,
            last_sas_success: false,
            last_sas_error: String::new(),
            last_sas_error_code: 0,
            last_sas_tick: 0,
            last_event_type: 0,
            last_event_session: active_session,
            rdp_sessions: std::collections::BTreeSet::new(),
            helper: HelperReport {
                session_id: NO_SESSION,
                ..Default::default()
            },
            session_helper: ChildReport::default(),
            secure_helper: ChildReport::default(),
            session_helper_started: 0,
            secure_helper_started: 0,
        }
    }

    pub fn reset_helper_report(&mut self, error: &str, code: u32) {
        self.helper = HelperReport {
            status_error: error.to_string(),
            status_error_code: code,
            session_id: NO_SESSION,
            ..Default::default()
        };
    }

    pub fn effective_session_locked(&self) -> bool {
        if self.lock_known || !self.helper.status_ok {
            self.session_locked
        } else {
            self.helper.session_locked
        }
    }

    fn helper_reports_lock_screen(&self) -> bool {
        self.helper.lock_app_visible || self.helper.interactive_stage == "lock-screen"
    }

    /// `IsCredentialUiVisible` for the service's own (Session 0) sample.
    fn service_host_credential_ui(&self) -> bool {
        self.consent_ui
            || ((self.prelogin || self.session_locked || self.secure_desktop_active)
                && (self.logon_ui || !self.input_available))
    }

    pub fn has_secure_input_ui(&self, now: u64) -> bool {
        let service_credential_ui = !self.helper.status_ok && self.service_host_credential_ui();
        self.sas_grace_active(now)
            || self.prelogin
            || self.secure_desktop_active
            || service_credential_ui
            || self.helper.consent_ui_visible
            || self.helper.credential_ui_visible
            || self.helper.secure_desktop_active
            || self.helper.unlock_ui_visible
            || self.helper.interactive_stage == "credential-ui"
            || self.helper.interactive_stage == "secure-desktop"
    }

    pub fn update_sas_grace(&mut self, observed_stage: &str) {
        if self.sas_until == 0 {
            self.sas_seen = false;
            return;
        }
        if matches!(
            observed_stage,
            "credential-ui" | "secure-desktop" | "lock-screen"
        ) {
            self.sas_seen = true;
            return;
        }
        if self.sas_seen && observed_stage == "user-desktop" {
            self.sas_until = 0;
            self.sas_seen = false;
        }
    }

    pub fn sas_grace_active(&self, now: u64) -> bool {
        self.last_sas_success && self.sas_until != 0 && now < self.sas_until
    }

    pub fn should_keep_secure_input_helper(&self, target_session: u32, now: u64) -> bool {
        target_session != NO_SESSION
            && (self.has_secure_input_ui(now)
                || self.effective_session_locked()
                || now < self.user_desktop_input_until)
    }

    pub fn resolve_interactive_stage(&self, now: u64) -> String {
        if self.prelogin {
            return "credential-ui".to_string();
        }
        if self.sas_grace_active(now)
            && (self.helper.interactive_stage.is_empty()
                || self.helper.interactive_stage == "user-desktop")
        {
            return "secure-desktop".to_string();
        }
        if !self.helper.interactive_stage.is_empty() {
            return self.helper.interactive_stage.clone();
        }
        if self.effective_session_locked() {
            return "secure-desktop".to_string();
        }
        super::determine_interactive_stage(
            self.helper_reports_lock_screen(),
            self.helper.credential_ui_visible || self.service_host_credential_ui(),
            self.helper.secure_desktop_active || self.secure_desktop_active,
        )
        .to_string()
    }

    pub fn resolve_interactive_desktop(&self, interactive_stage: &str) -> String {
        if self.prelogin {
            return "Winlogon".to_string();
        }
        if self.helper.status_ok
            && self.helper.input_desktop_available
            && !self.helper.input_desktop.is_empty()
            && (is_secure_desktop_interaction_required(interactive_stage)
                || self.helper.consent_ui_visible)
        {
            return self.helper.input_desktop.clone();
        }
        if interactive_stage == "lock-screen" || interactive_stage == "user-desktop" {
            return "Default".to_string();
        }
        if self.input_available
            && !self.input_desktop.is_empty()
            && (interactive_stage == "credential-ui" || self.consent_ui)
        {
            return self.input_desktop.clone();
        }
        if interactive_stage == "credential-ui" || interactive_stage == "secure-desktop" {
            return "Winlogon".to_string();
        }
        String::new()
    }

    pub fn apply_probe(&mut self, probe: SessionProbe, now: u64) {
        if self.active_session != probe.session {
            self.last_transition = now;
            self.lock_known = false;
            self.reset_helper_report("session_changed", 0);
            self.sas_until = 0;
            self.sas_seen = false;
            self.user_desktop_input_until = 0;
        }
        self.active_session = probe.session;
        self.process_session = probe.process_session;
        self.logon_ui = probe.processes.logon;
        self.consent_ui = probe.processes.consent;
        self.input_available = probe.desktop.available;
        self.input_error = probe.desktop.error_code;
        self.input_desktop = probe.desktop.name;
        self.secure_desktop_active = self.input_desktop.eq_ignore_ascii_case("Winlogon");
        self.username = probe.username;
        self.prelogin = self.username.is_empty();
        if let Some(locked) = probe.lock {
            if self.lock_known && self.session_locked != locked {
                self.last_transition = now;
                self.reset_helper_report("lock_state_changed", 0);
            }
            self.session_locked = locked;
            self.lock_known = true;
        } else if self.last_event_session == probe.session
            && self.last_event_type == WTS_SESSION_LOCK
        {
            self.session_locked = true;
            self.lock_known = true;
        } else if self.last_event_session == probe.session
            && matches!(self.last_event_type, WTS_SESSION_UNLOCK | WTS_SESSION_LOGON)
        {
            self.session_locked = false;
            self.lock_known = true;
        } else {
            self.lock_known = false;
            self.session_locked = (self.logon_ui || self.secure_desktop_active) && !self.prelogin;
        }
    }

    pub fn record_session_event(
        &mut self,
        event_type: u32,
        session_id: u32,
        console_session: u32,
        now: u64,
    ) {
        self.last_event_type = event_type;
        match event_type {
            WTS_REMOTE_CONNECT | WTS_REMOTE_DISCONNECT => {
                self.rdp_sessions.insert(session_id);
            }
            WTS_CONSOLE_CONNECT | WTS_SESSION_LOGOFF => {
                self.rdp_sessions.remove(&session_id);
            }
            _ => {}
        }
        self.generation += 1;
        self.last_sample = 0;
        self.fast_poll_until = now + INTERACTIVE_ACTIVITY_MS;
        self.last_event_session = session_id;
        if self.active_session != console_session {
            self.reset_helper_report("session_changed", 0);
            self.sas_until = 0;
            self.sas_seen = false;
            self.user_desktop_input_until = 0;
        }
        self.active_session = console_session;
        if session_id == self.active_session {
            if event_type == WTS_SESSION_LOGOFF {
                self.user_desktop_input_until = 0;
            }
            // Do not let an older helper sample override a notification.
            self.reset_helper_report("session_event", 0);
            self.last_transition = now;
            if event_type == WTS_SESSION_LOCK {
                self.session_locked = true;
                self.lock_known = true;
            }
            if matches!(event_type, WTS_SESSION_UNLOCK | WTS_SESSION_LOGON) {
                self.session_locked = false;
                self.lock_known = true;
                self.sas_until = 0;
                self.sas_seen = false;
            }
        }
    }

    /// Apply a parsed helper report after the caller checked the session
    /// generation. Returns false when the sample was rejected.
    pub fn apply_helper_report(
        &mut self,
        report: &HelperReport,
        target: u32,
        helper_pid: u32,
    ) -> bool {
        if target != self.active_session
            || target != self.session_helper.session
            || report.session_id != target
            || report.process_id != helper_pid
        {
            self.reset_helper_report("helper_session_mismatch", 0);
            return false;
        }
        if !is_current_desktop_sample(
            report.sample_started_tick,
            self.last_transition,
            self.lock_known,
            self.session_locked,
            report.session_locked,
        ) {
            self.reset_helper_report("stale_helper_state", 0);
            return false;
        }
        let stage = report.interactive_stage.clone();
        self.helper = HelperReport {
            status_ok: true,
            ..report.clone()
        };
        self.update_sas_grace(&stage);
        true
    }
}

/// The input-desktop sample in a platform-neutral shape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopProbe {
    pub available: bool,
    pub error_code: u32,
    pub name: String,
}

/// One `RefreshSessionState` probe, taken before the state lock.
#[derive(Clone, Debug)]
pub struct SessionProbe {
    pub session: u32,
    pub process_session: u32,
    pub processes: super::SessionUiProcesses,
    pub desktop: DesktopProbe,
    pub username: String,
    pub lock: Option<bool>,
}

pub fn session_event_name(event_type: u32) -> &'static str {
    match event_type {
        WTS_CONSOLE_CONNECT => "console-connect",
        WTS_CONSOLE_DISCONNECT => "console-disconnect",
        WTS_REMOTE_CONNECT => "remote-connect",
        WTS_REMOTE_DISCONNECT => "remote-disconnect",
        WTS_SESSION_LOGON => "session-logon",
        WTS_SESSION_LOGOFF => "session-logoff",
        WTS_SESSION_LOCK => "session-lock",
        WTS_SESSION_UNLOCK => "session-unlock",
        _ => "unknown",
    }
}

/// `QuoteWindowsArgument`: only embedded quotes are escaped.
pub fn quote_argument(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if character == '"' {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// `BuildErrorJson`: the code field only appears when it is nonzero.
pub fn host_error_json(error: &str, code: u32) -> String {
    if code == 0 {
        format!("{{\"ok\":false,\"error\":{}}}", json_escape(error))
    } else {
        format!(
            "{{\"ok\":false,\"error\":{},\"code\":{code}}}",
            json_escape(error)
        )
    }
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\u{8}' => escaped.push_str("\\b"),
            '\u{c}' => escaped.push_str("\\f"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

/// `normalized command`: only trim and case fold the legacy command verbs.
pub fn normalized_command(command: &str) -> String {
    const SPACE: [char; 6] = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r'];
    command
        .trim_matches(|character| SPACE.contains(&character))
        .to_ascii_lowercase()
}

/// The GUI's secure-desktop keyboard request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecureKeyboardIpc {
    pub key_code: i32,
    pub is_down: bool,
    pub scan_code: u32,
    pub extended: bool,
}

/// The GUI's secure-desktop mouse request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecureMouseIpc {
    pub x: i32,
    pub y: i32,
    pub wheel: i32,
    pub flag: i32,
    pub relative: bool,
}

fn int_prefix(text: &str) -> Option<i32> {
    i32::try_from(super::secure_input::parse_long_prefix(text)?.0).ok()
}

fn uint_prefix(text: &str) -> Option<u32> {
    super::secure_input::parse_uint_prefix(text)
}

pub fn parse_secure_keyboard_ipc(command: &str) -> Option<SecureKeyboardIpc> {
    let body = command.strip_prefix(SECURE_INPUT_KEY_IPC_PREFIX)?;
    let mut parts = body.splitn(4, ':');
    let key_code = int_prefix(parts.next()?)?;
    let state = parts.next()?;
    let is_down = match state {
        "1" | "down" => true,
        "0" | "up" => false,
        _ => return None,
    };
    let Some(scan) = parts.next() else {
        return Some(SecureKeyboardIpc {
            key_code,
            is_down,
            scan_code: 0,
            extended: false,
        });
    };
    let scan_code = uint_prefix(scan)?;
    let Some(extended) = parts.next() else {
        return Some(SecureKeyboardIpc {
            key_code,
            is_down,
            scan_code,
            extended: false,
        });
    };
    let extended = match extended {
        "1" | "true" => true,
        "0" | "false" => false,
        _ => return None,
    };
    Some(SecureKeyboardIpc {
        key_code,
        is_down,
        scan_code,
        extended,
    })
}

pub fn parse_secure_mouse_ipc(command: &str) -> Option<SecureMouseIpc> {
    let (relative, body) = match command.strip_prefix(SECURE_INPUT_RELATIVE_MOUSE_IPC_PREFIX) {
        Some(body) => (true, body),
        None => (false, command.strip_prefix(SECURE_INPUT_MOUSE_IPC_PREFIX)?),
    };
    let mut parts = body.splitn(4, ':');
    let x = int_prefix(parts.next()?)?;
    let y = int_prefix(parts.next()?)?;
    let wheel = int_prefix(parts.next()?)?;
    let flag = int_prefix(parts.next()?)?;
    Some(SecureMouseIpc {
        x,
        y,
        wheel,
        flag,
        relative,
    })
}

/// The full `BuildStatusResponse` answer. Field order matches the nlohmann
/// `ostringstream` the GUI parses today.
pub fn status_json(
    state: &HostSessionState,
    session_helper_path: &str,
    secure_input_helper_path: &str,
    now: u64,
) -> String {
    let interactive_ready = state.helper.status_ok;
    let sas_grace = state.sas_grace_active(now);
    let effective_locked = state.effective_session_locked();
    let interactive_lock_screen =
        interactive_ready && effective_locked && state.helper_reports_lock_screen();
    let service_credential_ui = state.service_host_credential_ui();
    let credential_ui = if interactive_ready {
        state.helper.credential_ui_visible
    } else {
        service_credential_ui
    };
    let mut unlock_ui = if interactive_ready {
        state.helper.unlock_ui_visible
    } else {
        credential_ui || state.secure_desktop_active
    };
    unlock_ui |= sas_grace;
    let mut interactive_secure = if interactive_ready {
        state.helper.secure_desktop_active
    } else {
        state.secure_desktop_active
    };
    interactive_secure |= sas_grace;
    let interactive_logon = credential_ui;
    let interactive_locked = effective_locked || interactive_lock_screen || unlock_ui || sas_grace;
    let interactive_desktop = if interactive_ready {
        &state.helper.input_desktop
    } else {
        &state.input_desktop
    };
    let stage = state.resolve_interactive_stage(now);
    let interactive_source = if interactive_ready {
        "session-helper"
    } else {
        "service-host"
    };
    let helper_uptime = uptime_since(now, state.started_at, state.session_helper_started);
    let secure_uptime = uptime_since(now, state.started_at, state.secure_helper_started);
    let sas_uptime = state.last_sas_tick.saturating_sub(state.started_at);

    let mut out = String::with_capacity(4096);
    out.push_str("{\"ok\":true,\"service\":\"");
    out.push_str(SERVICE_NAME);
    out.push('"');
    macro_rules! number {
        ($name:expr, $value:expr) => {
            out.push_str(",\"");
            out.push_str($name);
            out.push_str("\":");
            out.push_str(&$value.to_string());
        };
    }
    macro_rules! boolean {
        ($name:expr, $value:expr) => {
            number!($name, if $value { "true" } else { "false" })
        };
    }
    macro_rules! text {
        ($name:expr, $value:expr) => {
            out.push_str(",\"");
            out.push_str($name);
            out.push_str("\":");
            out.push_str(&json_escape($value));
        };
    }
    number!("active_session_id", state.active_session);
    number!("process_session_id", state.process_session);
    boolean!("session_locked", state.session_locked);
    boolean!("interactive_state_ready", interactive_ready);
    text!("interactive_state_source", interactive_source);
    boolean!("interactive_session_locked", interactive_locked);
    text!("interactive_stage", &stage);
    text!("interactive_input_desktop", interactive_desktop);
    boolean!("interactive_lock_screen_visible", interactive_lock_screen);
    boolean!("interactive_logon_ui_visible", interactive_logon);
    boolean!("interactive_secure_desktop_active", interactive_secure);
    boolean!("sas_secure_desktop_grace_active", sas_grace);
    boolean!("unlock_ui_visible", unlock_ui);
    boolean!("credential_ui_visible", credential_ui);
    boolean!("consent_ui_visible", state.consent_ui);
    boolean!("credential_box_visible", credential_ui);
    boolean!("logon_ui_visible", state.logon_ui);
    boolean!("secure_desktop_active", state.secure_desktop_active);
    boolean!("input_desktop_available", state.input_available);
    number!("input_desktop_error_code", state.input_error);
    text!("input_desktop", &state.input_desktop);
    boolean!("prelogin", state.prelogin);
    text!("session_user", &state.username);
    text!("session_helper_path", session_helper_path);
    boolean!("session_helper_running", state.session_helper.running);
    number!("session_helper_pid", state.session_helper.pid);
    number!("session_helper_session_id", state.session_helper.session);
    number!("session_helper_exit_code", state.session_helper.exit_code);
    text!(
        "session_helper_last_error",
        &state.session_helper.last_error
    );
    number!(
        "session_helper_last_error_code",
        state.session_helper.last_error_code
    );
    boolean!("session_helper_status_ok", state.helper.status_ok);
    text!("session_helper_status_error", &state.helper.status_error);
    number!(
        "session_helper_status_error_code",
        state.helper.status_error_code
    );
    number!("session_helper_report_session_id", state.helper.session_id);
    number!("session_helper_report_process_id", state.helper.process_id);
    boolean!(
        "session_helper_report_session_locked",
        state.helper.session_locked
    );
    boolean!(
        "session_helper_report_input_desktop_available",
        state.helper.input_desktop_available
    );
    number!(
        "session_helper_report_input_desktop_error_code",
        state.helper.input_desktop_error_code
    );
    text!(
        "session_helper_report_input_desktop",
        &state.helper.input_desktop
    );
    boolean!(
        "session_helper_report_lock_app_visible",
        state.helper.lock_app_visible
    );
    boolean!(
        "session_helper_report_logon_ui_visible",
        state.helper.logon_ui_visible
    );
    boolean!(
        "session_helper_report_consent_ui_visible",
        state.helper.consent_ui_visible
    );
    boolean!(
        "session_helper_report_secure_desktop_active",
        state.helper.secure_desktop_active
    );
    boolean!(
        "session_helper_report_credential_ui_visible",
        state.helper.credential_ui_visible
    );
    boolean!(
        "session_helper_report_unlock_ui_visible",
        state.helper.unlock_ui_visible
    );
    text!(
        "session_helper_report_interactive_stage",
        &state.helper.interactive_stage
    );
    number!(
        "session_helper_report_state_age_ms",
        state.helper.state_age_ms
    );
    number!("session_helper_report_uptime_ms", state.helper.uptime_ms);
    number!("session_helper_uptime_ms", helper_uptime);
    text!("secure_input_helper_path", secure_input_helper_path);
    boolean!("secure_input_helper_running", state.secure_helper.running);
    number!("secure_input_helper_pid", state.secure_helper.pid);
    number!(
        "secure_input_helper_session_id",
        state.secure_helper.session
    );
    number!(
        "secure_input_helper_exit_code",
        state.secure_helper.exit_code
    );
    text!(
        "secure_input_helper_last_error",
        &state.secure_helper.last_error
    );
    number!(
        "secure_input_helper_last_error_code",
        state.secure_helper.last_error_code
    );
    text!("secure_input_helper_stage", &state.secure_helper.stage);
    text!("secure_input_helper_desktop", &state.secure_helper.desktop);
    number!("secure_input_helper_uptime_ms", secure_uptime);
    boolean!("last_sas_success", state.last_sas_success);
    text!("last_sas_error", &state.last_sas_error);
    number!("last_sas_error_code", state.last_sas_error_code);
    number!("last_sas_uptime_ms", sas_uptime);
    text!(
        "last_session_event",
        session_event_name(state.last_event_type)
    );
    number!("last_session_event_id", state.last_event_type);
    number!("last_session_id", state.last_event_session);
    number!(
        "uptime_ms",
        uptime_since(now, state.started_at, state.started_at)
    );
    out.push('}');
    out
}

fn uptime_since(now: u64, started_at: u64, started: u64) -> u64 {
    if started >= started_at {
        now.saturating_sub(started)
    } else {
        0
    }
}

const _: () = assert!(PIPE_BUFFER_BYTES == 6 * 16 * 1024 + 1024);

#[cfg(windows)]
mod windows_imp {
    use std::collections::BTreeSet;
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr;
    use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    use windows_sys::core::{GUID, PWSTR};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_CALL_NOT_IMPLEMENTED,
        ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_INVALID_HANDLE, ERROR_IO_PENDING,
        ERROR_NOT_READY, ERROR_NO_MORE_FILES, ERROR_PIPE_CONNECTED, ERROR_PROCESS_ABORTED,
        ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
        TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Com::{CoCreateGuid, StringFromGUID2};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId,
        PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTSClientProtocolType, WTSEnumerateSessionsW, WTSFreeMemory,
        WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
        WTSSESSION_NOTIFICATION, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
    };
    use windows_sys::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
        SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
        SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
        SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
        SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, CreateProcessAsUserW, CreateProcessW, GetCurrentProcess,
        GetCurrentProcessId, GetExitCodeProcess, GetProcessId, OpenProcessToken, ReleaseMutex,
        ResetEvent, SetEvent, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };

    use super::*;
    use crate::windows_service::helper::{
        input_desktop_info, query_session_lock_state, query_session_ui_processes,
        secure_input_helper_pipe, session_helper_pipe, SESSION_HELPER_STATUS_COMMAND,
    };
    use crate::windows_service::secure_input::{
        build_secure_keyboard_command, build_secure_mouse_command, parse_secure_text_input_command,
    };
    use crate::windows_service::{pipe, registration, sas, unattended, SECURE_TEXT_INPUT_PREFIX};

    /// Kids of the service: the interactive helper and the SYSTEM secure-input
    /// helper. Handles are only touched while holding the runtime mutex.
    struct Child {
        process: HANDLE,
        stop: HANDLE,
    }

    struct UnattendedChild {
        process: HANDLE,
        stop: HANDLE,
        heartbeat: HANDLE,
        suspended: HANDLE,
        health: crate::windows_service::UnattendedHeartbeat,
    }

    struct HostRuntime {
        session: HostSessionState,
        status_handle: SERVICE_STATUS_HANDLE,
        current_state: u32,
        stop_event: HANDLE,
        wake_event: HANDLE,
        lifetime_mutex: HANDLE,
        lifetime_name: String,
        console_mode: bool,
        session_helper: Option<Child>,
        secure_helper: Option<Child>,
        session_helper_path: String,
        secure_helper_path: String,
        session_thread: Option<std::thread::JoinHandle<()>>,
        ipc_thread: Option<std::thread::JoinHandle<()>>,
        monitor_thread: Option<std::thread::JoinHandle<()>>,
        unattended: Option<UnattendedChild>,
        unattended_session: u32,
        unattended_logoff_generation: u64,
    }

    struct ServiceHost {
        runtime: Mutex<HostRuntime>,
        sample_ready: Condvar,
    }

    // SAFETY: kernel handles are process-wide, and every field is reached only
    // with `runtime` locked; the SCM handler and the two worker threads share
    // this one instance by the Win32 contract.
    unsafe impl Send for ServiceHost {}
    unsafe impl Sync for ServiceHost {}

    static HOST: OnceLock<ServiceHost> = OnceLock::new();

    const LIFETIME_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100000;;;AU)";
    const KERNEL_OBJECT_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;AU)";
    const CLIENT_PROCESS_NAME: &str = "cacrremote.exe";

    fn host() -> Option<&'static ServiceHost> {
        HOST.get()
    }

    fn lock(host: &ServiceHost) -> MutexGuard<'_, HostRuntime> {
        // INFALLIBLE: no code panics while holding the runtime lock.
        host.runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn tick() -> u64 {
        // SAFETY: GetTickCount64 has no preconditions.
        unsafe { GetTickCount64() }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn set_status(
        status_handle: SERVICE_STATUS_HANDLE,
        state: u32,
        exit_code: u32,
        wait_hint: u32,
    ) {
        if status_handle.is_null() {
            return;
        }
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
            } else {
                0
            },
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        // SAFETY: the handle came from the SCM and the status is valid.
        unsafe { SetServiceStatus(status_handle, &status) };
    }

    /// Reports and remembers the state so `SERVICE_CONTROL_INTERROGATE` can
    /// replay it.
    fn report(host: &ServiceHost, state: u32, exit_code: u32, wait_hint: u32) {
        let status_handle = {
            let mut guard = lock(host);
            guard.current_state = state;
            guard.status_handle
        };
        set_status(status_handle, state, exit_code, wait_hint);
    }

    fn create_lifetime_mutex() -> Result<(HANDLE, String), i32> {
        let mut guid: GUID = unsafe { std::mem::zeroed() };
        // SAFETY: plain output parameter for a fresh GUID.
        if unsafe { CoCreateGuid(&mut guid) } < 0 {
            return Err(ERROR_GEN_FAILURE as i32);
        }
        let mut buffer = [0u16; 40];
        // SAFETY: the buffer has room for the braced GUID text.
        if unsafe { StringFromGUID2(&guid, buffer.as_mut_ptr(), 40) } == 0 {
            return Err(ERROR_GEN_FAILURE as i32);
        }
        let end = buffer
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(buffer.len());
        let name = format!(
            "Global\\CaCrRemoteServiceLifetime-{}",
            String::from_utf16_lossy(&buffer[..end])
        );
        let Some(security) = pipe::PipeSecurity::with_sddl(LIFETIME_SDDL) else {
            return Err(unsafe { GetLastError() } as i32);
        };
        let name_wide = wide(&name);
        // SAFETY: the name is NUL-terminated and the descriptor outlives the
        // call; the mutex starts owned by this service thread.
        let mutex = unsafe { CreateMutexW(&security.attributes, 1, name_wide.as_ptr()) };
        let error = unsafe { GetLastError() };
        drop(security);
        if mutex.is_null() || error == ERROR_ALREADY_EXISTS {
            if !mutex.is_null() {
                unsafe { CloseHandle(mutex) };
            }
            return Err(ERROR_INVALID_HANDLE as i32);
        }
        Ok((mutex, name))
    }

    fn helper_path() -> String {
        std::env::current_exe()
            .ok()
            .map(|path| registration::session_helper_path(&path))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Sessions already in RDP when the service starts never deliver their
    /// earlier remote-connect notification; seed them once.
    fn seed_rdp_sessions(sessions: &mut BTreeSet<u32>) {
        let mut list: *mut WTS_SESSION_INFOW = ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: WTS allocates the list and frees it with WTSFreeMemory.
        if unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count) }
            == 0
        {
            return;
        }
        for index in 0..count as usize {
            // SAFETY: `count` entries were returned.
            let session_id = unsafe { (*list.add(index)).SessionId };
            let mut buffer: PWSTR = ptr::null_mut();
            let mut bytes = 0u32;
            // SAFETY: WTS allocates the buffer, freed below.
            let queried = unsafe {
                WTSQuerySessionInformationW(
                    WTS_CURRENT_SERVER_HANDLE,
                    session_id,
                    WTSClientProtocolType,
                    &mut buffer,
                    &mut bytes,
                )
            };
            if queried != 0 {
                if !buffer.is_null() && bytes >= 2 && unsafe { *buffer } == 2 {
                    sessions.insert(session_id);
                }
                if !buffer.is_null() {
                    // SAFETY: the buffer came from WTS.
                    unsafe { WTSFreeMemory(buffer.cast()) };
                }
            }
        }
        // SAFETY: the list came from WTS.
        unsafe { WTSFreeMemory(list.cast()) };
    }

    fn session_user_name(session_id: u32) -> String {
        let mut buffer: PWSTR = ptr::null_mut();
        let mut bytes = 0u32;
        // SAFETY: WTS allocates the buffer, freed below.
        let queried = unsafe {
            WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session_id,
                WTSUserName,
                &mut buffer,
                &mut bytes,
            )
        };
        if queried == 0 || buffer.is_null() {
            return String::new();
        }
        let length = (bytes as usize / 2).max(1);
        let mut name = Vec::with_capacity(length);
        for index in 0..length {
            // SAFETY: the buffer holds at least `length` UTF-16 units.
            let value = unsafe { *buffer.add(index) };
            if value == 0 {
                break;
            }
            name.push(value);
        }
        // SAFETY: the buffer came from WTS.
        unsafe { WTSFreeMemory(buffer.cast()) };
        String::from_utf16_lossy(&name)
    }

    fn initialize_host(
        as_service: bool,
        status_handle: SERVICE_STATUS_HANDLE,
    ) -> Result<&'static ServiceHost, i32> {
        if host().is_none() {
            // SAFETY: manual-reset events with default security.
            let stop = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if stop.is_null() {
                return Err(unsafe { GetLastError() } as i32);
            }
            let wake = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
            if wake.is_null() {
                unsafe { CloseHandle(stop) };
                return Err(unsafe { GetLastError() } as i32);
            }
            let (lifetime_mutex, lifetime_name) = match create_lifetime_mutex() {
                Ok(pair) => pair,
                Err(error) => {
                    unsafe {
                        CloseHandle(wake);
                        CloseHandle(stop);
                    }
                    return Err(error);
                }
            };
            // SAFETY: plain query.
            let active = unsafe { WTSGetActiveConsoleSessionId() };
            let mut session = HostSessionState::new(tick(), active);
            seed_rdp_sessions(&mut session.rdp_sessions);
            let path = helper_path();
            let created = ServiceHost {
                runtime: Mutex::new(HostRuntime {
                    session,
                    status_handle,
                    current_state: SERVICE_STOPPED,
                    stop_event: stop,
                    wake_event: wake,
                    lifetime_mutex,
                    lifetime_name,
                    console_mode: !as_service,
                    session_helper: None,
                    secure_helper: None,
                    session_helper_path: path.clone(),
                    secure_helper_path: path,
                    session_thread: None,
                    ipc_thread: None,
                    monitor_thread: None,
                    unattended: None,
                    unattended_session: NO_SESSION,
                    unattended_logoff_generation: 0,
                }),
                sample_ready: Condvar::new(),
            };
            let _ = HOST.set(created);
        }
        host().ok_or(ERROR_GEN_FAILURE as i32)
    }

    fn set_child_error(host: &ServiceHost, secure: bool, error: &str, code: u32) {
        let mut guard = lock(host);
        let report = if secure {
            &mut guard.session.secure_helper
        } else {
            &mut guard.session.session_helper
        };
        report.last_error = error.to_string();
        report.last_error_code = code;
    }

    fn reap(host: &ServiceHost, secure: bool) {
        let mut guard = lock(host);
        let exited = {
            let Some(child) = (if secure {
                guard.secure_helper.as_ref()
            } else {
                guard.session_helper.as_ref()
            }) else {
                return;
            };
            // SAFETY: the process handle is owned by this runtime.
            unsafe { WaitForSingleObject(child.process, 0) == WAIT_OBJECT_0 }
        };
        if !exited {
            if secure {
                guard.session.secure_helper.running = true;
            } else {
                guard.session.session_helper.running = true;
            }
            return;
        }
        let child = if secure {
            guard.secure_helper.take()
        } else {
            guard.session_helper.take()
        };
        let Some(child) = child else {
            return;
        };
        let mut exit_code = 0u32;
        // SAFETY: the exited process handle is still open.
        unsafe { GetExitCodeProcess(child.process, &mut exit_code) };
        if secure {
            guard.session.secure_helper.running = false;
            guard.session.secure_helper.pid = 0;
            guard.session.secure_helper.exit_code = exit_code;
            guard.session.secure_helper_started = 0;
            guard.session.secure_helper.stage.clear();
            guard.session.secure_helper.desktop.clear();
        } else {
            guard.session.session_helper.running = false;
            guard.session.session_helper.pid = 0;
            guard.session.session_helper.exit_code = exit_code;
            guard.session.session_helper_started = 0;
        }
        drop(guard);
        // SAFETY: both handles are owned by this runtime.
        unsafe {
            CloseHandle(child.process);
            CloseHandle(child.stop);
        }
    }

    fn stop_child(host: &ServiceHost, secure: bool) {
        let mut guard = lock(host);
        let child = if secure {
            guard.secure_helper.take()
        } else {
            guard.session_helper.take()
        };
        if secure {
            guard.session.secure_helper.running = false;
            guard.session.secure_helper.pid = 0;
            guard.session.secure_helper_started = 0;
            guard.session.secure_helper.stage.clear();
            guard.session.secure_helper.desktop.clear();
        } else {
            guard.session.session_helper.running = false;
            guard.session.session_helper.pid = 0;
            guard.session.session_helper_started = 0;
            guard.session.reset_helper_report("", 0);
        }
        drop(guard);
        let Some(child) = child else {
            return;
        };
        // SAFETY: the stop event is owned by this child.
        unsafe { SetEvent(child.stop) };
        // SAFETY: plain waits on the owned process handle.
        unsafe {
            if WaitForSingleObject(child.process, 3000) == WAIT_TIMEOUT {
                TerminateProcess(child.process, ERROR_PROCESS_ABORTED);
                WaitForSingleObject(child.process, 1000);
            }
            CloseHandle(child.process);
            CloseHandle(child.stop);
        }
    }

    fn startup_info(desktop: &[u16]) -> STARTUPINFOW {
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_ptr() as *mut u16;
        startup
    }

    fn create_process(
        path: &str,
        command: &str,
        desktop: &str,
    ) -> (bool, PROCESS_INFORMATION, &'static str, u32) {
        let path = wide(path);
        let mut command: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let desktop = wide(desktop);
        let startup = startup_info(&desktop);
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the command buffer is writable and the startup block is
        // valid for the call.
        let created = unsafe {
            CreateProcessW(
                path.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_NO_WINDOW,
                ptr::null(),
                ptr::null(),
                &startup,
                &mut info,
            )
        };
        if created == 0 {
            return (false, info, "create_process_failed", unsafe {
                GetLastError()
            });
        }
        (true, info, "", 0)
    }

    fn create_process_with_token(
        token: HANDLE,
        path: &str,
        command: &str,
        desktop: &str,
        error_name: &'static str,
    ) -> (bool, PROCESS_INFORMATION, &'static str, u32) {
        let path = wide(path);
        let mut command: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let desktop = wide(desktop);
        let startup = startup_info(&desktop);
        let mut environment: *mut c_void = ptr::null_mut();
        // SAFETY: the token is live; the environment block is freed below.
        unsafe { CreateEnvironmentBlock(&mut environment, token, 0) };
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the token, command buffer and startup block are live.
        let created = unsafe {
            CreateProcessAsUserW(
                token,
                path.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                environment,
                ptr::null(),
                &startup,
                &mut info,
            )
        };
        let error = unsafe { GetLastError() };
        if !environment.is_null() {
            // SAFETY: the block was created above.
            unsafe { DestroyEnvironmentBlock(environment) };
        }
        if created == 0 {
            return (false, info, error_name, error);
        }
        (true, info, "", 0)
    }

    fn create_process_as_user(
        session_id: u32,
        path: &str,
        command: &str,
        desktop: &str,
    ) -> (bool, PROCESS_INFORMATION, &'static str, u32) {
        let mut user_token: HANDLE = ptr::null_mut();
        // SAFETY: plain token out-parameter; closed below.
        if unsafe { WTSQueryUserToken(session_id, &mut user_token) } == 0 {
            return (
                false,
                unsafe { std::mem::zeroed() },
                "wts_query_user_token_failed",
                unsafe { GetLastError() },
            );
        }
        let mut primary: HANDLE = ptr::null_mut();
        // SAFETY: both token handles are live for the call.
        let duplicated = unsafe {
            DuplicateTokenEx(
                user_token,
                TOKEN_ASSIGN_PRIMARY
                    | TOKEN_DUPLICATE
                    | TOKEN_QUERY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                ptr::null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        };
        let duplicate_error = unsafe { GetLastError() };
        // SAFETY: the handle is owned by this function.
        unsafe { CloseHandle(user_token) };
        if duplicated == 0 {
            return (
                false,
                unsafe { std::mem::zeroed() },
                "duplicate_token_failed",
                duplicate_error,
            );
        }
        let result = create_process_with_token(
            primary,
            path,
            command,
            desktop,
            "create_process_as_user_failed",
        );
        // SAFETY: the duplicated token is owned here.
        unsafe { CloseHandle(primary) };
        result
    }

    fn create_session_system_token(session_id: u32) -> Result<HANDLE, u32> {
        let mut process_token: HANDLE = ptr::null_mut();
        // SAFETY: plain token out-parameter; closed below.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ASSIGN_PRIMARY
                    | TOKEN_DUPLICATE
                    | TOKEN_QUERY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                &mut process_token,
            )
        } == 0
        {
            return Err(unsafe { GetLastError() });
        }
        let mut primary: HANDLE = ptr::null_mut();
        // SAFETY: the process token is live for the call.
        let duplicated = unsafe {
            DuplicateTokenEx(
                process_token,
                TOKEN_ASSIGN_PRIMARY
                    | TOKEN_DUPLICATE
                    | TOKEN_QUERY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                ptr::null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        };
        let duplicate_error = unsafe { GetLastError() };
        unsafe { CloseHandle(process_token) };
        if duplicated == 0 {
            return Err(duplicate_error);
        }
        // SAFETY: the token is live and the session id is an exact u32.
        let assigned = unsafe {
            SetTokenInformation(
                primary,
                TokenSessionId,
                (&session_id as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if assigned == 0 {
            let error = unsafe { GetLastError() };
            unsafe { CloseHandle(primary) };
            return Err(error);
        }
        Ok(primary)
    }

    fn launch_session_helper(host: &ServiceHost) -> bool {
        let (path, lifetime, console_mode, process_session, target) = {
            let guard = lock(host);
            (
                guard.session_helper_path.clone(),
                guard.lifetime_name.clone(),
                guard.console_mode,
                guard.session.process_session,
                guard.session.active_session,
            )
        };
        if path.is_empty() || !Path::new(&path).is_file() {
            set_child_error(host, false, "helper_binary_missing", ERROR_FILE_NOT_FOUND);
            return false;
        }
        let stop_name = format!("{SESSION_HELPER_STOP_EVENT_PREFIX}{target}");
        let security = pipe::PipeSecurity::with_sddl(KERNEL_OBJECT_SDDL);
        let attributes = security
            .as_ref()
            .map_or(ptr::null(), |security| &security.attributes);
        let stop_name_wide = wide(&stop_name);
        // SAFETY: the name and attributes stay alive for the call.
        let stop = unsafe { CreateEventW(attributes, 1, 0, stop_name_wide.as_ptr()) };
        if stop.is_null() {
            set_child_error(host, false, "create_helper_stop_event_failed", unsafe {
                GetLastError()
            });
            return false;
        }
        let command = format!(
            "{} --session-helper --session-id {target} --stop-event {} --service-lifetime {}",
            quote_argument(&path),
            quote_argument(&stop_name),
            quote_argument(&lifetime)
        );
        let created = if console_mode && process_session == target {
            create_process(&path, &command, "winsta0\\default")
        } else {
            create_process_as_user(target, &path, &command, "winsta0\\default")
        };
        let (ok, info, error, error_code) = created;
        if !ok {
            unsafe { CloseHandle(stop) };
            set_child_error(host, false, error, error_code);
            return false;
        }
        // SAFETY: the thread handle is not needed.
        unsafe { CloseHandle(info.hThread) };
        let mut guard = lock(host);
        guard.session_helper = Some(Child {
            process: info.hProcess,
            stop,
        });
        let report = &mut guard.session.session_helper;
        report.running = true;
        report.pid = info.dwProcessId;
        report.session = target;
        report.exit_code = STILL_ACTIVE as u32;
        report.last_error.clear();
        report.last_error_code = 0;
        guard.session.session_helper_started = tick();
        true
    }

    fn launch_secure_input_helper(
        host: &ServiceHost,
        target: u32,
        interactive_stage: &str,
        interactive_desktop: &str,
    ) -> bool {
        let (path, lifetime, console_mode, process_session) = {
            let guard = lock(host);
            (
                guard.secure_helper_path.clone(),
                guard.lifetime_name.clone(),
                guard.console_mode,
                guard.session.process_session,
            )
        };
        if path.is_empty() || !Path::new(&path).is_file() {
            set_child_error(
                host,
                true,
                "secure_input_helper_binary_missing",
                ERROR_FILE_NOT_FOUND,
            );
            return false;
        }
        let stop_name = format!("{SECURE_INPUT_HELPER_STOP_EVENT_PREFIX}{target}");
        let security = pipe::PipeSecurity::with_sddl(KERNEL_OBJECT_SDDL);
        let attributes = security
            .as_ref()
            .map_or(ptr::null(), |security| &security.attributes);
        let stop_name_wide = wide(&stop_name);
        // SAFETY: the name and attributes stay alive for the call.
        let stop = unsafe { CreateEventW(attributes, 1, 0, stop_name_wide.as_ptr()) };
        if stop.is_null() {
            set_child_error(
                host,
                true,
                "create_secure_input_helper_stop_event_failed",
                unsafe { GetLastError() },
            );
            return false;
        }
        let helper_desktop = if !interactive_desktop.is_empty() {
            format!("winsta0\\{interactive_desktop}")
        } else if matches!(interactive_stage, "credential-ui" | "secure-desktop") {
            "winsta0\\Winlogon".to_string()
        } else {
            "winsta0\\default".to_string()
        };
        let command = format!(
            "{} --secure-input-helper --session-id {target} --stop-event {} \
             --service-lifetime {}",
            quote_argument(&path),
            quote_argument(&stop_name),
            quote_argument(&lifetime)
        );
        let created = if console_mode && process_session == target {
            create_process(&path, &command, &helper_desktop)
        } else {
            match create_session_system_token(target) {
                Ok(token) => {
                    let result = create_process_with_token(
                        token,
                        &path,
                        &command,
                        &helper_desktop,
                        "create_secure_input_helper_failed",
                    );
                    // SAFETY: the token is owned here.
                    unsafe { CloseHandle(token) };
                    result
                }
                Err(error) => {
                    unsafe { CloseHandle(stop) };
                    set_child_error(host, true, "create_session_system_token_failed", error);
                    return false;
                }
            }
        };
        let (ok, info, error, error_code) = created;
        if !ok {
            unsafe { CloseHandle(stop) };
            set_child_error(host, true, error, error_code);
            return false;
        }
        // SAFETY: the thread handle is not needed.
        unsafe { CloseHandle(info.hThread) };
        let mut guard = lock(host);
        guard.secure_helper = Some(Child {
            process: info.hProcess,
            stop,
        });
        let report = &mut guard.session.secure_helper;
        report.running = true;
        report.pid = info.dwProcessId;
        report.session = target;
        report.exit_code = STILL_ACTIVE as u32;
        report.last_error.clear();
        report.last_error_code = 0;
        report.stage = interactive_stage.to_string();
        report.desktop = interactive_desktop.to_string();
        guard.session.secure_helper_started = tick();
        true
    }

    /// Returns the generation captured before the probe; `None` when a session
    /// change invalidated it.
    fn refresh_session_state(host: &ServiceHost) -> Option<u64> {
        let probe_started = tick();
        let generation = lock(host).session.generation;
        // SAFETY: plain query.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        let mut process_session = NO_SESSION;
        // SAFETY: plain out-parameter query.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut process_session) };
        let processes = query_session_ui_processes(session);
        let desktop = input_desktop_info();
        let username = session_user_name(session);
        let session_locked = query_session_lock_state(session);
        let mut guard = lock(host);
        if guard.session.generation != generation
            || session != unsafe { WTSGetActiveConsoleSessionId() }
        {
            return None;
        }
        guard.session.apply_probe(
            SessionProbe {
                session,
                process_session,
                processes,
                desktop: DesktopProbe {
                    available: desktop.available,
                    error_code: desktop.error_code,
                    name: desktop.name,
                },
                username,
                lock: session_locked,
            },
            probe_started,
        );
        Some(generation)
    }

    fn ensure_session_helper(host: &ServiceHost) {
        reap(host, false);
        let (target, has_active_user, already_running) = {
            let guard = lock(host);
            (
                guard.session.active_session,
                !guard.session.prelogin,
                guard.session.session_helper.running
                    && guard.session.session_helper.session == guard.session.active_session,
            )
        };
        if already_running {
            return;
        }
        if target == NO_SESSION || !has_active_user {
            stop_child(host, false);
            let error = if target == NO_SESSION {
                "no_active_console_session"
            } else {
                "no_active_user_session"
            };
            let mut guard = lock(host);
            guard.session.session_helper.last_error = error.to_string();
            guard.session.session_helper.last_error_code = 0;
            return;
        }
        stop_child(host, false);
        launch_session_helper(host);
    }

    fn refresh_helper_reported_state(host: &ServiceHost) {
        let (target, running, generation, pid) = {
            let guard = lock(host);
            (
                guard.session.session_helper.session,
                guard.session.session_helper.running,
                guard.session.generation,
                guard.session.session_helper.pid,
            )
        };
        if !running || target == NO_SESSION {
            let mut guard = lock(host);
            if guard.session.generation == generation {
                guard.session.reset_helper_report("helper_not_running", 0);
            }
            return;
        }
        let reply = match pipe::query_named_pipe(
            &session_helper_pipe(target),
            SESSION_HELPER_STATUS_COMMAND.as_bytes(),
            HELPER_STATUS_TIMEOUT_MS,
        ) {
            Ok(bytes) => parse_helper_reply(&bytes),
            Err(error) => HelperReply::Rejected {
                error: error.error.to_string(),
                code: error.code,
            },
        };
        let mut guard = lock(host);
        if guard.session.generation != generation {
            return;
        }
        match reply {
            HelperReply::Invalid => guard
                .session
                .reset_helper_report("invalid_helper_status_json", 0),
            HelperReply::Rejected { error, code } => {
                guard.session.reset_helper_report(&error, code);
            }
            HelperReply::Report(report) => {
                guard.session.apply_helper_report(&report, target, pid);
            }
        }
    }

    fn refresh_interactive_state(host: &ServiceHost) {
        reap(host, true);
        reap(host, false);
        let sample_started = tick();
        let generation = refresh_session_state(host);
        ensure_session_helper(host);
        refresh_helper_reported_state(host);
        let now = tick();
        let (keep, launch, target, stage, desktop) = {
            let mut guard = lock(host);
            if generation == Some(guard.session.generation) {
                guard.session.last_sample = sample_started;
                host.sample_ready.notify_all();
            }
            let target = guard.session.active_session;
            let stage = guard.session.resolve_interactive_stage(now);
            let desktop = guard.session.resolve_interactive_desktop(&stage);
            let keep = guard.session.should_keep_secure_input_helper(target, now);
            let launch = keep
                && (!guard.session.secure_helper.running
                    || guard.session.secure_helper.session != target);
            (keep, launch, target, stage, desktop)
        };
        if keep {
            if launch {
                stop_child(host, true);
                launch_secure_input_helper(host, target, &stage, &desktop);
            }
        } else {
            stop_child(host, true);
        }
    }

    fn session_state_loop(host: &'static ServiceHost) {
        let (stop, wake) = {
            let guard = lock(host);
            (guard.stop_event, guard.wake_event)
        };
        loop {
            // SAFETY: plain non-blocking query.
            if unsafe { WaitForSingleObject(stop, 0) } == WAIT_OBJECT_0 {
                break;
            }
            refresh_interactive_state(host);
            let interval = {
                let guard = lock(host);
                if tick() < guard.session.fast_poll_until {
                    ACTIVE_SESSION_POLL_MS
                } else {
                    IDLE_SESSION_POLL_MS
                }
            };
            let handles = [stop, wake];
            // SAFETY: both handles are live for the whole loop.
            if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, interval) } == WAIT_OBJECT_0
            {
                break;
            }
        }
    }

    fn has_running_client_process() -> bool {
        // SAFETY: the snapshot is closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return true;
        }
        // The service is this same executable; its own entry must not keep it
        // alive after the last GUI instance exits.
        let own_pid = unsafe { GetCurrentProcessId() };
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `entry` is sized and the snapshot is live.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) };
        if more == 0 {
            let error = unsafe { GetLastError() };
            unsafe { CloseHandle(snapshot) };
            return error != ERROR_NO_MORE_FILES;
        }
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&value| value == 0)
                .unwrap_or(entry.szExeFile.len());
            if entry.th32ProcessID != own_pid
                && String::from_utf16_lossy(&entry.szExeFile[..end])
                    .eq_ignore_ascii_case(CLIENT_PROCESS_NAME)
            {
                // SAFETY: the snapshot is owned here.
                unsafe { CloseHandle(snapshot) };
                return true;
            }
            // SAFETY: the entry stays sized and the snapshot is live.
            more = unsafe { Process32NextW(snapshot, &mut entry) };
            if more == 0 {
                break;
            }
        }
        let error = unsafe { GetLastError() };
        // SAFETY: the snapshot is owned here.
        unsafe { CloseHandle(snapshot) };
        error != ERROR_NO_MORE_FILES
    }

    fn launch_unattended_host(host: &ServiceHost, session_id: u32) -> bool {
        if unattended::repair_unattended_directory(false).is_err() {
            return false;
        }
        let Some(executable) = std::env::current_exe()
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
        else {
            return false;
        };
        let mut guid: GUID = unsafe { std::mem::zeroed() };
        // SAFETY: plain output parameter for a fresh GUID.
        if unsafe { CoCreateGuid(&mut guid) } < 0 {
            return false;
        }
        let mut buffer = [0u16; 40];
        // SAFETY: the buffer has room for the braced GUID text.
        if unsafe { StringFromGUID2(&guid, buffer.as_mut_ptr(), 40) } == 0 {
            return false;
        }
        let end = buffer
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(buffer.len());
        let event_name = format!(
            "Global\\CaCrRemoteUnattendedStop-{}",
            String::from_utf16_lossy(&buffer[..end])
        );
        let Some(security) = pipe::PipeSecurity::with_sddl("D:P(A;;GA;;;SY)") else {
            return false;
        };
        let attributes = &security.attributes;
        let create_event = |suffix: &str, manual: u32, initial: u32| {
            let name = wide(&format!("{event_name}{suffix}"));
            // SAFETY: the name and descriptor stay alive for the call.
            let handle =
                unsafe { CreateEventW(attributes, manual as i32, initial as i32, name.as_ptr()) };
            let error = unsafe { GetLastError() };
            if handle.is_null() || error == ERROR_ALREADY_EXISTS {
                if !handle.is_null() {
                    unsafe { CloseHandle(handle) };
                }
                None
            } else {
                Some(handle)
            }
        };
        let Some(stop) = create_event("", 1, 0) else {
            return false;
        };
        let Some(heartbeat) = create_event(".heartbeat", 0, 0) else {
            unsafe { CloseHandle(stop) };
            return false;
        };
        let Some(suspended) = create_event(".suspended", 1, 0) else {
            unsafe {
                CloseHandle(heartbeat);
                CloseHandle(stop);
            }
            return false;
        };
        let lifetime = lock(host).lifetime_name.clone();
        let command = format!(
            "{} --unattended-host {} {}",
            quote_argument(&executable),
            quote_argument(&event_name),
            quote_argument(&lifetime)
        );
        let token = match create_session_system_token(session_id) {
            Ok(token) => token,
            Err(_) => {
                unsafe {
                    CloseHandle(suspended);
                    CloseHandle(heartbeat);
                    CloseHandle(stop);
                }
                return false;
            }
        };
        let (created, info, _, _) = create_process_with_token(
            token,
            &executable,
            &command,
            "winsta0\\default",
            "create_unattended_host_failed",
        );
        // SAFETY: the token is owned here.
        unsafe { CloseHandle(token) };
        if !created {
            unsafe {
                CloseHandle(suspended);
                CloseHandle(heartbeat);
                CloseHandle(stop);
            }
            return false;
        }
        // SAFETY: the thread handle is not needed.
        unsafe { CloseHandle(info.hThread) };
        let mut guard = lock(host);
        guard.unattended = Some(UnattendedChild {
            process: info.hProcess,
            stop,
            heartbeat,
            suspended,
            health: crate::windows_service::UnattendedHeartbeat::default(),
        });
        guard.unattended_session = session_id;
        true
    }

    fn stop_unattended_host(host: &ServiceHost) {
        let child = {
            let mut guard = lock(host);
            guard.unattended_session = NO_SESSION;
            guard.unattended.take()
        };
        let Some(child) = child else {
            return;
        };
        // SAFETY: the stop event is owned by this child.
        unsafe { SetEvent(child.stop) };
        // SAFETY: plain waits on the owned process handle.
        unsafe {
            if WaitForSingleObject(child.process, 5000) == WAIT_TIMEOUT {
                TerminateProcess(child.process, ERROR_PROCESS_ABORTED);
            }
            // Do not start another instance until the previous identity exited.
            WaitForSingleObject(child.process, u32::MAX);
            CloseHandle(child.process);
            CloseHandle(child.heartbeat);
            CloseHandle(child.suspended);
            CloseHandle(child.stop);
        }
    }

    /// The host signals a heartbeat while its loop progresses; a manual-reset
    /// suspend event pauses the budget without restarting the host.
    fn unattended_health_expired(host: &ServiceHost) -> bool {
        let mut guard = lock(host);
        let session_id = guard.unattended_session;
        let Some(child) = guard.unattended.as_mut() else {
            return false;
        };
        let handles = [child.suspended, child.heartbeat];
        // SAFETY: both handles are owned by the child.
        let signal = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 0) };
        let progressed = signal == WAIT_OBJECT_0 + 1;
        if signal == WAIT_OBJECT_0 || !child.health.expired(progressed, CLIENT_MONITOR_INTERVAL_MS)
        {
            return false;
        }
        // The host can suspend or resume while the legacy status file is read.
        let pid = unsafe { GetProcessId(child.process) };
        if unattended::has_recent_host_status(pid, session_id) {
            child.health.expired(true, CLIENT_MONITOR_INTERVAL_MS);
            return false;
        }
        // SAFETY: both handles are owned by the child.
        let again = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 0) };
        if again != WAIT_TIMEOUT {
            child.health.expired(true, CLIENT_MONITOR_INTERVAL_MS);
            false
        } else {
            true
        }
    }

    fn client_process_monitor_loop(host: &'static ServiceHost) {
        let monitor_started = tick();
        let stop = lock(host).stop_event;
        let mut logoff_generation = lock(host).unattended_logoff_generation;
        loop {
            // SAFETY: the stop event is live for the loop.
            match unsafe { WaitForSingleObject(stop, CLIENT_MONITOR_INTERVAL_MS) } {
                WAIT_OBJECT_0 => return,
                WAIT_TIMEOUT => {}
                _ => continue,
            }
            let enabled = unattended::is_unattended_enabled();
            let generation = lock(host).unattended_logoff_generation;
            if generation != logoff_generation {
                logoff_generation = generation;
                stop_unattended_host(host);
                // Windows may destroy/recreate Default during logoff, even when
                // the numeric console session ID does not change. Rebind next tick.
                continue;
            }
            let exited = {
                let guard = lock(host);
                guard.unattended.as_ref().is_some_and(|child| {
                    // SAFETY: the process handle is owned by the runtime.
                    (unsafe { WaitForSingleObject(child.process, 0) }) != WAIT_TIMEOUT
                })
            };
            if exited || unattended_health_expired(host) {
                stop_unattended_host(host);
            }
            // SAFETY: plain query.
            let console_session = unsafe { WTSGetActiveConsoleSessionId() };
            let (running, process_session) = {
                let guard = lock(host);
                (guard.unattended.is_some(), guard.unattended_session)
            };
            let action = crate::windows_service::unattended_action(
                (enabled || unattended::gui_present()) && unattended::shared_identity_configured(),
                console_session,
                running,
                process_session,
            );
            if action == crate::windows_service::UnattendedProcessAction::Stop {
                stop_unattended_host(host);
            } else if action == crate::windows_service::UnattendedProcessAction::Start
                && !launch_unattended_host(host, console_session)
            {
                // Boot can precede creation of WinSta0 or network availability.
                // SAFETY: the stop event is live.
                unsafe { WaitForSingleObject(stop, 4000) };
            }
            // An enabled host is independent of the GUI, including while
            // Windows is between console sessions or the host is retrying.
            if enabled {
                continue;
            }
            if tick() - monitor_started < CLIENT_MONITOR_STARTUP_GRACE_MS {
                continue;
            }
            if has_running_client_process() {
                continue;
            }
            // SAFETY: the stop event is live.
            unsafe { SetEvent(stop) };
            return;
        }
    }

    fn await_interactive_sample<'a>(
        host: &'static ServiceHost,
        mut guard: MutexGuard<'a, HostRuntime>,
        client_session: u32,
    ) -> Result<MutexGuard<'a, HostRuntime>, String> {
        if client_session == NO_SESSION
            || client_session != unsafe { WTSGetActiveConsoleSessionId() }
        {
            return Err(host_error_json("service_session_mismatch", 0));
        }
        let now = tick();
        let idle = now >= guard.session.fast_poll_until;
        guard.session.fast_poll_until = now + INTERACTIVE_ACTIVITY_MS;
        let fresh = |state: &HostSessionState| {
            state.last_sample != 0
                && tick().saturating_sub(state.last_sample) <= u64::from(2 * ACTIVE_SESSION_POLL_MS)
        };
        let stale = !fresh(&guard.session);
        let wake = guard.wake_event;
        if idle || stale {
            // SAFETY: the wake event is live.
            unsafe { SetEvent(wake) };
        }
        if stale {
            let deadline = Instant::now() + Duration::from_millis(SAMPLE_WAIT_MS);
            while !fresh(&guard.session) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(host_error_json(
                        "interactive_state_pending",
                        ERROR_NOT_READY,
                    ));
                }
                let (next, _) = host
                    .sample_ready
                    .wait_timeout(guard, left)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
            }
        }
        if guard.session.active_session != client_session
            || client_session != unsafe { WTSGetActiveConsoleSessionId() }
        {
            return Err(host_error_json("service_session_mismatch", 0));
        }
        Ok(guard)
    }

    fn build_status_response(host: &'static ServiceHost, client_session: u32) -> String {
        let guard = lock(host);
        let guard = match await_interactive_sample(host, guard, client_session) {
            Ok(guard) => guard,
            Err(error) => return error,
        };
        status_json(
            &guard.session,
            &guard.session_helper_path,
            &guard.secure_helper_path,
            tick(),
        )
    }

    fn send_secure_attention_sequence(host: &'static ServiceHost, client_session: u32) -> String {
        if client_session == NO_SESSION
            || client_session != unsafe { WTSGetActiveConsoleSessionId() }
        {
            return host_error_json("service_session_mismatch", 0);
        }
        let result = sas::send_sas();
        let wake = {
            let mut guard = lock(host);
            let now = tick();
            guard.session.last_sas_tick = now;
            guard.session.last_sas_success = result.is_ok();
            match &result {
                Ok(()) => {
                    guard.session.last_sas_error.clear();
                    guard.session.last_sas_error_code = 0;
                    guard.session.fast_poll_until = now + INTERACTIVE_ACTIVITY_MS;
                }
                Err(error) => {
                    guard.session.last_sas_error = error.error.to_string();
                    guard.session.last_sas_error_code = error.code;
                }
            }
            guard.session.sas_until = if result.is_ok() {
                now + SAS_SECURE_DESKTOP_GRACE_MS
            } else {
                0
            };
            guard.session.sas_seen = false;
            guard.wake_event
        };
        match result {
            Ok(()) => {
                // SAFETY: the wake event is live.
                unsafe { SetEvent(wake) };
                "{\"ok\":true,\"sent\":\"sas\"}".to_string()
            }
            Err(error) => host_error_json(error.error, error.code),
        }
    }

    struct SecureInputTarget {
        session: u32,
        stage: String,
        desktop: String,
    }

    fn resolve_secure_input_target(
        host: &'static ServiceHost,
        client_session: u32,
    ) -> Result<SecureInputTarget, String> {
        let guard = lock(host);
        if guard.session.active_session == NO_SESSION {
            return Err(host_error_json("no_active_console_session", 0));
        }
        let mut guard = await_interactive_sample(host, guard, client_session)?;
        let now = tick();
        let stage = guard.session.resolve_interactive_stage(now);
        let desktop = guard.session.resolve_interactive_desktop(&stage);
        let target = SecureInputTarget {
            session: guard.session.active_session,
            stage,
            desktop,
        };
        let helper_running = guard.session.secure_helper.running
            && guard.session.secure_helper.session == target.session;
        let mut can_inject =
            guard.session.effective_session_locked() || guard.session.has_secure_input_ui(now);
        if target.stage == "user-desktop" {
            // Ordinary GUI input can be blocked by an elevated foreground
            // window; keep the SYSTEM helper available for a validated client.
            guard.session.user_desktop_input_until = now + USER_DESKTOP_INPUT_IDLE_MS;
            can_inject = true;
        }
        let wake = guard.wake_event;
        drop(guard);
        if !can_inject {
            // SAFETY: the wake event is live.
            unsafe { SetEvent(wake) };
            return Err(host_error_json("secure_input_not_active", 0));
        }
        if !helper_running {
            // SAFETY: the wake event is live.
            unsafe { SetEvent(wake) };
            return Err(host_error_json(
                "secure_input_helper_not_ready",
                ERROR_NOT_READY,
            ));
        }
        Ok(target)
    }

    fn helper_command(target: &SecureInputTarget, command: &str) -> String {
        match pipe::query_named_pipe(
            &secure_input_helper_pipe(target.session),
            command.as_bytes(),
            HELPER_COMMAND_TIMEOUT_MS,
        ) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => host_error_json(error.error, error.code),
        }
    }

    fn send_secure_desktop_keyboard_input(
        host: &'static ServiceHost,
        client_session: u32,
        key: SecureKeyboardIpc,
    ) -> String {
        let target = match resolve_secure_input_target(host, client_session) {
            Ok(target) => target,
            Err(error) => return error,
        };
        helper_command(
            &target,
            &build_secure_keyboard_command(
                key.key_code,
                key.is_down,
                key.scan_code,
                key.extended,
                &target.stage,
                &target.desktop,
            ),
        )
    }

    fn send_secure_desktop_mouse_input(
        host: &'static ServiceHost,
        client_session: u32,
        mouse: SecureMouseIpc,
    ) -> String {
        let target = match resolve_secure_input_target(host, client_session) {
            Ok(target) => target,
            Err(error) => return error,
        };
        helper_command(
            &target,
            &build_secure_mouse_command(
                mouse.x,
                mouse.y,
                mouse.wheel,
                mouse.flag,
                mouse.relative,
                &target.stage,
                &target.desktop,
            ),
        )
    }

    fn send_secure_desktop_text_input(
        host: &'static ServiceHost,
        client_session: u32,
        text: &str,
    ) -> String {
        let target = match resolve_secure_input_target(host, client_session) {
            Ok(target) => target,
            Err(error) => return error,
        };
        helper_command(
            &target,
            &crate::windows_service::build_secure_text_input_command(
                text,
                &target.stage,
                &target.desktop,
            ),
        )
    }

    fn handle_command(
        host: &'static ServiceHost,
        command: &str,
        client_session: u32,
        client_pipe: HANDLE,
    ) -> String {
        if command.starts_with(SECURE_TEXT_INPUT_PREFIX) {
            let Some(request) = parse_secure_text_input_command(command) else {
                return host_error_json("invalid_text_input", 0);
            };
            return send_secure_desktop_text_input(host, client_session, &request.text);
        }
        let normalized = normalized_command(command);
        if normalized == RDP_HANDOFF_COMMAND {
            let observed = lock(host).session.rdp_sessions.contains(&client_session);
            // SAFETY: the caller passes the connected server pipe it is serving.
            let result = unsafe {
                crate::windows_service::rdp_handoff::handoff_disconnected_rdp_session(
                    client_pipe,
                    client_session,
                    observed,
                )
            };
            if let Some(error) = result.error {
                return host_error_json(error, result.error_code);
            }
            // Wake the state loop so it samples the moved session at once.
            let guard = lock(host);
            // SAFETY: the wake event is manual-reset and owned by the runtime.
            unsafe { SetEvent(guard.wake_event) };
            return format!(
                "{{\"ok\":true,\"rdp_handoff\":\"{}\",\"session_id\":{client_session}}}",
                if result.already_console {
                    "already_console"
                } else {
                    "requested"
                }
            );
        }
        if normalized == "ping" {
            return "{\"ok\":true,\"reply\":\"pong\"}".to_string();
        }
        if normalized == "host-presence" {
            return unattended::read_unattended_host_presence();
        }
        if normalized == "status" {
            return build_status_response(host, client_session);
        }
        if normalized == "sas" {
            return send_secure_attention_sequence(host, client_session);
        }
        if let Some(key) = parse_secure_keyboard_ipc(&normalized) {
            return send_secure_desktop_keyboard_input(host, client_session, key);
        }
        if let Some(mouse) = parse_secure_mouse_ipc(&normalized) {
            return send_secure_desktop_mouse_input(host, client_session, mouse);
        }
        host_error_json("unknown_command", 0)
    }

    fn ipc_loop(host: &'static ServiceHost) {
        let stop = lock(host).stop_event;
        let security = pipe::PipeSecurity::new();
        let attributes = security
            .as_ref()
            .map_or(ptr::null(), |security| &security.attributes);
        let name = wide(SERVICE_PIPE_NAME);
        // SAFETY: a manual-reset event for overlapped connects.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return;
        }
        let mut pipe = INVALID_HANDLE_VALUE;
        // SAFETY: plain non-blocking query.
        while unsafe { WaitForSingleObject(stop, 0) } != WAIT_OBJECT_0 {
            // Keep the name registered between requests; recreating the only
            // instance makes high-rate mouse clients observe FILE_NOT_FOUND.
            if pipe == INVALID_HANDLE_VALUE {
                // SAFETY: the name is NUL-terminated and the descriptor lives
                // in `security` for the whole loop.
                pipe = unsafe {
                    CreateNamedPipeW(
                        name.as_ptr(),
                        PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                        PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                        1,
                        4096,
                        4096,
                        0,
                        attributes,
                    )
                };
            }
            if pipe == INVALID_HANDLE_VALUE {
                std::thread::sleep(Duration::from_millis(1000));
                continue;
            }
            let mut operation: windows_sys::Win32::System::IO::OVERLAPPED =
                unsafe { std::mem::zeroed() };
            operation.hEvent = event;
            // SAFETY: the event is live.
            unsafe { ResetEvent(event) };
            // SAFETY: the pipe is owned by this loop.
            let mut connected = unsafe { ConnectNamedPipe(pipe, &mut operation) } != 0;
            let connect_error = if connected {
                ERROR_SUCCESS
            } else {
                unsafe { GetLastError() }
            };
            if connected {
                // SAFETY: the event is live.
                unsafe { SetEvent(event) };
            }
            if !connected && connect_error == ERROR_PIPE_CONNECTED {
                // An already-waiting client completes the call with this error.
                unsafe { SetEvent(event) };
                connected = true;
            }
            if !connected && connect_error != ERROR_IO_PENDING {
                // SAFETY: the handle is owned by this loop.
                unsafe { CloseHandle(pipe) };
                pipe = INVALID_HANDLE_VALUE;
                continue;
            }
            if !connected {
                let handles = [stop, event];
                // SAFETY: both handles are live.
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) };
                if wait != WAIT_OBJECT_0 + 1 {
                    // SAFETY: cancel the pending connect before closing.
                    unsafe {
                        windows_sys::Win32::System::IO::CancelIoEx(pipe, &operation);
                        let mut ignored = 0;
                        windows_sys::Win32::System::IO::GetOverlappedResult(
                            pipe,
                            &operation,
                            &mut ignored,
                            1,
                        );
                    }
                    break;
                }
            }
            let mut buffer = vec![0u8; PIPE_BUFFER_BYTES];
            let deadline = tick() + 1000;
            let read = pipe::transfer(
                pipe,
                event,
                false,
                buffer.as_mut_ptr(),
                (buffer.len() - 1) as u32,
                deadline,
            );
            if let Ok(done) = read {
                if done.complete && done.transferred > 0 {
                    let command = String::from_utf8_lossy(&buffer[..done.transferred as usize]);
                    let mut client_session = NO_SESSION;
                    // SAFETY: the pipe is connected; identity comes from the
                    // kernel, never from the command payload.
                    let response =
                        if unsafe { GetNamedPipeClientSessionId(pipe, &mut client_session) } == 0 {
                            let code = unsafe { GetLastError() };
                            format!(
                                "{{\"ok\":false,\"error\":\"client_session_query_failed\",\
                                 \"code\":{code}}}"
                            )
                        } else {
                            handle_command(host, &command, client_session, pipe)
                        };
                    let write_deadline = tick() + 1000;
                    let _ = pipe::transfer(
                        pipe,
                        event,
                        true,
                        response.as_ptr() as *mut u8,
                        response.len() as u32,
                        write_deadline,
                    );
                    // SAFETY: the pipe is connected.
                    unsafe { FlushFileBuffers(pipe) };
                }
            }
            // SAFETY: the pipe is connected or still owned by this loop.
            unsafe { DisconnectNamedPipe(pipe) };
        }
        // SAFETY: both handles are owned by this loop.
        unsafe { CloseHandle(event) };
        if pipe != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(pipe) };
        }
    }

    unsafe extern "system" fn service_control(
        control: u32,
        event_type: u32,
        event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        let Some(host) = host() else {
            return ERROR_CALL_NOT_IMPLEMENTED;
        };
        match control {
            SERVICE_CONTROL_INTERROGATE => {
                let state = lock(host).current_state;
                report(host, state, 0, 0);
                ERROR_SUCCESS
            }
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                report(host, SERVICE_STOP_PENDING, 0, 20000);
                let stop = lock(host).stop_event;
                // SAFETY: the stop event is live.
                unsafe { SetEvent(stop) };
                ERROR_SUCCESS
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                let mut session_id = NO_SESSION;
                if !event_data.is_null() {
                    // SAFETY: the SCM supplies a WTSSESSION_NOTIFICATION.
                    session_id =
                        unsafe { (*(event_data as *const WTSSESSION_NOTIFICATION)).dwSessionId };
                }
                let wake = {
                    let mut guard = lock(host);
                    let now = tick();
                    let console_session = unsafe { WTSGetActiveConsoleSessionId() };
                    if event_type == WTS_SESSION_LOGOFF
                        && session_id == guard.session.active_session
                    {
                        guard.unattended_logoff_generation =
                            guard.unattended_logoff_generation.wrapping_add(1);
                    }
                    guard.session.record_session_event(
                        event_type,
                        session_id,
                        console_session,
                        now,
                    );
                    guard.wake_event
                };
                // SAFETY: the wake event is live.
                unsafe { SetEvent(wake) };
                ERROR_SUCCESS
            }
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        }
    }

    unsafe extern "system" fn console_control(control: u32) -> i32 {
        match control {
            0 | 1 | 2 | 6 => {
                if let Some(host) = host() {
                    let stop = lock(host).stop_event;
                    // SAFETY: the stop event is live.
                    unsafe { SetEvent(stop) };
                }
                1
            }
            _ => 0,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        run_service_loop(true);
    }

    fn shut_down(host: &'static ServiceHost) {
        let stop = lock(host).stop_event;
        // SAFETY: the stop event is live.
        unsafe { SetEvent(stop) };
        let (monitor, ipc, session) = {
            let mut guard = lock(host);
            (
                guard.monitor_thread.take(),
                guard.ipc_thread.take(),
                guard.session_thread.take(),
            )
        };
        if let Some(thread) = monitor {
            let _ = thread.join();
        }
        if let Some(thread) = ipc {
            let _ = thread.join();
        }
        if let Some(thread) = session {
            let _ = thread.join();
        }
        stop_unattended_host(host);
        stop_child(host, true);
        stop_child(host, false);
        let (lifetime, wake, stop) = {
            let guard = lock(host);
            (guard.lifetime_mutex, guard.wake_event, guard.stop_event)
        };
        // SAFETY: every child has stopped and the loop handles are ours.
        unsafe {
            ReleaseMutex(lifetime);
            CloseHandle(lifetime);
            CloseHandle(wake);
            CloseHandle(stop);
        }
    }

    fn run_service_loop(as_service: bool) -> i32 {
        // In-place updates replace this executable; keep the sibling helper
        // copy in step before it is launched.
        if let Ok(binary) = std::env::current_exe() {
            let _ = registration::refresh_session_helper(&binary);
        }
        let status_handle = if as_service {
            let name = wide(SERVICE_NAME);
            // SAFETY: the name and callback stay valid for the process.
            let handle = unsafe {
                RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(service_control), ptr::null())
            };
            if handle.is_null() {
                return unsafe { GetLastError() } as i32;
            }
            set_status(handle, SERVICE_START_PENDING, 0, 3000);
            handle
        } else {
            ptr::null_mut()
        };
        let host = match initialize_host(as_service, status_handle) {
            Ok(host) => host,
            Err(code) => {
                if as_service {
                    set_status(status_handle, SERVICE_STOPPED, code as u32, 0);
                }
                return code;
            }
        };
        refresh_session_state(host);
        ensure_session_helper(host);
        {
            let mut guard = lock(host);
            let session_host = host;
            guard.session_thread =
                Some(std::thread::spawn(move || session_state_loop(session_host)));
            let ipc_host = host;
            guard.ipc_thread = Some(std::thread::spawn(move || ipc_loop(ipc_host)));
            if !guard.console_mode {
                let monitor_host = host;
                guard.monitor_thread = Some(std::thread::spawn(move || {
                    client_process_monitor_loop(monitor_host)
                }));
            }
        }
        report(host, SERVICE_RUNNING, 0, 0);
        if !as_service {
            // SAFETY: the handler is process-wide.
            unsafe { SetConsoleCtrlHandler(Some(console_control), 1) };
            println!("CaCrRemote service running in console mode. Press Ctrl+C to stop.");
        }
        let stop = lock(host).stop_event;
        // SAFETY: the stop event is live.
        unsafe { WaitForSingleObject(stop, u32::MAX) };
        if as_service {
            report(host, SERVICE_STOP_PENDING, 0, 20000);
        }
        shut_down(host);
        if !as_service {
            // SAFETY: the handler was installed above.
            unsafe { SetConsoleCtrlHandler(Some(console_control), 0) };
        }
        report(host, SERVICE_STOPPED, 0, 0);
        0
    }

    /// Runs under the Service Control Manager (`--service`).
    pub fn run_as_service() -> i32 {
        let name = wide(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_ptr() as *mut u16,
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        // SAFETY: the table is NUL-terminated and lives for the call.
        if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
            (unsafe { GetLastError() }) as i32
        } else {
            0
        }
    }

    /// Runs the same loop from a console (`--console`).
    pub fn run_in_console() -> i32 {
        run_service_loop(false)
    }
}

#[cfg(windows)]
pub use windows_imp::{run_as_service, run_in_console};

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status_ok: bool, stage: &str, lock_app: bool) -> HelperReport {
        HelperReport {
            status_ok,
            session_id: 1,
            process_id: 42,
            session_locked: false,
            sample_started_tick: 10,
            input_desktop_available: true,
            input_desktop: "Default".to_string(),
            lock_app_visible: lock_app,
            interactive_stage: stage.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn helper_status_reply_separates_reports_from_rejections() {
        let ok = br#"{"ok":true,"session_id":3,"process_id":9,
            "session_locked":true,"sample_started_tick":77,
            "input_desktop_available":true,"input_desktop":"Winlogon",
            "lock_app_visible":false,"credential_ui_visible":true,
            "interactive_stage":"credential-ui","state_age_ms":12,"uptime_ms":800}"#;
        match parse_helper_reply(ok) {
            HelperReply::Report(report) => {
                assert_eq!(report.session_id, 3);
                assert_eq!(report.process_id, 9);
                assert!(report.session_locked);
                assert_eq!(report.sample_started_tick, 77);
                assert_eq!(report.input_desktop, "Winlogon");
                assert!(report.credential_ui_visible);
                assert_eq!(report.interactive_stage, "credential-ui");
                assert_eq!(report.state_age_ms, 12);
                assert_eq!(report.uptime_ms, 800);
            }
            other => panic!("expected a report, got {other:?}"),
        }
        match parse_helper_reply(br#"{"ok":false,"error":"pipe_unavailable","code":109}"#) {
            HelperReply::Rejected { error, code } => {
                assert_eq!(error, "pipe_unavailable");
                assert_eq!(code, 109);
            }
            other => panic!("expected a rejection, got {other:?}"),
        }
        assert_eq!(parse_helper_reply(b"not json"), HelperReply::Invalid);
        assert_eq!(parse_helper_reply(br#"[1,2]"#), HelperReply::Invalid);
    }

    #[test]
    fn helper_reports_are_only_applied_to_the_helper_that_sent_them() {
        let mut state = HostSessionState::new(1_000, 1);
        state.session_helper.running = true;
        state.session_helper.session = 1;
        state.session_helper.pid = 42;
        assert!(state.apply_helper_report(&report(true, "lock-screen", true), 1, 42));
        assert!(state.helper.status_ok);
        assert_eq!(state.resolve_interactive_stage(2_000), "lock-screen");

        let mut stale = state.clone();
        stale.last_transition = 20;
        assert!(!stale.apply_helper_report(&report(true, "lock-screen", true), 1, 42));
        assert_eq!(stale.helper.status_error, "stale_helper_state");

        let mut wrong_pid = state.clone();
        assert!(!wrong_pid.apply_helper_report(&report(true, "lock-screen", true), 1, 7));
        assert_eq!(wrong_pid.helper.status_error, "helper_session_mismatch");
    }

    #[test]
    fn session_notifications_move_lock_and_rdp_state() {
        let mut state = HostSessionState::new(1_000, 1);
        state.record_session_event(WTS_REMOTE_CONNECT, 4, 1, 1_100);
        assert!(state.rdp_sessions.contains(&4));
        state.record_session_event(WTS_CONSOLE_CONNECT, 4, 1, 1_200);
        assert!(state.rdp_sessions.is_empty());
        state.record_session_event(WTS_SESSION_LOCK, 1, 1, 1_300);
        assert!(state.session_locked && state.lock_known);
        assert_eq!(state.last_event_type, WTS_SESSION_LOCK);
        state.record_session_event(WTS_SESSION_UNLOCK, 1, 1, 1_400);
        assert!(!state.session_locked && state.lock_known);
        assert_eq!(state.generation, 4);
        assert_eq!(state.fast_poll_until, 1_400 + 2_000);
        assert_eq!(session_event_name(WTS_SESSION_LOGOFF), "session-logoff");
        assert_eq!(session_event_name(99), "unknown");
    }

    #[test]
    fn prelogin_always_targets_the_secure_desktop() {
        let mut state = HostSessionState::new(1_000, 1);
        state.prelogin = true;
        assert_eq!(state.resolve_interactive_stage(2_000), "credential-ui");
        assert_eq!(
            state.resolve_interactive_desktop("credential-ui"),
            "Winlogon"
        );
        assert!(state.should_keep_secure_input_helper(1, 2_000));

        // No supervised helper yet: the service falls back to its own probe.
        let mut state = HostSessionState::new(1_000, 1);
        state.input_available = true;
        state.input_desktop = "Default".to_string();
        assert_eq!(state.resolve_interactive_stage(2_000), "user-desktop");
        assert_eq!(state.resolve_interactive_desktop("user-desktop"), "Default");
        assert!(!state.has_secure_input_ui(2_000));
        state.user_desktop_input_until = 3_000;
        assert!(state.should_keep_secure_input_helper(1, 2_500));
        assert!(!state.should_keep_secure_input_helper(NO_SESSION, 2_500));
    }

    #[test]
    fn helper_reported_secure_desktop_wins_while_the_lock_screen_shows() {
        let mut state = HostSessionState::new(1_000, 1);
        state.session_helper.running = true;
        state.session_helper.session = 1;
        state.session_helper.pid = 42;
        let mut lock_report = report(true, "lock-screen", true);
        lock_report.session_locked = true;
        lock_report.input_desktop = "Winlogon".to_string();
        assert!(state.apply_helper_report(&lock_report, 1, 42));
        assert_eq!(state.resolve_interactive_stage(2_000), "lock-screen");
        // The helper's reported input desktop wins for secure stages.
        assert_eq!(state.resolve_interactive_desktop("lock-screen"), "Winlogon");
        let mut secure = state.clone();
        secure.helper.interactive_stage = "secure-desktop".to_string();
        assert_eq!(
            secure.resolve_interactive_desktop("secure-desktop"),
            "Winlogon"
        );
    }

    #[test]
    fn sas_grace_lasts_until_the_user_desktop_returns() {
        let mut state = HostSessionState::new(1_000, 1);
        state.last_sas_success = true;
        state.sas_until = 16_000;
        assert!(state.sas_grace_active(15_999));
        assert!(!state.sas_grace_active(16_000));
        state.update_sas_grace("secure-desktop");
        assert!(state.sas_seen);
        assert_eq!(state.resolve_interactive_stage(2_000), "secure-desktop");
        state.update_sas_grace("user-desktop");
        assert!(!state.sas_grace_active(2_000));
        assert_eq!(state.sas_until, 0);
    }

    #[test]
    fn status_json_keeps_the_ported_field_order() {
        let mut state = HostSessionState::new(1_000, 2);
        state.process_session = 0;
        state.username = "alice".to_string();
        state.input_desktop = "Default".to_string();
        let json = status_json(&state, r"C:\h.exe", r"C:\h.exe", 1_500);
        assert!(json.starts_with(
            "{\"ok\":true,\"service\":\"CaCrRemoteService\",\"active_session_id\":2,"
        ));
        assert!(json.contains(
            ",\"interactive_stage\":\"user-desktop\",\"interactive_input_desktop\":\"Default\""
        ));
        assert!(json.contains(",\"session_user\":\"alice\""));
        assert!(json.contains(",\"session_helper_path\":\"C:\\\\h.exe\""));
        assert!(json.contains(",\"session_helper_session_id\":4294967295"));
        assert!(json.contains(",\"last_session_event\":\"unknown\""));
        assert!(json.ends_with(",\"uptime_ms\":500}"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["interactive_state_ready"], false);
        assert_eq!(value["interactive_state_source"], "service-host");
        assert_eq!(value["credential_box_visible"], false);
    }

    #[test]
    fn errors_and_quoted_arguments_match_the_wire_format() {
        assert_eq!(
            host_error_json("unknown_command", 0),
            r#"{"ok":false,"error":"unknown_command"}"#
        );
        assert_eq!(
            host_error_json("interactive_state_pending", 21),
            r#"{"ok":false,"error":"interactive_state_pending","code":21}"#
        );
        assert_eq!(quote_argument(r"C:\a b\c.exe"), "\"C:\\a b\\c.exe\"");
        assert_eq!(quote_argument("a\"b"), "\"a\\\"b\"");
        assert_eq!(normalized_command("  STATUS\t"), "status");
        // Only ASCII whitespace is trimmed and only ASCII is case folded.
        assert_eq!(normalized_command("\u{a0}Ping"), "\u{a0}ping");
    }

    #[test]
    fn gui_ipc_commands_parse_only_complete_requests() {
        assert_eq!(
            parse_secure_keyboard_ipc("secure-input-key:65:1:30:1"),
            Some(SecureKeyboardIpc {
                key_code: 65,
                is_down: true,
                scan_code: 30,
                extended: true,
            })
        );
        assert_eq!(
            parse_secure_keyboard_ipc("secure-input-key:-3:up"),
            Some(SecureKeyboardIpc {
                key_code: -3,
                is_down: false,
                scan_code: 0,
                extended: false,
            })
        );
        assert_eq!(
            parse_secure_keyboard_ipc("secure-input-key:65:down:30"),
            Some(SecureKeyboardIpc {
                key_code: 65,
                is_down: true,
                scan_code: 30,
                extended: false,
            })
        );
        assert_eq!(
            parse_secure_keyboard_ipc("secure-input-key:65:sideways"),
            None
        );
        assert_eq!(parse_secure_keyboard_ipc("mouse:1:2:3:4"), None);
        assert_eq!(
            parse_secure_mouse_ipc("secure-input-relative-mouse:1:-2:120:0"),
            Some(SecureMouseIpc {
                x: 1,
                y: -2,
                wheel: 120,
                flag: 0,
                relative: true,
            })
        );
        assert_eq!(parse_secure_mouse_ipc("secure-input-mouse:1:2:3"), None);
    }

    #[test]
    fn host_timing_constants_are_the_ported_ones() {
        assert_eq!(ACTIVE_SESSION_POLL_MS, 250);
        assert_eq!(IDLE_SESSION_POLL_MS, 2000);
        assert_eq!(INTERACTIVE_ACTIVITY_MS, 2000);
        assert_eq!(SAS_SECURE_DESKTOP_GRACE_MS, 15_000);
        assert_eq!(USER_DESKTOP_INPUT_IDLE_MS, 5_000);
        assert_eq!(CLIENT_MONITOR_INTERVAL_MS, 1000);
        assert_eq!(CLIENT_MONITOR_STARTUP_GRACE_MS, 5_000);
        assert_eq!(HELPER_STATUS_TIMEOUT_MS, 300);
        assert_eq!(HELPER_COMMAND_TIMEOUT_MS, 1000);
        assert_eq!(SAMPLE_WAIT_MS, 350);
        assert_eq!(PIPE_BUFFER_BYTES, 6 * 16 * 1024 + 1024);
    }
}
