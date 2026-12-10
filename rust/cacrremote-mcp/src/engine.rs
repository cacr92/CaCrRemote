//! Port of `apps/mcp/src/sessions.ts` — the connection engine.
//!
//! One session owns one native agent process. Views observe sessions; they do
//! not own them. Authorized recovery and the browser/terminal glue follow in
//! later units.
//!
//! shortcut: the TypeScript `AbortSignal` waits are blocking loops bounded by
//! deadlines here; callers cancel by closing the session instead.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::common::{self, Failure};
use crate::environment::display_environment;
use crate::native::{native_binary, NativeClient};
use crate::sessions::{
    automation, choose, connection_error, describe, native_observation, native_snapshot,
    public_observation, public_snapshot, ui_element_matches, unlock_pending, unlock_status,
    AutomationSupport, UnlockRequest, UnlockState, View, ViewPanel,
};
use crate::store::{
    Authorization, Device, DeviceStore, KeyringCredentials, Lock, Panel, VideoOptions,
};

pub const MAX_VIEWS: usize = 32;
pub const MAX_SESSIONS: usize = 8;
const VIEW_TTL_MS: u64 = 30 * 60 * 1000;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn loopback_video_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("ws://127.0.0.1:") else {
        return false;
    };
    let Some(port) = rest.strip_suffix("/api/video") else {
        return false;
    };
    !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
}

pub struct Session {
    pub id: String,
    pub device: Device,
    pub native: Arc<NativeClient>,
    pub status: Mutex<Value>,
    release: Mutex<Option<Lock>>,
    pub connecting: AtomicBool,
    pub mode: String,
    pub desired_control: AtomicBool,
    pub audio_enabled: AtomicBool,
    pub recovery_enabled: AtomicBool,
    pub recovery_attempts: AtomicU32,
    pub recovery_attempt: AtomicU32,
    pub recovered_from: Mutex<Option<String>>,
    pub closing: AtomicBool,
    pub recovering: AtomicBool,
    pub monitoring: AtomicBool,
    pub display_batch: AtomicBool,
    pub unlock: Mutex<Option<UnlockRequest>>,
    pub unlocks: Mutex<HashMap<String, UnlockRequest>>,
}

impl Session {
    pub fn status_value(&self) -> Value {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, status: Value) {
        *self.status.lock().unwrap() = status;
    }

    fn merge_status(&self, values: Value) {
        let mut status = self.status.lock().unwrap();
        if let (Some(status), Some(values)) = (status.as_object_mut(), values.as_object()) {
            for (key, value) in values {
                status.insert(key.clone(), value.clone());
            }
        }
    }
}

pub struct Sessions {
    pub store: DeviceStore,
    pub policy: Panel,
    native_path: Option<String>,
    video_options: Option<VideoOptions>,
    binary: Mutex<Option<std::path::PathBuf>>,
    views: Mutex<HashMap<String, View>>,
    current: Mutex<Option<Arc<Session>>>,
    active: Mutex<HashMap<String, Arc<Session>>>,
    replacements: Mutex<HashMap<String, String>>,
    captures: Mutex<HashMap<String, Capture>>,
    drags: Mutex<HashMap<String, DragRecord>>,
    connecting: AtomicUsize,
    closing: AtomicBool,
}

#[derive(Clone)]
struct Capture {
    session: String,
    native: Arc<NativeClient>,
    created: u64,
    displays: Vec<Value>,
}

struct DragRecord {
    arguments: String,
    result: Value,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn error_of(value: &Failure) -> Value {
    common::failure(value)
}

impl Sessions {
    pub fn new(
        store: DeviceStore,
        policy: Panel,
        native_path: Option<String>,
        video_options: Option<VideoOptions>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            policy,
            native_path,
            video_options,
            binary: Mutex::new(None),
            views: Mutex::new(HashMap::new()),
            current: Mutex::new(None),
            active: Mutex::new(HashMap::new()),
            replacements: Mutex::new(HashMap::new()),
            captures: Mutex::new(HashMap::new()),
            drags: Mutex::new(HashMap::new()),
            connecting: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
        })
    }

    pub fn panel(
        self: &Arc<Self>,
        apps: bool,
        prefer_host_browser: bool,
    ) -> Result<ViewPanel, Failure> {
        choose(
            self.policy,
            apps,
            prefer_host_browser,
            display_environment(std::env::consts::OS, &std::env::vars().collect(), false),
        )
    }

    pub fn create(
        self: &Arc<Self>,
        panel: ViewPanel,
        alias: Option<&str>,
    ) -> Result<View, Failure> {
        let now = now_ms();
        let mut views = self.views.lock().unwrap();
        let expired: Vec<String> = views
            .iter()
            .filter(|(_, view)| now.saturating_sub(view.last_seen) > VIEW_TTL_MS)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            views.remove(&id);
        }
        if views.len() >= MAX_VIEWS {
            return Err(Failure::new("VIEW_LIMIT"));
        }
        let active = self.active.lock().unwrap();
        let selected = match alias {
            Some(alias) => active
                .values()
                .find(|session| {
                    session.device.alias == alias && !session.closing.load(Ordering::SeqCst)
                })
                .cloned(),
            None => self
                .current
                .lock()
                .unwrap()
                .clone()
                .filter(|session| !session.closing.load(Ordering::SeqCst))
                .or_else(|| {
                    active
                        .values()
                        .find(|session| !session.closing.load(Ordering::SeqCst))
                        .cloned()
                }),
        };
        let view = View::new(
            panel,
            alias.map(str::to_string).or_else(|| {
                selected
                    .as_ref()
                    .map(|session| session.device.alias.clone())
            }),
            selected.as_ref().map(|session| session.id.clone()),
            now,
        );
        views.insert(view.id.clone(), view.clone());
        Ok(view)
    }

    pub fn view(self: &Arc<Self>, id: &str) -> Result<View, Failure> {
        self.views
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| Failure::new("VIEW_NOT_FOUND"))
    }

    /// Update a stored view in place and return the new copy.
    pub fn update_view<F: FnOnce(&mut View)>(
        self: &Arc<Self>,
        id: &str,
        change: F,
    ) -> Result<View, Failure> {
        let mut views = self.views.lock().unwrap();
        let view = views
            .get_mut(id)
            .ok_or_else(|| Failure::new("VIEW_NOT_FOUND"))?;
        change(view);
        Ok(view.clone())
    }

    pub fn authenticate(
        self: &Arc<Self>,
        id: &str,
        generation: u64,
        secret: &str,
    ) -> Result<View, Failure> {
        let view = self.view(id)?;
        if view.generation != generation || !common::equal(&view.secret, secret) {
            return Err(Failure::new("VIEW_UNAUTHORIZED"));
        }
        Ok(view)
    }

    pub fn view_exists(&self, id: &str) -> bool {
        self.views.lock().unwrap().contains_key(id)
    }

    /// Drop a view the caller could not finish creating.
    pub fn remove_view(&self, id: &str) {
        self.views.lock().unwrap().remove(id);
    }

    /// Snapshot of every live view, for panels that keep their own references.
    pub fn views_snapshot(&self) -> Vec<View> {
        self.views.lock().unwrap().values().cloned().collect()
    }

    pub fn describe(self: &Arc<Self>, view: &View) -> Map<String, Value> {
        describe(view, now_ms())
    }

    pub fn session(self: &Arc<Self>, id: &str) -> Result<Arc<Session>, Failure> {
        if self.replacements.lock().unwrap().contains_key(id) {
            return Err(Failure::new("SESSION_REPLACED"));
        }
        self.active
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| Failure::new("SESSION_NOT_FOUND"))
    }

    fn automation(self: &Arc<Self>, session: &Session) -> Value {
        let status = session.status_value();
        let desktop = status
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("desktop"))
            .and_then(Value::as_bool)
            == Some(true);
        automation(&AutomationSupport {
            sequence_supported: session.native.sequence_supported.load(Ordering::SeqCst),
            input_ack_supported: status
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("input_ack"))
                .and_then(Value::as_bool)
                == Some(true),
            desktop_supported: desktop,
            frame_bound_wait_supported: session
                .native
                .wait_after_frame_supported
                .load(Ordering::SeqCst),
        })
    }

    pub fn list_sessions(self: &Arc<Self>) -> Result<Value, Failure> {
        let ids: Vec<String> = self.active.lock().unwrap().keys().cloned().collect();
        let mut sessions = Vec::new();
        for id in ids {
            sessions.push(self.status(Some(&id), None)?);
        }
        Ok(json!({ "sessions": sessions }))
    }

    pub fn status(
        self: &Arc<Self>,
        session_id: Option<&str>,
        view_id: Option<&str>,
    ) -> Result<Value, Failure> {
        let view = match view_id {
            Some(id) => Some(self.view(id)?),
            None => None,
        };
        let id = session_id
            .map(str::to_string)
            .or_else(|| view.as_ref().and_then(|view| view.session.clone()));
        let Some(id) = id else {
            return Ok(match view {
                Some(view) => Value::Object(self.describe(&view)),
                None => Value::Object(Map::new()),
            });
        };
        let replacement = self.replacements.lock().unwrap().get(&id).cloned();
        if let Some(replacement) = replacement {
            let mut value = self.status(Some(&replacement), None)?;
            value["previous_session_id"] = json!(id);
            return Ok(value);
        }
        let session = self.session(&id)?;
        if session.recovering.load(Ordering::SeqCst) {
            let mut value = session.status_value();
            value["error"] = json!("");
            value["frame_age_ms"] = Value::Null;
            if let Some(view) = &view {
                for (key, item) in self.describe(view) {
                    value[key] = item;
                }
            }
            value["session_id"] = json!(session.id);
            value["device_alias"] = json!(session.device.alias);
            value["state"] = json!("reconnecting");
            value["control"] = json!(false);
            value["reconnect_enabled"] = json!(session.recovery_enabled.load(Ordering::SeqCst));
            value["recovery_attempt"] = json!(session.recovery_attempt.load(Ordering::SeqCst));
            value["next_step"] = json!("Authorized connection recovery is running. Wait with cacrremote_get_session. Use the returned session_id and a fresh screenshot after recovery. Query uncertain task outcomes without replaying input.");
            return Ok(value);
        }
        let value = if session.connecting.load(Ordering::SeqCst) {
            let mut value = match &view {
                Some(view) => Value::Object(self.describe(view)),
                None => json!({}),
            };
            value["session_id"] = json!(session.id);
            value["device_alias"] = json!(session.device.alias);
            value["state"] = json!("connecting");
            value["control"] = json!(false);
            value
        } else {
            let current = session.status_value();
            let terminal = matches!(
                current.get("state").and_then(Value::as_str),
                Some("closed" | "failed")
            );
            if !terminal {
                match session
                    .native
                    .request("status", json!({}), Duration::from_millis(5000))
                {
                    Ok(status) => session.set_status(status),
                    Err(error) if error.code == "SESSION_CLOSED" => session.merge_status(json!({
                        "state": "closed",
                        "control": false,
                        "error": "native_process_closed",
                    })),
                    Err(error) => return Err(error),
                }
            }
            let status = session.status_value();
            if matches!(
                status.get("state").and_then(Value::as_str),
                Some("closed" | "failed")
            ) {
                if self.start_recovery(&session) {
                    return self.status(session_id, view_id);
                }
                self.dispose(&session);
            }
            self.check_unlock(&session);
            let unlock = session.unlock.lock().unwrap().clone();
            let mut value = status;
            let state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            value["automation"] = self.automation(&session);
            value["session_id"] = json!(session.id);
            value["device_alias"] = json!(session.device.alias);
            value["reconnect_enabled"] = json!(session.recovery_enabled.load(Ordering::SeqCst));
            value["recovery_attempt"] = json!(session.recovery_attempt.load(Ordering::SeqCst));
            if let Some(previous) = session.recovered_from.lock().unwrap().clone() {
                value["recovered_from"] = json!(previous);
            }
            if let Some(view) = &view {
                for (key, item) in self.describe(view) {
                    value[key] = item;
                }
            }
            if let Some(request) = &unlock {
                value["unlock"] = unlock_status(request);
            }
            value["state"] = json!(state);
            if state == "ready" {
                value["next_step"] = json!("Reuse this session and its advertised automation capabilities. Prefer desktop_action for supported URL/app/UI operations; otherwise use action. Group fixed inputs into short sequences and use the returned observation for the next decision. Do not duplicate screenshots unless stale or insufficient. Respect human_paused and control; continue the pending task without chat confirmation.");
            } else if matches!(state.as_str(), "closed" | "failed" | "disconnected") {
                value["next_step"] = json!("The connection ended. Stop waiting and do not automatically reconnect or replay actions.");
            }
            if let Some(request) = &unlock {
                if unlock_pending(request) {
                    value["next_step"] = unlock_status(request)["next_step"].clone();
                }
            }
            value
        };
        Ok(value)
    }

    pub fn connect_saved(
        self: &Arc<Self>,
        name: &str,
        mode: &str,
        display: u32,
    ) -> Result<Value, Failure> {
        let device = self.store.device(name)?;
        let authorized = match device.authorization {
            Some(Authorization::Observe | Authorization::Control) => true,
            None => false,
        };
        if !authorized
            || (mode == "control" && device.authorization != Some(Authorization::Control))
        {
            return Err(Failure::new("AUTH_REQUIRED"));
        }
        let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let secret = self
            .store
            .secret(&device, false, &env, &KeyringCredentials)?;
        self.connect(device, secret, mode, display, None)
    }

    fn binary(self: &Arc<Self>) -> Result<std::path::PathBuf, Failure> {
        if let Some(binary) = self.binary.lock().unwrap().clone() {
            return Ok(binary);
        }
        let binary = native_binary(self.native_path.as_deref())?;
        *self.binary.lock().unwrap() = Some(binary.clone());
        Ok(binary)
    }

    fn video_options(self: &Arc<Self>) -> VideoOptions {
        match &self.video_options {
            Some(options) => options.clone(),
            None => self
                .store
                .config()
                .map(|config| config.video)
                .unwrap_or_default(),
        }
    }

    pub fn connect(
        self: &Arc<Self>,
        device: Device,
        credential: String,
        mode: &str,
        display: u32,
        view_id: Option<&str>,
    ) -> Result<Value, Failure> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(Failure::new("SESSION_CLOSED"));
        }
        let established = self
            .active
            .lock()
            .unwrap()
            .values()
            .filter(|session| {
                !session.connecting.load(Ordering::SeqCst)
                    && !session.closing.load(Ordering::SeqCst)
            })
            .count();
        if established + self.connecting.load(Ordering::SeqCst) >= MAX_SESSIONS {
            return Err(Failure::new("SESSION_LIMIT"));
        }
        self.connecting.fetch_add(1, Ordering::SeqCst);
        let outcome = self.connect_inner(device, credential, mode, display, view_id);
        self.connecting.fetch_sub(1, Ordering::SeqCst);
        outcome
    }

    fn connect_inner(
        self: &Arc<Self>,
        device: Device,
        credential: String,
        mode: &str,
        display: u32,
        view_id: Option<&str>,
    ) -> Result<Value, Failure> {
        let release = self.store.lock(&format!(
            "device:{}:{}:{}",
            device.server, device.port, device.device_id
        ))?;
        let mut created: Option<Arc<Session>> = None;
        let result = (|| -> Result<Value, Failure> {
            let binary = self.binary()?;
            let id = common::token();
            let logs = self.store.directory.join("logs").join(&id);
            std::fs::create_dir_all(&logs).map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))?;
            let native = Arc::new(NativeClient::spawn_with(
                &binary,
                &device.server,
                device.port,
                &logs.to_string_lossy(),
                self.video_options(),
            )?);
            let session = Arc::new(Session {
                id: id.clone(),
                device: device.clone(),
                native: Arc::clone(&native),
                status: Mutex::new(json!({})),
                release: Mutex::new(Some(release)),
                connecting: AtomicBool::new(true),
                mode: mode.to_string(),
                desired_control: AtomicBool::new(mode == "control"),
                audio_enabled: AtomicBool::new(false),
                recovery_enabled: AtomicBool::new(false),
                recovery_attempts: AtomicU32::new(3),
                recovery_attempt: AtomicU32::new(0),
                recovered_from: Mutex::new(None),
                closing: AtomicBool::new(false),
                recovering: AtomicBool::new(false),
                monitoring: AtomicBool::new(false),
                display_batch: AtomicBool::new(false),
                unlock: Mutex::new(None),
                unlocks: Mutex::new(HashMap::new()),
            });
            created = Some(Arc::clone(&session));
            self.active
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::clone(&session));
            *self.current.lock().unwrap() = Some(Arc::clone(&session));
            if let Some(view_id) = view_id {
                let _ = self.update_view(view_id, |view| {
                    view.session = Some(id.clone());
                    view.alias = Some(device.alias.clone());
                    view.disconnected = false;
                    view.connection_error = None;
                });
            }
            let initial = native.connect(&device.device_id, credential, mode, display)?;
            session.set_status(initial);
            let deadline = Instant::now() + Duration::from_secs(35);
            while Instant::now() < deadline {
                let status = native.request("status", json!({}), Duration::from_millis(5000))?;
                session.set_status(status.clone());
                let ready = status.get("state").and_then(Value::as_str) == Some("ready")
                    && status
                        .get("frame_age_ms")
                        .and_then(Value::as_f64)
                        .is_some_and(|age| age <= 2000.0);
                if ready {
                    session.connecting.store(false, Ordering::SeqCst);
                    let mut value = status;
                    value["automation"] = self.automation(&session);
                    value["session_id"] = json!(session.id);
                    value["device_alias"] = json!(device.alias);
                    return Ok(value);
                }
                if matches!(
                    status.get("state").and_then(Value::as_str),
                    Some("failed" | "closed" | "disconnected")
                ) {
                    let reason = string_field(&status, "error").unwrap_or_default();
                    let code = connection_error(&reason);
                    return Err(Failure {
                        code: code.unwrap_or("CONNECTION_FAILED").to_string(),
                        side_effect: false,
                        retryable: false,
                        reason: if code.is_some() { Some(reason) } else { None },
                    });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(Failure::new("CONNECTION_TIMEOUT"))
        })();
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                if let Some(session) = created {
                    self.dispose(&session);
                    self.active.lock().unwrap().remove(&session.id);
                    let mut current = self.current.lock().unwrap();
                    if current
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &session))
                    {
                        *current = self
                            .active
                            .lock()
                            .unwrap()
                            .values()
                            .find(|session| !session.closing.load(Ordering::SeqCst))
                            .cloned();
                    }
                }
                if let Some(view_id) = view_id {
                    let _ = self.update_view(view_id, |view| {
                        view.session = None;
                        if !view.disconnected {
                            view.connection_error = Some(error_of(&error));
                        }
                    });
                }
                Err(error)
            }
        }
    }

    fn dispose(self: &Arc<Self>, session: &Session) {
        self.cancel_unlock(session, "CANCELLED");
        session.closing.store(true, Ordering::SeqCst);
        session.native.close();
        session.release.lock().unwrap().take();
    }

    pub fn disconnect(self: &Arc<Self>, id: &str) -> Result<Value, Failure> {
        let id = self
            .replacements
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string());
        let session = self.session(&id)?;
        session.recovery_enabled.store(false, Ordering::SeqCst);
        let mut views = self.views.lock().unwrap();
        for view in views.values_mut() {
            if view.session.as_deref() == Some(&id) {
                view.session = None;
                view.disconnected = true;
                view.connection_error = None;
            }
        }
        drop(views);
        self.dispose(&session);
        self.active.lock().unwrap().remove(&session.id);
        let mut current = self.current.lock().unwrap();
        if current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &session))
        {
            *current = self
                .active
                .lock()
                .unwrap()
                .values()
                .find(|other| !other.closing.load(Ordering::SeqCst))
                .cloned();
        }
        Ok(json!({"session_id": id, "state": "closed"}))
    }

    fn session_arg(p: &Value) -> Result<String, Failure> {
        p.get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Failure::new("SESSION_NOT_FOUND"))
    }

    fn args(p: &Value, drop: &[&str]) -> Map<String, Value> {
        let mut map = p.as_object().cloned().unwrap_or_default();
        for key in drop {
            map.remove(*key);
        }
        map
    }

    pub fn connect_ui(self: &Arc<Self>, view: &View, args: &Value) -> Result<Value, Failure> {
        let p = crate::schema::ui_connect(args)?;
        let alias_given = p.get("device_alias").is_some();
        let id_given = p.get("device_id").is_some();
        if alias_given == id_given {
            return Err(Failure::new("SELECT_ONE_DEVICE"));
        }
        let config = self.store.config()?;
        let device = if let Some(alias) = p.get("device_alias").and_then(Value::as_str) {
            self.store.device(alias)?
        } else {
            let device_id = p
                .get("device_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Device {
                alias: p
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&device_id)
                    .to_string(),
                device_id,
                server: p
                    .get("server")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or(config.server),
                port: p
                    .get("port")
                    .and_then(Value::as_u64)
                    .unwrap_or(config.port as u64) as u16,
                authorization: None,
                credential: None,
                environment_variable: None,
                unlock_credential: None,
                unlock_environment_variable: None,
            }
        };
        if alias_given
            && (p.get("server").is_some() || p.get("port").is_some() || p.get("label").is_some())
        {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        let save_device = p.get("save_device").and_then(Value::as_bool) == Some(true);
        let remember = p.get("remember_password").and_then(Value::as_bool) == Some(true);
        let unlock_secret = p.get("unlock_password").and_then(Value::as_str);
        let remember_unlock =
            p.get("remember_unlock_password").and_then(Value::as_bool) == Some(true);
        let persistent = p.get("persistent_authorization").and_then(Value::as_bool) == Some(true);
        if (remember || remember_unlock || persistent) && !save_device {
            return Err(Failure::new("SAVE_DEVICE_REQUIRED"));
        }
        if remember_unlock && unlock_secret.is_none() {
            return Err(Failure::new("UNLOCK_CREDENTIAL_REQUIRED"));
        }
        if unlock_secret.is_some() && !remember_unlock {
            return Err(Failure::new("SAVE_UNLOCK_REQUIRED"));
        }
        let mode = p
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("observe")
            .to_string();
        let display = p.get("display_index").and_then(Value::as_u64).unwrap_or(0) as u32;
        let mut password = match p.get("password").and_then(Value::as_str) {
            Some(value) => value.to_string(),
            None => {
                let environment: std::collections::BTreeMap<String, String> =
                    std::env::vars().collect();
                self.store
                    .secret(&device, false, &environment, &KeyringCredentials)?
            }
        };
        // Persist only after successful authentication.
        let mut result = self.connect(
            device.clone(),
            password.clone(),
            &mode,
            display,
            Some(&view.id),
        )?;
        if save_device {
            let mut saved = device;
            saved.authorization = if persistent {
                Some(if mode == "control" {
                    Authorization::Control
                } else {
                    Authorization::Observe
                })
            } else {
                None
            };
            saved.unlock_credential = None;
            saved.unlock_environment_variable = None;
            let stored = self.store.save(
                saved,
                if remember {
                    Some(password.as_str())
                } else {
                    None
                },
                unlock_secret,
                crate::store::Update::Device,
                &KeyringCredentials,
            );
            if let Err(error) = stored {
                result["persistence_error"] = json!(error.code);
            }
        }
        password.clear();
        Ok(result)
    }

    pub fn wait_for_connection(
        self: &Arc<Self>,
        view_id: &str,
        wait_ms: u64,
    ) -> Result<Value, Failure> {
        let deadline = now_ms() + wait_ms;
        let timed_out = |result: &Value| {
            let mut value = result.clone();
            value["wait_timed_out"] = json!(true);
            value["next_step"] = json!("Still waiting for the user to connect in the panel. Call cacrremote_get_session again with the same view_id and wait_ms: 25000 while the remote task is pending. Do not ask the user to type a connection confirmation.");
            value
        };
        loop {
            if self.closing.load(Ordering::SeqCst) {
                return Err(Failure::new("CANCELLED"));
            }
            let view = self.view(view_id)?;
            self.update_view(view_id, |view| view.last_seen = now_ms())?;
            let result = self.status(None, Some(view_id))?;
            if wait_ms == 0
                || view.panel == ViewPanel::Off
                || matches!(
                    result.get("state").and_then(Value::as_str),
                    Some("ready" | "closed" | "failed" | "disconnected")
                )
            {
                return Ok(result);
            }
            let remaining = deadline.saturating_sub(now_ms());
            if remaining == 0 {
                return Ok(timed_out(&result));
            }
            std::thread::sleep(Duration::from_millis(remaining.min(250)));
        }
    }

    /// One browser/terminal panel action (`apps/mcp/src/ui-actions.ts`).
    pub fn ui_action(
        self: &Arc<Self>,
        view: &View,
        name: &str,
        args: &Value,
    ) -> Result<Value, Failure> {
        let invalid = || Failure::new("INVALID_ARGUMENT");
        let fields = args.as_object().cloned().unwrap_or_default();
        let allowed = |keys: &[&str]| -> Result<(), Failure> {
            if fields.keys().any(|key| !keys.contains(&key.as_str())) {
                return Err(invalid());
            }
            Ok(())
        };
        let p = match name {
            "ready" | "devices" | "status" | "video_open" => {
                allowed(&[])?;
                json!({})
            }
            "preview" => {
                allowed(&["generation", "after_frame_id"])?;
                let mut out = Map::new();
                for key in ["generation", "after_frame_id"] {
                    match fields.get(key) {
                        None | Some(Value::Null) => {}
                        Some(value) => match value.as_u64() {
                            Some(value) => {
                                out.insert(key.into(), json!(value));
                            }
                            None => return Err(invalid()),
                        },
                    }
                }
                Value::Object(out)
            }
            "connect" => json!({}),
            "input" => crate::schema::viewer_input(args)?,
            "audio" => {
                allowed(&["enabled"])?;
                let enabled = fields.get("enabled").and_then(Value::as_bool);
                json!({"enabled": enabled.ok_or_else(invalid)?})
            }
            "recovery" => {
                allowed(&["enabled", "max_attempts"])?;
                let enabled = fields.get("enabled").and_then(Value::as_bool);
                let attempts = match fields.get("max_attempts") {
                    None | Some(Value::Null) => 3,
                    Some(value) => value
                        .as_u64()
                        .filter(|value| (1..=5).contains(value))
                        .ok_or_else(invalid)?,
                };
                json!({"enabled": enabled.ok_or_else(invalid)?, "max_attempts": attempts})
            }
            "unlock" => {
                allowed(&["request_id", "password", "remember_password", "cancel"])?;
                let request_id = fields
                    .get("request_id")
                    .and_then(Value::as_str)
                    .filter(|value| crate::schema::id(value))
                    .ok_or_else(invalid)?;
                let mut out = json!({
                    "request_id": request_id,
                    "remember_password": fields
                        .get("remember_password")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    "cancel": fields
                        .get("cancel")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
                if let Some(value) = fields.get("password").filter(|value| !value.is_null()) {
                    let value = value.as_str().ok_or_else(invalid)?;
                    if !common::is_unlock_password(value) {
                        return Err(invalid());
                    }
                    out["password"] = json!(value);
                }
                out
            }
            "control" => {
                allowed(&["operation"])?;
                let operation = fields
                    .get("operation")
                    .and_then(Value::as_str)
                    .filter(|value| {
                        matches!(*value, "pause" | "resume" | "disconnect" | "take_over")
                    })
                    .ok_or_else(invalid)?;
                json!({"operation": operation})
            }
            _ => return Err(Failure::new("UNKNOWN_ACTION")),
        };
        self.update_view(&view.id, |view| view.last_seen = now_ms())?;
        match name {
            "ready" => {
                self.update_view(&view.id, |view| view.ready = true)?;
                Ok(Value::Object(self.describe(&self.view(&view.id)?)))
            }
            "devices" => {
                let config = self.store.config()?;
                Ok(json!({
                    "devices": self.store.list()?,
                    "defaults": {"server": config.server, "port": config.port},
                }))
            }
            "status" => self.status(None, Some(&view.id)),
            "preview" => self.preview(view, &p),
            "connect" => self.connect_ui(view, args),
            "audio" => {
                let session_id = view
                    .session
                    .clone()
                    .ok_or_else(|| Failure::new("NOT_READY"))?;
                self.audio(
                    &json!({"session_id": session_id, "enabled": p["enabled"]}),
                    false,
                )
            }
            "input" => self.viewer_input(view, &p),
            "control" => self.viewer_control(
                view,
                p.get("operation").and_then(Value::as_str).unwrap_or(""),
            ),
            "unlock" => {
                if p["cancel"].as_bool() != Some(true) && p.get("password").is_none() {
                    return Err(Failure::new("UNLOCK_CREDENTIAL_REQUIRED"));
                }
                self.unlock_ui(view, &p)
            }
            "recovery" => {
                let session_id = view
                    .session
                    .clone()
                    .ok_or_else(|| Failure::new("NOT_READY"))?;
                self.set_recovery(
                    &session_id,
                    p["enabled"].as_bool() == Some(true),
                    p["max_attempts"].as_u64().unwrap_or(3) as u32,
                )
            }
            _ => Err(Failure::new("UNKNOWN_ACTION")),
        }
    }

    pub fn set_recovery(
        self: &Arc<Self>,
        session_id: &str,
        enabled: bool,
        attempts: u32,
    ) -> Result<Value, Failure> {
        let session = self.session(session_id)?;
        if enabled {
            if session.closing.load(Ordering::SeqCst) {
                return Err(Failure::new("SESSION_CLOSED"));
            }
            let device = self.store.device(&session.device.alias)?;
            if device.device_id != session.device.device_id
                || device.server != session.device.server
                || device.port != session.device.port
            {
                return Err(Failure::new("DEVICE_ALIAS_CONFLICT"));
            }
            let authorized = matches!(
                device.authorization,
                Some(Authorization::Observe | Authorization::Control)
            );
            if !authorized
                || (session.mode == "control"
                    && device.authorization != Some(Authorization::Control))
            {
                return Err(Failure::new("AUTH_REQUIRED"));
            }
            let environment: std::collections::BTreeMap<String, String> =
                std::env::vars().collect();
            self.store
                .secret(&device, false, &environment, &KeyringCredentials)?;
            if session.closing.load(Ordering::SeqCst)
                || self
                    .active
                    .lock()
                    .unwrap()
                    .get(&session.id)
                    .map(|current| Arc::ptr_eq(current, &session))
                    != Some(true)
            {
                return Err(Failure::new("SESSION_CLOSED"));
            }
        }
        session.recovery_enabled.store(enabled, Ordering::SeqCst);
        session.recovery_attempts.store(attempts, Ordering::SeqCst);
        if enabled {
            self.monitor(&session);
        }
        Ok(json!({
            "session_id": session.id,
            "reconnect_enabled": enabled,
            "max_attempts": attempts,
        }))
    }

    pub fn wait_for_session(
        self: &Arc<Self>,
        session_id: &str,
        wait_ms: u64,
    ) -> Result<Value, Failure> {
        let deadline = now_ms() + wait_ms;
        loop {
            let result = self.status(Some(session_id), None)?;
            if !matches!(
                result.get("state").and_then(Value::as_str),
                Some("connecting" | "reconnecting")
            ) {
                return Ok(result);
            }
            if now_ms() >= deadline {
                let mut result = result;
                result["wait_timed_out"] = json!(true);
                return Ok(result);
            }
            std::thread::sleep(Duration::from_millis((deadline - now_ms()).min(200)));
        }
    }

    fn start_recovery(self: &Arc<Self>, session: &Arc<Session>) -> bool {
        let status = session.status_value();
        let recoverable = matches!(
            status.get("error").and_then(Value::as_str),
            Some(
                "connection_lost"
                    | "signaling_disconnected"
                    | "server_restarting"
                    | "native_process_closed"
                    | "native_process_unresponsive"
            )
        );
        if !session.recovery_enabled.load(Ordering::SeqCst)
            || session.closing.load(Ordering::SeqCst)
            || self.closing.load(Ordering::SeqCst)
            || status.get("human_paused").and_then(Value::as_bool) == Some(true)
            || !recoverable
        {
            return false;
        }
        if session.recovering.swap(true, Ordering::SeqCst) {
            return true;
        }
        let sessions = Arc::clone(self);
        let session = Arc::clone(session);
        std::thread::spawn(move || {
            sessions.recover(&session);
            session.recovering.store(false, Ordering::SeqCst);
        });
        true
    }

    fn monitor(self: &Arc<Self>, session: &Arc<Session>) {
        if !session.recovery_enabled.load(Ordering::SeqCst)
            || session.closing.load(Ordering::SeqCst)
            || session.monitoring.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let sessions = Arc::clone(self);
        let session = Arc::clone(session);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if !session.recovery_enabled.load(Ordering::SeqCst)
                    || session.closing.load(Ordering::SeqCst)
                    || sessions.closing.load(Ordering::SeqCst)
                {
                    break;
                }
                if session.recovering.load(Ordering::SeqCst)
                    || session.connecting.load(Ordering::SeqCst)
                {
                    continue;
                }
                let current = sessions
                    .active
                    .lock()
                    .unwrap()
                    .get(&session.id)
                    .map(|current| Arc::ptr_eq(current, &session))
                    == Some(true);
                if !current {
                    break;
                }
                if let Err(error) = sessions.status(Some(&session.id), None) {
                    if error.code == "NATIVE_TIMEOUT" {
                        session.merge_status(json!({
                            "state": "failed",
                            "error": "native_process_unresponsive",
                        }));
                        sessions.start_recovery(&session);
                        break;
                    }
                }
            }
            session.monitoring.store(false, Ordering::SeqCst);
        });
    }

    fn recover(self: &Arc<Self>, session: &Arc<Session>) {
        let views: Vec<View> = self
            .views
            .lock()
            .unwrap()
            .values()
            .filter(|view| view.session.as_deref() == Some(&session.id))
            .cloned()
            .collect();
        let old_status = session.status_value();
        let display = old_status
            .get("display")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        self.dispose(session);
        let deadline = now_ms() + 60000;
        let attempts = session.recovery_attempts.load(Ordering::SeqCst);
        for attempt in 1..=attempts {
            if now_ms() >= deadline {
                break;
            }
            session.recovery_attempt.store(attempt, Ordering::SeqCst);
            let step = (|| -> Result<Arc<Session>, Failure> {
                let backoff = 500u64
                    .saturating_mul(3u64.saturating_pow(attempt - 1))
                    .min(5000);
                std::thread::sleep(Duration::from_millis(
                    backoff.min(deadline.saturating_sub(now_ms())),
                ));
                if !session.recovery_enabled.load(Ordering::SeqCst)
                    || self.closing.load(Ordering::SeqCst)
                {
                    return Err(Failure::new("CANCELLED"));
                }
                let device = self.store.device(&session.device.alias)?;
                if device.device_id != session.device.device_id
                    || device.server != session.device.server
                    || device.port != session.device.port
                {
                    return Err(Failure::new("DEVICE_ALIAS_CONFLICT"));
                }
                let result = self.connect_saved(&session.device.alias, &session.mode, display)?;
                let next = self.session(
                    result
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )?;
                if self.closing.load(Ordering::SeqCst)
                    || !session.recovery_enabled.load(Ordering::SeqCst)
                {
                    let _ = self.disconnect(&next.id);
                    return Err(Failure::new("CANCELLED"));
                }
                let desired_control = session.desired_control.load(Ordering::SeqCst);
                if !desired_control {
                    let _ = next.native.request(
                        "control",
                        json!({"enabled": false}),
                        Duration::from_secs(5),
                    );
                }
                next.desired_control
                    .store(desired_control, Ordering::SeqCst);
                let previous = session.status_value();
                let next_status = next.status_value();
                if next_status
                    .get("preview_supported")
                    .and_then(Value::as_bool)
                    == Some(true)
                    && previous.get("preview_supported").and_then(Value::as_bool) == Some(true)
                {
                    let mut settings = json!({
                        "fps": previous.get("preview_fps").cloned().unwrap_or(Value::Null),
                        "quality": previous.get("preview_quality").cloned().unwrap_or(Value::Null),
                    });
                    if next_status
                        .get("preview_resolution_supported")
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        settings["width"] = previous
                            .get("preview_width")
                            .cloned()
                            .unwrap_or(Value::Null);
                        settings["height"] = previous
                            .get("preview_height")
                            .cloned()
                            .unwrap_or(Value::Null);
                    }
                    if next_status
                        .get("preview_bitrate_supported")
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        settings["max_bitrate_bps"] = previous
                            .get("preview_bitrate_bps")
                            .cloned()
                            .unwrap_or(Value::Null);
                    }
                    let _ = next
                        .native
                        .request("video_settings", settings, Duration::from_secs(5));
                }
                if session.audio_enabled.load(Ordering::SeqCst) {
                    let _ = next.native.request(
                        "audio",
                        json!({"enabled": true}),
                        Duration::from_secs(5),
                    );
                    next.audio_enabled.store(true, Ordering::SeqCst);
                }
                next.recovery_enabled.store(true, Ordering::SeqCst);
                next.recovery_attempts.store(attempts, Ordering::SeqCst);
                next.recovery_attempt.store(attempt, Ordering::SeqCst);
                *next.recovered_from.lock().unwrap() = Some(session.id.clone());
                {
                    let mut current = self.views.lock().unwrap();
                    for view in views.iter() {
                        if let Some(entry) = current.get_mut(&view.id) {
                            if entry.session.as_deref() == Some(&session.id) {
                                entry.session = Some(next.id.clone());
                                entry.disconnected = false;
                                entry.connection_error = None;
                            }
                        }
                    }
                }
                {
                    let mut replacements = self.replacements.lock().unwrap();
                    for value in replacements.values_mut() {
                        if *value == session.id {
                            *value = next.id.clone();
                        }
                    }
                    if replacements.len() >= 128 {
                        if let Some(key) = replacements.keys().next().cloned() {
                            replacements.remove(&key);
                        }
                    }
                    replacements.insert(session.id.clone(), next.id.clone());
                }
                self.active.lock().unwrap().remove(&session.id);
                self.monitor(&next);
                Ok(next)
            })();
            match step {
                Ok(_) => return,
                Err(error) => {
                    session.merge_status(json!({
                        "state": "failed",
                        "control": false,
                        "recovery_error": common::failure(&error),
                    }));
                    let stop = self.closing.load(Ordering::SeqCst)
                        || !session.recovery_enabled.load(Ordering::SeqCst)
                        || [
                            "AUTH_REQUIRED",
                            "AUTH_FAILED",
                            "DEVICE_ALIAS_CONFLICT",
                            "CANCELLED",
                        ]
                        .contains(&error.code.as_str())
                        || error.reason.as_deref() == Some("tls_certificate_error");
                    if stop {
                        break;
                    }
                }
            }
        }
        session.recovery_enabled.store(false, Ordering::SeqCst);
        session.merge_status(json!({
            "state": "failed",
            "control": false,
            "recovery_exhausted": true,
        }));
    }

    fn check_unlock(self: &Arc<Self>, session: &Session) {
        let current = session.unlock.lock().unwrap().clone();
        let Some(request) = current else { return };
        if !unlock_pending(&request) {
            return;
        }
        let status = session.status_value();
        let geometry_changed = request.generation.is_some_and(|generation| {
            status.get("generation").and_then(Value::as_u64) != Some(generation)
                || status.get("geometry_epoch").and_then(Value::as_u64) != request.geometry
        });
        let denied = session.closing.load(Ordering::SeqCst)
            || status.get("control").and_then(Value::as_bool) != Some(true)
            || status.get("human_paused").and_then(Value::as_bool) == Some(true)
            || geometry_changed;
        if now_ms() > request.expires {
            self.cancel_unlock(session, "UNLOCK_EXPIRED");
        } else if denied {
            self.cancel_unlock(session, "CONTROL_DENIED");
        }
    }

    fn cancel_unlock(self: &Arc<Self>, session: &Session, code: &str) {
        let mut guard = session.unlock.lock().unwrap();
        let Some(request) = guard.as_mut() else {
            return;
        };
        if !unlock_pending(request) {
            return;
        }
        let side_effect = matches!(
            request.state,
            Some(UnlockState::Submitting | UnlockState::Verifying)
        );
        request.error = Some(common::failure(&Failure {
            code: code.to_string(),
            side_effect,
            retryable: false,
            reason: None,
        }));
        request.state = Some(UnlockState::Cancelled);
    }

    fn update_unlock<F: FnOnce(&mut UnlockRequest)>(
        self: &Arc<Self>,
        session: &Session,
        id: &str,
        change: F,
    ) {
        let updated = {
            let mut guard = session.unlock.lock().unwrap();
            match guard.as_mut() {
                Some(request) if request.id == id => {
                    change(request);
                    Some(request.clone())
                }
                _ => None,
            }
        };
        if let Some(request) = updated {
            session
                .unlocks
                .lock()
                .unwrap()
                .insert(id.to_string(), request);
        }
    }

    fn fail_unlock(self: &Arc<Self>, session: &Session, id: &str, error: &Failure) {
        self.update_unlock(session, id, |request| {
            if request.state == Some(UnlockState::Cancelled) {
                return;
            }
            let mut value = common::failure(error);
            if request
                .result
                .as_ref()
                .and_then(|result| result.get("status"))
                .and_then(Value::as_str)
                == Some("submitted")
            {
                value["side_effect_possible"] = json!(true);
            }
            request.state = Some(UnlockState::Failed);
            request.error = Some(value);
        });
    }

    pub fn screenshot(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        let args = Self::args(p, &["session_id"]);
        if args.contains_key("after_frame_id") && !args.contains_key("generation") {
            return Err(Failure::new("GENERATION_REQUIRED"));
        }
        let timeout = p.get("timeout_ms").and_then(Value::as_u64).unwrap_or(2000) + 3000;
        let result = session.native.request(
            "screenshot",
            Value::Object(args),
            Duration::from_millis(timeout),
        )?;
        Ok(public_observation(&session.id, result))
    }

    pub fn action(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        self.check_unlock(&session);
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        let mut args = Self::args(p, &["session_id", "observe_after", "wait"]);
        let observe_after = p
            .get("observe_after")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let wait = p.get("wait").cloned().filter(|value| !value.is_null());
        let action_type = args
            .get("action")
            .and_then(|action| action.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if action_type == "sequence" && !session.native.sequence_supported.load(Ordering::SeqCst) {
            return Err(Failure::new("NATIVE_SEQUENCE_UNSUPPORTED"));
        }
        let desktop = session
            .status_value()
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("desktop"))
            .and_then(Value::as_bool)
            == Some(true);
        if wait
            .as_ref()
            .and_then(|wait| wait.get("condition"))
            .and_then(Value::as_str)
            == Some("ui")
            && !desktop
        {
            return Err(Failure::new("UI_AUTOMATION_UNSUPPORTED"));
        }
        let observation = args
            .get("observation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let native = native_observation(&session.id, &observation)?;
        args.insert("observation_id".into(), json!(native));
        // Reject cross-session wait references before sending any input.
        let wait_observation = match wait
            .as_ref()
            .and_then(|wait| wait.get("observation_id"))
            .and_then(Value::as_str)
        {
            Some(id) => native_observation(&session.id, id)?,
            None => native.clone(),
        };
        let duration = args
            .get("action")
            .and_then(|action| action.get("duration_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let timeout = if action_type == "sequence" {
            30000
        } else {
            duration + 5000
        };
        let started = Instant::now();
        let mut result = session.native.request(
            "action",
            Value::Object(args),
            Duration::from_millis(timeout),
        )?;
        let input_ms = started.elapsed().as_millis() as u64;
        if observe_after && result.get("status").and_then(Value::as_str) == Some("submitted") {
            let condition = match &wait {
                Some(wait) => Some(wait.clone()),
                None if matches!(
                    action_type.as_str(),
                    "move" | "key_down" | "key_up" | "mouse_down" | "mouse_up"
                ) =>
                {
                    None
                }
                None => Some(json!({"condition": "changed", "timeout_ms": 1000})),
            };
            let waited = (|| -> Result<Value, Failure> {
                let Some(condition) = condition else {
                    return Ok(Value::Null);
                };
                if condition.get("condition").and_then(Value::as_str) == Some("ui") {
                    let mut query = condition.as_object().cloned().unwrap_or_default();
                    query.remove("condition");
                    query.insert("session_id".into(), json!(session.id));
                    query.insert("condition".into(), json!("present"));
                    return self.wait_ui(&Value::Object(query));
                }
                let mut request = json!({
                    "observation_id": wait_observation,
                    "condition": condition.get("condition").cloned().unwrap_or(Value::Null),
                    "stable_ms": condition.get("stable_ms").and_then(Value::as_u64).unwrap_or(200),
                    "timeout_ms": condition.get("timeout_ms").and_then(Value::as_u64).unwrap_or(1000),
                });
                let wait_after_frame = session
                    .native
                    .wait_after_frame_supported
                    .load(Ordering::SeqCst);
                if wait_after_frame {
                    request["after_frame_id"] =
                        result.get("after_frame_id").cloned().unwrap_or(Value::Null);
                }
                let timeout = condition
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(1000)
                    + 3000;
                let mut waited = session.native.request(
                    "wait_frame",
                    request,
                    Duration::from_millis(timeout),
                )?;
                waited["frame_bound"] = json!(wait_after_frame);
                Ok(waited)
            })();
            match waited {
                Ok(Value::Null) => {}
                Ok(value) => result["wait"] = value,
                Err(error) => {
                    result["wait"] = json!({"matched": false, "error": common::failure(&error)})
                }
            }
            let mut shot = json!({"session_id": session.id, "timeout_ms": 2000});
            if let Some(generation) = result.get("generation").and_then(Value::as_u64) {
                shot["generation"] = json!(generation);
            }
            if let Some(frame) = result.get("after_frame_id").and_then(Value::as_u64) {
                let matched = result
                    .get("wait")
                    .and_then(|wait| wait.get("matched"))
                    .and_then(Value::as_bool)
                    == Some(true);
                let frame = match result
                    .get("wait")
                    .and_then(|wait| wait.get("frame_id"))
                    .and_then(Value::as_u64)
                {
                    Some(id) if matched => frame.max(id.saturating_sub(1)),
                    _ => frame,
                };
                shot["after_frame_id"] = json!(frame);
            }
            match self.screenshot(&shot) {
                Ok(observation) => result["observation"] = observation,
                Err(error) => result["observation_error"] = json!(error.code),
            }
        }
        let total = started.elapsed().as_millis() as u64;
        let mut timing = result
            .get("timing_ms")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        timing.insert("input_round_trip".into(), json!(input_ms));
        timing.insert("observation".into(), json!(total.saturating_sub(input_ms)));
        timing.insert("total".into(), json!(total));
        result["timing_ms"] = Value::Object(timing);
        Ok(result)
    }

    pub fn wait_for(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        let mut args = Self::args(p, &["session_id"]);
        let observation = args
            .get("observation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        args.insert(
            "observation_id".into(),
            json!(native_observation(&session.id, &observation)?),
        );
        let timeout = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(5000);
        let mut result = session.native.request(
            "wait_frame",
            Value::Object(args),
            Duration::from_millis(timeout + 3000),
        )?;
        if result.get("matched").and_then(Value::as_bool) == Some(true) {
            result["observation"] = self.screenshot(&json!({"session_id": session.id}))?;
        }
        Ok(result)
    }

    pub fn capture_displays(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        let status = self.status(Some(&session.id), None)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        let held = |key: &str| {
            status
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        };
        if held("held_key_codes") || held("held_mouse_flags") {
            return Err(Failure::new("INPUT_HELD"));
        }
        let displays: Vec<Value> = status
            .get("displays")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let indices: Vec<u64> = match p.get("display_indices").and_then(Value::as_array) {
            Some(list) => list.iter().filter_map(Value::as_u64).collect(),
            None => displays
                .iter()
                .filter_map(|display| display.get("index").and_then(Value::as_u64))
                .collect(),
        };
        if indices.is_empty() || indices.len() > 8 {
            return Err(Failure::new("DISPLAY_LIMIT"));
        }
        if indices.iter().any(|index| {
            !displays
                .iter()
                .any(|display| display.get("index").and_then(Value::as_u64) == Some(*index))
        }) {
            return Err(Failure::new("DISPLAY_UNAVAILABLE"));
        }
        let current_display = status.get("display").and_then(Value::as_u64).unwrap_or(0);
        if !matches!(
            status.get("state").and_then(Value::as_str),
            Some("ready" | "waiting_frame")
        ) {
            return Err(Failure::new("NOT_READY"));
        }
        let native = Arc::clone(&session.native);
        session.display_batch.store(true, Ordering::SeqCst);
        let mut observations = Vec::new();
        let mut error: Option<Failure> = None;
        for index in &indices {
            let step = (|| -> Result<Value, Failure> {
                native.request("display", json!({"index": index}), Duration::from_secs(5))?;
                let observation = native.request(
                    "screenshot",
                    json!({"max_edge": p.get("max_edge").and_then(Value::as_u64).unwrap_or(1024)}),
                    Duration::from_secs(5),
                )?;
                Ok(public_observation(&session.id, observation))
            })();
            match step {
                Ok(mut observation) => {
                    observation["actionable"] = json!(false);
                    observations.push(observation);
                }
                Err(failure) => {
                    error = Some(failure);
                    break;
                }
            }
        }
        let restore = (|| -> Result<(), Failure> {
            native.request(
                "display",
                json!({"index": current_display}),
                Duration::from_secs(5),
            )?;
            native.request(
                "screenshot",
                json!({"max_edge": 64}),
                Duration::from_secs(5),
            )?;
            Ok(())
        })();
        session.display_batch.store(false, Ordering::SeqCst);
        if error.is_none() {
            error = restore.err();
        }
        if let Some(error) = error {
            return Err(error);
        }
        let created = now_ms();
        let capture_id = common::token();
        let displays = observations
            .iter()
            .map(|observation| observation.get("metadata").cloned().unwrap_or(Value::Null))
            .collect();
        let mut captures = self.captures.lock().unwrap();
        captures.retain(|_, capture| created.saturating_sub(capture.created) <= 30000);
        if captures.len() >= 32 {
            if let Some(key) = captures.keys().next().cloned() {
                captures.remove(&key);
            }
        }
        captures.insert(
            capture_id.clone(),
            Capture {
                session: session.id.clone(),
                native,
                created,
                displays,
            },
        );
        Ok(json!({
            "session_id": session.id,
            "capture_id": capture_id,
            "observations": observations,
            "restored_display": current_display,
        }))
    }

    pub fn drag_across(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        let operation = p
            .get("operation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let arguments = serde_json::to_string(&json!({
            "capture_id": p.get("capture_id").cloned().unwrap_or(Value::Null),
            "path": p.get("path").cloned().unwrap_or(Value::Null),
            "button": p.get("button").cloned().unwrap_or_else(|| json!("left")),
            "duration_ms": p.get("duration_ms").and_then(Value::as_u64).unwrap_or(500),
        }))
        .unwrap_or_default();
        let key = format!("{}:{}", session.id, operation);
        if let Some(previous) = self.drags.lock().unwrap().get(&key) {
            if previous.arguments != arguments {
                return Err(Failure::new("OPERATION_ID_CONFLICT"));
            }
            return Ok(previous.result.clone());
        }
        let capture_id = p
            .get("capture_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let capture = self
            .captures
            .lock()
            .unwrap()
            .get(&capture_id)
            .cloned()
            .filter(|capture| {
                capture.session == session.id
                    && Arc::ptr_eq(&capture.native, &session.native)
                    && now_ms().saturating_sub(capture.created) <= 30000
            })
            .ok_or_else(|| Failure::new("STALE_OBSERVATION"))?;
        let path: Vec<Value> = p
            .get("path")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for point in &path {
            let index = point.get("display_index").and_then(Value::as_u64);
            let source = capture
                .displays
                .iter()
                .find(|display| display.get("display_index").and_then(Value::as_u64) == index)
                .ok_or_else(|| Failure::new("INVALID_COORDINATE"))?;
            let size = |key: &str| source.get("image_size").and_then(|image| image.get(key));
            let x = point.get("x").and_then(Value::as_f64).unwrap_or(-1.0);
            let y = point.get("y").and_then(Value::as_f64).unwrap_or(-1.0);
            let width = size("width").and_then(Value::as_f64).unwrap_or(0.0);
            let height = size("height").and_then(Value::as_f64).unwrap_or(0.0);
            if x < 0.0 || y < 0.0 || x >= width || y >= height {
                return Err(Failure::new("INVALID_COORDINATE"));
            }
        }
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        if path.is_empty() {
            return Err(Failure::new("INVALID_COORDINATE"));
        }
        session.display_batch.store(true, Ordering::SeqCst);
        let native = Arc::clone(&session.native);
        let duration = p.get("duration_ms").and_then(Value::as_u64).unwrap_or(500);
        let button = p.get("button").cloned().unwrap_or_else(|| json!("left"));
        let placeholder = json!({"operation_id": operation, "status": "in_progress"});
        {
            let mut drags = self.drags.lock().unwrap();
            if drags.len() >= 128 {
                if let Some(key) = drags.keys().next().cloned() {
                    drags.remove(&key);
                }
            }
            drags.insert(
                key.clone(),
                DragRecord {
                    arguments: arguments.clone(),
                    result: placeholder,
                },
            );
        }
        let mut submitted = false;
        let outcome = (|| -> Result<Value, Failure> {
            let status = native.request("status", json!({}), Duration::from_secs(5))?;
            if status.get("control").and_then(Value::as_bool) != Some(true)
                || status.get("human_paused").and_then(Value::as_bool) == Some(true)
            {
                return Err(Failure::new("CONTROL_DENIED"));
            }
            let held = |key: &str| {
                status
                    .get(key)
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
            };
            if held("held_key_codes") || held("held_mouse_flags") {
                return Err(Failure::new("INPUT_HELD"));
            }
            let deadline = now_ms() + 30000;
            let mut display: Option<u64> = None;
            let mut observation = Value::Null;
            {
                let mut submit = |kind: &str, point: &Value| -> Result<(), Failure> {
                    if now_ms() > deadline {
                        return Err(Failure {
                            code: "ACTION_TIMEOUT".into(),
                            side_effect: submitted,
                            retryable: false,
                            reason: None,
                        });
                    }
                    let index = point.get("display_index").and_then(Value::as_u64);
                    if display != index {
                        native.request(
                            "display",
                            json!({"index": index, "preserve_input": submitted}),
                            Duration::from_secs(5),
                        )?;
                        observation = native.request(
                            "screenshot",
                            json!({"max_edge": 1024}),
                            Duration::from_secs(5),
                        )?;
                        display = index;
                    }
                    let source = capture
                        .displays
                        .iter()
                        .find(|source| {
                            source.get("display_index").and_then(Value::as_u64) == display
                        })
                        .cloned()
                        .unwrap_or_default();
                    let image = observation
                        .get("metadata")
                        .and_then(|metadata| metadata.get("image_size"));
                    let scale = |key: &str| -> f64 {
                        let image = image
                            .and_then(|image| image.get(key))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let source = source
                            .get("image_size")
                            .and_then(|size| size.get(key))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        if source == 0.0 {
                            0.0
                        } else {
                            image / source
                        }
                    };
                    let mut action = json!({
                        "type": kind,
                        "x": point.get("x").and_then(Value::as_f64).unwrap_or(0.0) * scale("width"),
                        "y": point.get("y").and_then(Value::as_f64).unwrap_or(0.0) * scale("height"),
                    });
                    if kind != "move" {
                        action["button"] = button.clone();
                    }
                    submitted = true;
                    let result = native.request(
                        "action",
                        json!({
                            "operation_id": common::token(),
                            "observation_id": observation.get("metadata").and_then(|metadata| metadata.get("observation_id")).cloned().unwrap_or(Value::Null),
                            "action": action,
                        }),
                        Duration::from_secs(5),
                    )?;
                    if result.get("status").and_then(Value::as_str) != Some("submitted") {
                        return Err(Failure {
                            code: "ACTION_OUTCOME_UNKNOWN".into(),
                            side_effect: true,
                            retryable: false,
                            reason: None,
                        });
                    }
                    Ok(())
                };
                submit("mouse_down", &path[0])?;
                let steps = (path.len() - 1) as u64;
                for point in &path[1..] {
                    std::thread::sleep(Duration::from_millis(duration / steps.max(1)));
                    submit("move", point)?;
                }
                submit("mouse_up", path.last().expect("path is not empty"))?;
            }
            let observation = native.request("screenshot", json!({}), Duration::from_secs(5))?;
            Ok(json!({
                "operation_id": operation,
                "status": "submitted",
                "side_effect_possible": true,
                "observation": public_observation(&session.id, observation),
            }))
        })();
        let _ = native.request("release_inputs", json!({}), Duration::from_secs(5));
        session.display_batch.store(false, Ordering::SeqCst);
        let result = match outcome {
            Ok(result) => result,
            Err(error) => json!({
                "operation_id": operation,
                "status": if submitted { "outcome_unknown" } else { "failed_before_submit" },
                "error": common::failure(&error),
                "side_effect_possible": submitted,
            }),
        };
        if let Some(record) = self.drags.lock().unwrap().get_mut(&key) {
            record.result = result.clone();
        }
        Ok(result)
    }

    pub fn audio(self: &Arc<Self>, p: &Value, capture: bool) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        let args = Self::args(p, &["session_id"]);
        let duration = args
            .get("duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(3000);
        let timeout = if capture { duration + 5000 } else { 5000 };
        let enabled = args
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result = session.native.request(
            if capture { "audio_capture" } else { "audio" },
            Value::Object(args),
            Duration::from_millis(timeout),
        )?;
        if !capture {
            session.set_status(result.clone());
            session.audio_enabled.store(enabled, Ordering::SeqCst);
        }
        Ok(result)
    }

    pub fn video_settings(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        let requested = session.native.request(
            "video_settings",
            Value::Object(Self::args(p, &["session_id"])),
            Duration::from_secs(5),
        )?;
        let deadline = now_ms() + 2500;
        loop {
            let status = self.status(Some(&session.id), None)?;
            if status.get("preview_ack") == requested.get("preview_request") {
                return Ok(status);
            }
            if now_ms() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut result = requested;
        result["wait_timed_out"] = json!(true);
        Ok(result)
    }

    pub fn clipboard(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        self.check_unlock(&session);
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        session.native.request(
            "clipboard",
            Value::Object(Self::args(p, &["session_id"])),
            Duration::from_secs(7),
        )
    }

    pub fn files(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        self.check_unlock(&session);
        let args = Self::args(p, &["session_id"]);
        let operation = args
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
            && !matches!(operation.as_str(), "status" | "cancel")
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        if operation != "list" {
            return session
                .native
                .request("files", Value::Object(args), Duration::from_secs(7));
        }
        let request_id = match args.get("request_id").and_then(Value::as_str) {
            Some(id) => id.to_string(),
            None => session
                .native
                .request(
                    "files",
                    json!({
                        "operation": "list",
                        "path": args.get("path").cloned().unwrap_or_else(|| json!("")),
                    }),
                    Duration::from_secs(7),
                )?
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        };
        let offset = args.get("offset").cloned().unwrap_or_else(|| json!(0));
        let outcome = (|| -> Result<Value, Failure> {
            let deadline = now_ms() + 25000;
            loop {
                let result = session.native.request(
                    "files",
                    json!({
                        "operation": "list_result",
                        "request_id": request_id,
                        "offset": offset,
                    }),
                    Duration::from_secs(7),
                )?;
                if result.get("state").and_then(Value::as_str) != Some("pending") {
                    if result.get("next_offset").map_or(true, Value::is_null) {
                        let _ = session.native.request(
                            "files",
                            json!({"operation": "list_cancel", "request_id": request_id}),
                            Duration::from_secs(7),
                        );
                    }
                    return Ok(result);
                }
                if now_ms() >= deadline {
                    return Ok(json!({
                        "request_id": request_id,
                        "state": "pending",
                        "wait_timed_out": true,
                    }));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        match outcome {
            Ok(result) => Ok(result),
            Err(error) => {
                let _ = session.native.request(
                    "files",
                    json!({"operation": "list_cancel", "request_id": request_id}),
                    Duration::from_secs(7),
                );
                Err(error)
            }
        }
    }

    pub fn desktop(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        let mut args = Self::args(p, &["session_id"]);
        if let Some(action) = args.remove("action") {
            if let Some(action) = action.as_object() {
                for (key, value) in action {
                    args.insert(key.clone(), value.clone());
                }
            }
        }
        let write = !matches!(
            args.get("operation").and_then(Value::as_str),
            Some("capabilities" | "windows" | "tree")
        );
        if write && session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        if write
            && session
                .unlock
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        let mut request = Value::Object(args);
        native_snapshot(&session.id, &mut request)?;
        let mut result = session
            .native
            .request("desktop", request, Duration::from_secs(7))?;
        public_snapshot(&session.id, &mut result);
        Ok(result)
    }

    pub fn wait_ui(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let deadline = now_ms() + p.get("timeout_ms").and_then(Value::as_u64).unwrap_or(5000);
        let case_sensitive = p
            .get("case_sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = p.get("text").and_then(Value::as_str);
        let role = p.get("role").and_then(Value::as_str);
        let condition = p.get("condition").and_then(Value::as_str).unwrap_or("");
        let mut incomplete = false;
        loop {
            let mut query = json!({
                "session_id": p.get("session_id").cloned().unwrap_or(Value::Null),
                "operation": p.get("scope").and_then(Value::as_str).unwrap_or("tree"),
                "max_nodes": 128,
                "max_depth": 16,
            });
            if let Some(pid) = p.get("pid") {
                query["pid"] = pid.clone();
            }
            let mut result = self.desktop(&query)?;
            if result.get("error").is_some() {
                return Ok(result);
            }
            let matches: Vec<Value> = result
                .get("elements")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|element| ui_element_matches(element, text, role, case_sensitive))
                .collect();
            let truncated = result.get("truncated").and_then(Value::as_bool) == Some(true);
            if truncated != incomplete {
                incomplete = truncated;
            }
            let matched = if condition == "absent" {
                matches.is_empty() && !incomplete
            } else {
                !matches.is_empty()
            };
            if matched {
                result["matched"] = json!(true);
                result["matches"] = json!(matches);
                return Ok(result);
            }
            if now_ms() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis((deadline - now_ms()).min(250)));
        }
        Ok(json!({
            "matched": false,
            "wait_timed_out": true,
            "search_incomplete": incomplete,
        }))
    }

    pub fn system(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        let args = Self::args(p, &["session_id"]);
        if args.get("command").and_then(Value::as_str) != Some("status")
            && session
                .unlock
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        session
            .native
            .request("system", Value::Object(args), Duration::from_secs(7))
    }

    pub fn release_inputs(self: &Arc<Self>, session_id: &str) -> Result<Value, Failure> {
        let session = self.session(session_id)?;
        self.cancel_unlock(&session, "CANCELLED");
        session
            .native
            .request("release_inputs", json!({}), Duration::from_secs(7))
    }

    pub fn control(self: &Arc<Self>, id: &str, enabled: bool) -> Result<Value, Failure> {
        let session = self.session(id)?;
        if !enabled {
            self.cancel_unlock(&session, "CANCELLED");
            session.desired_control.store(false, Ordering::SeqCst);
        }
        let result = session.native.request(
            "control",
            json!({"enabled": enabled}),
            Duration::from_secs(5),
        )?;
        session.desired_control.store(enabled, Ordering::SeqCst);
        Ok(result)
    }

    pub fn display(self: &Arc<Self>, id: &str, index: u64) -> Result<Value, Failure> {
        let session = self.session(id)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        self.check_unlock(&session);
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        session
            .native
            .request("display", json!({"index": index}), Duration::from_secs(5))
    }

    pub fn viewer_control(
        self: &Arc<Self>,
        view: &View,
        operation: &str,
    ) -> Result<Value, Failure> {
        let session_id = view
            .session
            .clone()
            .ok_or_else(|| Failure::new("NOT_READY"))?;
        if operation == "disconnect" {
            return self.disconnect(&session_id);
        }
        let session = self.session(&session_id)?;
        if operation == "take_over" && !session.native.viewer_input_supported.load(Ordering::SeqCst)
        {
            return Err(Failure::new("NATIVE_INPUT_UNSUPPORTED"));
        }
        if matches!(operation, "pause" | "take_over") {
            self.cancel_unlock(&session, "CANCELLED");
            session.merge_status(json!({"human_paused": true}));
            session.desired_control.store(false, Ordering::SeqCst);
        }
        let result = session.native.request(
            "viewer_control",
            json!({"operation": operation, "owner": view.id}),
            Duration::from_secs(5),
        )?;
        if operation == "resume" {
            session.desired_control.store(true, Ordering::SeqCst);
        }
        session.set_status(result.clone());
        Ok(result)
    }

    pub fn viewer_input(self: &Arc<Self>, view: &View, args: &Value) -> Result<Value, Failure> {
        let session_id = view
            .session
            .clone()
            .ok_or_else(|| Failure::new("NOT_READY"))?;
        let session = self.session(&session_id)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        let mut request = args.as_object().cloned().unwrap_or_default();
        request.insert("owner".into(), json!(view.id));
        session.native.request(
            "viewer_input",
            Value::Object(request),
            Duration::from_secs(5),
        )
    }

    pub fn request_unlock(self: &Arc<Self>, p: &Value) -> Result<Value, Failure> {
        let session = self.session(&Self::session_arg(p)?)?;
        if session.display_batch.load(Ordering::SeqCst) {
            return Err(Failure::new("BUSY"));
        }
        if !session.native.unlock_supported.load(Ordering::SeqCst) {
            return Err(Failure::new("NATIVE_UNLOCK_UNSUPPORTED"));
        }
        let operation_id = p
            .get("operation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let observation = p
            .get("observation_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let use_saved = p.get("use_saved").and_then(Value::as_bool).unwrap_or(false);
        let previous = session.unlocks.lock().unwrap().get(&operation_id).cloned();
        if let Some(previous) = previous {
            if previous.observation != observation || previous.use_saved != use_saved {
                return Err(Failure::new("OPERATION_ID_CONFLICT"));
            }
            self.check_unlock(&session);
            return Ok(json!({
                "session_id": session.id,
                "unlock": unlock_status(&previous),
            }));
        }
        self.check_unlock(&session);
        if session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(unlock_pending)
        {
            return Err(Failure::new("UNLOCK_PENDING"));
        }
        let request = UnlockRequest {
            id: operation_id,
            operation: common::token(),
            observation,
            use_saved,
            state: Some(UnlockState::Preparing),
            expires: now_ms() + 300_000,
            ..UnlockRequest::default()
        };
        *session.unlock.lock().unwrap() = Some(request.clone());
        {
            let mut unlocks = session.unlocks.lock().unwrap();
            unlocks.insert(request.id.clone(), request.clone());
            if unlocks.len() > 128 {
                if let Some(key) = unlocks.keys().next().cloned() {
                    unlocks.remove(&key);
                }
            }
        }
        let outcome = (|| -> Result<(), Failure> {
            let prepared = session.native.request(
                "unlock_prepare",
                json!({"observation_id": native_observation(&session.id, &request.observation)?}),
                Duration::from_secs(5),
            )?;
            self.update_unlock(&session, &request.id, |request| {
                request.generation = prepared.get("generation").and_then(Value::as_u64);
                request.geometry = prepared.get("geometry_epoch").and_then(Value::as_u64);
            });
            let mut secret: Option<String> = None;
            if use_saved {
                let found = (|| -> Result<String, Failure> {
                    let device = self.store.device(&session.device.alias)?;
                    if device.device_id != session.device.device_id
                        || device.server != session.device.server
                        || device.port != session.device.port
                    {
                        return Err(Failure::new("DEVICE_ALIAS_CONFLICT"));
                    }
                    let environment: std::collections::BTreeMap<String, String> =
                        std::env::vars().collect();
                    self.store
                        .secret(&device, true, &environment, &KeyringCredentials)
                })();
                match found {
                    Ok(value) => secret = Some(value),
                    Err(error)
                        if ![
                            "DEVICE_NOT_FOUND",
                            "UNLOCK_CREDENTIAL_REQUIRED",
                            "CREDENTIAL_STORE_UNAVAILABLE",
                        ]
                        .contains(&error.code.as_str()) =>
                    {
                        return Err(error);
                    }
                    Err(_) => {}
                }
            }
            if !session
                .unlock
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(unlock_pending)
            {
                return Err(Failure::new("CANCELLED"));
            }
            self.update_unlock(&session, &request.id, |request| {
                request.state = Some(UnlockState::AwaitingCredential);
            });
            match secret {
                Some(secret) => {
                    let _ = self.submit_unlock(&session, &request.id, secret, false);
                }
                None if self.policy == Panel::Off => {
                    return Err(Failure::new("UNLOCK_CREDENTIAL_REQUIRED"));
                }
                None => {}
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            self.fail_unlock(&session, &request.id, &error);
        }
        let current = session.unlock.lock().unwrap().clone().unwrap_or_default();
        Ok(json!({"session_id": session.id, "unlock": unlock_status(&current)}))
    }

    fn submit_unlock(
        self: &Arc<Self>,
        session: &Session,
        id: &str,
        secret: String,
        remember: bool,
    ) -> Result<(), Failure> {
        if !common::is_unlock_password(&secret) {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        self.status(Some(&session.id), None)?;
        let state = session
            .unlock
            .lock()
            .unwrap()
            .as_ref()
            .filter(|request| request.id == id)
            .and_then(|request| request.state);
        if state != Some(UnlockState::AwaitingCredential) {
            return Err(Failure::new("UNLOCK_EXPIRED"));
        }
        self.update_unlock(session, id, |request| {
            request.state = Some(UnlockState::Submitting);
        });
        let verify = session
            .status_value()
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("system"))
            .and_then(Value::as_bool)
            == Some(true);
        let outcome = (|| -> Result<(), Failure> {
            if verify {
                let before =
                    self.system(&json!({"session_id": session.id, "command": "status"}))?;
                if before.get("lock_state").and_then(Value::as_str) == Some("unlocked") {
                    self.update_unlock(session, id, |request| {
                        request.state = Some(UnlockState::Verified);
                        request.verification = Some("unlocked".into());
                        request.result = Some(json!({"status": "already_unlocked"}));
                    });
                    return Ok(());
                }
            }
            // User input may take longer than an observation's lifetime.
            let observation = self.screenshot(&json!({"session_id": session.id}))?;
            let metadata = observation.get("metadata").cloned().unwrap_or_default();
            let current = session.unlock.lock().unwrap().clone().unwrap_or_default();
            if metadata.get("generation").and_then(Value::as_u64) != current.generation
                || metadata.get("geometry_epoch").and_then(Value::as_u64) != current.geometry
            {
                return Err(Failure::new("STALE_OBSERVATION"));
            }
            let observation_id = metadata
                .get("observation_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let result = session.native.request(
                "unlock",
                json!({
                    "operation_id": current.operation,
                    "observation_id": native_observation(&session.id, observation_id)?,
                    "password": secret,
                }),
                Duration::from_secs(5),
            )?;
            let submitted = result.get("status").and_then(Value::as_str) == Some("submitted");
            self.update_unlock(session, id, |request| {
                request.result = Some(result.clone());
                request.state = Some(if submitted {
                    UnlockState::Submitted
                } else {
                    UnlockState::Failed
                });
            });
            if verify && submitted {
                self.update_unlock(session, id, |request| {
                    request.state = Some(UnlockState::Verifying);
                });
                let deadline = now_ms() + 8000;
                let verification = loop {
                    let state =
                        self.system(&json!({"session_id": session.id, "command": "status"}))?;
                    let verification = match state.get("lock_state").and_then(Value::as_str) {
                        Some(state @ ("locked" | "unlocked")) => state.to_string(),
                        _ => "unknown".to_string(),
                    };
                    self.update_unlock(session, id, |request| {
                        request.verification = Some(verification.clone());
                    });
                    if verification != "locked" || now_ms() >= deadline {
                        break verification;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                };
                self.update_unlock(session, id, |request| {
                    request.state = Some(if verification == "unlocked" {
                        UnlockState::Verified
                    } else {
                        UnlockState::Submitted
                    });
                    if verification == "locked" {
                        request.error = Some(common::failure(&Failure {
                            code: "UNLOCK_NOT_CONFIRMED".into(),
                            side_effect: true,
                            retryable: false,
                            reason: None,
                        }));
                    }
                });
            }
            let state = session
                .unlock
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|request| request.state);
            if remember
                && (state == Some(UnlockState::Verified)
                    || (!verify && state == Some(UnlockState::Submitted)))
            {
                match self.store.save_unlock(session.device.clone(), &secret) {
                    Ok(()) => {
                        self.update_unlock(session, id, |request| {
                            request.saved = true;
                        });
                    }
                    Err(error) => {
                        self.update_unlock(session, id, |request| {
                            request.persistence_error = Some(error.code);
                        });
                    }
                }
            } else if remember && state == Some(UnlockState::Submitted) {
                self.update_unlock(session, id, |request| {
                    request.persistence_error = Some("UNLOCK_NOT_CONFIRMED".into());
                });
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            self.fail_unlock(session, id, &error);
        }
        Ok(())
    }

    pub fn unlock_ui(self: &Arc<Self>, view: &View, p: &Value) -> Result<Value, Failure> {
        let session_id = view
            .session
            .clone()
            .ok_or_else(|| Failure::new("NOT_READY"))?;
        let session = self.session(&session_id)?;
        let request_id = p
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let current = session.unlock.lock().unwrap().clone();
        let Some(request) = current.filter(|request| request.id == request_id) else {
            return Err(Failure::new("UNLOCK_NOT_FOUND"));
        };
        if p.get("cancel").and_then(Value::as_bool) == Some(true) {
            self.cancel_unlock(&session, "CANCELLED");
        } else if request.state == Some(UnlockState::AwaitingCredential) {
            let secret = p
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let remember = p
                .get("remember_password")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.submit_unlock(&session, &request_id, secret, remember)?;
        }
        let latest = session.unlock.lock().unwrap().clone().unwrap_or(request);
        Ok(json!({"unlock": unlock_status(&latest)}))
    }

    pub fn wait_for_unlock(
        self: &Arc<Self>,
        session_id: Option<&str>,
        view_id: Option<&str>,
        request_id: &str,
        wait_ms: u64,
    ) -> Result<Value, Failure> {
        let deadline = now_ms() + wait_ms;
        loop {
            let mut result = self.status(session_id, view_id)?;
            let id = result
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let session = self.active.lock().unwrap().get(&id).cloned();
            let Some(session) = session else {
                return Ok(result);
            };
            if matches!(
                result.get("state").and_then(Value::as_str),
                Some("closed" | "failed")
            ) {
                return Ok(result);
            }
            let request = session.unlocks.lock().unwrap().get(request_id).cloned();
            let Some(request) = request else {
                return Err(Failure::new("UNLOCK_NOT_FOUND"));
            };
            result["unlock"] = unlock_status(&request);
            if !unlock_pending(&request) {
                return Ok(result);
            }
            if now_ms() >= deadline {
                result["wait_timed_out"] = json!(true);
                return Ok(result);
            }
            std::thread::sleep(Duration::from_millis((deadline - now_ms()).min(200)));
        }
    }

    pub fn terminal_frame(self: &Arc<Self>, view: &View, args: &Value) -> Result<Value, Failure> {
        let Some(session_id) = view.session.clone() else {
            return Err(Failure::new("NOT_READY"));
        };
        if view.panel != ViewPanel::Terminal {
            return Err(Failure::new("NOT_READY"));
        }
        let session = self.session(&session_id)?;
        session
            .native
            .request("terminal_frame", args.clone(), Duration::from_secs(5))
    }

    pub fn open_video(self: &Arc<Self>, view: &View, origin: &str) -> Result<Value, Failure> {
        let Some(session_id) = view.session.clone() else {
            return Err(Failure::new("NOT_READY"));
        };
        if self.views.lock().unwrap().get(&view.id).is_none() {
            return Err(Failure::new("NOT_READY"));
        }
        let session = self.session(&session_id)?;
        if self.closing.load(Ordering::SeqCst)
            || session.connecting.load(Ordering::SeqCst)
            || matches!(
                session.status_value().get("state").and_then(Value::as_str),
                Some("closed" | "failed")
            )
        {
            return Err(Failure::new("NOT_READY"));
        }
        let generation = view.generation;
        let ticket = common::token();
        let result = session.native.request(
            "video_open",
            json!({
                "ticket": ticket,
                "view": view.id,
                "view_generation": generation,
                "session": session_id,
                "origin": origin,
                "apps": view.panel == ViewPanel::Apps,
            }),
            Duration::from_secs(5),
        )?;
        let current = self.views.lock().unwrap().get(&view.id).cloned();
        if self.active.lock().unwrap().get(&session.id).is_none()
            || current.as_ref().map(|view| view.generation) != Some(generation)
            || current.and_then(|view| view.session).as_deref() != Some(&session_id)
        {
            let _ = session.native.request(
                "video_revoke",
                json!({"view": view.id}),
                Duration::from_secs(5),
            );
            return Err(Failure::new("SESSION_CHANGED"));
        }
        let options = session.native.video_options();
        let protocol = if options.decode_path == crate::store::DecodePath::Minirtc {
            "nv12/1"
        } else {
            "h264-annexb/1"
        };
        let decoder = match options.decoder {
            crate::store::Decoder::Auto => "auto",
            crate::store::Decoder::Software => "software",
        };
        let url = result.get("url").and_then(Value::as_str).unwrap_or("");
        if result.get("transport").and_then(Value::as_str) != Some("loopback-websocket/1")
            || !loopback_video_url(url)
            || result.get("protocol").and_then(Value::as_str) != Some(protocol)
            || result.get("decoder").and_then(Value::as_str) != Some(decoder)
        {
            return Err(Failure::new("NATIVE_PROTOCOL_MISMATCH"));
        }
        let mut result = result;
        result["ticket"] = json!(ticket);
        Ok(result)
    }

    pub fn preview(self: &Arc<Self>, view: &View, args: &Value) -> Result<Value, Failure> {
        let Some(session_id) = view.session.clone() else {
            return Err(Failure::new("NOT_READY"));
        };
        let current = self.views.lock().unwrap().get(&view.id).cloned();
        if view.panel != ViewPanel::Apps
            || current.as_ref().map(|view| view.generation) != Some(view.generation)
        {
            return Err(Failure::new("NOT_READY"));
        }
        let session = self.session(&session_id)?;
        if self.closing.load(Ordering::SeqCst)
            || session.connecting.load(Ordering::SeqCst)
            || session.display_batch.load(Ordering::SeqCst)
            || session.status_value().get("state").and_then(Value::as_str) != Some("ready")
        {
            return Err(Failure::new("NOT_READY"));
        }
        if args.get("after_frame_id").is_some() && args.get("generation").is_none() {
            return Err(Failure::new("GENERATION_REQUIRED"));
        }
        let now = now_ms();
        {
            let mut views = self.views.lock().unwrap();
            if let Some(current) = views.get_mut(&view.id) {
                if current.preview_pending
                    || now.saturating_sub(current.preview_at.unwrap_or(0)) < 1000
                {
                    return Err(Failure {
                        code: "BUSY".into(),
                        side_effect: false,
                        retryable: true,
                        reason: None,
                    });
                }
                current.preview_pending = true;
                current.preview_at = Some(now);
            }
        }
        let generation = view.generation;
        let outcome = {
            let mut request = args.as_object().cloned().unwrap_or_default();
            request.insert("max_edge".into(), json!(960));
            request.insert("timeout_ms".into(), json!(1000));
            session
                .native
                .request("preview", Value::Object(request), Duration::from_secs(4))
        };
        {
            let mut views = self.views.lock().unwrap();
            if let Some(current) = views.get_mut(&view.id) {
                current.preview_pending = false;
            }
        }
        let result = outcome?;
        let current = self.views.lock().unwrap().get(&view.id).cloned();
        if self.active.lock().unwrap().get(&session.id).is_none()
            || current.as_ref().map(|view| view.generation) != Some(generation)
            || current.and_then(|view| view.session).as_deref() != Some(&session_id)
            || session.closing.load(Ordering::SeqCst)
        {
            return Err(Failure::new("SESSION_CHANGED"));
        }
        Ok(result)
    }

    pub fn revoke_video(self: &Arc<Self>, view: Option<&View>) {
        let targets: Vec<Arc<Session>> = match view {
            Some(view) => view
                .session
                .as_ref()
                .and_then(|id| self.active.lock().unwrap().get(id).cloned())
                .into_iter()
                .collect(),
            None => self.active.lock().unwrap().values().cloned().collect(),
        };
        for session in targets {
            let args = match view {
                Some(view) => json!({"view": view.id}),
                None => json!({}),
            };
            let still_active = {
                let active = self.active.lock().unwrap();
                active.contains_key(&session.id)
            };
            if session
                .native
                .request("video_revoke", args, Duration::from_secs(5))
                .is_err()
                && still_active
            {
                let _ = self.disconnect(&session.id);
            }
        }
    }

    pub fn close(self: &Arc<Self>) {
        self.closing.store(true, Ordering::SeqCst);
        let ids: Vec<String> = self.active.lock().unwrap().keys().cloned().collect();
        for id in ids {
            let _ = self.disconnect(&id);
        }
        self.views.lock().unwrap().clear();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, sys
if len(sys.argv) > 1 and sys.argv[1] == "doctor":
    print(json.dumps({
        "automation_protocol": "cacrremote-automation/1",
        "automation_terminal_protocol": "ansi/1",
        "automation_video_transport": "loopback-websocket/1",
        "automation_video_protocols": ["h264-annexb/1", "nv12/1"],
        "automation_video_decoders": ["auto", "software"],
    }))
    sys.exit(0)
failed = False
lock_state = "locked"
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "hello":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "protocol": "cacrremote-automation/1",
            "terminal_protocol": "ansi/1",
            "video_transport": "loopback-websocket/1",
            "video_protocols": ["h264-annexb/1", "nv12/1"],
            "video_decoders": ["auto", "software"],
            "unlock_protocol": "password/1",
            "viewer_input_protocol": "events/1",
            "action_sequence_protocol": "sequence/1",
            "wait_after_frame_supported": True,
        }}), flush=True)
    elif method == "connect":
        failed = request.get("device") == "999999999"
        print(json.dumps({"id": request["id"], "ok": True, "result": {"state": "connecting"}}), flush=True)
    elif method == "status":
        if os.path.exists(__file__ + ".closed"):
            result = {"state": "closed", "error": "connection_lost", "control": False}
        elif failed:
            result = {"state": "failed", "error": "incorrect_password", "control": False}
        else:
            result = {"state": "ready", "frame_age_ms": 12, "display": 0,
                      "generation": 2, "geometry_epoch": 3, "control": True,
                      "held_key_codes": [], "held_mouse_flags": [],
                      "displays": [{"index": 0}, {"index": 1}],
                      "capabilities": {"desktop": True, "input_ack": True, "system": True}}
        print(json.dumps({"id": request["id"], "ok": True, "result": result}), flush=True)
    elif method == "screenshot":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "metadata": {"observation_id": "o1", "generation": 2, "geometry_epoch": 3,
                         "display_index": 1,
                         "image_size": {"width": 100, "height": 50}}}}), flush=True)
    elif method == "action":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "status": "submitted", "after_frame_id": 5, "generation": 2,
            "observation_received": request.get("observation_id"),
            "action_received": request.get("action")}}), flush=True)
    elif method == "wait_frame":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "matched": True, "frame_id": 6}}), flush=True)
    elif method == "display":
        print(json.dumps({"id": request["id"], "ok": True, "result": {}}), flush=True)
    elif method == "files":
        operation = request.get("operation")
        if operation == "list":
            result = {"request_id": "r1"}
        elif operation == "list_result":
            result = {"state": "ready", "next_offset": None, "entries": [{"name": "a.txt"}]}
        else:
            result = {}
        print(json.dumps({"id": request["id"], "ok": True, "result": result}), flush=True)
    elif method == "desktop":
        result = {"snapshot_id": "s1"}
        if request.get("operation") == "tree":
            result["elements"] = [{"name": "Save", "role": "button"}]
            result["truncated"] = False
        print(json.dumps({"id": request["id"], "ok": True, "result": result}), flush=True)
    elif method == "system":
        print(json.dumps({"id": request["id"], "ok": True, "result": {"lock_state": lock_state}}), flush=True)
    elif method == "unlock_prepare":
        print(json.dumps({"id": request["id"], "ok": True, "result": {"generation": 2, "geometry_epoch": 3}}), flush=True)
    elif method == "unlock":
        lock_state = "unlocked"
        print(json.dumps({"id": request["id"], "ok": True, "result": {"status": "submitted"}}), flush=True)
    elif method == "video_open":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "transport": "loopback-websocket/1", "url": "ws://127.0.0.1:4040/api/video",
            "protocol": "h264-annexb/1", "decoder": "auto"}}), flush=True)
    elif method == "video_settings":
        print(json.dumps({"id": request["id"], "ok": True, "result": {"preview_request": "p1"}}), flush=True)
    elif method == "terminal_frame":
        print(json.dumps({"id": request["id"], "ok": True, "result": {"frame": "ok"}}), flush=True)
    elif method == "disconnect":
        print(json.dumps({"id": request["id"], "ok": True, "result": {}}), flush=True)
        break
    else:
        print(json.dumps({"id": request["id"], "ok": True, "result": {}}), flush=True)
"#;

    fn set_password() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            std::env::set_var("CACRREMOTE_ENGINE_TEST_PASSWORD", "pässwörd");
        });
    }

    fn agent_path() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("cacrremote-engine-{}.py", common::token()));
        std::fs::write(&path, AGENT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn store_with(device: Value) -> (DeviceStore, std::path::PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("cacrremote-engine-store-{}", common::token()));
        let store = DeviceStore::new(Some(&directory.to_string_lossy()));
        store.initialize().unwrap();
        let config = json!({"version": 1, "devices": [device]});
        std::fs::write(&store.file, serde_json::to_vec(&config).unwrap()).unwrap();
        (store, directory)
    }

    fn device(alias: &str, id: &str) -> Value {
        json!({
            "alias": alias,
            "device_id": id,
            "server": "127.0.0.1",
            "port": 9099,
            "authorization": "control",
            "credential": "environment",
            "environment_variable": "CACRREMOTE_ENGINE_TEST_PASSWORD",
        })
    }

    #[test]
    fn saved_devices_connect_and_disconnect() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Mac", "123456789"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let view = sessions.create(ViewPanel::Browser, None).unwrap();
        let result = sessions.connect_saved("Mac", "observe", 0).unwrap();
        assert_eq!(result["state"], "ready");
        assert_eq!(result["automation"]["preferred_input"], "desktop_action");
        let view = sessions
            .update_view(&view.id, |view| {
                view.session = Some(result["session_id"].as_str().unwrap().to_string())
            })
            .unwrap();
        let status = sessions.status(None, Some(&view.id)).unwrap();
        assert_eq!(status["state"], "ready");
        assert_eq!(status["session_id"], result["session_id"]);
        let listed = sessions.list_sessions().unwrap();
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
        sessions
            .disconnect(result["session_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            sessions
                .status(Some(result["session_id"].as_str().unwrap()), None)
                .unwrap_err()
                .code,
            "SESSION_NOT_FOUND"
        );
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn unauthorized_devices_are_refused_before_spawning() {
        let agent = agent_path();
        let mut entry = device("Mac", "123456789");
        entry.as_object_mut().unwrap().remove("authorization");
        let (store, directory) = store_with(entry);
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        assert_eq!(
            sessions
                .connect_saved("Mac", "observe", 0)
                .unwrap_err()
                .code,
            "AUTH_REQUIRED"
        );
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn native_connection_failures_map_to_public_codes() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Bad", "999999999"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let error = sessions.connect_saved("Bad", "observe", 0).unwrap_err();
        assert_eq!(error.code, "AUTH_FAILED");
        assert_eq!(error.reason.as_deref(), Some("incorrect_password"));
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn views_are_limited_and_authenticated() {
        let (store, directory) = store_with(device("Mac", "123456789"));
        let sessions = Sessions::new(store, Panel::Browser, None, None);
        let first = sessions.create(ViewPanel::Browser, Some("Mac")).unwrap();
        assert_eq!(
            sessions
                .authenticate(&first.id, first.generation, &first.secret)
                .unwrap()
                .id,
            first.id
        );
        assert_eq!(
            sessions
                .authenticate(&first.id, first.generation + 1, &first.secret)
                .unwrap_err()
                .code,
            "VIEW_UNAUTHORIZED"
        );
        assert_eq!(
            sessions
                .authenticate(&first.id, first.generation, "wrong")
                .unwrap_err()
                .code,
            "VIEW_UNAUTHORIZED"
        );
        for _ in 1..MAX_VIEWS {
            sessions.create(ViewPanel::Browser, None).unwrap();
        }
        assert_eq!(
            sessions.create(ViewPanel::Browser, None).unwrap_err().code,
            "VIEW_LIMIT"
        );
        sessions.close();
        let _ = std::fs::remove_dir_all(directory);
    }

    fn connected(agent: &std::path::Path) -> (Arc<Sessions>, String) {
        let (store, directory) = store_with(device("Mac", "123456789"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let result = sessions.connect_saved("Mac", "control", 0).unwrap();
        let id = result["session_id"].as_str().unwrap().to_string();
        std::mem::forget(directory);
        (sessions, id)
    }

    #[test]
    fn actions_scope_observation_ids_and_attach_a_frame() {
        let agent = agent_path();
        let (sessions, id) = connected(&agent);
        let result = sessions
            .action(&json!({
                "session_id": id,
                "observation_id": format!("{id}_o1"),
                "action": {"type": "click", "x": 0.5, "y": 0.5},
            }))
            .unwrap();
        assert_eq!(result["status"], "submitted");
        assert_eq!(result["wait"]["matched"], true);
        assert_eq!(result["wait"]["frame_bound"], true);
        assert_eq!(
            result["observation"]["metadata"]["observation_id"],
            format!("{id}_o1")
        );
        assert_eq!(result["observation_received"], "o1");
        assert!(result["timing_ms"]["total"].as_u64().is_some());
        let foreign = sessions
            .action(&json!({
                "session_id": id,
                "observation_id": "other_o1",
                "action": {"type": "click", "x": 0.5, "y": 0.5},
            }))
            .unwrap_err();
        assert_eq!(foreign.code, "STALE_OBSERVATION");
        sessions.close();
        let _ = std::fs::remove_file(agent);
    }

    #[test]
    fn files_list_collects_the_ready_result() {
        let agent = agent_path();
        let (sessions, id) = connected(&agent);
        let result = sessions
            .files(&json!({"session_id": id, "operation": "list", "path": ""}))
            .unwrap();
        assert_eq!(result["state"], "ready");
        assert_eq!(result["entries"][0]["name"], "a.txt");
        sessions.close();
        let _ = std::fs::remove_file(agent);
    }

    #[test]
    fn desktop_scopes_snapshots_and_wait_ui_matches_elements() {
        let agent = agent_path();
        let (sessions, id) = connected(&agent);
        let result = sessions
            .desktop(&json!({
                "session_id": id, "operation": "tree", "snapshot_id": format!("{id}_s1"),
            }))
            .unwrap();
        assert_eq!(result["snapshot_id"], format!("{id}_s1"));
        let matched = sessions
            .wait_ui(&json!({"session_id": id, "text": "save"}))
            .unwrap();
        assert_eq!(matched["matched"], true);
        assert_eq!(matched["matches"][0]["name"], "Save");
        let stale = sessions
            .desktop(&json!({
                "session_id": id, "operation": "tree", "snapshot_id": "other_s1",
            }))
            .unwrap_err();
        assert_eq!(stale.code, "STALE_UI_SNAPSHOT");
        sessions.close();
        let _ = std::fs::remove_file(agent);
    }

    #[test]
    fn unlock_verifies_and_video_tickets_are_scoped() {
        let agent = agent_path();
        let (sessions, id) = connected(&agent);
        let view = sessions.create(ViewPanel::Apps, None).unwrap();
        sessions
            .update_view(&view.id, |view| {
                view.session = Some(id.clone());
                view.ready = true;
            })
            .unwrap();
        let view = sessions.view(&view.id).unwrap();
        let started = sessions
            .request_unlock(&json!({
                "session_id": id,
                "operation_id": "u1",
                "observation_id": format!("{id}_o1"),
                "use_saved": false,
            }))
            .unwrap();
        assert_eq!(started["unlock"]["state"], "awaiting_password");
        let submitted = sessions
            .unlock_ui(
                &view,
                &json!({
                    "request_id": "u1",
                    "password": "unlock-secret",
                    "remember_password": false,
                }),
            )
            .unwrap();
        assert_eq!(submitted["unlock"]["state"], "verified");
        assert_eq!(submitted["unlock"]["verification"], "unlocked");
        let captured = sessions
            .capture_displays(&json!({"session_id": id, "display_indices": [1]}))
            .unwrap();
        assert_eq!(captured["restored_display"], 0);
        assert_eq!(captured["observations"][0]["actionable"], false);
        let drag = sessions
            .drag_across(&json!({
                "session_id": id,
                "operation_id": "d1",
                "capture_id": captured["capture_id"],
                "path": [
                    {"display_index": 1, "x": 10.0, "y": 10.0},
                    {"display_index": 1, "x": 20.0, "y": 20.0},
                ],
            }))
            .unwrap();
        assert_eq!(drag["status"], "submitted");
        assert_eq!(
            drag["observation"]["metadata"]["observation_id"],
            format!("{id}_o1")
        );
        let again = sessions
            .drag_across(&json!({
                "session_id": id,
                "operation_id": "d1",
                "capture_id": captured["capture_id"],
                "path": [
                    {"display_index": 1, "x": 10.0, "y": 10.0},
                    {"display_index": 1, "x": 20.0, "y": 20.0},
                ],
            }))
            .unwrap();
        assert_eq!(again["status"], "submitted");
        let video = sessions.open_video(&view, "http://127.0.0.1").unwrap();
        assert!(video["ticket"].as_str().is_some());
        assert_eq!(video["protocol"], "h264-annexb/1");
        sessions.close();
        let _ = std::fs::remove_file(agent);
    }

    #[test]
    fn ui_connect_binds_the_view_and_waits() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Mac", "123456789"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let view = sessions.create(ViewPanel::Browser, None).unwrap();
        assert_eq!(
            sessions.connect_ui(&view, &json!({})).unwrap_err().code,
            "SELECT_ONE_DEVICE"
        );
        let result = sessions
            .connect_ui(
                &view,
                &json!({
                    "device_alias": "Mac",
                    "mode": "control",
                    "password": "pässwörd",
                }),
            )
            .unwrap();
        assert_eq!(result["state"], "ready");
        let waited = sessions.wait_for_connection(&view.id, 3000).unwrap();
        assert_eq!(waited["state"], "ready");
        assert_eq!(
            sessions.view(&view.id).unwrap().session.as_deref(),
            Some(result["session_id"].as_str().unwrap())
        );
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ui_actions_cover_panels_and_validate_arguments() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Mac", "123456789"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Browser,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let view = sessions.create(ViewPanel::Browser, None).unwrap();
        let devices = sessions.ui_action(&view, "devices", &json!({})).unwrap();
        assert_eq!(devices["defaults"]["port"], 9099);
        assert_eq!(
            sessions.ui_action(&view, "ready", &json!({})).unwrap()["panel_status"],
            "ready"
        );
        assert_eq!(
            sessions
                .ui_action(&view, "missing", &json!({}))
                .unwrap_err()
                .code,
            "UNKNOWN_ACTION"
        );
        assert_eq!(
            sessions
                .ui_action(&view, "audio", &json!({"enabled": "yes"}))
                .unwrap_err()
                .code,
            "INVALID_ARGUMENT"
        );
        let connected = sessions
            .ui_action(
                &view,
                "connect",
                &json!({
                    "device_alias": "Mac",
                    "password": "pässwörd",
                }),
            )
            .unwrap();
        assert_eq!(connected["state"], "ready");
        let view = sessions.view(&view.id).unwrap();
        sessions
            .ui_action(&view, "control", &json!({"operation": "pause"}))
            .unwrap();
        let session = sessions.session(view.session.as_deref().unwrap()).unwrap();
        assert!(!session.desired_control.load(Ordering::SeqCst));
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn terminal_panel_serves_frames_over_a_local_socket() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Mac", "123456789"));
        set_password();
        let sessions = Sessions::new(
            store,
            Panel::Terminal,
            Some(agent.to_string_lossy().into()),
            None,
        );
        let view = sessions.create(ViewPanel::Terminal, None).unwrap();
        let panel = crate::terminal::TerminalPanel::new(Arc::clone(&sessions));
        let opened = panel.open(&sessions.view(&view.id).unwrap()).unwrap();
        assert_eq!(opened["terminal_command"]["command"], "cacrremote-mcp");
        assert!(opened["next_step"]
            .as_str()
            .unwrap()
            .contains("cacrremote_get_session"));
        let client = crate::terminal::TerminalClient::attach(
            &sessions.store.directory.to_string_lossy(),
            &view.id,
        )
        .unwrap();
        assert_eq!(
            client.call("ready", &json!({}), 2000).unwrap()["panel_status"],
            "ready"
        );
        sessions
            .ui_action(
                &sessions.view(&view.id).unwrap(),
                "connect",
                &json!({
                    "device_alias": "Mac",
                    "password": "pässwörd",
                }),
            )
            .unwrap();
        let frame = client
            .call(
                "frame",
                &json!({"columns": 80, "rows": 24, "colors": 8, "cell_aspect": 0.5}),
                3000,
            )
            .unwrap();
        assert_eq!(frame["frame"], "ok");
        assert_eq!(
            client
                .call(
                    "frame",
                    &json!({"columns": 0, "rows": 24, "colors": 8, "cell_aspect": 0.5}),
                    3000,
                )
                .unwrap_err()
                .code,
            "INVALID_ARGUMENT"
        );
        panel.close();
        sessions.close();
        let _ = std::fs::remove_file(agent);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn closed_sessions_reconnect_and_remap_views() {
        let agent = agent_path();
        let (sessions, id) = connected(&agent);
        let view = sessions.create(ViewPanel::Browser, None).unwrap();
        sessions
            .update_view(&view.id, |view| view.session = Some(id.clone()))
            .unwrap();
        sessions.set_recovery(&id, true, 2).unwrap();
        let marker = format!("{}.closed", agent.to_string_lossy());
        std::fs::write(&marker, b"").unwrap();
        let mut reconnecting = false;
        for _ in 0..60 {
            let status = sessions.status(Some(&id), None).unwrap();
            if status["state"] == "reconnecting" {
                reconnecting = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_file(&marker);
        let mut recovered = None;
        for _ in 0..600 {
            let status = sessions.status(Some(&id), None).unwrap();
            if status["state"] == "ready" && status.get("previous_session_id").is_some() {
                recovered = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(reconnecting);
        let recovered = recovered.expect("recovery never completed");
        let next = recovered["session_id"].as_str().unwrap().to_string();
        assert_ne!(next, id);
        assert_eq!(recovered["recovered_from"], id);
        assert_eq!(
            sessions.view(&view.id).unwrap().session.as_deref(),
            Some(next.as_str())
        );
        sessions.close();
        let _ = std::fs::remove_file(agent);
    }
}
