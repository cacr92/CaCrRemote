//! Port of `apps/mcp/src/terminal.ts`: the private local channel that lets the
//! user's own terminal render frames and enter credentials.
//!
//! The channel is a Unix domain socket (Windows named pipes follow with the
//! platform unit); every request is one JSON line carrying the view's secret.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::common::{self, Failure};
use crate::engine::{now_ms, Sessions};
use crate::sessions::{View, ViewPanel};
use crate::store::Panel;

const MAX_REQUEST_BYTES: usize = 65536;
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;

pub struct TerminalPanel {
    sessions: Arc<Sessions>,
    closed: Arc<AtomicBool>,
    state: Mutex<Option<ServerState>>,
    frames: Arc<Mutex<std::collections::HashMap<String, u64>>>,
}

struct ServerState {
    endpoint: String,
    descriptor: String,
}

impl TerminalPanel {
    pub fn new(sessions: Arc<Sessions>) -> Self {
        Self {
            sessions,
            closed: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(None),
            frames: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    pub fn open(&self, view: &View) -> Result<Value, Failure> {
        self.start()?;
        let mut frames = self.frames.lock().unwrap();
        frames.retain(|id, _| self.sessions.view_exists(id));
        drop(frames);
        let mut value = Value::Object(self.sessions.describe(view));
        value["terminal_command"] = json!({
            "command": "cacrremote-mcp",
            "args": ["view", "--view", view.id, "--config-dir", self.sessions.store.directory],
        });
        value["next_step"] = json!("Show terminal_command to the user to run in a separate interactive terminal on this host. It displays the existing MCP session and accepts credentials locally. Never run it inside MCP stdio or capture its video into chat. Then wait with cacrremote_get_session(view_id, wait_ms: 25000).");
        Ok(value)
    }

    fn start(&self) -> Result<(), Failure> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        let mut state = self.state.lock().unwrap();
        if state.is_some() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            let server = start_unix(
                Arc::clone(&self.sessions),
                Arc::clone(&self.frames),
                Arc::clone(&self.closed),
            )?;
            *state = Some(server);
            Ok(())
        }
        #[cfg(not(unix))]
        {
            // shortcut: Windows named pipes arrive with the platform unit.
            Err(Failure::new("PLATFORM_UNSUPPORTED"))
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let state = self.state.lock().unwrap().take();
        if let Some(state) = state {
            let _ = std::fs::remove_file(&state.descriptor);
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(&state.endpoint);
            }
        }
        self.frames.lock().unwrap().clear();
    }
}

#[cfg(unix)]
fn start_unix(
    sessions: Arc<Sessions>,
    frames: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    closed: Arc<AtomicBool>,
) -> Result<ServerState, Failure> {
    use std::os::unix::net::UnixListener;

    let secret = common::token();
    let suffix: String = common::token().chars().take(20).collect();
    let endpoint = std::env::temp_dir().join(format!("cd-term-{suffix}.sock"));
    let endpoint_text = endpoint.to_string_lossy().to_string();
    let listener = UnixListener::bind(&endpoint).map_err(|_| Failure::new("PANEL_CLOSED"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600));
    }
    listener
        .set_nonblocking(true)
        .map_err(|_| Failure::new("PANEL_CLOSED"))?;
    let listener = Arc::new(listener);
    let accepting = Arc::clone(&listener);
    let accepting_sessions = Arc::clone(&sessions);
    let accepting_secret = secret.clone();
    std::thread::spawn(move || loop {
        if closed.load(Ordering::SeqCst) {
            break;
        }
        match accepting.accept() {
            Ok((stream, _)) => {
                let sessions = Arc::clone(&accepting_sessions);
                let secret = accepting_secret.clone();
                let frames = Arc::clone(&frames);
                std::thread::spawn(move || {
                    let _ = handle_unix(stream, &sessions, &secret, &frames);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    });
    let descriptor = sessions
        .store
        .directory
        .join(format!("terminal-{}-{suffix}.json", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&descriptor)?;
        file.write_all(
            serde_json::to_string(&json!({"endpoint": endpoint_text, "secret": secret}))
                .map_err(std::io::Error::other)?
                .as_bytes(),
        )?;
        file.flush()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&endpoint);
        return Err(Failure::new("CONFIG_WRITE_FAILED"));
    }
    Ok(ServerState {
        endpoint: endpoint_text,
        descriptor: descriptor.to_string_lossy().to_string(),
    })
}

#[cfg(unix)]
fn handle_unix(
    mut stream: std::os::unix::net::UnixStream,
    sessions: &Arc<Sessions>,
    secret: &str,
    frames: &Mutex<std::collections::HashMap<String, u64>>,
) -> std::io::Result<()> {
    use std::io::{BufRead, BufReader, Read, Write};

    stream.set_read_timeout(Some(Duration::from_secs(45)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let mut limited = (&mut reader).take(MAX_REQUEST_BYTES as u64);
    if limited.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let reply = match dispatch(sessions, secret, frames, &line) {
        Ok(result) => json!({"result": result}),
        Err(error) => json!({"error": common::failure(&error)}),
    };
    stream.write_all(format!("{reply}\n").as_bytes())?;
    stream.flush()
}

fn dispatch(
    sessions: &Arc<Sessions>,
    secret: &str,
    frames: &Mutex<std::collections::HashMap<String, u64>>,
    line: &str,
) -> Result<Value, Failure> {
    let request: Value =
        serde_json::from_str(line).map_err(|_| Failure::new("INVALID_ARGUMENT"))?;
    if request.get("secret").and_then(Value::as_str) != Some(secret) {
        return Err(Failure::new("PANEL_UNAUTHORIZED"));
    }
    let view_id = request
        .get("view_id")
        .and_then(Value::as_str)
        .filter(|id| crate::schema::id(id))
        .ok_or_else(|| Failure::new("INVALID_ARGUMENT"))?;
    let view = sessions.view(view_id)?;
    if view.panel != ViewPanel::Terminal
        || !matches!(sessions.policy, Panel::Auto | Panel::Terminal)
    {
        return Err(Failure::new("PANEL_POLICY_DENIED"));
    }
    sessions.update_view(&view.id, |view| view.last_seen = now_ms())?;
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
    if method == "frame" {
        let columns = args.get("columns").and_then(Value::as_u64);
        let rows = args.get("rows").and_then(Value::as_u64);
        let colors = args.get("colors").and_then(Value::as_u64);
        let aspect = args.get("cell_aspect").and_then(Value::as_f64);
        let valid = args.as_object().is_some_and(|fields| fields.len() == 4)
            && columns.is_some_and(|value| (1..=160).contains(&value))
            && rows.is_some_and(|value| (1..=60).contains(&value))
            && colors.is_some_and(|value| matches!(value, 8 | 24 | 256))
            && aspect.is_some_and(|value| value.is_finite() && (0.2..=2.0).contains(&value));
        if !valid {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        let now = now_ms();
        {
            let mut frames = frames.lock().unwrap();
            let recent = frames
                .get(&view.id)
                .is_some_and(|created| now.saturating_sub(*created) < 100);
            if recent {
                return Err(Failure {
                    code: "BUSY".into(),
                    side_effect: false,
                    retryable: true,
                    reason: None,
                });
            }
            frames.insert(view.id.clone(), now);
        }
        sessions.terminal_frame(&view, &args)
    } else if method == "detach" {
        sessions.update_view(&view.id, |view| view.ready = false)?;
        Ok(Value::Object(sessions.describe(&sessions.view(&view.id)?)))
    } else {
        sessions.ui_action(&view, &method, &args)
    }
}

pub struct TerminalClient {
    endpoint: String,
    secret: String,
    view: String,
}

impl TerminalClient {
    #[cfg(unix)]
    pub fn attach(directory: &str, view: &str) -> Result<Self, Failure> {
        if !crate::schema::id(view) {
            return Err(Failure::new("INVALID_ARGUMENT"));
        }
        let entries = std::fs::read_dir(directory).map_err(|_| Failure::new("PANEL_NOT_FOUND"))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !terminal_descriptor(&name) {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let (Some(endpoint), Some(secret)) = (
                value.get("endpoint").and_then(Value::as_str),
                value.get("secret").and_then(Value::as_str),
            ) else {
                continue;
            };
            let client = Self {
                endpoint: endpoint.to_string(),
                secret: secret.to_string(),
                view: view.to_string(),
            };
            if client.call("ready", &json!({}), 2000).is_ok() {
                return Ok(client);
            }
        }
        Err(Failure::new("PANEL_NOT_FOUND"))
    }

    #[cfg(not(unix))]
    pub fn attach(_directory: &str, _view: &str) -> Result<Self, Failure> {
        Err(Failure::new("PLATFORM_UNSUPPORTED"))
    }

    #[cfg(unix)]
    pub fn call(&self, method: &str, args: &Value, timeout_ms: u64) -> Result<Value, Failure> {
        use std::io::{BufRead, BufReader, Read, Write};

        let stream = std::os::unix::net::UnixStream::connect(&self.endpoint)
            .map_err(|_| Failure::new("PANEL_CLOSED"))?;
        stream
            .set_read_timeout(Some(Duration::from_millis(timeout_ms)))
            .ok();
        stream
            .set_write_timeout(Some(Duration::from_millis(timeout_ms)))
            .ok();
        let mut writer = stream
            .try_clone()
            .map_err(|_| Failure::new("PANEL_CLOSED"))?;
        let request = json!({
            "secret": self.secret,
            "view_id": self.view,
            "method": method,
            "args": args,
        });
        writer
            .write_all(format!("{request}\n").as_bytes())
            .map_err(|_| Failure::new("PANEL_CLOSED"))?;
        writer.flush().ok();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut limited = (&mut reader).take(MAX_REPLY_BYTES as u64);
        match limited.read_line(&mut line) {
            Ok(0) => Err(Failure::new("PANEL_CLOSED")),
            Ok(_) => {
                let reply: Value =
                    serde_json::from_str(&line).map_err(|_| Failure::new("INVALID_RESPONSE"))?;
                if let Some(error) = reply.get("error") {
                    return Err(Failure {
                        code: error
                            .get("code")
                            .and_then(Value::as_str)
                            .unwrap_or("INTERNAL_ERROR")
                            .to_string(),
                        side_effect: error
                            .get("side_effect_possible")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        retryable: error
                            .get("retryable")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        reason: error
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
                match reply.get("result") {
                    Some(result) if result.is_object() => Ok(result.clone()),
                    _ => Err(Failure::new("INVALID_RESPONSE")),
                }
            }
            Err(_) => Err(Failure::new("PANEL_TIMEOUT")),
        }
    }

    #[cfg(not(unix))]
    pub fn call(&self, _method: &str, _args: &Value, _timeout_ms: u64) -> Result<Value, Failure> {
        Err(Failure::new("PLATFORM_UNSUPPORTED"))
    }
}

/// `terminal-<pid>-<suffix>.json`.
fn terminal_descriptor(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("terminal-") else {
        return false;
    };
    let Some(rest) = rest.strip_suffix(".json") else {
        return false;
    };
    let Some((pid, suffix)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::terminal_descriptor;

    #[test]
    fn descriptors_match_only_the_panel_pattern() {
        assert!(terminal_descriptor("terminal-42-AbC_12-x.json"));
        assert!(!terminal_descriptor("terminal-.json"));
        assert!(!terminal_descriptor("terminal-x-1.json"));
        assert!(!terminal_descriptor("config.json"));
    }
}
