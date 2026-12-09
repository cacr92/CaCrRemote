//! Port of `apps/mcp/src/sessions.ts` — the connection engine.
//!
//! One session owns one native agent process. Views observe sessions; they do
//! not own them. Recovery, unlock and the input verbs follow in later units.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::common::{self, Failure};
use crate::environment::display_environment;
use crate::native::{native_binary, NativeClient};
use crate::sessions::{
    automation, choose, connection_error, describe, AutomationSupport, View, ViewPanel,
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
    connecting: AtomicUsize,
    closing: AtomicBool,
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
    ) -> Self {
        Self {
            store,
            policy,
            native_path,
            video_options,
            binary: Mutex::new(None),
            views: Mutex::new(HashMap::new()),
            current: Mutex::new(None),
            active: Mutex::new(HashMap::new()),
            replacements: Mutex::new(HashMap::new()),
            connecting: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
        }
    }

    pub fn panel(&self, apps: bool, prefer_host_browser: bool) -> Result<ViewPanel, Failure> {
        choose(
            self.policy,
            apps,
            prefer_host_browser,
            display_environment(std::env::consts::OS, &std::env::vars().collect(), false),
        )
    }

    pub fn create(&self, panel: ViewPanel, alias: Option<&str>) -> Result<View, Failure> {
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

    pub fn view(&self, id: &str) -> Result<View, Failure> {
        self.views
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| Failure::new("VIEW_NOT_FOUND"))
    }

    /// Update a stored view in place and return the new copy.
    pub fn update_view<F: FnOnce(&mut View)>(&self, id: &str, change: F) -> Result<View, Failure> {
        let mut views = self.views.lock().unwrap();
        let view = views
            .get_mut(id)
            .ok_or_else(|| Failure::new("VIEW_NOT_FOUND"))?;
        change(view);
        Ok(view.clone())
    }

    pub fn authenticate(&self, id: &str, generation: u64, secret: &str) -> Result<View, Failure> {
        let view = self.view(id)?;
        if view.generation != generation || !common::equal(&view.secret, secret) {
            return Err(Failure::new("VIEW_UNAUTHORIZED"));
        }
        Ok(view)
    }

    pub fn describe(&self, view: &View) -> Map<String, Value> {
        describe(view, now_ms())
    }

    pub fn session(&self, id: &str) -> Result<Arc<Session>, Failure> {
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

    fn automation(&self, session: &Session) -> Value {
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

    pub fn list_sessions(&self) -> Result<Value, Failure> {
        let ids: Vec<String> = self.active.lock().unwrap().keys().cloned().collect();
        let mut sessions = Vec::new();
        for id in ids {
            sessions.push(self.status(Some(&id), None)?);
        }
        Ok(json!({ "sessions": sessions }))
    }

    pub fn status(
        &self,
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
        if let Some(replacement) = self.replacements.lock().unwrap().get(&id).cloned() {
            let mut value = self.status(Some(&replacement), None)?;
            value["previous_session_id"] = json!(id);
            return Ok(value);
        }
        let session = self.session(&id)?;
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
                self.dispose(&session);
            }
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
            value["state"] = json!(state);
            if state == "ready" {
                value["next_step"] = json!("Reuse this session and its advertised automation capabilities. Prefer desktop_action for supported URL/app/UI operations; otherwise use action. Group fixed inputs into short sequences and use the returned observation for the next decision. Do not duplicate screenshots unless stale or insufficient. Respect human_paused and control; continue the pending task without chat confirmation.");
            } else if matches!(state.as_str(), "closed" | "failed" | "disconnected") {
                value["next_step"] = json!("The connection ended. Stop waiting and do not automatically reconnect or replay actions.");
            }
            value
        };
        Ok(value)
    }

    pub fn connect_saved(&self, name: &str, mode: &str, display: u32) -> Result<Value, Failure> {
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

    fn binary(&self) -> Result<std::path::PathBuf, Failure> {
        if let Some(binary) = self.binary.lock().unwrap().clone() {
            return Ok(binary);
        }
        let binary = native_binary(self.native_path.as_deref())?;
        *self.binary.lock().unwrap() = Some(binary.clone());
        Ok(binary)
    }

    fn video_options(&self) -> VideoOptions {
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
        &self,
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
        &self,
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

    fn dispose(&self, session: &Session) {
        session.closing.store(true, Ordering::SeqCst);
        session.native.close();
        session.release.lock().unwrap().take();
    }

    pub fn disconnect(&self, id: &str) -> Result<Value, Failure> {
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

    pub fn close(&self) {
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
import json, sys
if len(sys.argv) > 1 and sys.argv[1] == "doctor":
    print(json.dumps({
        "automation_protocol": "crossdesk-automation/1",
        "automation_terminal_protocol": "ansi/1",
        "automation_video_transport": "loopback-websocket/1",
        "automation_video_protocols": ["h264-annexb/1", "nv12/1"],
        "automation_video_decoders": ["auto", "software"],
    }))
    sys.exit(0)
failed = False
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "hello":
        print(json.dumps({"id": request["id"], "ok": True, "result": {
            "protocol": "crossdesk-automation/1",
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
        if failed:
            result = {"state": "failed", "error": "incorrect_password", "control": False}
        else:
            result = {"state": "ready", "frame_age_ms": 12, "display": 0,
                      "generation": 1, "geometry_epoch": 1, "control": True,
                      "capabilities": {"desktop": True, "input_ack": True}}
        print(json.dumps({"id": request["id"], "ok": True, "result": result}), flush=True)
    elif method == "disconnect":
        print(json.dumps({"id": request["id"], "ok": True, "result": {}}), flush=True)
        break
"#;

    fn agent_path() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("crossdesk-engine-{}.py", common::token()));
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
            std::env::temp_dir().join(format!("crossdesk-engine-store-{}", common::token()));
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
            "server": "api.crossdesk.cn",
            "port": 9099,
            "authorization": "control",
            "credential": "environment",
            "environment_variable": "CROSSDESK_ENGINE_TEST_PASSWORD",
        })
    }

    #[test]
    fn saved_devices_connect_and_disconnect() {
        let agent = agent_path();
        let (store, directory) = store_with(device("Mac", "123456789"));
        std::env::set_var("CROSSDESK_ENGINE_TEST_PASSWORD", "pässwörd");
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
        std::env::remove_var("CROSSDESK_ENGINE_TEST_PASSWORD");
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
        std::env::set_var("CROSSDESK_ENGINE_TEST_PASSWORD", "pw");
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
        std::env::remove_var("CROSSDESK_ENGINE_TEST_PASSWORD");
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
}
