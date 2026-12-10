//! The `bridge --stdio` mode from `apps/cli/main.cpp`.
//!
//! The MCP server drives this process with one JSON object per line and gets
//! one reply per request plus `state`/`frame` events. Frame rendering, input
//! translation and the remote session are the already-ported pieces; this
//! module keeps the protocol and its bounds.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cacrremote_controller::controller_session::{ControllerSession, SessionOptions};
use cacrremote_terminal::{
    convert, lines, AnsiDetail, Grid, Input, Session as TerminalSession, Viewport,
};
use serde_json::{json, Value};

struct LastFrame {
    frame: cacrremote_terminal::DecodedFrame,
    generation: u64,
    frame_id: u64,
    queued: Instant,
}

use crate::terminal_io;

const MAX_LINE: usize = 65_536;
const MAX_INPUT: usize = 16_384;
const MAX_REPLIES: usize = 64;
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const FRAME_BUDGET: usize = 64 * 1024 * 1024;

pub(crate) struct Terminal<'a>(pub(crate) &'a mut ControllerSession);

impl TerminalSession for Terminal<'_> {
    fn key(&mut self, key: i32, down: bool) {
        self.0.key(key, down);
    }
    fn set_control(&mut self, enabled: bool) {
        self.0.set_control(enabled);
    }
    fn pointer(&mut self, x: f32, y: f32, flag: i32, wheel: i32) -> bool {
        self.0.pointer(x, y, flag, wheel)
    }
    fn text(&mut self, text: &[u8]) -> bool {
        self.0.text(&String::from_utf8_lossy(text))
    }
}

/// Protocol state and the session it drives; transport is owned by the caller.
pub struct Bridge {
    session: ControllerSession,
    options: SessionOptions,
    input: Input,
    viewport: Viewport,
    hello: bool,
    quit: bool,
    current: Option<Grid>,
    pending: Option<Grid>,
    awaiting: u64,
    last_frame: Option<LastFrame>,
    frame_sequence: u64,
    view_revision: u64,
    redraw: bool,
    replies: VecDeque<Value>,
    use_peer: bool,
}

impl Bridge {
    pub fn new(options: SessionOptions) -> Self {
        let viewport = Viewport {
            detail: AnsiDetail::Quadrant,
            ..Viewport::default()
        };
        Self {
            session: ControllerSession::new(),
            options,
            input: Input::new(),
            viewport,
            hello: false,
            quit: false,
            current: None,
            pending: None,
            awaiting: 0,
            last_frame: None,
            frame_sequence: 0,
            view_revision: 0,
            redraw: true,
            replies: VecDeque::new(),
            use_peer: false,
        }
    }

    /// Enables the real MiniRTC transport; tests keep it off.
    pub fn with_peer(mut self) -> Self {
        self.use_peer = true;
        self
    }

    pub fn session(&mut self) -> &mut ControllerSession {
        &mut self.session
    }

    pub fn quit(&self) -> bool {
        self.quit
    }

    pub fn status(&self) -> Value {
        let mut value = self.session.status();
        if let Some(object) = value.as_object_mut() {
            object.insert("command_mode".into(), json!(self.input.command_mode));
            object.insert("resume_control".into(), json!(self.input.control));
            object.insert("exit_requested".into(), json!(self.input.exit));
            object.insert("cell_aspect".into(), json!(self.viewport.cell_aspect));
        }
        value
    }

    fn reply(&mut self, value: Value) {
        if self.replies.len() < MAX_REPLIES {
            self.replies.push_back(value);
        } else {
            // The C++ bridge treats an exceeded queue as fatal.
            self.quit = true;
        }
    }

    /// Handles one line and queues its reply. `read_credential` runs only for
    /// `connect`; the process passes the dedicated secret descriptor.
    pub fn handle_line(
        &mut self,
        line: &[u8],
        read_credential: &mut dyn FnMut() -> Result<String, String>,
    ) {
        if line.len() > MAX_LINE {
            self.replies.push_back(json!({
                "id": null, "ok": false, "error": "message_too_large"
            }));
            self.quit = true;
            return;
        }
        let mut id = Value::Null;
        let outcome = (|| -> Result<(), String> {
            let request: Value =
                serde_json::from_slice(line).map_err(|_| "invalid_json".to_string())?;
            let object = request.as_object().ok_or("invalid_json")?;
            id = object.get("id").cloned().unwrap_or(Value::Null);
            if !id.is_i64() && !id.is_u64() {
                return Err("integer_request_id_required".into());
            }
            let method = object
                .get("method")
                .and_then(Value::as_str)
                .ok_or("invalid_json")?;
            if method == "hello" {
                if integer(object, "version", 1, 1, 0)? != 1 {
                    return Err("unsupported_version".into());
                }
                self.hello = true;
            } else if !self.hello {
                return Err("hello_required".into());
            } else if method == "viewport" {
                self.viewport_request(object)?;
            } else if method == "connect" {
                if self.session.connected()
                    || (!self.session.finished()
                        && self.session.status()["state"].as_str() != Some("idle"))
                {
                    return Err("session_active".into());
                }
                self.options.display = integer(object, "display", 0, 63, 0)?;
                let credential = read_credential()?;
                let device = object
                    .get("device")
                    .and_then(Value::as_str)
                    .ok_or("invalid_json")?
                    .to_string();
                if !self.use_peer {
                    return Err("transport_unavailable".into());
                }
                let config = cacrremote_client::controller_peer_config(&self.options);
                cacrremote_client::connect(
                    &mut self.session,
                    self.options.clone(),
                    &device,
                    &credential,
                    &config,
                )?;
                self.input.control = false;
                self.input.command_mode = false;
                self.input.center_x = 0.5;
                self.input.center_y = 0.5;
                self.last_frame = None;
                self.redraw = true;
                self.current = None;
                self.awaiting = 0;
            } else if method == "control" {
                self.input.control = boolean(object, "enabled", false)?;
                self.session
                    .set_control(self.input.control && !self.input.command_mode);
            } else if method == "input" {
                let text = object
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or("invalid_json")?;
                if text.len() > MAX_INPUT {
                    return Err("input_too_large".into());
                }
                self.feed(text.as_bytes());
                if self.input.exit {
                    self.quit = true;
                }
                if !self.input.error.is_empty() {
                    return Err(self.input.error.clone());
                }
            } else if method == "ack" {
                let frame_id = object
                    .get("frame_id")
                    .and_then(Value::as_u64)
                    .ok_or("invalid_frame_ack")?;
                let generation = object
                    .get("generation")
                    .and_then(Value::as_u64)
                    .ok_or("invalid_frame_ack")?;
                if generation == self.session.generation() && frame_id == self.awaiting {
                    self.current = self.pending.take();
                    self.awaiting = 0;
                }
            } else if method == "display" {
                if !self
                    .session
                    .select_display(integer(object, "index", 0, 63, 0)?, true)
                {
                    return Err("display_unavailable".into());
                }
                self.current = None;
                self.awaiting = 0;
            } else if method == "disconnect" {
                self.session.disconnect();
                self.input.control = false;
                self.input.command_mode = false;
                self.last_frame = None;
                self.current = None;
                self.awaiting = 0;
            } else if method == "exit" {
                self.quit = true;
            } else if method != "status" {
                return Err("unsupported_method".into());
            }
            Ok(())
        })();
        let reply = match outcome {
            Ok(()) => json!({
                "id": id, "ok": true, "version": 1, "status": self.status()
            }),
            Err(_) => json!({
                "id": id,
                "ok": false,
                "error": "invalid_request_or_unavailable_operation",
                "status": self.status(),
            }),
        };
        self.reply(reply);
    }

    fn viewport_request(&mut self, object: &serde_json::Map<String, Value>) -> Result<(), String> {
        let mut view = self.viewport;
        let mut options = self.options.clone();
        view.columns = integer(object, "columns", 1, 240, 80)?;
        view.rows = integer(object, "rows", 1, 100, 23)?;
        view.colors = integer(object, "colors", 8, 256, 24)?;
        if !matches!(view.colors, 8 | 24 | 256) {
            return Err("unsupported_colors".into());
        }
        view.utf8 = boolean(object, "utf8", true)?;
        view.cell_aspect = real(object, "cell_aspect", 0.2, 2.0, self.viewport.cell_aspect)?;
        if let Some(detail) = object.get("detail") {
            view.detail = match detail.as_str() {
                Some("half") => AnsiDetail::Half,
                Some("quadrant") => AnsiDetail::Quadrant,
                _ => return Err("invalid_ansi_detail".into()),
            };
        }
        options.fps = integer(object, "fps", 1, 30, 8)?;
        if let Some(quality) = object.get("quality") {
            quality_options(&mut options, quality.as_str().unwrap_or(""))?;
        }
        let zoom = integer(object, "zoom", 1, 32, self.input.zoom as i32)?;
        let native = boolean(object, "native", self.input.native)?;
        self.session.set_preview(
            options.fps,
            options.preview_width,
            options.preview_height,
            options.quality,
            options.max_bitrate_bps,
        )?;
        self.viewport = view;
        self.options = options;
        self.input.zoom = f64::from(zoom);
        self.input.native = native;
        self.redraw = true;
        self.current = None;
        self.awaiting = 0;
        Ok(())
    }

    fn feed(&mut self, bytes: &[u8]) {
        let Self {
            session,
            input,
            current,
            ..
        } = self;
        input.feed(bytes, &mut Terminal(session), current.as_ref());
    }

    /// Advances the remote session and emits at most one frame event.
    pub fn produce_frame(&mut self, now: Instant) -> Option<Value> {
        if self.input.view_revision != self.view_revision {
            self.view_revision = self.input.view_revision;
            self.redraw = true;
        }
        let mut fresh = false;
        if let Some(frame) = self.session.take_frame(None) {
            if frame.generation == self.session.generation() {
                self.last_frame = Some(LastFrame {
                    frame: cacrremote_terminal::DecodedFrame {
                        width: frame.width,
                        height: frame.height,
                        nv12: frame.nv12,
                    },
                    generation: frame.generation,
                    frame_id: frame.frame_id,
                    queued: frame.queued,
                });
                fresh = true;
            }
        }
        if self
            .last_frame
            .as_ref()
            .is_some_and(|frame| frame.generation != self.session.generation())
        {
            self.last_frame = None;
        }
        let frame = self.last_frame.as_ref()?;
        if !(fresh || self.redraw) {
            return None;
        }
        let mut viewport = self.viewport;
        viewport.zoom = self.input.zoom;
        viewport.native = self.input.native;
        viewport.center_x = self.input.center_x;
        viewport.center_y = self.input.center_y;
        let grid = convert(&frame.frame, viewport).ok()?;
        self.redraw = false;
        self.awaiting = self.frame_sequence + 1;
        self.frame_sequence = self.awaiting;
        let rendered: Vec<String> = lines(&grid)
            .iter()
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect();
        let event = json!({
            "event": "frame",
            "frame_id": self.awaiting,
            "decoded_frame_id": frame.frame_id,
            "generation": frame.generation,
            "columns": viewport.columns,
            "rows": viewport.rows,
            "cell_aspect": viewport.cell_aspect,
            "source_width": frame.frame.width,
            "source_height": frame.frame.height,
            "zoom": viewport.zoom,
            "native": viewport.native,
            "source_rect": [grid.source.x, grid.source.y, grid.source.width, grid.source.height],
            "detail": if viewport.detail == AnsiDetail::Quadrant { "quadrant" } else { "half" },
            "lines": rendered,
            "queue_ms": if fresh {
                now.duration_since(frame.queued).as_secs_f64() * 1000.0
            } else {
                0.0
            },
        });
        self.pending = Some(grid);
        Some(event)
    }

    pub fn take_reply(&mut self) -> Option<Value> {
        self.replies.pop_front()
    }

    pub fn reset_redraw(&mut self) {
        self.redraw = true;
    }
}

fn integer(
    object: &serde_json::Map<String, Value>,
    key: &str,
    low: i64,
    high: i64,
    fallback: i32,
) -> Result<i32, String> {
    let Some(value) = object.get(key) else {
        return Ok(fallback);
    };
    let number = value
        .as_i64()
        .ok_or_else(|| format!("{key} must be an integer"))?;
    if number < low || number > high {
        return Err(format!("{key} out of range"));
    }
    Ok(number as i32)
}

fn boolean(
    object: &serde_json::Map<String, Value>,
    key: &str,
    fallback: bool,
) -> Result<bool, String> {
    match object.get(key) {
        None => Ok(fallback),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("{key} must be boolean")),
    }
}

fn real(
    object: &serde_json::Map<String, Value>,
    key: &str,
    low: f64,
    high: f64,
    fallback: f64,
) -> Result<f64, String> {
    match object.get(key) {
        None => Ok(fallback),
        Some(value) => {
            let number = value
                .as_f64()
                .ok_or_else(|| format!("{key} must be a number"))?;
            if !number.is_finite() || number < low || number > high {
                return Err(format!("{key} out of range"));
            }
            Ok(number)
        }
    }
}

fn quality_options(options: &mut SessionOptions, name: &str) -> Result<(), String> {
    let (quality, width, height, bitrate) = match name {
        "low" => (0, 640, 360, 1_000_000),
        "balanced" => (1, 1280, 720, 2_500_000),
        "high" => (2, 1920, 1080, 6_000_000),
        "ultra" => (2, 3840, 2160, 12_000_000),
        _ => return Err("quality must be low, balanced, high or ultra".into()),
    };
    options.quality = quality;
    options.preview_width = width;
    options.preview_height = height;
    options.max_bitrate_bps = bitrate;
    Ok(())
}

/// Runs the stdio bridge until EOF or `exit`.
pub fn run(fd: i32, options: SessionOptions, credential_fd: i32) -> i32 {
    let mut bridge = Bridge::new(options).with_peer();
    let mut output = Output::new(fd);
    let _input_mode = match terminal_io::NonBlocking::new(0) {
        Ok(mode) => mode,
        Err(_) => return 1,
    };
    let started = Instant::now();
    let mut status_tick = started;
    let mut next = started;
    let mut buffer = Vec::new();
    let mut eof = false;
    let mut quit_deadline: Option<Instant> = None;
    let mut submitted_frames = 0u64;
    let mut writing_frame = false;

    while terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        bridge.session.tick(Instant::now());
        let now = Instant::now();
        if output.pump() && writing_frame {
            submitted_frames += 1;
            writing_frame = false;
        }
        if !bridge.quit {
            let mut bytes = [0u8; 8192];
            let count = terminal_io::read(0, &mut bytes);
            if count > 0 {
                buffer.extend_from_slice(&bytes[..count as usize]);
                if buffer.len() > MAX_LINE {
                    bridge.replies.push_back(json!({
                        "id": null, "ok": false, "error": "message_too_large"
                    }));
                    bridge.quit = true;
                }
            } else if count == 0 {
                eof = true;
            } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN)
                && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
            {
                bridge.quit = true;
            }
            for _ in 0..16 {
                let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else {
                    break;
                };
                let line: Vec<u8> = buffer.drain(..=end).collect();
                bridge.handle_line(&line[..end], &mut || read_secret(credential_fd));
                if bridge.quit {
                    break;
                }
            }
        }
        if eof && !buffer.contains(&b'\n') {
            if !buffer.is_empty() {
                bridge.replies.push_back(json!({
                    "id": null, "ok": false, "error": "incomplete_message"
                }));
                buffer.clear();
            }
            bridge.quit = true;
        }
        if bridge.quit && quit_deadline.is_none() {
            bridge.session.disconnect();
            quit_deadline = Some(now + Duration::from_secs(2));
        }
        if output.idle() {
            if let Some(reply) = bridge.take_reply() {
                if !output.put(format!("{reply}\n")) {
                    bridge.quit = true;
                }
            } else if bridge.quit {
                break;
            } else if bridge.hello() && now >= status_tick {
                let event = json!({
                    "event": "state",
                    "status": bridge.status(),
                    "output_bytes": output.bytes,
                    "submitted_frames": submitted_frames,
                    "elapsed_seconds": now.duration_since(started).as_secs_f64(),
                });
                if !output.put(format!("{event}\n")) {
                    bridge.quit = true;
                }
                status_tick = now + Duration::from_secs(1);
            } else if bridge.hello() && bridge.awaiting() == 0 && now >= next {
                next = now
                    + Duration::from_millis(1000 / u64::try_from(bridge.fps().max(1)).unwrap_or(1));
                if let Some(frame) = bridge.produce_frame(now) {
                    writing_frame = true;
                    if !output.put(format!("{frame}\n")) {
                        bridge.quit = true;
                    }
                }
            }
        }
        if quit_deadline.is_some_and(|deadline| now >= deadline) {
            break;
        }
        output.wait(if eof { -1 } else { 0 });
    }
    bridge.session.disconnect();
    if terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        130
    } else {
        0
    }
}

pub(crate) fn read_secret(fd: i32) -> Result<String, String> {
    if !(3..=1024).contains(&fd) {
        return Err("credential_fd must be a dedicated descriptor >= 3".into());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut secret = String::new();
    while Instant::now() < deadline
        && terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) == 0
    {
        if !terminal_io::wait_readable(fd, 20)? {
            continue;
        }
        let mut byte = 0u8;
        let count = terminal_io::read(fd, std::slice::from_mut(&mut byte));
        if count == 0 {
            return Ok(secret);
        }
        if count < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err("credential read failed".into());
        }
        if byte == b'\n' {
            return Ok(secret);
        }
        if byte == 0 || secret.len() >= 256 {
            return Err("invalid credentials".into());
        }
        secret.push(char::from(byte));
    }
    Err("credential channel timeout".into())
}

/// Rate-limited, bounded stdout writer.
pub(crate) struct Output {
    fd: i32,
    pending: Vec<u8>,
    offset: usize,
    byte_rate: f64,
    credit: f64,
    last: Instant,
    pub bytes: u64,
    _mode: terminal_io::NonBlocking,
}

impl Output {
    pub(crate) fn new(fd: i32) -> Self {
        let mode = terminal_io::NonBlocking::new(fd).expect("nonblocking stdout");
        Self {
            fd,
            pending: Vec::new(),
            offset: 0,
            byte_rate: 1_048_576.0,
            credit: 1_048_576.0,
            last: Instant::now(),
            bytes: 0,
            _mode: mode,
        }
    }

    pub(crate) fn idle(&self) -> bool {
        self.offset == self.pending.len()
    }

    pub(crate) fn put(&mut self, text: String) -> bool {
        self.put_bytes(text.into_bytes())
    }

    pub(crate) fn put_bytes(&mut self, bytes: Vec<u8>) -> bool {
        if !self.idle()
            || bytes.len() > MAX_OUTPUT
            || self.pending.len() + bytes.len() > FRAME_BUDGET
        {
            return false;
        }
        self.pending = bytes;
        self.offset = 0;
        true
    }

    pub(crate) fn pump(&mut self) -> bool {
        let now = Instant::now();
        self.credit = (self.credit + now.duration_since(self.last).as_secs_f64() * self.byte_rate)
            .min(1_048_576.0);
        self.last = now;
        if self.idle() {
            return false;
        }
        let size = (self.pending.len() - self.offset)
            .min(16_384)
            .min(self.credit as usize);
        if size == 0 {
            return false;
        }
        let count = terminal_io::write(self.fd, &self.pending[self.offset..self.offset + size]);
        if count < 0 {
            let error = std::io::Error::last_os_error().raw_os_error();
            if error != Some(libc::EAGAIN) && error != Some(libc::EINTR) {
                return false;
            }
        } else if count > 0 {
            self.offset += count as usize;
            self.credit -= f64::from(count as u32);
            self.bytes += count as u64;
        }
        self.offset == self.pending.len()
    }

    pub(crate) fn set_byte_rate(&mut self, rate: f64) {
        self.byte_rate = rate;
        self.last = Instant::now();
    }

    pub(crate) fn byte_rate(&self) -> f64 {
        self.byte_rate
    }

    pub(crate) fn wait(&self, input_fd: i32) {
        self.wait_with_timeout(input_fd, 5);
    }

    pub(crate) fn wait_with_timeout(&self, input_fd: i32, timeout: i32) {
        let output = if !self.idle() && self.credit >= 1.0 {
            self.fd
        } else {
            -1
        };
        terminal_io::wait_io(input_fd, output, timeout);
    }
}

impl Bridge {
    pub fn hello(&self) -> bool {
        self.hello
    }
    pub fn awaiting(&self) -> u64 {
        self.awaiting
    }
    pub fn fps(&self) -> i32 {
        self.options.fps
    }
}

#[cfg(test)]
mod tests {
    use super::Bridge;
    use cacrremote_controller::controller_session::SessionOptions;
    use serde_json::{json, Value};

    fn bridge() -> Bridge {
        Bridge::new(SessionOptions {
            log_directory: "/tmp".into(),
            ..SessionOptions::default()
        })
    }

    fn request(bridge: &mut Bridge, line: &str) -> Value {
        bridge.handle_line(line.as_bytes(), &mut || Ok(String::new()));
        bridge.take_reply().expect("reply")
    }

    #[test]
    fn hello_is_required_and_versioned() {
        let mut bridge = bridge();
        let early = request(&mut bridge, r#"{"id":1,"method":"status"}"#);
        assert_eq!(early["ok"], false);
        assert_eq!(early["error"], "invalid_request_or_unavailable_operation");
        assert_eq!(early["id"], 1);

        let wrong = request(&mut bridge, r#"{"id":2,"method":"hello","version":2}"#);
        assert_eq!(wrong["ok"], false);
        let ok = request(&mut bridge, r#"{"id":3,"method":"hello","version":1}"#);
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["version"], 1);
        let status = request(&mut bridge, r#"{"id":4,"method":"status"}"#);
        assert_eq!(status["ok"], true);
        assert_eq!(status["status"]["state"], "idle");
        assert_eq!(status["status"]["command_mode"], false);
    }

    #[test]
    fn viewport_applies_bounded_values() {
        let mut bridge = bridge();
        let _ = request(&mut bridge, r#"{"id":1,"method":"hello","version":1}"#);
        let bad = request(
            &mut bridge,
            r#"{"id":2,"method":"viewport","columns":80,"rows":23,"colors":16,"fps":8}"#,
        );
        assert_eq!(bad["ok"], false);
        let large = request(
            &mut bridge,
            r#"{"id":3,"method":"viewport","columns":241,"rows":23,"colors":24,"fps":8}"#,
        );
        assert_eq!(large["ok"], false);
        let ok = request(
            &mut bridge,
            r#"{"id":4,"method":"viewport","columns":100,"rows":30,"colors":256,"fps":15,"quality":"balanced","cell_aspect":0.5}"#,
        );
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["status"]["preview_fps"], 15);
        assert_eq!(ok["status"]["preview_quality"], 1);
        assert_eq!(ok["status"]["preview_width"], 1280);
    }

    #[test]
    fn invalid_requests_keep_the_request_id() {
        let mut bridge = bridge();
        let _ = request(&mut bridge, r#"{"id":1,"method":"hello","version":1}"#);
        for (id, line) in [
            (2, r#"{"id":2,"method":"nope"}"#),
            (3, r#"not json"#),
            (4, r#"{"id":4}"#),
            (5, r#"{"id":"text","method":"status"}"#),
        ] {
            let reply = request(&mut bridge, line);
            assert_eq!(reply["ok"], false);
            if id != 3 && id != 5 {
                assert_eq!(reply["id"], id);
            }
            assert!(reply.get("status").is_some() || reply["id"].is_null());
        }
        let oversized = request(
            &mut bridge,
            &json!({"id": 6, "method": "input", "data": "x".repeat(16_385)}).to_string(),
        );
        assert_eq!(oversized["ok"], false);
    }

    #[test]
    fn connect_without_a_transport_fails_cleanly() {
        let mut bridge = bridge();
        let _ = request(&mut bridge, r#"{"id":1,"method":"hello","version":1}"#);
        bridge.handle_line(
            br#"{"id":2,"method":"connect","device":"123456789"}"#,
            &mut || Ok(String::new()),
        );
        let reply = bridge.take_reply().expect("reply");
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["id"], 2);
        // The missing transport is reported as a generic unavailable operation.
    }

    #[test]
    fn acknowledgements_and_control_are_tracked() {
        let mut bridge = bridge();
        let _ = request(&mut bridge, r#"{"id":1,"method":"hello","version":1}"#);
        let ack = request(
            &mut bridge,
            r#"{"id":2,"method":"ack","frame_id":1,"generation":0}"#,
        );
        assert_eq!(ack["ok"], true);
        let control = request(&mut bridge, r#"{"id":3,"method":"control","enabled":true}"#);
        assert_eq!(control["ok"], true);
        assert_eq!(control["status"]["control"], true);
        let disconnect = request(&mut bridge, r#"{"id":4,"method":"disconnect"}"#);
        assert_eq!(disconnect["ok"], true);
    }
}
