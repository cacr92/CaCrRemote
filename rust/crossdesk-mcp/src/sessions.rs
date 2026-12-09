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

const NEXT_READY: &str = "Call crossdesk_get_session with view_id.";
const NEXT_CLOSED: &str = "The session was disconnected. Do not automatically reconnect.";
const NEXT_OFF: &str = "Use setup to configure credentials and authorization, then crossdesk_connect with the saved device alias. Never send passwords in chat.";
const NEXT_AWAITING: &str = "The user selects and authorizes a device in the panel. To continue a pending remote task, immediately call crossdesk_get_session with this view_id and wait_ms: 25000; repeat on wait_timed_out. Do not ask the user to send a connection confirmation message.";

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
