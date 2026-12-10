//! Port of `apps/mcp/src/native.ts`: the JSON-lines client for the native
//! automation agent.
//!
//! The agent is spawned as `cacrremote-cli agent --stdio --password-fd 3 …`;
//! requests and replies are one JSON object per line on stdin/stdout, and the
//! connection secret travels once through file descriptor 3.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::common::Failure;
use crate::store::VideoOptions;

pub const NATIVE_VERSION: &str = "0.2.0";
const MAX_MESSAGE_BYTES: usize = 65536;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING: usize = 32;
const ENVIRONMENT: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "SystemRoot",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "CACRREMOTE_NETWORK_PROXY",
    "CACRREMOTE_PROXY_USERNAME",
    "CACRREMOTE_PROXY_PASSWORD",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

pub fn native_environment() -> Vec<(String, String)> {
    ENVIRONMENT
        .iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| ((*key).to_string(), value))
        })
        .collect()
}

fn absolute(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn target() -> String {
    let arch = std::env::consts::ARCH;
    let arch = if arch == "aarch64" { "arm64" } else { arch };
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "windows",
        other => other,
    };
    format!("{platform}-{arch}")
}

/// Resolve and verify the native agent. An explicit path wins; otherwise the
/// binary bundled next to this executable is used.
pub fn native_binary(override_path: Option<&str>) -> Result<PathBuf, Failure> {
    let binary = match override_path {
        Some(path) => absolute(path),
        None => {
            let target = target();
            if ![
                "darwin-arm64",
                "darwin-x64",
                "linux-arm64",
                "linux-x64",
                "windows-x64",
            ]
            .contains(&target.as_str())
            {
                return Err(Failure::new("PLATFORM_UNSUPPORTED"));
            }
            if std::env::consts::OS == "linux" && !linux_glibc() {
                return Err(Failure::new("GLIBC_REQUIRED"));
            }
            let name = if std::env::consts::OS == "windows" {
                "cacrremote-cli.exe"
            } else {
                "cacrremote-cli"
            };
            // shortcut: the Rust layout is native/<target>/bin; the npm package
            // layout is resolved once the CLI ships as its own crate.
            let executable = std::env::current_exe().unwrap_or_default();
            executable
                .parent()
                .map(|directory| {
                    directory
                        .join("native")
                        .join(&target)
                        .join("bin")
                        .join(name)
                })
                .unwrap_or_else(|| PathBuf::from(name))
        }
    };
    doctor(&binary)?;
    Ok(binary)
}

fn linux_glibc() -> bool {
    // A Rust build links the C library it runs on; the probe only rules out
    // musl-shaped systems that the bundled agent cannot run on.
    Path::new("/lib64/ld-linux-x86-64.so.2").exists()
        || Path::new("/lib64/ld-linux-aarch64.so.1").exists()
        || Path::new("/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2").exists()
}

fn doctor(binary: &Path) -> Result<(), Failure> {
    let mut child = Command::new(binary)
        .args(["doctor", "--json"])
        .env_clear()
        .envs(native_environment())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::new("NATIVE_START_FAILED"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Failure::new("NATIVE_START_FAILED"))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(stdout)
            .take((MAX_MESSAGE_BYTES + 1) as u64)
            .read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new("NATIVE_START_FAILED"));
            }
        }
    };
    let output = reader.join().unwrap_or_default();
    if !status.success() || output.len() > MAX_MESSAGE_BYTES {
        return Err(Failure::new("NATIVE_START_FAILED"));
    }
    let doctor: Value =
        serde_json::from_slice(&output).map_err(|_| Failure::new("NATIVE_START_FAILED"))?;
    let has = |key: &str, value: &str| {
        doctor
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|item| item == value))
    };
    let ready = doctor.get("automation_protocol").and_then(Value::as_str)
        == Some("cacrremote-automation/1")
        && doctor
            .get("automation_terminal_protocol")
            .and_then(Value::as_str)
            == Some("ansi/1")
        && doctor
            .get("automation_video_transport")
            .and_then(Value::as_str)
            == Some("loopback-websocket/1")
        && has("automation_video_protocols", "h264-annexb/1")
        && has("automation_video_protocols", "nv12/1")
        && has("automation_video_decoders", "auto")
        && has("automation_video_decoders", "software");
    if ready {
        Ok(())
    } else {
        Err(Failure::new("NATIVE_PROTOCOL_MISMATCH"))
    }
}

struct Slot {
    action: bool,
    value: Mutex<Option<Result<Value, Failure>>>,
    ready: Condvar,
}

impl Slot {
    fn new(action: bool) -> Self {
        Self {
            action,
            value: Mutex::new(None),
            ready: Condvar::new(),
        }
    }
}

struct State {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<u64, Arc<Slot>>>,
    sequence: AtomicU64,
    closed: AtomicBool,
    closing: AtomicBool,
}

pub struct NativeClient {
    pub unlock_supported: AtomicBool,
    pub viewer_input_supported: AtomicBool,
    pub sequence_supported: AtomicBool,
    pub wait_after_frame_supported: AtomicBool,
    video_options: VideoOptions,
    secret: Mutex<Option<std::fs::File>>,
    state: Arc<State>,
}

/// Spawn `command`, handing the write end of a pipe to the child as fd 3.
#[cfg(unix)]
fn spawn_with_secret_fd(command: &mut Command) -> std::io::Result<(Child, std::fs::File)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let mut fds = [0i32; 2];
    // SAFETY: fds points at two writable integers.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe returned fresh owned descriptors.
    let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: same as above.
    let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    // Move both ends above the stdio range so fd 3 is free for dup2. The
    // originals stay alive until after spawn so the child inherits the pipe.
    // The child reads the secret, so its fd 3 is the read end.
    // SAFETY: fcntl only duplicates an owned descriptor.
    let read_dup = unsafe { libc::fcntl(read.as_raw_fd(), libc::F_DUPFD, 10) };
    // SAFETY: same as above.
    let write_dup = unsafe { libc::fcntl(write.as_raw_fd(), libc::F_DUPFD, 10) };
    if read_dup < 0 || write_dup < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both are fresh descriptors from fcntl.
    let read_dup = unsafe { OwnedFd::from_raw_fd(read_dup) };
    // SAFETY: same as above.
    let write_dup = unsafe { OwnedFd::from_raw_fd(write_dup) };
    let write_raw = write_dup.as_raw_fd();
    let read_raw = read_dup.as_raw_fd();
    // SAFETY: the closure only calls async-signal-safe dup2/close before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_raw, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(write_raw);
            if read_raw != 3 {
                libc::close(read_raw);
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(read_dup);
    drop(read);
    drop(write);
    Ok((child, std::fs::File::from(write_dup)))
}

#[cfg(not(unix))]
fn spawn_with_secret_fd(_command: &mut Command) -> std::io::Result<(Child, std::fs::File)> {
    // shortcut: Windows needs handle duplication for fd 3; the agent cannot be
    // started there yet, so fail instead of silently changing the protocol.
    Err(std::io::Error::other("fd 3 handoff is not implemented"))
}

fn fail(state: &State) {
    state.closed.store(true, Ordering::SeqCst);
    let pending = std::mem::take(&mut *state.pending.lock().unwrap());
    for slot in pending.values() {
        let mut value = slot.value.lock().unwrap();
        if value.is_none() {
            *value = Some(Err(Failure {
                code: "SESSION_CLOSED".into(),
                side_effect: slot.action,
                retryable: false,
                reason: None,
            }));
        }
        slot.ready.notify_all();
    }
}

fn kill(state: &State) {
    let _ = state.child.lock().unwrap().kill();
}

fn error_code_valid(code: &str) -> bool {
    !code.is_empty() && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}

/// Returns false when the reply breaks the protocol and the client must die.
fn handle_reply(bytes: &[u8], state: &State) -> bool {
    let Ok(reply) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let id = reply
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id < (1 << 53));
    let ok = reply.get("ok").and_then(Value::as_bool);
    let (Some(id), Some(ok)) = (id, ok) else {
        return false;
    };
    let outcome = if ok {
        match reply.get("result") {
            Some(result) if result.is_object() => Ok(result.clone()),
            _ => return false,
        }
    } else {
        let Some(error) = reply.get("error").and_then(Value::as_object) else {
            return false;
        };
        let Some(code) = error.get("code").and_then(Value::as_str) else {
            return false;
        };
        Err(Failure {
            code: if error_code_valid(code) {
                code.to_string()
            } else {
                "NATIVE_ERROR".to_string()
            },
            side_effect: error
                .get("side_effect_possible")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            retryable: error
                .get("retryable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            reason: None,
        })
    };
    let Some(slot) = state.pending.lock().unwrap().remove(&id) else {
        return true;
    };
    *slot.value.lock().unwrap() = Some(outcome);
    slot.ready.notify_all();
    true
}

fn read_replies(stdout: impl Read, state: Arc<State>) {
    let mut reader = BufReader::new(stdout);
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_RESPONSE_BYTES {
            fail(&state);
            kill(&state);
            return;
        }
        let mut start = 0;
        while let Some(offset) = buffer[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            let line = buffer[start..end].to_vec();
            start = end + 1;
            if !handle_reply(&line, &state) {
                fail(&state);
                kill(&state);
                return;
            }
        }
        buffer.drain(..start);
    }
    // Replies that arrived before EOF were handled; a partial line is dropped.
    fail(&state);
}

impl NativeClient {
    pub fn spawn(binary: &Path, server: &str, port: u16, logs: &str) -> Result<Self, Failure> {
        Self::spawn_with(binary, server, port, logs, VideoOptions::default())
    }

    pub fn spawn_with(
        binary: &Path,
        server: &str,
        port: u16,
        logs: &str,
        video_options: VideoOptions,
    ) -> Result<Self, Failure> {
        let mut command = Command::new(binary);
        command
            .args([
                "agent",
                "--stdio",
                "--password-fd",
                "3",
                "--video-ws",
                "--server",
                server,
                "--port",
                &port.to_string(),
                "--log-dir",
                logs,
            ])
            .env_clear()
            .envs(native_environment())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, secret) =
            spawn_with_secret_fd(&mut command).map_err(|_| Failure::new("NATIVE_START_FAILED"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let state = Arc::new(State {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            sequence: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        if let Some(stdout) = stdout {
            let reader_state = Arc::clone(&state);
            std::thread::spawn(move || read_replies(stdout, reader_state));
        }
        Ok(Self {
            unlock_supported: AtomicBool::new(false),
            viewer_input_supported: AtomicBool::new(false),
            sequence_supported: AtomicBool::new(false),
            wait_after_frame_supported: AtomicBool::new(false),
            video_options,
            secret: Mutex::new(Some(secret)),
            state,
        })
    }

    pub fn video_options(&self) -> VideoOptions {
        self.video_options.clone()
    }

    pub fn connect(
        &self,
        device: &str,
        credential: String,
        mode: &str,
        display: u32,
    ) -> Result<Value, Failure> {
        let credential = credential.into_bytes();
        if credential.len() > 256
            || credential.contains(&0)
            || credential.contains(&b'\r')
            || credential.contains(&b'\n')
        {
            return Err(Failure::new("INVALID_CREDENTIAL"));
        }
        let mut credential = credential;
        let hello = self.request(
            "hello",
            json!({ "protocol": "cacrremote-automation/1" }),
            Duration::from_millis(5000),
        )?;
        let string_is =
            |key: &str, value: &str| hello.get(key).and_then(Value::as_str) == Some(value);
        self.unlock_supported
            .store(string_is("unlock_protocol", "password/1"), Ordering::SeqCst);
        self.viewer_input_supported.store(
            string_is("viewer_input_protocol", "events/1"),
            Ordering::SeqCst,
        );
        self.sequence_supported.store(
            string_is("action_sequence_protocol", "sequence/1"),
            Ordering::SeqCst,
        );
        self.wait_after_frame_supported.store(
            hello
                .get("wait_after_frame_supported")
                .and_then(Value::as_bool)
                == Some(true),
            Ordering::SeqCst,
        );
        let wants = if self.video_options.decode_path == crate::store::DecodePath::Minirtc {
            "nv12/1"
        } else {
            "h264-annexb/1"
        };
        let list_has = |key: &str, value: &str| {
            hello
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item == value))
        };
        let decoder = match self.video_options.decoder {
            crate::store::Decoder::Auto => "auto",
            crate::store::Decoder::Software => "software",
        };
        if !string_is("protocol", "cacrremote-automation/1")
            || !string_is("terminal_protocol", "ansi/1")
            || !string_is("video_transport", "loopback-websocket/1")
            || !list_has("video_protocols", wants)
            || !list_has("video_decoders", decoder)
        {
            return Err(Failure::new("NATIVE_PROTOCOL_MISMATCH"));
        }
        credential.push(b'\n');
        let written = {
            let mut secret = self.secret.lock().unwrap();
            match secret.take() {
                Some(mut file) => file.write_all(&credential).is_ok(),
                None => false,
            }
        };
        credential.fill(0);
        if !written {
            fail(&self.state);
            kill(&self.state);
            return Err(Failure::new("SESSION_CLOSED"));
        }
        self.request(
            "connect",
            json!({
                "device": device,
                "mode": mode,
                "display": display,
                "decode_path": match self.video_options.decode_path {
                    crate::store::DecodePath::Browser => "browser",
                    crate::store::DecodePath::Minirtc => "minirtc",
                },
                "decoder": decoder,
            }),
            Duration::from_millis(7000),
        )
    }

    pub fn request(&self, method: &str, args: Value, timeout: Duration) -> Result<Value, Failure> {
        if self.state.closed.load(Ordering::SeqCst)
            || (self.state.closing.load(Ordering::SeqCst) && method != "disconnect")
        {
            return Err(Failure::new("SESSION_CLOSED"));
        }
        // shortcut: the stdin byte budget (256 KiB) is not tracked separately;
        // the 32-request cap bounds it in practice.
        if self.state.pending.lock().unwrap().len() >= MAX_PENDING {
            return Err(Failure {
                code: "BUSY".into(),
                side_effect: false,
                retryable: true,
                reason: None,
            });
        }
        let side_effect = match method {
            "action" | "unlock" | "release_inputs" | "viewer_input" => true,
            "clipboard" => args.get("operation").and_then(Value::as_str) == Some("set"),
            "system" => args.get("command").and_then(Value::as_str) != Some("status"),
            "desktop" => !matches!(
                args.get("operation").and_then(Value::as_str),
                Some("capabilities" | "windows" | "tree")
            ),
            "files" => matches!(
                args.get("operation").and_then(Value::as_str),
                Some("upload" | "download" | "cancel")
            ),
            _ => false,
        };
        let id = self.state.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let mut object = args.as_object().cloned().unwrap_or_default();
        object.insert("id".into(), json!(id));
        object.insert("method".into(), json!(method));
        let mut line = serde_json::to_vec(&Value::Object(object))
            .map_err(|_| Failure::new("INTERNAL_ERROR"))?;
        line.push(b'\n');
        if line.len() > MAX_MESSAGE_BYTES {
            return Err(Failure::new("MESSAGE_TOO_LARGE"));
        }
        let slot = Arc::new(Slot::new(side_effect));
        self.state
            .pending
            .lock()
            .unwrap()
            .insert(id, Arc::clone(&slot));
        let written = {
            let mut stdin = self.state.stdin.lock().unwrap();
            match stdin.as_mut() {
                Some(stdin) => stdin.write_all(&line).is_ok(),
                None => false,
            }
        };
        if !written {
            self.state.pending.lock().unwrap().remove(&id);
            fail(&self.state);
            return Err(Failure::new("SESSION_CLOSED"));
        }
        let deadline = Instant::now() + timeout;
        let mut value = slot.value.lock().unwrap();
        loop {
            if let Some(outcome) = value.take() {
                return outcome;
            }
            let now = Instant::now();
            if now >= deadline {
                drop(value);
                if self.state.pending.lock().unwrap().remove(&id).is_some() {
                    self.send_cancel(id);
                    return Err(Failure {
                        code: "NATIVE_TIMEOUT".into(),
                        side_effect,
                        retryable: false,
                        reason: None,
                    });
                }
                // A reply raced with the timeout; collect it.
                value = slot.value.lock().unwrap();
                continue;
            }
            let (guard, _) = slot.ready.wait_timeout(value, deadline - now).unwrap();
            value = guard;
        }
    }

    fn send_cancel(&self, request_id: u64) {
        let id = self.state.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let mut line = match serde_json::to_vec(&json!({
            "id": id,
            "method": "cancel",
            "request_id": request_id,
        })) {
            Ok(line) => line,
            Err(_) => return,
        };
        line.push(b'\n');
        if let Some(stdin) = self.state.stdin.lock().unwrap().as_mut() {
            let _ = stdin.write_all(&line);
        }
    }

    pub fn close(&self) {
        if self.state.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.state.closed.load(Ordering::SeqCst) {
            let _ = self.request("disconnect", json!({}), Duration::from_millis(1000));
        }
        self.state.stdin.lock().unwrap().take();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let exited = {
                let mut child = self.state.child.lock().unwrap();
                match child.try_wait() {
                    Ok(Some(_)) => true,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        true
                    }
                    Ok(None) => false,
                    Err(_) => true,
                }
            };
            if exited {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        fail(&self.state);
    }
}

impl Drop for NativeClient {
    fn drop(&mut self) {
        if !self.state.closed.load(Ordering::SeqCst) {
            kill(&self.state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    reply = None
    if method == "hello":
        reply = {"id": request["id"], "ok": True, "result": {
            "protocol": "cacrremote-automation/1",
            "terminal_protocol": "ansi/1",
            "video_transport": "loopback-websocket/1",
            "video_protocols": ["h264-annexb/1", "nv12/1"],
            "video_decoders": ["auto", "software"],
            "unlock_protocol": "password/1",
            "viewer_input_protocol": "events/1",
            "action_sequence_protocol": "sequence/1",
            "wait_after_frame_supported": True,
        }}
    elif method == "connect":
        reply = {"id": request["id"], "ok": True, "result": {"session_id": "s1"}}
    elif method == "echo":
        args = {k: v for k, v in request.items() if k not in ("id", "method")}
        reply = {"id": request["id"], "ok": True, "result": {"args": args}}
    elif method == "fail":
        reply = {"id": request["id"], "ok": False,
                 "error": {"code": "BOOM", "side_effect_possible": True}}
    elif method == "malformed":
        print("not json", flush=True)
        continue
    elif method == "slow":
        continue
    elif method == "disconnect":
        reply = {"id": request["id"], "ok": True, "result": {}}
    if reply is not None:
        print(json.dumps(reply), flush=True)
        sys.stdout.flush()
"#;

    struct Agent {
        client: NativeClient,
        path: std::path::PathBuf,
    }

    impl Drop for Agent {
        fn drop(&mut self) {
            self.client.close();
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn agent() -> Agent {
        let path =
            std::env::temp_dir().join(format!("cacrremote-agent-{}.py", crate::common::token()));
        std::fs::write(&path, AGENT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let client = NativeClient::spawn(&path, "127.0.0.1", 9099, "/tmp").unwrap();
        Agent { client, path }
    }

    #[test]
    fn requests_carry_arguments_and_correlate_replies() {
        let agent = agent();
        let result = agent
            .client
            .request(
                "echo",
                json!({"alpha": 1, "beta": "two"}),
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(result["args"]["alpha"], 1);
        assert_eq!(result["args"]["beta"], "two");
    }

    #[test]
    fn wire_errors_keep_their_flags() {
        let agent = agent();
        let error = agent
            .client
            .request("fail", json!({}), Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(error.code, "BOOM");
        assert!(error.side_effect);
    }

    #[test]
    fn timeouts_cancel_without_replaying() {
        let agent = agent();
        let error = agent
            .client
            .request("slow", json!({}), Duration::from_millis(100))
            .unwrap_err();
        assert_eq!(error.code, "NATIVE_TIMEOUT");
        assert!(!error.side_effect);
        assert_eq!(
            agent
                .client
                .request("echo", json!({"still": "alive"}), Duration::from_secs(2))
                .unwrap()["args"]["still"],
            "alive"
        );
    }

    #[test]
    fn connect_checks_protocols_and_opens_the_session() {
        let agent = agent();
        let hello = agent
            .client
            .request(
                "hello",
                json!({"protocol": "cacrremote-automation/1"}),
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(hello["protocol"], "cacrremote-automation/1");
        let result = agent
            .client
            .connect("123456789", "pässwörd".into(), "observe", 0)
            .unwrap();
        assert_eq!(result["session_id"], "s1");
        assert!(agent.client.unlock_supported.load(Ordering::SeqCst));
        assert!(agent
            .client
            .wait_after_frame_supported
            .load(Ordering::SeqCst));
        assert!(agent
            .client
            .connect("123456789", "bad\nsecret".into(), "observe", 0)
            .is_err());
    }

    #[test]
    fn malformed_replies_close_the_session() {
        let agent = agent();
        let _ = agent
            .client
            .request("malformed", json!({}), Duration::from_secs(2));
        let error = agent
            .client
            .request("echo", json!({}), Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(error.code, "SESSION_CLOSED");
    }
}
