//! Port of `apps/mcp/src/server.ts`: the MCP tool/resource registry and the
//! JSON-RPC 2.0 stdio loop.
//!
//! Tool arguments are validated by the engine's own schema helpers; this module
//! adds the strict object check (unknown keys are rejected) and applies the
//! defaults the TypeScript zod schemas supplied.
//!
//! shortcut: client identity and UI capability come from `initialize` params
//! instead of the SDK's per-request envelope; the protocol loop answers
//! one JSON-RPC request per line and does not batch.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::browser::{viewer_apps_html, BrowserPanel};
use crate::browser_host::{browser_host, BrowserHost};
use crate::common::{self, failure, Failure};
use crate::engine::{now_ms, Sessions};
use crate::sessions::{View, ViewPanel};
use crate::terminal::TerminalPanel;
use crate::tool_text::{description, INSTRUCTIONS};

pub const VERSION: &str = "0.2.0";
pub const RESOURCE_URI: &str = "ui://cacrremote/viewer.html";
/// MCP Apps resource media type.
pub const RESOURCE_MIME_TYPE: &str = "text/html;profile=mcp-app";

const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARGUMENT_BYTES: usize = 65_536;

// --- JSON schema helpers -----------------------------------------------------

fn id_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 128,
        "pattern": "^[a-zA-Z0-9_-]+$",
    })
}

fn alias_prop() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 80})
}

fn text_prop(max: u64) -> Value {
    json!({"type": "string", "maxLength": max})
}

fn int_prop(min: i64, max: i64) -> Value {
    json!({"type": "integer", "minimum": min, "maximum": max})
}

fn number_prop(min: f64, max: f64) -> Value {
    json!({"type": "number", "minimum": min, "maximum": max})
}

fn bool_prop() -> Value {
    json!({"type": "boolean"})
}

fn enum_prop(values: &[&str]) -> Value {
    json!({"type": "string", "enum": values})
}

fn array_prop(item: Value, min: usize, max: usize) -> Value {
    json!({"type": "array", "items": item, "minItems": min, "maxItems": max})
}

fn point_prop() -> Value {
    json!({
        "type": "object",
        "properties": {"x": number_prop(0.0, 8192.0), "y": number_prop(0.0, 8192.0)},
        "required": ["x", "y"],
        "additionalProperties": false,
    })
}

fn action_prop() -> Value {
    json!({
        "type": "object",
        "description": "See the tool description for the action shapes.",
        "required": ["type"],
    })
}

fn wait_prop() -> Value {
    json!({"type": "object", "required": ["condition"]})
}

fn schema(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut map = Map::new();
    for (name, value) in properties {
        map.insert(name.to_string(), value);
    }
    let mut out = Map::new();
    out.insert("type".into(), json!("object"));
    out.insert("properties".into(), Value::Object(map));
    out.insert("additionalProperties".into(), json!(false));
    if !required.is_empty() {
        out.insert("required".into(), json!(required));
    }
    Value::Object(out)
}

fn session_schema(extra: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut properties: Vec<(&str, Value)> = vec![("session_id", id_prop())];
    properties.extend(extra);
    let mut required_names: Vec<&str> = vec!["session_id"];
    required_names.extend_from_slice(required);
    schema(properties, &required_names)
}

// --- server ------------------------------------------------------------------

#[derive(Default, Clone)]
struct ClientState {
    info: Option<Value>,
    capabilities: Value,
}

pub struct Server {
    sessions: Arc<Sessions>,
    browser: BrowserPanel,
    terminal: Arc<TerminalPanel>,
    client: Mutex<ClientState>,
    tools: Vec<ToolSpec>,
}

struct ToolSpec {
    name: &'static str,
    schema: Value,
    ui: bool,
    app: bool,
    read_only: bool,
}

impl Server {
    pub fn new(
        sessions: Arc<Sessions>,
        browser: BrowserPanel,
        terminal: Arc<TerminalPanel>,
    ) -> Self {
        Self {
            sessions,
            browser,
            terminal,
            client: Mutex::new(ClientState::default()),
            tools: build_tools(),
        }
    }

    fn supported(&self) -> bool {
        let capabilities = self.client.lock().unwrap().capabilities.clone();
        ui_capability(&capabilities)
    }

    fn apps(&self) -> bool {
        self.sessions.policy == crate::store::Panel::Apps && self.supported()
    }

    fn host(&self) -> Option<BrowserHost> {
        let name = self
            .client
            .lock()
            .unwrap()
            .info
            .as_ref()
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        browser_host(name.as_deref())
    }

    fn open_panel(&self, view: &View) -> Result<Value, Failure> {
        match view.panel {
            ViewPanel::Browser => self.browser.open(view, self.host()),
            ViewPanel::Terminal => self.terminal.open(view),
            _ => Ok(Value::Object(self.sessions.describe(view))),
        }
    }

    fn view_result(&self, view: &View, result: Value) -> Value {
        if view.panel == ViewPanel::Apps {
            output(
                result,
                Some(json!({
                    "cacrremote/ui": {
                        "view_id": view.id,
                        "view_generation": view.generation,
                        "ui_token": view.secret,
                    },
                })),
            )
        } else {
            output(result, None)
        }
    }

    fn call_tool(&self, name: &str, arguments: &Value) -> Result<Value, Failure> {
        if !arguments.is_object() {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        let bytes = serde_json::to_vec(arguments)
            .map_err(|_| Failure::new("INVALID_ARGUMENT"))?
            .len();
        if bytes > MAX_ARGUMENT_BYTES {
            return Err(Failure::new("MESSAGE_TOO_LARGE"));
        }
        let spec = self
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .ok_or_else(|| Failure::new("UNKNOWN_TOOL"))?;
        if spec.app && !self.apps() {
            return Err(Failure::new("UNKNOWN_TOOL"));
        }
        self.run(name, arguments)
    }

    fn run(&self, name: &str, p: &Value) -> Result<Value, Failure> {
        match name {
            "cacrremote_open" => {
                deny_unknown(p, &["device_alias"])?;
                if let Some(alias) = string(p, "device_alias") {
                    self.sessions.store.device(alias)?;
                }
                let view = self.sessions.create(
                    self.sessions
                        .panel(self.supported(), self.host().is_some())?,
                    string(p, "device_alias"),
                )?;
                let panel = self.open_panel(&view)?;
                Ok(self.view_result(&view, panel))
            }
            "cacrremote_open_browser" => {
                deny_unknown(p, &["view_id"])?;
                if !matches!(
                    self.sessions.policy,
                    crate::store::Panel::Auto | crate::store::Panel::Browser
                ) {
                    return Err(Failure::new("PANEL_POLICY_DENIED"));
                }
                let view = match string(p, "view_id") {
                    Some(id) => self.sessions.view(id)?,
                    None => self.sessions.create(ViewPanel::Browser, None)?,
                };
                let view = if view.panel != ViewPanel::Browser {
                    self.sessions.revoke_video(Some(&view));
                    self.sessions.update_view(&view.id, |view| {
                        view.panel = ViewPanel::Browser;
                        view.generation += 1;
                        view.secret = common::token();
                        view.ready = false;
                        view.created = now_ms();
                    })?
                } else {
                    view
                };
                Ok(output(self.browser.open(&view, self.host())?, None))
            }
            "cacrremote_list_devices" => {
                deny_unknown(p, &[])?;
                Ok(output(
                    json!({"devices": self.sessions.store.list()?}),
                    None,
                ))
            }
            "cacrremote_connect" => {
                deny_unknown(p, &["device_alias", "mode", "display_index"])?;
                let alias = require_string(p, "device_alias")?;
                let mode = string(p, "mode").unwrap_or("observe");
                if !crate::schema::mode(mode) {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                let display = p.get("display_index").and_then(Value::as_u64).unwrap_or(0);
                if display > 63 {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                let selected = self
                    .sessions
                    .panel(self.supported(), self.host().is_some())?;
                // Reserve panel capacity before connecting; a panel error must not
                // hide a live session.
                let view = self.sessions.create(selected, Some(alias))?;
                let result = match self.sessions.connect_saved(alias, mode, display as u32) {
                    Ok(result) => result,
                    Err(error) => {
                        self.sessions.remove_view(&view.id);
                        return Err(error);
                    }
                };
                if let Some(session) = result.get("session_id").and_then(Value::as_str) {
                    let session = session.to_string();
                    self.sessions
                        .update_view(&view.id, |view| view.session = Some(session))?;
                }
                let view = self.sessions.view(&view.id)?;
                let panel = match self.open_panel(&view) {
                    Ok(result) if result.is_object() => result,
                    Ok(_) => Value::Object(self.sessions.describe(&view)),
                    Err(error) => {
                        let mut fallback = self.sessions.describe(&view);
                        fallback.insert("panel_error".into(), failure(&error));
                        Value::Object(fallback)
                    }
                };
                let mut merged = result;
                if let (Some(merged), Some(panel)) = (merged.as_object_mut(), panel.as_object()) {
                    for (key, value) in panel {
                        merged.insert(key.clone(), value.clone());
                    }
                }
                let state = merged.get("state").cloned();
                if let Some(state) = state {
                    merged["state"] = state;
                }
                Ok(self.view_result(&view, merged))
            }
            "cacrremote_get_session" => {
                deny_unknown(
                    p,
                    &["session_id", "view_id", "wait_ms", "unlock_request_id"],
                )?;
                let session_id = string(p, "session_id");
                let view_id = string(p, "view_id");
                if session_id.is_some() == view_id.is_some() {
                    return Err(Failure::new("SELECT_ONE_SESSION"));
                }
                let wait = p.get("wait_ms").and_then(Value::as_u64);
                if wait.is_some_and(|wait| wait > 25_000) {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                if let Some(request) = string(p, "unlock_request_id") {
                    return Ok(output(
                        self.sessions.wait_for_unlock(
                            session_id,
                            view_id,
                            request,
                            wait.unwrap_or(25_000),
                        )?,
                        None,
                    ));
                }
                if let (Some(session_id), Some(wait)) = (session_id, wait) {
                    return Ok(output(
                        self.sessions.wait_for_session(session_id, wait)?,
                        None,
                    ));
                }
                if let Some(view_id) = view_id {
                    return Ok(output(
                        self.sessions
                            .wait_for_connection(view_id, wait.unwrap_or(25_000))?,
                        None,
                    ));
                }
                Ok(output(self.sessions.status(session_id, None)?, None))
            }
            "cacrremote_desktop" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "operation",
                        "pid",
                        "snapshot_id",
                        "element_id",
                        "max_nodes",
                        "max_depth",
                    ],
                )?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.desktop(p)?, None))
            }
            "cacrremote_desktop_action" => {
                deny_unknown(p, &["session_id", "operation_id", "action"])?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                if !p.get("action").is_some_and(Value::is_object) {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(self.sessions.desktop(p)?, None))
            }
            "cacrremote_wait_ui" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "scope",
                        "pid",
                        "text",
                        "role",
                        "condition",
                        "case_sensitive",
                        "timeout_ms",
                    ],
                )?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.wait_ui(p)?, None))
            }
            "cacrremote_audio" => {
                deny_unknown(p, &["session_id", "enabled"])?;
                require_string(p, "session_id")?;
                if !p.get("enabled").is_some_and(Value::is_boolean) {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(self.sessions.audio(p, false)?, None))
            }
            "cacrremote_audio_capture" => {
                deny_unknown(p, &["session_id", "duration_ms"])?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.audio(p, true)?, None))
            }
            "cacrremote_list_sessions" => {
                deny_unknown(p, &[])?;
                Ok(output(self.sessions.list_sessions()?, None))
            }
            "cacrremote_set_recovery" => {
                deny_unknown(p, &["session_id", "enabled", "max_attempts"])?;
                let id = require_string(p, "session_id")?;
                let enabled = p
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| Failure::new("INVALID_ARGUMENT"))?;
                let attempts = p.get("max_attempts").and_then(Value::as_u64).unwrap_or(3);
                if !(1..=5).contains(&attempts) {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(
                    self.sessions.set_recovery(id, enabled, attempts as u32)?,
                    None,
                ))
            }
            "cacrremote_capture_displays" => {
                deny_unknown(p, &["session_id", "display_indices", "max_edge"])?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.capture_displays(p)?, None))
            }
            "cacrremote_drag_across" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "operation_id",
                        "capture_id",
                        "path",
                        "button",
                        "duration_ms",
                    ],
                )?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                require_string(p, "capture_id")?;
                Ok(output(self.sessions.drag_across(p)?, None))
            }
            "cacrremote_video_settings" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "fps",
                        "width",
                        "height",
                        "quality",
                        "max_bitrate_bps",
                    ],
                )?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.video_settings(p)?, None))
            }
            "cacrremote_screenshot" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "region",
                        "max_edge",
                        "after_frame_id",
                        "generation",
                        "timeout_ms",
                    ],
                )?;
                require_string(p, "session_id")?;
                Ok(output(self.sessions.screenshot(p)?, None))
            }
            "cacrremote_action" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "operation_id",
                        "observation_id",
                        "action",
                        "observe_after",
                        "wait",
                    ],
                )?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                require_string(p, "observation_id")?;
                if crate::schema::action(p.get("action").unwrap_or(&Value::Null)).is_err() {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                if p.get("wait").is_some_and(|wait| !wait.is_null())
                    && p.get("observe_after").and_then(Value::as_bool) == Some(false)
                {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(self.sessions.action(p)?, None))
            }
            "cacrremote_unlock" => {
                deny_unknown(
                    p,
                    &["session_id", "operation_id", "observation_id", "use_saved"],
                )?;
                let session_id = require_string(p, "session_id")?;
                let existing = self
                    .sessions
                    .views_snapshot()
                    .into_iter()
                    .find(|view| view.session.as_deref() == Some(session_id));
                let created = existing.is_none();
                let view = match existing {
                    Some(view) => view,
                    None => self.sessions.create(
                        self.sessions
                            .panel(self.supported(), self.host().is_some())?,
                        None,
                    )?,
                };
                let result = match self.sessions.request_unlock(p) {
                    Ok(result) => result,
                    Err(error) => {
                        if created {
                            self.sessions.remove_view(&view.id);
                        }
                        return Err(error);
                    }
                };
                let mut panel = Value::Object(self.sessions.describe(&view));
                if result
                    .get("unlock")
                    .and_then(|unlock| unlock.get("state"))
                    .and_then(Value::as_str)
                    == Some("awaiting_password")
                    && !view.ready
                {
                    match self.open_panel(&view) {
                        Ok(opened) => panel = opened,
                        Err(error) => panel["panel_error"] = failure(&error),
                    }
                }
                let mut merged = panel;
                if let (Some(merged), Some(result)) = (merged.as_object_mut(), result.as_object()) {
                    for (key, value) in result {
                        merged.insert(key.clone(), value.clone());
                    }
                }
                if let Some(next) = result
                    .get("unlock")
                    .and_then(|unlock| unlock.get("next_step"))
                    .cloned()
                {
                    merged["next_step"] = next;
                }
                Ok(self.view_result(&view, merged))
            }
            "cacrremote_wait" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "observation_id",
                        "condition",
                        "stable_ms",
                        "timeout_ms",
                    ],
                )?;
                require_string(p, "session_id")?;
                require_string(p, "observation_id")?;
                Ok(output(self.sessions.wait_for(p)?, None))
            }
            "cacrremote_set_control" => {
                deny_unknown(p, &["session_id", "enabled"])?;
                let id = require_string(p, "session_id")?;
                let enabled = p
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| Failure::new("INVALID_ARGUMENT"))?;
                Ok(output(self.sessions.control(id, enabled)?, None))
            }
            "cacrremote_clipboard_get" => {
                deny_unknown(p, &["session_id"])?;
                require_string(p, "session_id")?;
                Ok(output(
                    self.sessions.clipboard(&with_operation(p, "get"))?,
                    None,
                ))
            }
            "cacrremote_clipboard_set" => {
                deny_unknown(p, &["session_id", "operation_id", "text"])?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                Ok(output(
                    self.sessions.clipboard(&with_operation(p, "set"))?,
                    None,
                ))
            }
            "cacrremote_files_list" => {
                deny_unknown(p, &["session_id", "path", "request_id", "offset"])?;
                require_string(p, "session_id")?;
                Ok(output(
                    self.sessions.files(&with_operation(p, "list"))?,
                    None,
                ))
            }
            "cacrremote_files_transfer" => {
                deny_unknown(
                    p,
                    &[
                        "session_id",
                        "operation_id",
                        "direction",
                        "paths",
                        "destination",
                    ],
                )?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                let direction = require_string(p, "direction")?;
                if !matches!(direction, "upload" | "download") {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(
                    self.sessions.files(&with_operation(p, direction))?,
                    None,
                ))
            }
            "cacrremote_files_status" => {
                deny_unknown(p, &["session_id", "operation_id", "offset"])?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                Ok(output(
                    self.sessions.files(&with_operation(p, "status"))?,
                    None,
                ))
            }
            "cacrremote_files_cancel" => {
                deny_unknown(p, &["session_id", "operation_id"])?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                Ok(output(
                    self.sessions.files(&with_operation(p, "cancel"))?,
                    None,
                ))
            }
            "cacrremote_system_status" => {
                deny_unknown(p, &["session_id"])?;
                require_string(p, "session_id")?;
                Ok(output(
                    self.sessions.system(&with_command(p, "status"))?,
                    None,
                ))
            }
            "cacrremote_system_command" => {
                deny_unknown(p, &["session_id", "operation_id", "command"])?;
                require_string(p, "session_id")?;
                require_string(p, "operation_id")?;
                let command = require_string(p, "command")?;
                if !matches!(command, "lock" | "send_sas") {
                    return Err(Failure::new("INVALID_ARGUMENT"));
                }
                Ok(output(self.sessions.system(p)?, None))
            }
            "cacrremote_release_inputs" => {
                deny_unknown(p, &["session_id"])?;
                let id = require_string(p, "session_id")?;
                Ok(output(self.sessions.release_inputs(id)?, None))
            }
            "cacrremote_select_display" => {
                deny_unknown(p, &["session_id", "display_index"])?;
                let id = require_string(p, "session_id")?;
                let index = p
                    .get("display_index")
                    .and_then(Value::as_u64)
                    .filter(|index| *index <= 63)
                    .ok_or_else(|| Failure::new("INVALID_ARGUMENT"))?;
                Ok(output(self.sessions.display(id, index)?, None))
            }
            "cacrremote_disconnect" => {
                deny_unknown(p, &["session_id"])?;
                let id = require_string(p, "session_id")?;
                Ok(output(self.sessions.disconnect(id)?, None))
            }
            name if ui_action_of(name).is_some() => self.run_ui(name, p),
            _ => Err(Failure::new("UNKNOWN_TOOL")),
        }
    }

    fn run_ui(&self, name: &str, p: &Value) -> Result<Value, Failure> {
        if !self.apps() {
            return Err(Failure::new("PANEL_UNSUPPORTED"));
        }
        let view_id = require_string(p, "view_id")?;
        let generation = p
            .get("view_generation")
            .and_then(Value::as_u64)
            .ok_or_else(|| Failure::new("INVALID_ARGUMENT"))?;
        let token = require_string(p, "ui_token")?;
        let view = self.sessions.authenticate(view_id, generation, token)?;
        if view.panel != ViewPanel::Apps {
            return Err(Failure::new("VIEW_UNAUTHORIZED"));
        }
        let action = ui_action_of(name).unwrap_or("");
        let mut args = p.clone();
        if let Some(map) = args.as_object_mut() {
            map.remove("view_id");
            map.remove("view_generation");
            map.remove("ui_token");
        }
        // Video grants stay in the authenticated app-only response.
        let result = if action == "video_open" {
            self.browser.video(&view)?
        } else {
            self.sessions.ui_action(&view, action, &args)?
        };
        if action == "preview" {
            return Ok(json!({
                "content": [{"type": "text", "text": "Panel preview frame"}],
                "structuredContent": {"transport": "mcp-preview/1"},
                "_meta": {"cacrremote/preview": result},
            }));
        }
        Ok(json!({
            "content": [{
                "type": "text",
                "text": if action == "video_open" {
                    "Video viewer connection".to_string()
                } else {
                    serde_json::to_string(&result).unwrap_or_default()
                },
            }],
            "structuredContent": result,
        }))
    }

    fn list_tools(&self) -> Value {
        let apps = self.apps();
        let tools: Vec<Value> = self
            .tools
            .iter()
            .filter(|tool| !tool.app || apps)
            .map(|tool| {
                let mut value = json!({
                    "name": tool.name,
                    "description": description(tool.name),
                    "inputSchema": tool.schema,
                    "annotations": {
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": matches!(
                            tool.name,
                            "cacrremote_action"
                                | "cacrremote_unlock"
                                | "cacrremote_clipboard_set"
                                | "cacrremote_files_transfer"
                                | "cacrremote_files_cancel"
                                | "cacrremote_system_command"
                                | "cacrremote_drag_across"
                        ),
                        "openWorldHint": true,
                    },
                });
                if (tool.ui || tool.app) && apps {
                    let mut ui = Map::new();
                    if tool.ui {
                        ui.insert("resourceUri".into(), json!(RESOURCE_URI));
                    }
                    ui.insert(
                        "visibility".into(),
                        if tool.app {
                            json!(["app"])
                        } else {
                            json!(["model", "app"])
                        },
                    );
                    value["_meta"] = json!({"ui": Value::Object(ui)});
                    if tool.ui {
                        value["_meta"]["ui/resourceUri"] = json!(RESOURCE_URI);
                    }
                }
                value
            })
            .collect();
        json!({"tools": tools})
    }

    fn read_resource(&self) -> Result<Value, Failure> {
        if !self.apps() {
            return Err(Failure::new("PANEL_UNSUPPORTED"));
        }
        let domains = self.browser.connect_domains()?;
        Ok(json!({
            "contents": [{
                "uri": RESOURCE_URI,
                "mimeType": RESOURCE_MIME_TYPE,
                "text": viewer_apps_html()?,
                "_meta": {
                    "ui": {
                        "prefersBorder": true,
                        "csp": {"connectDomains": domains, "resourceDomains": []},
                    },
                },
            }],
        }))
    }
}

// --- helpers -----------------------------------------------------------------

fn ui_capability(capabilities: &Value) -> bool {
    capabilities
        .get("extensions")
        .and_then(|extensions| extensions.get("io.modelcontextprotocol/ui"))
        .and_then(|ui| ui.get("mimeTypes"))
        .and_then(Value::as_array)
        .is_some_and(|types| {
            types
                .iter()
                .any(|value| value.as_str() == Some(RESOURCE_MIME_TYPE))
        })
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn require_string<'a>(value: &'a Value, key: &str) -> Result<&'a str, Failure> {
    string(value, key).ok_or_else(|| Failure::new("INVALID_ARGUMENT"))
}

fn deny_unknown(value: &Value, allowed: &[&str]) -> Result<(), Failure> {
    let Some(fields) = value.as_object() else {
        return Err(Failure::new("INVALID_ARGUMENT"));
    };
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    Ok(())
}

fn with_operation(value: &Value, operation: &str) -> Value {
    let mut out = value.clone();
    if let Some(map) = out.as_object_mut() {
        map.insert("operation".into(), json!(operation));
    }
    out
}

fn with_command(value: &Value, command: &str) -> Value {
    let mut out = value.clone();
    if let Some(map) = out.as_object_mut() {
        map.insert("command".into(), json!(command));
    }
    out
}

fn ui_action_of(name: &str) -> Option<&'static str> {
    Some(match name {
        "cacrremote_ui_ready" => "ready",
        "cacrremote_ui_list_devices" => "devices",
        "cacrremote_ui_get_session" => "status",
        "cacrremote_ui_connect" => "connect",
        "cacrremote_video_open" => "video_open",
        "cacrremote_ui_preview" => "preview",
        "cacrremote_viewer_control" => "control",
        "cacrremote_ui_unlock" => "unlock",
        "cacrremote_ui_recovery" => "recovery",
        "cacrremote_ui_input" => "input",
        "cacrremote_ui_audio" => "audio",
        _ => return None,
    })
}

/// Tool result envelope: image/audio blocks, text summary, structured data.
fn output(value: Value, meta: Option<Value>) -> Value {
    let mut data = value;
    let mut content: Vec<Value> = Vec::new();
    for mime in ["audio/wav", "image/png"] {
        let media = data
            .get("mime_type")
            .and_then(Value::as_str)
            .filter(|kind| *kind == mime)
            .and_then(|_| data.get("data"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(bytes) = media {
            content.push(json!({
                "type": if mime == "audio/wav" { "audio" } else { "image" },
                "mimeType": mime,
                "data": bytes,
            }));
            if let Some(map) = data.as_object_mut() {
                map.remove("data");
            }
        }
    }
    let observation = data
        .get("observation")
        .filter(|observation| observation.is_object())
        .and_then(|observation| {
            observation
                .get("data")
                .and_then(Value::as_str)
                .map(|bytes| {
                    (
                        bytes.to_string(),
                        observation
                            .get("mime_type")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png")
                            .to_string(),
                    )
                })
        });
    if let Some((bytes, mime)) = observation {
        content.push(json!({"type": "image", "mimeType": mime, "data": bytes}));
        if let Some(map) = data.get_mut("observation").and_then(Value::as_object_mut) {
            map.remove("data");
        }
    }
    if let Some(observations) = data.get("observations").and_then(Value::as_array) {
        let mut metadata = Vec::new();
        for observation in observations {
            let mut observation = observation.clone();
            let media = observation
                .get("data")
                .and_then(Value::as_str)
                .map(|bytes| {
                    (
                        bytes.to_string(),
                        observation
                            .get("mime_type")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png")
                            .to_string(),
                    )
                });
            if let Some((bytes, mime)) = media {
                content.push(json!({"type": "image", "mimeType": mime, "data": bytes}));
            }
            if let Some(map) = observation.as_object_mut() {
                map.remove("data");
            }
            metadata.push(observation);
        }
        if let Some(map) = data.as_object_mut() {
            map.insert("observations".into(), Value::Array(metadata));
        }
    }
    content.insert(
        0,
        json!({"type": "text", "text": serde_json::to_string(&data).unwrap_or_default()}),
    );
    let mut result = json!({"content": content, "structuredContent": data});
    if let Some(meta) = meta {
        result["_meta"] = meta;
    }
    result
}

// --- protocol ----------------------------------------------------------------

impl Server {
    pub fn serve_stdio(&self) -> Result<(), Failure> {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let mut line = String::new();
        loop {
            line.clear();
            let read = match reader.read_line(&mut line) {
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => break,
                Err(_) => break,
            };
            if read == 0 {
                break;
            }
            if line.len() > MAX_MESSAGE_BYTES {
                write_message(&json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32600, "message": "MESSAGE_TOO_LARGE"},
                }))?;
                continue;
            }
            let request: Value = match serde_json::from_str(&line) {
                Ok(request) => request,
                Err(_) => {
                    write_message(&json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": {"code": -32700, "message": "PARSE_ERROR"},
                    }))?;
                    continue;
                }
            };
            if let Some(reply) = self.handle_message(&request) {
                write_message(&reply)?;
            }
        }
        Ok(())
    }

    fn handle_message(&self, request: &Value) -> Option<Value> {
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        if method.is_empty() {
            // A response sent by the client; nothing to answer.
            return None;
        }
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = self.dispatch(method, &params);
        let id = id?;
        let method = method.to_string();
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32603, "message": error.code, "data": {"method": method}},
            }),
        })
    }

    fn dispatch(&self, method: &str, params: &Value) -> Result<Value, Failure> {
        match method {
            "initialize" => {
                let info = params.get("clientInfo").cloned();
                let capabilities = params
                    .get("capabilities")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                {
                    let mut client = self.client.lock().unwrap();
                    client.info = info;
                    client.capabilities = capabilities;
                }
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2025-06-18");
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}, "resources": {"listChanged": false}},
                    "serverInfo": {"name": "cacrremote-mcp", "version": VERSION},
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.list_tools()),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.call_tool(name, &arguments) {
                    Ok(result) => Ok(result),
                    Err(error) => {
                        let mut result = output(json!({"error": failure(&error)}), None);
                        result["isError"] = json!(true);
                        Ok(result)
                    }
                }
            }
            "resources/list" => Ok(json!({
                "resources": if self.apps() {
                    json!([{
                        "name": "CaCrRemote viewer",
                        "uri": RESOURCE_URI,
                        "mimeType": RESOURCE_MIME_TYPE,
                    }])
                } else {
                    json!([])
                },
            })),
            "resources/read" => Ok(self.read_resource()?),
            _ => Err(Failure::new("METHOD_NOT_FOUND")),
        }
    }
}

fn write_message(value: &Value) -> Result<(), Failure> {
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(format!("{}\n", value).as_bytes())
        .and_then(|_| stdout.flush())
        .map_err(|_| Failure::new("PROTOCOL_WRITE_FAILED"))
}

// --- tool registry -----------------------------------------------------------

fn tool(name: &'static str, schema: Value, read_only: bool, ui: bool, app: bool) -> ToolSpec {
    ToolSpec {
        name,
        schema,
        ui,
        app,
        read_only,
    }
}

fn build_tools() -> Vec<ToolSpec> {
    let ui_account = || {
        schema(
            vec![
                ("view_id", id_prop()),
                ("view_generation", int_prop(1, i64::MAX)),
                ("ui_token", id_prop()),
            ],
            &["view_id", "view_generation", "ui_token"],
        )
    };
    let ui_with = |extra: Vec<(&str, Value)>, required: &[&str]| {
        let mut properties: Vec<(&str, Value)> = vec![
            ("view_id", id_prop()),
            ("view_generation", int_prop(1, i64::MAX)),
            ("ui_token", id_prop()),
        ];
        properties.extend(extra);
        let mut required_names: Vec<&str> = vec!["view_id", "view_generation", "ui_token"];
        required_names.extend_from_slice(required);
        schema(properties, &required_names)
    };
    vec![
        tool(
            "cacrremote_open",
            schema(vec![("device_alias", alias_prop())], &[]),
            false,
            true,
            false,
        ),
        tool(
            "cacrremote_open_browser",
            schema(vec![("view_id", id_prop())], &[]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_list_devices",
            schema(vec![], &[]),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_connect",
            schema(
                vec![
                    ("device_alias", alias_prop()),
                    ("mode", enum_prop(&["observe", "control"])),
                    ("display_index", int_prop(0, 63)),
                ],
                &["device_alias"],
            ),
            false,
            true,
            false,
        ),
        {
            let mut value = schema(
                vec![
                    ("session_id", id_prop()),
                    ("view_id", id_prop()),
                    ("wait_ms", int_prop(0, 25_000)),
                    ("unlock_request_id", id_prop()),
                ],
                &[],
            );
            value["oneOf"] = json!([
                {"required": ["session_id"]},
                {"required": ["view_id"]},
            ]);
            tool("cacrremote_get_session", value, true, false, false)
        },
        tool(
            "cacrremote_desktop",
            session_schema(
                vec![
                    ("operation", enum_prop(&["capabilities", "windows", "tree"])),
                    ("pid", int_prop(0, 2_147_483_647)),
                    ("snapshot_id", id_prop()),
                    ("element_id", int_prop(0, 127)),
                    ("max_nodes", int_prop(1, 128)),
                    ("max_depth", int_prop(0, 16)),
                ],
                &["operation"],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_desktop_action",
            session_schema(
                vec![("operation_id", id_prop()), ("action", action_prop())],
                &["operation_id", "action"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_wait_ui",
            session_schema(
                vec![
                    ("scope", enum_prop(&["tree", "windows"])),
                    ("pid", int_prop(0, 2_147_483_647)),
                    ("text", text_prop(256)),
                    ("role", text_prop(128)),
                    ("condition", enum_prop(&["present", "absent"])),
                    ("case_sensitive", bool_prop()),
                    ("timeout_ms", int_prop(0, 25_000)),
                ],
                &[],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_audio",
            session_schema(vec![("enabled", bool_prop())], &["enabled"]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_audio_capture",
            session_schema(vec![("duration_ms", int_prop(100, 10_000))], &[]),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_list_sessions",
            schema(vec![], &[]),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_set_recovery",
            session_schema(
                vec![("enabled", bool_prop()), ("max_attempts", int_prop(1, 5))],
                &["enabled"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_capture_displays",
            session_schema(
                vec![
                    ("display_indices", array_prop(int_prop(0, 63), 1, 8)),
                    ("max_edge", int_prop(64, 2048)),
                ],
                &[],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_drag_across",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("capture_id", id_prop()),
                    ("path", array_prop(point_prop(), 2, 32)),
                    ("button", enum_prop(&["left", "right", "middle"])),
                    ("duration_ms", int_prop(100, 10_000)),
                ],
                &["operation_id", "capture_id", "path"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_video_settings",
            session_schema(
                vec![
                    (
                        "fps",
                        json!({"type": "integer", "enum": [1, 8, 15, 30, 60, 120, 144]}),
                    ),
                    ("width", int_prop(2, 3840)),
                    ("height", int_prop(2, 2160)),
                    ("quality", int_prop(0, 2)),
                    ("max_bitrate_bps", int_prop(128_000, 100_000_000)),
                ],
                &[],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_screenshot",
            session_schema(
                vec![
                    (
                        "region",
                        json!({
                            "type": "object",
                            "properties": {
                                "x": int_prop(0, i64::MAX),
                                "y": int_prop(0, i64::MAX),
                                "width": int_prop(1, 8192),
                                "height": int_prop(1, 8192),
                            },
                            "required": ["x", "y", "width", "height"],
                            "additionalProperties": false,
                        }),
                    ),
                    ("max_edge", int_prop(64, 2048)),
                    ("after_frame_id", int_prop(0, i64::MAX)),
                    ("generation", int_prop(0, i64::MAX)),
                    ("timeout_ms", int_prop(0, 5000)),
                ],
                &[],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_action",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("observation_id", id_prop()),
                    ("action", action_prop()),
                    ("observe_after", bool_prop()),
                    ("wait", wait_prop()),
                ],
                &["operation_id", "observation_id", "action"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_unlock",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("observation_id", id_prop()),
                    ("use_saved", bool_prop()),
                ],
                &["operation_id", "observation_id"],
            ),
            false,
            true,
            false,
        ),
        tool(
            "cacrremote_wait",
            session_schema(
                vec![
                    ("observation_id", id_prop()),
                    ("condition", enum_prop(&["changed", "stable"])),
                    ("stable_ms", int_prop(100, 5000)),
                    ("timeout_ms", int_prop(0, 25_000)),
                ],
                &["observation_id", "condition"],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_set_control",
            session_schema(vec![("enabled", bool_prop())], &["enabled"]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_clipboard_get",
            session_schema(vec![], &[]),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_files_list",
            session_schema(
                vec![
                    ("path", text_prop(4096)),
                    ("request_id", int_prop(1, 4_294_967_295)),
                    ("offset", int_prop(0, i64::MAX)),
                ],
                &[],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_files_transfer",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("direction", enum_prop(&["upload", "download"])),
                    ("paths", array_prop(text_prop(4096), 1, 256)),
                    ("destination", text_prop(4096)),
                ],
                &["operation_id", "direction", "paths", "destination"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_files_status",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("offset", int_prop(0, i64::MAX)),
                ],
                &["operation_id"],
            ),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_files_cancel",
            session_schema(vec![("operation_id", id_prop())], &["operation_id"]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_system_status",
            session_schema(vec![], &[]),
            true,
            false,
            false,
        ),
        tool(
            "cacrremote_release_inputs",
            session_schema(vec![], &[]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_system_command",
            session_schema(
                vec![
                    ("operation_id", id_prop()),
                    ("command", enum_prop(&["lock", "send_sas"])),
                ],
                &["operation_id", "command"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_clipboard_set",
            session_schema(
                vec![("operation_id", id_prop()), ("text", text_prop(16_384))],
                &["operation_id", "text"],
            ),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_select_display",
            session_schema(vec![("display_index", int_prop(0, 63))], &["display_index"]),
            false,
            false,
            false,
        ),
        tool(
            "cacrremote_disconnect",
            session_schema(vec![], &[]),
            false,
            false,
            false,
        ),
        tool("cacrremote_ui_ready", ui_account(), false, false, true),
        tool(
            "cacrremote_ui_list_devices",
            ui_account(),
            false,
            false,
            true,
        ),
        tool("cacrremote_ui_get_session", ui_account(), true, false, true),
        tool(
            "cacrremote_ui_connect",
            ui_with(
                vec![
                    ("device_alias", alias_prop()),
                    (
                        "device_id",
                        json!({"type": "string", "pattern": "^\\d{9}$"}),
                    ),
                    ("label", alias_prop()),
                    ("password", text_prop(256)),
                    ("mode", enum_prop(&["observe", "control"])),
                    ("display_index", int_prop(0, 63)),
                    ("server", text_prop(253)),
                    ("port", int_prop(1, 65535)),
                    ("save_device", bool_prop()),
                    ("remember_password", bool_prop()),
                    ("unlock_password", text_prop(256)),
                    ("remember_unlock_password", bool_prop()),
                    ("persistent_authorization", bool_prop()),
                ],
                &[],
            ),
            false,
            false,
            true,
        ),
        tool("cacrremote_video_open", ui_account(), false, false, true),
        tool(
            "cacrremote_ui_preview",
            ui_with(
                vec![
                    ("generation", int_prop(0, i64::MAX)),
                    ("after_frame_id", int_prop(0, i64::MAX)),
                ],
                &[],
            ),
            true,
            false,
            true,
        ),
        tool(
            "cacrremote_viewer_control",
            ui_with(
                vec![(
                    "operation",
                    enum_prop(&["pause", "resume", "disconnect", "take_over"]),
                )],
                &["operation"],
            ),
            false,
            false,
            true,
        ),
        tool(
            "cacrremote_ui_unlock",
            ui_with(
                vec![
                    ("request_id", id_prop()),
                    ("password", text_prop(256)),
                    ("remember_password", bool_prop()),
                    ("cancel", bool_prop()),
                ],
                &["request_id"],
            ),
            false,
            false,
            true,
        ),
        tool(
            "cacrremote_ui_recovery",
            ui_with(
                vec![("enabled", bool_prop()), ("max_attempts", int_prop(1, 5))],
                &["enabled"],
            ),
            false,
            false,
            true,
        ),
        tool(
            "cacrremote_ui_input",
            ui_with(
                vec![
                    ("input_epoch", int_prop(0, i64::MAX)),
                    ("generation", int_prop(0, i64::MAX)),
                    ("width", int_prop(1, 8192)),
                    ("height", int_prop(1, 8192)),
                    ("action", action_prop()),
                ],
                &["input_epoch", "generation", "width", "height", "action"],
            ),
            false,
            false,
            true,
        ),
        tool(
            "cacrremote_ui_audio",
            ui_with(vec![("enabled", bool_prop())], &["enabled"]),
            false,
            false,
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{output, ui_capability, Server, RESOURCE_MIME_TYPE};
    use crate::browser::BrowserPanel;
    use crate::engine::Sessions;
    use crate::store::{DeviceStore, Panel};
    use crate::terminal::TerminalPanel;
    use serde_json::json;
    use std::sync::Arc;

    fn server(policy: Panel) -> Server {
        let directory =
            std::env::temp_dir().join(format!("cacrremote-server-{}", crate::common::token()));
        let store = DeviceStore::new(Some(&directory.to_string_lossy()));
        let sessions = Sessions::new(store, policy, None, None);
        let browser = BrowserPanel::new(Arc::clone(&sessions), "auto");
        let terminal = Arc::new(TerminalPanel::new(Arc::clone(&sessions)));
        Server::new(sessions, browser, terminal)
    }

    fn capabilities() -> serde_json::Value {
        json!({
            "extensions": {
                "io.modelcontextprotocol/ui": {
                    "mimeTypes": [RESOURCE_MIME_TYPE],
                },
            },
        })
    }

    #[test]
    fn initialize_answers_with_instructions_and_version() {
        let server = server(Panel::Auto);
        let reply = server
            .handle_message(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "codex-mcp-client"}},
            }))
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(reply["result"]["serverInfo"]["name"], "cacrremote-mcp");
        assert!(reply["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Never request passwords in chat"));
        assert!(server.host().is_some());
    }

    #[test]
    fn tools_list_hides_app_tools_until_the_client_supports_them() {
        let server = server(Panel::Auto);
        let plain = server.dispatch("tools/list", &json!({})).unwrap();
        let names: Vec<&str> = plain["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"cacrremote_open"));
        assert!(names.contains(&"cacrremote_list_sessions"));
        assert!(!names.contains(&"cacrremote_ui_ready"));
        assert!(!names.contains(&"cacrremote_video_open"));
        // App tools also require the strict apps panel policy.
        server
            .dispatch(
                "initialize",
                &json!({
                    "capabilities": capabilities(),
                    "clientInfo": {"name": "dsh-mcp-client"},
                }),
            )
            .unwrap();
        let still_hidden = server.dispatch("tools/list", &json!({})).unwrap();
        assert!(!still_hidden["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "cacrremote_ui_ready"));
        let apps_server = self::server(Panel::Apps);
        apps_server
            .dispatch(
                "initialize",
                &json!({
                    "capabilities": capabilities(),
                    "clientInfo": {"name": "dsh-mcp-client"},
                }),
            )
            .unwrap();
        let apps = apps_server.dispatch("tools/list", &json!({})).unwrap();
        let names: Vec<&str> = apps["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"cacrremote_ui_ready"));
        let get_session = apps["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "cacrremote_get_session")
            .unwrap();
        assert_eq!(
            get_session["inputSchema"]["oneOf"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn unknown_tools_and_arguments_fail_without_touching_sessions() {
        let server = server(Panel::Auto);
        let result = server
            .call_tool(
                "cacrremote_disconnect",
                &json!({"session_id": "nope", "extra": 1}),
            )
            .unwrap_err();
        assert_eq!(result.code, "INVALID_ARGUMENT");
        let result = server.call_tool("cacrremote_nope", &json!({})).unwrap_err();
        assert_eq!(result.code, "UNKNOWN_TOOL");
        let result = server
            .call_tool("cacrremote_ui_ready", &json!({}))
            .unwrap_err();
        assert_eq!(result.code, "UNKNOWN_TOOL");
        let reply = server
            .handle_message(&json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {"name": "cacrremote_nope", "arguments": {}},
            }))
            .unwrap();
        assert_eq!(reply["result"]["isError"], json!(true));
        assert_eq!(
            reply["result"]["structuredContent"]["error"]["code"],
            "UNKNOWN_TOOL"
        );
    }

    #[test]
    fn tool_results_carry_images_as_content_blocks() {
        let value = json!({
            "observation": {"data": "AAAA", "mime_type": "image/png", "frame_id": "f"},
            "observations": [{"data": "BBBB", "mime_type": "image/png", "index": 0}],
        });
        let result = output(value, Some(json!({"cacrremote/ui": {"view_id": "v"}})));
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[2]["data"], "BBBB");
        assert!(result["structuredContent"]["observation"]["data"].is_null());
        assert!(result["structuredContent"]["observations"][0]["data"].is_null());
        assert_eq!(result["_meta"]["cacrremote/ui"]["view_id"], "v");
    }

    #[test]
    fn ui_capability_requires_the_apps_mime_type() {
        assert!(ui_capability(&capabilities()));
        assert!(!ui_capability(&json!({})));
        assert!(!ui_capability(&json!({
            "extensions": {"io.modelcontextprotocol/ui": {"mimeTypes": ["text/html"]}},
        })));
    }
}
