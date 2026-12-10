//! Port of `apps/mcp/src/sessions.ts` — the view half.
//!
//! A view is one panel the user is looking at. Views are short-lived, carry a
//! generation and a one-time secret, and never grant device authorization.
//! The session engine that drives the native agent follows in a later unit.

use serde_json::{json, Map, Value};

use crate::common::{self, Failure};
use crate::environment::DisplayEnvironment;
use crate::store::Panel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPanel {
    Apps,
    Browser,
    Terminal,
    Off,
}

impl ViewPanel {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewPanel::Apps => "apps",
            ViewPanel::Browser => "browser",
            ViewPanel::Terminal => "terminal",
            ViewPanel::Off => "off",
        }
    }
}

#[derive(Clone, Debug)]
pub struct View {
    pub id: String,
    pub generation: u64,
    pub secret: String,
    pub panel: ViewPanel,
    pub created: u64,
    pub ready: bool,
    pub last_seen: u64,
    pub alias: Option<String>,
    pub session: Option<String>,
    pub disconnected: bool,
    pub connection_error: Option<Value>,
    pub preview_pending: bool,
    pub preview_at: Option<u64>,
}

impl View {
    pub fn new(panel: ViewPanel, alias: Option<String>, session: Option<String>, now: u64) -> Self {
        Self {
            id: common::token(),
            generation: 1,
            secret: common::token(),
            panel,
            created: now,
            ready: false,
            last_seen: now,
            alias,
            session,
            disconnected: false,
            connection_error: None,
            preview_pending: false,
            preview_at: None,
        }
    }
}

/// Pick the panel for a new view. Strict policies never fall back.
pub fn choose(
    policy: Panel,
    apps_supported: bool,
    prefer_host_browser: bool,
    environment: DisplayEnvironment,
) -> Result<ViewPanel, Failure> {
    if policy == Panel::Apps && !apps_supported {
        return Err(Failure::new("PANEL_UNSUPPORTED"));
    }
    Ok(match policy {
        Panel::Apps => ViewPanel::Apps,
        Panel::Browser => ViewPanel::Browser,
        Panel::Terminal => ViewPanel::Terminal,
        Panel::Off => ViewPanel::Off,
        Panel::Auto => {
            if prefer_host_browser || environment.gui {
                ViewPanel::Browser
            } else if environment.terminal {
                ViewPanel::Terminal
            } else {
                ViewPanel::Off
            }
        }
    })
}

const NEXT_READY: &str = "Call cacrremote_get_session with view_id.";
const NEXT_CLOSED: &str = "The session was disconnected. Do not automatically reconnect.";
const NEXT_OFF: &str = "Use setup to configure credentials and authorization, then cacrremote_connect with the saved device alias. Never send passwords in chat.";
const NEXT_AWAITING: &str = "The user selects and authorizes a device in the panel. To continue a pending remote task, immediately call cacrremote_get_session with this view_id and wait_ms: 25000; repeat on wait_timed_out. Do not ask the user to send a connection confirmation message.";

pub fn describe(view: &View, now: u64) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("view_id".into(), json!(view.id));
    data.insert("view_generation".into(), json!(view.generation));
    data.insert("panel".into(), json!(view.panel.as_str()));
    data.insert(
        "panel_status".into(),
        json!(if view.ready {
            "ready"
        } else if now.saturating_sub(view.created) > 10_000 {
            "not_confirmed"
        } else {
            "waiting"
        }),
    );
    data.insert(
        "session_id".into(),
        view.session.as_ref().map_or(Value::Null, |id| json!(id)),
    );
    data.insert(
        "state".into(),
        json!(if view.session.is_some() {
            "session_available"
        } else if view.disconnected {
            "closed"
        } else if view.connection_error.is_some() {
            "failed"
        } else {
            "awaiting_user"
        }),
    );
    if let Some(error) = &view.connection_error {
        data.insert("error".into(), error.clone());
    }
    data.insert(
        "device_alias".into(),
        view.alias
            .as_ref()
            .map_or(Value::Null, |alias| json!(alias)),
    );
    data.insert(
        "next_step".into(),
        json!(if view.session.is_some() {
            NEXT_READY
        } else if view.disconnected || view.connection_error.is_some() {
            NEXT_CLOSED
        } else if view.panel == ViewPanel::Off {
            NEXT_OFF
        } else {
            NEXT_AWAITING
        }),
    );
    data
}

pub struct AutomationSupport {
    pub sequence_supported: bool,
    pub input_ack_supported: bool,
    pub desktop_supported: bool,
    pub frame_bound_wait_supported: bool,
}

pub fn automation(support: &AutomationSupport) -> Value {
    let mut value = json!({
        "sequence_supported": support.sequence_supported,
        "input_ack_supported": support.input_ack_supported,
        "desktop_supported": support.desktop_supported,
        "frame_bound_wait_supported": support.frame_bound_wait_supported,
        "preferred_input": if support.desktop_supported { "desktop_action" } else { "action" },
    });
    if !support.desktop_supported {
        value["compatibility_note"] = json!("Remote desktop automation is not advertised. Use screenshot-based input; update the remote client to enable direct URL/app and accessibility operations.");
    }
    value
}

/// Public error categories for native connection reasons. Unknown details are
/// kept in `reason` rather than exposed as a code.
pub fn connection_error(reason: &str) -> Option<&'static str> {
    const AUTH_FAILED: &str = "AUTH_FAILED";
    const CONNECTION_TIMEOUT: &str = "CONNECTION_TIMEOUT";
    const CONNECTION_FAILED: &str = "CONNECTION_FAILED";
    match reason {
        "incorrect_password" => Some(AUTH_FAILED),
        "signaling_timeout" | "connection_timeout" => Some(CONNECTION_TIMEOUT),
        "signaling_login_failed"
        | "signaling_disconnected"
        | "server_restarting"
        | "tls_certificate_error"
        | "cli_identity_not_supported"
        | "join_request_failed"
        | "device_not_found"
        | "device_offline_or_unavailable"
        | "connection_lost"
        | "connection_failed"
        | "remote_disconnected"
        | "display_not_available"
        | "media_initialization_failed"
        | "control_event_overflow" => Some(CONNECTION_FAILED),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockState {
    Preparing,
    AwaitingCredential,
    Submitting,
    Verifying,
    Verified,
    Submitted,
    Failed,
    Cancelled,
}

impl UnlockState {
    pub fn as_str(self) -> &'static str {
        match self {
            UnlockState::Preparing => "preparing",
            UnlockState::AwaitingCredential => "awaiting_password",
            UnlockState::Submitting => "submitting",
            UnlockState::Verifying => "verifying",
            UnlockState::Verified => "verified",
            UnlockState::Submitted => "submitted",
            UnlockState::Failed => "failed",
            UnlockState::Cancelled => "cancelled",
        }
    }

    pub fn pending(self) -> bool {
        matches!(
            self,
            UnlockState::Preparing
                | UnlockState::AwaitingCredential
                | UnlockState::Submitting
                | UnlockState::Verifying
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct UnlockRequest {
    pub id: String,
    pub operation: String,
    pub observation: String,
    pub use_saved: bool,
    pub state: Option<UnlockState>,
    pub verification: Option<String>,
    pub expires: u64,
    pub generation: Option<u64>,
    pub geometry: Option<u64>,
    pub error: Option<Value>,
    pub result: Option<Value>,
    pub persistence_error: Option<String>,
    pub saved: bool,
}

pub fn unlock_pending(request: &UnlockRequest) -> bool {
    request.state.map(UnlockState::pending).unwrap_or(false)
}

pub fn unlock_status(request: &UnlockRequest) -> Value {
    let state = request.state.unwrap_or(UnlockState::Preparing);
    let mut value = json!({
        "request_id": request.id,
        "state": state.as_str(),
        "expires_at": request.expires,
    });
    if let Some(verification) = &request.verification {
        value["verification"] = json!(verification);
    }
    if let Some(error) = &request.error {
        value["error"] = error.clone();
    }
    if let Some(result) = &request.result {
        value["result"] = result.clone();
    }
    if let Some(error) = &request.persistence_error {
        value["persistence_error"] = json!(error);
    }
    if request.saved {
        value["credential_saved"] = json!(true);
    }
    value["next_step"] = json!(match state {
        UnlockState::Verifying =>
            "The remote system is verifying unlock completion. Wait with cacrremote_get_session and unlock_request_id.",
        _ if state.pending() =>
            "The user enters the system lock-screen password in the local panel. Never request it in chat. Wait with cacrremote_get_session and unlock_request_id.",
        UnlockState::Submitted | UnlockState::Verified =>
            "Take a fresh screenshot to verify that the desktop is unlocked, then continue the pending task. If the password was rejected, request user entry with use_saved: false; never automatically replay an unlock.",
        _ =>
            "Unlock stopped. Inspect the error and current screen before starting another request. Never automatically replay an uncertain submission.",
    });
    value
}

/// Prefix an observation id with the session id so references cannot cross
/// sessions.
pub fn public_observation(session_id: &str, mut observation: Value) -> Value {
    let metadata = observation
        .get_mut("metadata")
        .and_then(Value::as_object_mut);
    let previous = metadata
        .as_ref()
        .and_then(|metadata| metadata.get("observation_id"))
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_string();
    let prefixed = format!("{session_id}_{previous}");
    match metadata {
        Some(metadata) => {
            metadata.insert("observation_id".into(), json!(prefixed));
        }
        None => {
            observation["metadata"] = json!({ "observation_id": prefixed });
        }
    }
    observation
}

pub fn native_observation(session_id: &str, observation: &str) -> Result<String, Failure> {
    observation
        .strip_prefix(&format!("{session_id}_"))
        .map(str::to_string)
        .ok_or_else(|| Failure::new("STALE_OBSERVATION"))
}

pub fn native_snapshot(session_id: &str, snapshot: &mut Value) -> Result<(), Failure> {
    let Some(id) = snapshot.get("snapshot_id").and_then(Value::as_str) else {
        return Ok(());
    };
    let stripped =
        native_observation(session_id, id).map_err(|_| Failure::new("STALE_UI_SNAPSHOT"))?;
    snapshot["snapshot_id"] = json!(stripped);
    Ok(())
}

pub fn public_snapshot(session_id: &str, result: &mut Value) {
    if let Some(id) = result.get("snapshot_id").and_then(Value::as_str) {
        if !id.is_empty() {
            let prefixed = format!("{session_id}_{id}");
            result["snapshot_id"] = json!(prefixed);
        }
    }
}

/// One accessibility element matching a `cacrremote_wait_ui` query.
pub fn ui_element_matches(
    element: &Value,
    text: Option<&str>,
    role: Option<&str>,
    case_sensitive: bool,
) -> bool {
    // shortcut: JS toLocaleLowerCase is locale-aware; Rust lowercases with the
    // Unicode default, which differs only for locale-specific casings.
    let normalize = |value: &str| {
        if case_sensitive {
            value.to_string()
        } else {
            value.to_lowercase()
        }
    };
    let text_matches = text.map_or(true, |text| {
        let name = element.get("name").and_then(Value::as_str).unwrap_or("");
        let value = element.get("value").and_then(Value::as_str).unwrap_or("");
        normalize(&format!("{name} {value}")).contains(&normalize(text))
    });
    let role_matches = role.map_or(true, |role| {
        let actual = element.get("role").and_then(Value::as_str).unwrap_or("");
        normalize(actual) == normalize(role)
    });
    text_matches && role_matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(gui: bool, terminal: bool) -> DisplayEnvironment {
        DisplayEnvironment { gui, terminal }
    }

    #[test]
    fn policy_selects_the_panel() {
        assert_eq!(
            choose(Panel::Apps, true, false, environment(true, true)).unwrap(),
            ViewPanel::Apps
        );
        assert_eq!(
            choose(Panel::Apps, false, false, environment(true, true))
                .unwrap_err()
                .code,
            "PANEL_UNSUPPORTED"
        );
        assert_eq!(
            choose(Panel::Auto, false, false, environment(true, false)).unwrap(),
            ViewPanel::Browser
        );
        assert_eq!(
            choose(Panel::Auto, false, false, environment(false, true)).unwrap(),
            ViewPanel::Terminal
        );
        assert_eq!(
            choose(Panel::Auto, false, false, environment(false, false)).unwrap(),
            ViewPanel::Off
        );
        assert_eq!(
            choose(Panel::Auto, false, true, environment(false, false)).unwrap(),
            ViewPanel::Browser
        );
        assert_eq!(
            choose(Panel::Browser, false, false, environment(false, false)).unwrap(),
            ViewPanel::Browser
        );
    }

    #[test]
    fn describe_reports_waiting_then_not_confirmed() {
        let view = View::new(ViewPanel::Browser, None, None, 1_000);
        let fresh = describe(&view, 5_000);
        assert_eq!(fresh["panel_status"], "waiting");
        assert_eq!(fresh["state"], "awaiting_user");
        assert_eq!(fresh["session_id"], Value::Null);
        assert_eq!(fresh["device_alias"], Value::Null);
        assert!(fresh["next_step"]
            .as_str()
            .unwrap()
            .starts_with("The user selects and authorizes"));
        let stale = describe(&view, 12_000);
        assert_eq!(stale["panel_status"], "not_confirmed");
    }

    #[test]
    fn describe_covers_ready_closed_and_failed() {
        let mut view = View::new(ViewPanel::Apps, Some("Mac".into()), None, 0);
        view.ready = true;
        let value = describe(&view, 10);
        assert_eq!(value["panel_status"], "ready");
        assert_eq!(value["device_alias"], "Mac");
        assert_eq!(value["state"], "awaiting_user");
        assert_eq!(value["next_step"], NEXT_AWAITING);

        let mut failed = View::new(ViewPanel::Terminal, None, None, 0);
        failed.connection_error = Some(json!({"code": "AUTH_FAILED"}));
        let value = describe(&failed, 10);
        assert_eq!(value["state"], "failed");
        assert_eq!(value["error"]["code"], "AUTH_FAILED");
        assert_eq!(value["next_step"], NEXT_CLOSED);

        let mut closed = View::new(ViewPanel::Off, None, None, 0);
        closed.disconnected = true;
        assert_eq!(describe(&closed, 10)["next_step"], NEXT_CLOSED);
        let off = describe(&View::new(ViewPanel::Off, None, None, 0), 10);
        assert_eq!(off["next_step"], NEXT_OFF);
    }

    #[test]
    fn sessions_are_available_once_attached() {
        let mut view = View::new(ViewPanel::Browser, None, None, 0);
        view.session = Some("s1".into());
        let value = describe(&view, 10);
        assert_eq!(value["state"], "session_available");
        assert_eq!(value["session_id"], "s1");
        assert_eq!(value["next_step"], NEXT_READY);
    }

    #[test]
    fn automation_advertises_desktop_or_fallback() {
        let desktop = automation(&AutomationSupport {
            sequence_supported: true,
            input_ack_supported: true,
            desktop_supported: true,
            frame_bound_wait_supported: true,
        });
        assert_eq!(desktop["preferred_input"], "desktop_action");
        assert!(desktop.get("compatibility_note").is_none());
        let fallback = automation(&AutomationSupport {
            sequence_supported: false,
            input_ack_supported: false,
            desktop_supported: false,
            frame_bound_wait_supported: false,
        });
        assert_eq!(fallback["preferred_input"], "action");
        assert!(fallback["compatibility_note"]
            .as_str()
            .unwrap()
            .contains("screenshot"));
    }

    #[test]
    fn native_reasons_map_to_public_codes() {
        assert_eq!(connection_error("incorrect_password"), Some("AUTH_FAILED"));
        assert_eq!(
            connection_error("signaling_timeout"),
            Some("CONNECTION_TIMEOUT")
        );
        assert_eq!(
            connection_error("connection_lost"),
            Some("CONNECTION_FAILED")
        );
        assert_eq!(connection_error("other"), None);
    }

    #[test]
    fn view_ids_and_secrets_are_distinct_tokens() {
        let view = View::new(ViewPanel::Browser, None, None, 0);
        assert_eq!(view.id.len(), 32);
        assert_eq!(view.secret.len(), 32);
        assert_ne!(view.id, view.secret);
        assert_eq!(view.generation, 1);
    }
}

#[cfg(test)]
mod unlock_and_observation_tests {
    use super::*;

    #[test]
    fn unlock_states_split_pending_from_finished() {
        assert!(UnlockState::Preparing.pending());
        assert!(UnlockState::AwaitingCredential.pending());
        assert!(UnlockState::Submitting.pending());
        assert!(UnlockState::Verifying.pending());
        assert!(!UnlockState::Verified.pending());
        assert!(!UnlockState::Submitted.pending());
        assert!(!UnlockState::Failed.pending());
        assert!(!UnlockState::Cancelled.pending());
        assert_eq!(
            UnlockState::AwaitingCredential.as_str(),
            "awaiting_password"
        );
    }

    #[test]
    fn unlock_status_reports_progress_and_next_steps() {
        let mut request = UnlockRequest {
            id: "op".into(),
            expires: 42,
            state: Some(UnlockState::Submitting),
            ..UnlockRequest::default()
        };
        let value = unlock_status(&request);
        assert_eq!(value["state"], "submitting");
        assert_eq!(value["expires_at"], 42);
        assert!(value["next_step"]
            .as_str()
            .unwrap()
            .starts_with("The user enters"));
        assert!(value.get("verification").is_none());

        request.state = Some(UnlockState::Verifying);
        assert!(unlock_status(&request)["next_step"]
            .as_str()
            .unwrap()
            .starts_with("The remote system is verifying"));

        request.state = Some(UnlockState::Verified);
        request.verification = Some("unlocked".into());
        request.saved = true;
        let value = unlock_status(&request);
        assert_eq!(value["verification"], "unlocked");
        assert_eq!(value["credential_saved"], true);
        assert!(value["next_step"]
            .as_str()
            .unwrap()
            .starts_with("Take a fresh screenshot"));

        request.state = Some(UnlockState::Failed);
        request.error = Some(json!({"code": "UNLOCK_NOT_CONFIRMED"}));
        assert!(unlock_status(&request)["next_step"]
            .as_str()
            .unwrap()
            .starts_with("Unlock stopped"));
    }

    #[test]
    fn observations_are_scoped_to_their_session() {
        let observation = public_observation(
            "s1",
            json!({"metadata": {"observation_id": "o1", "width": 2}}),
        );
        assert_eq!(observation["metadata"]["observation_id"], "s1_o1");
        assert_eq!(observation["metadata"]["width"], 2);
        assert_eq!(native_observation("s1", "s1_o1").unwrap(), "o1");
        assert_eq!(
            native_observation("s1", "o1").unwrap_err().code,
            "STALE_OBSERVATION"
        );
        assert_eq!(
            native_observation("s1", "s2_o1").unwrap_err().code,
            "STALE_OBSERVATION"
        );

        let mut snapshot = json!({"snapshot_id": "s1_snap", "elements": []});
        native_snapshot("s1", &mut snapshot).unwrap();
        assert_eq!(snapshot["snapshot_id"], "snap");
        let mut stale = json!({"snapshot_id": "snap"});
        assert_eq!(
            native_snapshot("s1", &mut stale).unwrap_err().code,
            "STALE_UI_SNAPSHOT"
        );
        let mut result = json!({"snapshot_id": "snap"});
        public_snapshot("s1", &mut result);
        assert_eq!(result["snapshot_id"], "s1_snap");
    }

    #[test]
    fn ui_elements_match_text_and_role() {
        let element = json!({"role": "button", "name": "Save File", "value": "ctrl+s"});
        assert!(ui_element_matches(&element, Some("save"), None, false));
        assert!(ui_element_matches(&element, Some("CTRL+S"), None, false));
        assert!(!ui_element_matches(&element, Some("SAVE"), None, true));
        assert!(ui_element_matches(&element, None, Some("BUTTON"), false));
        assert!(!ui_element_matches(&element, None, Some("menu"), false));
        assert!(ui_element_matches(
            &element,
            Some("save"),
            Some("button"),
            false
        ));
        assert!(ui_element_matches(&element, None, None, false));
    }
}
