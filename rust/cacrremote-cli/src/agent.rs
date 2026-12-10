//! `agent --stdio` automation host, from `apps/cli/agent.cpp`.
//!
//! JSON-RPC on stdin/stdout; the remote session, protocol translation and
//! picture/terminal encoding are shared with the viewer and bridge.

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cacrremote_controller::controller_session::{AudioFrame, ControllerSession, SessionOptions};
use cacrremote_controller::frame_image::{
    encode_frame_image, frame_signature, image_base64, FrameImage, ImageRegion,
};
use cacrremote_controller::latest_frame::DecodedFrame;
use cacrremote_terminal::{convert, lines, AnsiDetail, Grid, Viewport};
use serde_json::{json, Value};

use crate::automation::{
    build_input_sequence, build_input_steps, build_unlock_steps, fields, flag, number, sequence,
    string, ImageRegion as ActionRegion, InputGeometry, Step, StepKind,
};
use crate::terminal_io;
use crate::video_server::{EncodedVideoFrame, VideoGrant, VideoServer};

const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const FRAME_RATES_MAX: i32 = 144;

type Job<T> = Receiver<Result<T, String>>;

struct Responses {
    fd: i32,
    queue: VecDeque<Vec<u8>>,
    offset: usize,
    bytes: usize,
    progressed: Instant,
    _mode: terminal_io::NonBlocking,
}

impl Responses {
    fn new(fd: i32) -> Option<Self> {
        Some(Self {
            fd,
            queue: VecDeque::new(),
            offset: 0,
            bytes: 0,
            progressed: Instant::now(),
            _mode: terminal_io::NonBlocking::new(fd).ok()?,
        })
    }

    fn put(&mut self, value: Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(&value).map_err(|_| "OPERATION_FAILED")?;
        line.push(b'\n');
        if line.len() > MAX_RESPONSE
            || self.queue.len() >= 64
            || self.bytes + line.len() > 8 * 1024 * 1024
        {
            return Err("OUTPUT_BACKPRESSURE".into());
        }
        if self.queue.is_empty() {
            self.progressed = Instant::now();
        }
        self.bytes += line.len();
        self.queue.push_back(line);
        Ok(())
    }

    fn empty(&self) -> bool {
        self.queue.is_empty()
    }

    fn pump(&mut self) -> Result<(), String> {
        let Some(front) = self.queue.front() else {
            return Ok(());
        };
        let size = (front.len() - self.offset).min(16_384);
        let count = terminal_io::write(self.fd, &front[self.offset..self.offset + size]);
        if count > 0 {
            self.offset += count as usize;
            self.bytes = self.bytes.saturating_sub(count as usize);
            self.progressed = Instant::now();
            if self.offset == front.len() {
                self.queue.pop_front();
                self.offset = 0;
            }
        } else if count < 0 {
            let error = std::io::Error::last_os_error().raw_os_error();
            if error != Some(libc::EAGAIN) && error != Some(libc::EINTR) {
                return Err("OUTPUT_CLOSED".into());
            }
        }
        if self.progressed.elapsed() > Duration::from_secs(10) {
            return Err("OUTPUT_TIMEOUT".into());
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Observation {
    id: String,
    generation: u64,
    epoch: u64,
    width: i32,
    height: i32,
    source_width: i32,
    source_height: i32,
    region: ImageRegion,
    created: Instant,
    signature: u64,
}

struct FrameWait {
    id: Value,
    observation: Observation,
    stable: bool,
    stable_ms: i32,
    signature: u64,
    frame: u64,
    after_frame: u64,
    deadline: Instant,
    changed: Instant,
}

struct RemoteJob {
    id: Value,
    request: u64,
    operation: String,
    write: bool,
    deadline: Instant,
}

struct AudioCapture {
    id: Value,
    target: usize,
    restore_enabled: bool,
    deadline: Instant,
    pcm: Vec<u8>,
}

struct Capture {
    id: Value,
    request: Value,
    preview: bool,
    deadline: Instant,
}

struct Encoding {
    capture: Capture,
    frame: Arc<DecodedFrame>,
    epoch: u64,
    cancelled: bool,
    result: Job<FrameImage>,
}

struct TerminalEncoding {
    id: Value,
    generation: u64,
    epoch: u64,
    queued: Instant,
    cancelled: bool,
    result: Job<Grid>,
}

struct RunningAction {
    id: Value,
    operation: String,
    generation: u64,
    epoch: u64,
    steps: Vec<Step>,
    remaining: VecDeque<Vec<Step>>,
    action_index: usize,
    action_count: usize,
    interval_ms: i32,
    sequence: bool,
    unacknowledged: bool,
    next: usize,
    submitted: bool,
    retain_input: bool,
    started: Instant,
    total_started: Instant,
    awaiting_ack: Option<Instant>,
}

struct Record {
    operation: String,
    arguments: String,
    result: Value,
    created: Instant,
}

/// Whether the method falls through to the shared `status` reply.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Quiet,
    Status,
}

pub struct Automation {
    session: ControllerSession,
    output: Responses,
    options: SessionOptions,
    credential_fd: i32,
    video: Option<VideoServer>,
    decode_path: String,
    decoder: String,
    hello: bool,
    connected_once: bool,
    allowed: bool,
    paused: bool,
    human_control: bool,
    human_owner: String,
    human_epoch: u64,
    epoch: u64,
    observation_sequence: u64,
    frame: Option<Arc<DecodedFrame>>,
    observations: VecDeque<Observation>,
    captures: VecDeque<Capture>,
    frame_waits: Vec<FrameWait>,
    remote_jobs: Vec<RemoteJob>,
    audio_capture: Option<AudioCapture>,
    encoding: Option<Encoding>,
    terminal_encoding: Option<TerminalEncoding>,
    action: Option<RunningAction>,
    records: VecDeque<Record>,
    preview: Value,
    preview_edge: i32,
    preview_time: Instant,
    input_lease: Instant,
    video_generation: u64,
    last_video_frame: u64,
    video_connected: bool,
    video_enabled: bool,
    video_cursor: Value,
    cursor_visible: bool,
    cursor_x: f32,
    cursor_y: f32,
}

impl Automation {
    pub fn new(
        output: i32,
        options: SessionOptions,
        credential_fd: i32,
        video: bool,
    ) -> Option<Self> {
        Some(Self {
            session: ControllerSession::new(),
            output: Responses::new(output)?,
            options,
            credential_fd,
            video: if video {
                Some(VideoServer::new().ok()?)
            } else {
                None
            },
            decode_path: "browser".into(),
            decoder: "auto".into(),
            hello: false,
            connected_once: false,
            allowed: false,
            paused: false,
            human_control: false,
            human_owner: String::new(),
            human_epoch: 0,
            epoch: 0,
            observation_sequence: 0,
            frame: None,
            observations: VecDeque::new(),
            captures: VecDeque::new(),
            frame_waits: Vec::new(),
            remote_jobs: Vec::new(),
            audio_capture: None,
            encoding: None,
            terminal_encoding: None,
            action: None,
            records: VecDeque::new(),
            preview: Value::Null,
            preview_edge: 960,
            preview_time: Instant::now(),
            input_lease: Instant::now(),
            video_generation: 0,
            last_video_frame: 0,
            video_connected: false,
            video_enabled: false,
            video_cursor: Value::Null,
            cursor_visible: false,
            cursor_x: 0.0,
            cursor_y: 0.0,
        })
    }

    pub fn run(&mut self) -> i32 {
        let Ok(_input_mode) = terminal_io::NonBlocking::new(0) else {
            return 1;
        };
        let mut buffer: Vec<u8> = Vec::new();
        let mut eof = false;
        let mut quit = false;
        let mut until: Option<Instant> = None;
        while terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            self.tick();
            if self.output.pump().is_err() {
                break;
            }
            self.pump_video();
            if !quit {
                let mut bytes = [0u8; 8192];
                let count = terminal_io::read(0, &mut bytes);
                if count > 0 {
                    buffer.extend_from_slice(&bytes[..count as usize]);
                } else if count == 0 {
                    eof = true;
                } else {
                    let error = std::io::Error::last_os_error().raw_os_error();
                    if error != Some(libc::EAGAIN) && error != Some(libc::EINTR) {
                        eof = true;
                    }
                }
                for _ in 0..16 {
                    if quit {
                        break;
                    }
                    let Some(end) = buffer.iter().position(|&byte| byte == b'\n') else {
                        if buffer.len() > 65_536 {
                            self.error(None, "MESSAGE_TOO_LARGE");
                            quit = true;
                        }
                        break;
                    };
                    if end > 65_536 {
                        self.error(None, "MESSAGE_TOO_LARGE");
                        quit = true;
                        break;
                    }
                    let line = String::from_utf8_lossy(&buffer[..end]).into_owned();
                    buffer.drain(..=end);
                    quit = self.handle_line(&line);
                }
                if !quit && buffer.len() > 128 * 1024 {
                    self.error(None, "INPUT_BACKPRESSURE");
                    quit = true;
                }
                if eof && !buffer.contains(&b'\n') {
                    if !buffer.is_empty() {
                        self.error(None, "INCOMPLETE_MESSAGE");
                    }
                    quit = true;
                }
            }
            if quit && until.is_none() {
                self.stop("CANCELLED");
                self.session.disconnect();
                self.pump_video();
                until = Some(Instant::now() + Duration::from_secs(2));
            }
            if quit && (self.output.empty() || until.is_some_and(|until| Instant::now() >= until)) {
                break;
            }
            terminal_io::wait_io(
                if quit { -1 } else { 0 },
                if self.output.empty() {
                    -1
                } else {
                    self.output.fd
                },
                5,
            );
        }
        self.session.disconnect();
        if terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            130
        } else {
            0
        }
    }

    fn status(&self) -> Value {
        let mut result = self.session.status();
        result["video"] = json!({"decode_path": self.decode_path, "decoder": self.decoder});
        result["video_output"]["enabled"] =
            json!(self.video.as_ref().is_some_and(VideoServer::enabled));
        result["video_output"]["protocol"] = json!(if self.decode_path == "minirtc" {
            "nv12/1"
        } else {
            "h264-annexb/1"
        });
        if let Some(video) = &self.video {
            let status = video.status();
            if let (Some(output), Some(status)) =
                (result["video_output"].as_object_mut(), status.as_object())
            {
                output.extend(status.clone());
            }
        }
        if self.decode_path == "minirtc" {
            result["video_output"]["received"] =
                json!(self.frame.as_ref().map_or(0, |frame| frame.frame_id));
            result["video_output"]["waiting_keyframe"] = json!(false);
            if let Some(output) = result["video_output"].as_object_mut() {
                output.remove("has_sps");
                output.remove("has_pps");
            }
        }
        result["transport_state"] = result["state"].clone();
        result["geometry_epoch"] = json!(self.epoch);
        result["cursor"] = self.cursor();
        result["human_paused"] = json!(self.paused);
        result["control_owner"] = json!(if self.human_control {
            "human"
        } else if !self.paused && self.session.control_enabled() {
            "agent"
        } else {
            "none"
        });
        result["human_view"] = json!(self.human_owner);
        result["human_input_epoch"] = json!(self.human_epoch);
        result["viewer_input_protocol"] = json!("events/1");
        result["control_allowed"] = json!(self.allowed);
        result["action_sequence_protocol"] = json!("sequence/1");
        result["wait_after_frame_supported"] = json!(true);
        result["frame_age_ms"] = self.frame.as_ref().map_or(Value::Null, |frame| {
            json!(frame.queued.elapsed().as_millis() as u64)
        });
        result["source_size"] = self.frame.as_ref().map_or(
            Value::Null,
            |frame| json!({"width": frame.width, "height": frame.height}),
        );
        if self.session.connected() {
            result["state"] = json!(if self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.generation == self.session.generation())
            {
                "ready"
            } else {
                "waiting_frame"
            });
        }
        result
    }

    fn cursor(&self) -> Value {
        let visible = self.cursor_visible
            && self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.generation == self.session.generation())
            && self.session.connected()
            && self.allowed
            && !self.paused
            && self.session.control_enabled();
        json!({
            "type": "cursor",
            "visible": visible,
            "x": self.cursor_x,
            "y": self.cursor_y,
            "generation": self.session.generation(),
            "geometry_epoch": self.epoch,
            "width": self.frame.as_ref().map_or(0, |frame| frame.width),
            "height": self.frame.as_ref().map_or(0, |frame| frame.height),
        })
    }

    fn pump_video(&mut self) {
        let Some(video) = &self.video else {
            return;
        };
        let generation = self.session.generation();
        let connected = self.session.connected();
        let decoded = self.decode_path == "minirtc";
        if generation != self.video_generation || connected != self.video_connected {
            video.bind(generation, decoded, connected);
            self.video_generation = generation;
            self.video_connected = connected;
            self.last_video_frame = 0;
        }
        let cursor = self.cursor();
        if cursor != self.video_cursor {
            video.cursor(cursor.clone());
            self.video_cursor = cursor;
        }
        let enabled = video.enabled();
        let key = video.take_keyframe_request();
        if enabled != self.video_enabled || key {
            self.session
                .set_video_output(enabled && !decoded, key && !decoded);
            self.video_enabled = enabled;
            self.last_video_frame = 0;
        }
        if !enabled {
            return;
        }
        if decoded {
            if let Some(frame) = &self.frame {
                if frame.generation == generation
                    && frame.queued.elapsed() <= Duration::from_secs(2)
                    && frame.frame_id != self.last_video_frame
                {
                    let _ = video.submit_decoded(clone_frame(frame));
                    self.last_video_frame = frame.frame_id;
                }
            }
        } else {
            for _ in 0..8 {
                let Some(frame) = self.session.take_encoded_video() else {
                    break;
                };
                let _ = video.submit_encoded(EncodedVideoFrame {
                    generation: frame.generation,
                    sequence: frame.sequence,
                    timestamp_us: frame.timestamp_us,
                    key: frame.key,
                    data: frame.data,
                });
            }
        }
    }

    fn reply(&mut self, id: &Value, value: Value) {
        let _ = self
            .output
            .put(json!({"id": id, "ok": true, "result": value}));
    }

    fn error(&mut self, id: Option<&Value>, code: &str) {
        self.error_side(id, code, false);
    }

    fn error_side(&mut self, id: Option<&Value>, code: &str, side_effect: bool) {
        let _ = self.output.put(json!({
            "id": id.cloned().unwrap_or(Value::Null),
            "ok": false,
            "error": {
                "code": code,
                "retryable": !side_effect && (code == "FRAME_TIMEOUT" || code == "BUSY"),
                "side_effect_possible": side_effect,
            }
        }));
    }

    fn finish_action(&mut self, error: Option<&str>) {
        let Some(mut action) = self.action.take() else {
            return;
        };
        let mut error = error.map(str::to_string);
        if error.is_some() {
            self.session.release_input();
        } else if !action.retain_input {
            self.session.release_action_input();
        }
        let remote = self.session.input_result().to_string();
        if error.is_none() && remote == "pending" {
            let since = *action.awaiting_ack.get_or_insert_with(Instant::now);
            if since.elapsed() < Duration::from_secs(2) {
                self.action = Some(action);
                return;
            }
            error = Some("REMOTE_ACK_TIMEOUT".into());
        }
        if error.is_none() && remote == "failed" {
            error = Some("REMOTE_INPUT_FAILED".into());
        }
        if error.is_some() {
            self.session.release_input();
        }
        if remote == "unsupported" {
            action.unacknowledged = true;
        }
        if error.is_none() {
            if let Some(steps) = action.remaining.pop_front() {
                action.steps = steps;
                action.action_index += 1;
                action.next = 0;
                action.awaiting_ack = None;
                self.session.begin_input(true);
                action.started =
                    Instant::now() + Duration::from_millis(action.interval_ms.max(0) as u64);
                self.action = Some(action);
                return;
            }
        }
        let pressed = self.session.has_pressed_input();
        if pressed {
            self.input_lease = Instant::now() + Duration::from_secs(15);
        }
        let mut result = json!({
            "status": if error.is_some() {
                if action.submitted { "outcome_unknown" } else { "failed_before_submit" }
            } else {
                "submitted"
            },
            "operation_id": action.operation,
            "remote_execution": if error.is_none() && action.unacknowledged { "unsupported" } else { &remote },
            "input_lease_ms": if pressed { 15000 } else { 0 },
            "generation": action.generation,
            "after_frame_id": self.frame.as_ref().map_or(0, |frame| frame.frame_id),
            "side_effect_possible": action.submitted,
            "retryable": false,
        });
        result["timing_ms"] = json!({"input": action.total_started.elapsed().as_millis() as u64});
        if action.sequence {
            result["sequence"] = json!({
                "action_count": action.action_count,
                "finished_actions": action.action_index + usize::from(error.is_none()),
            });
            if error.is_some() {
                result["sequence"]["stopped_at"] = json!(action.action_index);
            }
        }
        if let Some(error) = &error {
            result["error"] = json!(error);
        }
        for record in &mut self.records {
            if record.operation == action.operation {
                record.result = result.clone();
                break;
            }
        }
        self.reply(&action.id, result);
    }

    fn finish_audio(&mut self, error: Option<&str>) {
        let Some(capture) = self.audio_capture.take() else {
            return;
        };
        if self.session.connected() && self.session.audio_enabled() != capture.restore_enabled {
            let _ = self.session.set_audio(capture.restore_enabled);
        }
        if let Some(error) = error {
            self.error(Some(&capture.id), error);
            return;
        }
        let pcm_size = capture.pcm.len() as u32;
        let mut wave = Vec::with_capacity(44 + capture.pcm.len());
        wave.extend_from_slice(b"RIFF");
        wave.extend_from_slice(&(pcm_size + 36).to_le_bytes());
        wave.extend_from_slice(b"WAVEfmt ");
        wave.extend_from_slice(&16u32.to_le_bytes());
        wave.extend_from_slice(&1u16.to_le_bytes());
        wave.extend_from_slice(&1u16.to_le_bytes());
        wave.extend_from_slice(&48_000u32.to_le_bytes());
        wave.extend_from_slice(&96_000u32.to_le_bytes());
        wave.extend_from_slice(&2u16.to_le_bytes());
        wave.extend_from_slice(&16u16.to_le_bytes());
        wave.extend_from_slice(b"data");
        wave.extend_from_slice(&pcm_size.to_le_bytes());
        wave.extend_from_slice(&capture.pcm);
        self.reply(
            &capture.id,
            json!({
                "mime_type": "audio/wav",
                "data": image_base64(&wave),
                "duration_ms": capture.pcm.len() / 96,
                "sample_rate": 48000,
                "channels": 1,
            }),
        );
    }

    fn pump_audio(&mut self) {
        while let Some(frame) = self.session.take_audio() {
            let mut complete = false;
            if let Some(capture) = &mut self.audio_capture {
                let remaining = capture.target.saturating_sub(capture.pcm.len());
                let size = frame.pcm.len().min(remaining);
                capture.pcm.extend_from_slice(&frame.pcm[..size]);
                complete = capture.pcm.len() >= capture.target;
            }
            if let Some(video) = &self.video {
                if video.enabled() {
                    video.submit_audio(AudioFrame {
                        generation: frame.generation,
                        sequence: frame.sequence,
                        pcm: frame.pcm,
                    });
                }
            }
            if complete {
                self.finish_audio(None);
            }
        }
        let Some(capture) = &self.audio_capture else {
            return;
        };
        if !self.session.connected() {
            self.finish_audio(Some("SESSION_CLOSED"));
        } else if capture.pcm.len() >= capture.target {
            self.finish_audio(None);
        } else if Instant::now() >= capture.deadline {
            self.finish_audio(Some("AUDIO_UNAVAILABLE"));
        }
    }

    fn cancel_remote_jobs(&mut self, code: &str) {
        let jobs = std::mem::take(&mut self.remote_jobs);
        for job in jobs {
            self.finish_remote(job, Value::Null, Some(code));
        }
    }

    fn stop(&mut self, code: &str) {
        self.finish_audio(Some(code));
        self.finish_action(Some(code));
        self.cancel_remote_jobs(code);
        let captures = std::mem::take(&mut self.captures);
        for capture in captures {
            self.error(Some(&capture.id), code);
        }
        if let Some(encoding) = &mut self.encoding {
            if !encoding.cancelled {
                let id = encoding.capture.id.clone();
                encoding.cancelled = true;
                self.error(Some(&id), code);
            }
        }
        if let Some(encoding) = &mut self.terminal_encoding {
            if !encoding.cancelled {
                let id = encoding.id.clone();
                encoding.cancelled = true;
                self.error(Some(&id), code);
            }
        }
        self.observations.clear();
        let waits = std::mem::take(&mut self.frame_waits);
        for wait in waits {
            self.error(Some(&wait.id), code);
        }
        self.preview = Value::Null;
    }

    fn tick(&mut self) {
        let now = Instant::now();
        self.session.tick(now);
        self.pump_audio();
        if self.action.is_none() && self.session.has_pressed_input() && now >= self.input_lease {
            self.session.release_input();
        }
        let mut index = 0;
        while index < self.remote_jobs.len() {
            let result = self
                .session
                .take_remote_result(self.remote_jobs[index].request);
            let error = if !self.session.connected() {
                Some("SESSION_CLOSED")
            } else if now >= self.remote_jobs[index].deadline {
                Some("REMOTE_REQUEST_TIMEOUT")
            } else {
                None
            };
            if result.is_some() || error.is_some() {
                let job = self.remote_jobs.remove(index);
                self.finish_remote(job, result.unwrap_or(Value::Null), error);
            } else {
                index += 1;
            }
        }
        // Recycle only uniquely owned pixels; an encoder may still read them.
        let mut recycle = None;
        if let Some(frame) = &mut self.frame {
            if let Some(inner) = Arc::get_mut(frame) {
                recycle = Some(std::mem::take(&mut inner.nv12));
            }
        }
        let taken = self.session.take_frame(recycle.as_mut());
        if let Some(frame) = taken {
            if self.frame.as_ref().map_or(true, |previous| {
                previous.generation != frame.generation
                    || previous.width != frame.width
                    || previous.height != frame.height
            }) {
                self.bump_epoch();
            }
            self.frame = Some(Arc::new(frame));
        } else if let (Some(frame), Some(recycle)) = (&mut self.frame, recycle) {
            if let Some(inner) = Arc::get_mut(frame) {
                if inner.nv12.is_empty() {
                    inner.nv12 = recycle;
                }
            }
        }
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.generation != self.session.generation())
        {
            self.frame = None;
            self.bump_epoch();
        }
        if self.action.is_some() {
            let stale = !self.session.connected()
                || self.frame.is_none()
                || self.paused
                || !self.allowed
                || self.human_control
                || !self.session.control_enabled()
                || self.action.as_ref().is_some_and(|action| {
                    action.generation != self.session.generation() || action.epoch != self.epoch
                });
            if stale {
                self.finish_action(Some("SESSION_CHANGED"));
            }
            if self.action.as_ref().is_some_and(|action| {
                action.sequence && action.total_started.elapsed() >= Duration::from_secs(25)
            }) {
                self.finish_action(Some("SEQUENCE_TIMEOUT"));
            }
            let mut outcome: Option<Option<&'static str>> = None;
            while let Some(action) = self.action.as_mut() {
                if action.next >= action.steps.len() {
                    break;
                }
                let step = action.steps[action.next].clone();
                if action.started.elapsed() < Duration::from_millis(step.delay.max(0) as u64) {
                    break;
                }
                action.next += 1;
                action.submitted = true;
                let sent = match step.kind {
                    StepKind::Pointer => {
                        self.session.pointer(step.x, step.y, step.flag, step.wheel)
                    }
                    StepKind::Key => self.session.key(step.key, step.down),
                    StepKind::Text => self.session.text(&step.text),
                };
                if !sent {
                    outcome = Some(Some("ACTION_OUTCOME_UNKNOWN"));
                    break;
                }
                if step.kind == StepKind::Pointer {
                    self.cursor_x = step.x;
                    self.cursor_y = step.y;
                    self.cursor_visible = true;
                }
                if action.next == action.steps.len() {
                    outcome = Some(None);
                    break;
                }
            }
            if let Some(error) = outcome {
                self.finish_action(error);
            }
        }
        let mut index = 0;
        while index < self.frame_waits.len() {
            let changed = {
                let wait = &self.frame_waits[index];
                !self.session.connected()
                    || self.frame.is_none()
                    || wait.observation.generation != self.session.generation()
                    || wait.observation.epoch != self.epoch
            };
            if changed {
                let wait = self.frame_waits.remove(index);
                self.error(Some(&wait.id), "SESSION_CHANGED");
                continue;
            }
            let mut matched = false;
            if let Some(frame) = &self.frame {
                let wait = &mut self.frame_waits[index];
                if frame.frame_id > wait.after_frame
                    && frame.frame_id != wait.frame
                    && frame.queued.elapsed() <= Duration::from_secs(2)
                {
                    wait.frame = frame.frame_id;
                    let signature = frame_signature(frame, wait.observation.region).unwrap_or(0);
                    if signature != wait.signature {
                        wait.signature = signature;
                        wait.changed = now;
                    }
                    matched = if wait.stable {
                        now.duration_since(wait.changed).as_millis() as i32 >= wait.stable_ms
                    } else {
                        signature != wait.observation.signature
                    };
                }
            }
            if matched || now >= self.frame_waits[index].deadline {
                let wait = self.frame_waits.remove(index);
                let frame_id = self.frame.as_ref().map_or(0, |frame| frame.frame_id);
                self.reply(
                    &wait.id,
                    json!({
                        "matched": matched,
                        "wait_timed_out": !matched,
                        "generation": self.session.generation(),
                        "frame_id": frame_id,
                    }),
                );
            } else {
                index += 1;
            }
        }
        self.poll_terminal_encoding();
        self.poll_encoding();
        let mut index = 0;
        while index < self.captures.len() {
            let stale = self.captures[index]
                .request
                .get("generation")
                .is_some_and(|generation| generation.as_u64() != Some(self.session.generation()));
            let expired = now > self.captures[index].deadline || self.session.finished();
            if stale || expired {
                if let Some(capture) = self.captures.remove(index) {
                    self.error(
                        Some(&capture.id),
                        if self.session.finished() {
                            "NOT_READY"
                        } else if stale {
                            "STALE_OBSERVATION"
                        } else {
                            "FRAME_TIMEOUT"
                        },
                    );
                }
            } else {
                index += 1;
            }
        }
        if self.encoding.is_none()
            && !self.captures.is_empty()
            && self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.queued.elapsed() <= Duration::from_secs(2))
            && self.session.connected()
        {
            let ready = self.captures.iter().position(|capture| {
                capture.request.get("after_frame_id").map_or(true, |after| {
                    self.frame
                        .as_ref()
                        .is_some_and(|frame| Some(frame.frame_id) > after.as_u64())
                })
            });
            if let Some(position) = ready {
                if let Some(capture) = self.captures.remove(position) {
                    let id = capture.id.clone();
                    if self.encode(capture).is_err() {
                        self.error(Some(&id), "INVALID_REGION");
                    }
                }
            }
        }
    }

    fn bump_epoch(&mut self) {
        self.epoch += 1;
        self.cursor_visible = false;
        self.observations.clear();
        self.preview = Value::Null;
    }

    fn poll_terminal_encoding(&mut self) {
        let Some(job) = self.terminal_encoding.take() else {
            return;
        };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.terminal_encoding = Some(job);
                return;
            }
            Err(TryRecvError::Disconnected) => Err("FRAME_RENDER_FAILED".into()),
        };
        if job.cancelled {
            return;
        }
        let grid = match result {
            Ok(grid) => grid,
            Err(_) => {
                self.error(Some(&job.id), "FRAME_RENDER_FAILED");
                return;
            }
        };
        if !self.session.connected()
            || job.generation != self.session.generation()
            || job.epoch != self.epoch
        {
            self.error(Some(&job.id), "STALE_OBSERVATION");
            return;
        }
        if job.queued.elapsed() > Duration::from_secs(2) {
            self.error(Some(&job.id), "FRAME_TIMEOUT");
            return;
        }
        let mut cursor = Value::Null;
        if self.cursor()["visible"].as_bool() == Some(true) {
            let x = grid.content.x
                + (self.cursor_x * grid.content.width as f32)
                    .clamp(0.0, (grid.content.width - 1) as f32) as i32;
            let y = grid.content.y
                + (self.cursor_y * grid.content.height as f32)
                    .clamp(0.0, (grid.content.height - 1) as f32) as i32;
            cursor = json!({"column": x / grid.samples_x, "row": y / grid.samples_y});
        }
        let text: Vec<String> = lines(&grid)
            .iter()
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect();
        self.reply(
            &job.id,
            json!({
                "columns": grid.viewport.columns,
                "rows": grid.viewport.rows,
                "lines": text,
                "cursor": cursor,
                "generation": job.generation,
                "geometry_epoch": job.epoch,
            }),
        );
    }

    fn poll_encoding(&mut self) {
        let Some(job) = self.encoding.take() else {
            return;
        };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.encoding = Some(job);
                return;
            }
            Err(TryRecvError::Disconnected) => Err("IMAGE_ENCODING_FAILED".into()),
        };
        if job.cancelled {
            return;
        }
        let image = match result {
            Ok(image) => image,
            Err(_) => {
                self.error(Some(&job.capture.id), "IMAGE_ENCODING_FAILED");
                return;
            }
        };
        if self.frame.is_none()
            || job.epoch != self.epoch
            || job.frame.generation != self.session.generation()
        {
            self.error(Some(&job.capture.id), "STALE_OBSERVATION");
            return;
        }
        if job.frame.queued.elapsed() > Duration::from_secs(2) {
            self.error(Some(&job.capture.id), "FRAME_TIMEOUT");
            return;
        }
        let frame = &job.frame;
        let mut meta = json!({
            "generation": frame.generation,
            "geometry_epoch": job.epoch,
            "frame_id": frame.frame_id,
            "display_index": self.session.status()["display"],
            "source_size": {"width": frame.width, "height": frame.height},
            "source_rect": {
                "x": image.region.x, "y": image.region.y,
                "width": image.region.width, "height": image.region.height,
            },
            "image_size": {"width": image.width, "height": image.height},
            "frame_age_ms": frame.queued.elapsed().as_millis() as u64,
        });
        let mut result = json!({
            "mime_type": "image/png",
            "data": image_base64(&image.png),
            "metadata": meta,
        });
        if job.capture.preview {
            self.preview = result.clone();
            self.preview_time = frame.queued;
            self.preview_edge =
                number(&job.capture.request, "max_edge", 64, 960, 960).unwrap_or(960);
        } else {
            self.observation_sequence += 1;
            let observation_id = format!("obs_{}_{}", frame.generation, self.observation_sequence);
            meta["observation_id"] = json!(observation_id);
            result["metadata"] = meta;
            if self.observations.len() >= 32 {
                self.observations.pop_front();
            }
            self.observations.push_back(Observation {
                id: observation_id,
                generation: frame.generation,
                epoch: job.epoch,
                width: image.width,
                height: image.height,
                source_width: frame.width as i32,
                source_height: frame.height as i32,
                region: image.region,
                created: Instant::now(),
                signature: frame_signature(frame, image.region).unwrap_or(0),
            });
        }
        self.reply(&job.capture.id, result);
    }

    fn encode(&mut self, capture: Capture) -> Result<(), String> {
        let frame = Arc::clone(self.frame.as_ref().ok_or("FRAME_TIMEOUT")?);
        let mut region = ImageRegion::default();
        if let Some(value) = capture.request.get("region") {
            fields(value, &["x", "y", "width", "height"])?;
            region = ImageRegion {
                x: number(value, "x", 0, i64::from(frame.width) - 1, -1)?,
                y: number(value, "y", 0, i64::from(frame.height) - 1, -1)?,
                width: number(value, "width", 1, i64::from(frame.width), -1)?,
                height: number(value, "height", 1, i64::from(frame.height), -1)?,
            };
            if region.x < 0
                || region.y < 0
                || region.width < 1
                || region.height < 1
                || region.x > frame.width as i32 - region.width
                || region.y > frame.height as i32 - region.height
            {
                return Err("INVALID_REGION".into());
            }
        }
        let edge = number(
            &capture.request,
            "max_edge",
            64,
            if capture.preview { 960 } else { 2048 },
            if capture.preview { 960 } else { 1280 },
        )?;
        let epoch = self.epoch;
        let preview = capture.preview;
        let (sender, receiver) = channel();
        let worker = Arc::clone(&frame);
        thread::spawn(move || {
            let result = encode_frame_image(
                &worker,
                region,
                edge,
                if preview { 256 * 1024 } else { 2 * 1024 * 1024 },
            )
            .map_err(str::to_string);
            let _ = sender.send(result);
        });
        self.encoding = Some(Encoding {
            capture,
            frame,
            epoch,
            cancelled: false,
            result: receiver,
        });
        Ok(())
    }

    fn capture_frame(&mut self, request: &Value, id: &Value, preview: bool) -> Result<(), String> {
        fields(
            request,
            &[
                "id",
                "method",
                "region",
                "max_edge",
                "after_frame_id",
                "generation",
                "timeout_ms",
            ],
        )?;
        if !self.session.connected() {
            return Err("NOT_READY".into());
        }
        number(
            request,
            "max_edge",
            64,
            if preview { 960 } else { 2048 },
            if preview { 960 } else { 1280 },
        )?;
        if preview && request.get("region").is_some() {
            return Err("INVALID_REQUEST".into());
        }
        if request.get("after_frame_id").is_some() && request.get("generation").is_none() {
            return Err("GENERATION_REQUIRED".into());
        }
        let after_frame = sequence(request, "after_frame_id", 0)?;
        if request
            .get("generation")
            .is_some_and(|generation| generation.as_u64() != Some(self.session.generation()))
        {
            return Err("STALE_OBSERVATION".into());
        }
        if preview
            && self.frame.as_ref().is_some_and(|frame| {
                request.get("after_frame_id").is_some() && after_frame >= frame.frame_id
            })
        {
            let frame = self.frame.as_ref().ok_or("NOT_READY")?;
            self.reply(
                id,
                json!({
                    "unchanged": true,
                    "generation": frame.generation,
                    "frame_id": frame.frame_id,
                    "frame_age_ms": frame.queued.elapsed().as_millis() as u64,
                    "stale": frame.queued.elapsed() > Duration::from_secs(2),
                }),
            );
            return Ok(());
        }
        if preview
            && self.frame.as_ref().is_some_and(|frame| {
                !self.preview.is_null()
                    && self.preview_time.elapsed() <= Duration::from_secs(2)
                    && self.preview_edge == number(request, "max_edge", 64, 960, 960).unwrap_or(960)
                    && self.preview["metadata"]["generation"].as_u64() == Some(frame.generation)
                    && self.preview["metadata"]["frame_id"].as_u64() == Some(frame.frame_id)
            })
        {
            let mut cached = self.preview.clone();
            cached["metadata"]["frame_age_ms"] =
                json!(self.preview_time.elapsed().as_millis() as u64);
            self.reply(id, cached);
            return Ok(());
        }
        if self.captures.len() >= 16 {
            return Err("BUSY".into());
        }
        let timeout = number(request, "timeout_ms", 0, 5000, 2000)?;
        let capture = Capture {
            id: id.clone(),
            request: request.clone(),
            preview,
            deadline: Instant::now() + Duration::from_millis(timeout.max(0) as u64),
        };
        let available = self.frame.as_ref().is_some_and(|frame| {
            frame.generation == self.session.generation()
                && frame.queued.elapsed() <= Duration::from_secs(2)
                && (request.get("after_frame_id").is_none() || frame.frame_id > after_frame)
        });
        if self.encoding.is_none() && self.captures.is_empty() && available {
            return self.encode(capture);
        }
        if timeout == 0 {
            return Err(if self.encoding.is_some() || !self.captures.is_empty() {
                "BUSY"
            } else {
                "FRAME_TIMEOUT"
            }
            .into());
        }
        if preview {
            self.captures.push_back(capture);
        } else {
            let position = self
                .captures
                .iter()
                .position(|queued| queued.preview)
                .unwrap_or(self.captures.len());
            self.captures.insert(position, capture);
        }
        Ok(())
    }

    fn observe(&self, request: &Value) -> Result<Observation, String> {
        let id = string(request, "observation_id", 128)?;
        self.observations
            .iter()
            .find(|observation| observation.id == id)
            .filter(|observation| {
                observation.generation == self.session.generation()
                    && observation.epoch == self.epoch
                    && observation.created.elapsed() <= Duration::from_secs(30)
            })
            .cloned()
            .ok_or_else(|| "STALE_OBSERVATION".into())
    }

    fn finish_remote(&mut self, job: RemoteJob, reply: Value, error: Option<&str>) {
        self.session.forget_remote_request(job.request);
        let mut error = error.map(str::to_string);
        if error.is_none() && reply.get("ok").and_then(Value::as_bool) != Some(true) {
            error = Some("REMOTE_REQUEST_FAILED".into());
        }
        let mut result = if let Some(error) = &error {
            json!({
                "status": if job.write { "outcome_unknown" } else { "failed" },
                "error": error,
                "side_effect_possible": job.write,
            })
        } else {
            reply.get("result").cloned().unwrap_or_else(|| json!({}))
        };
        if error.is_some() {
            if let Some(reason) = reply.get("error").and_then(Value::as_str) {
                if !reason.is_empty()
                    && reason.len() <= 64
                    && reason
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
                {
                    result["remote_error"] = json!(reason);
                }
            }
        }
        if !job.operation.is_empty() {
            result["operation_id"] = json!(job.operation);
            for record in &mut self.records {
                if record.operation == job.operation {
                    record.result = result.clone();
                }
            }
        }
        self.reply(&job.id, result);
    }

    fn previous_remote(
        &mut self,
        request: &Value,
        id: &Value,
        operation: &str,
    ) -> Result<bool, String> {
        for record in &self.records {
            if record.operation != operation {
                continue;
            }
            let mut arguments = request.clone();
            if let Some(object) = arguments.as_object_mut() {
                object.remove("id");
            }
            let dumped = arguments.to_string();
            if record.arguments != dumped {
                return Err("OPERATION_ID_CONFLICT".into());
            }
            let result = record.result.clone();
            self.reply(id, result);
            return Ok(true);
        }
        Ok(false)
    }

    fn track_remote(
        &mut self,
        request: &Value,
        id: &Value,
        request_id: u64,
        write: bool,
        operation: &str,
    ) -> Result<(), String> {
        if request_id == 0 {
            return Err("NOT_READY".into());
        }
        if !operation.is_empty() {
            let mut arguments = request.clone();
            if let Some(object) = arguments.as_object_mut() {
                object.remove("id");
            }
            while self.records.len() >= 128 {
                self.records.pop_front();
            }
            self.records.push_back(Record {
                operation: operation.to_string(),
                arguments: arguments.to_string(),
                result: json!({"status": "in_progress", "operation_id": operation}),
                created: Instant::now(),
            });
        }
        self.remote_jobs.push(RemoteJob {
            id: id.clone(),
            request: request_id,
            operation: operation.to_string(),
            write,
            deadline: Instant::now() + Duration::from_secs(5),
        });
        Ok(())
    }

    fn input_observation(&self, request: &Value) -> Result<Observation, String> {
        if !self.allowed || self.paused || !self.session.control_enabled() {
            return Err("CONTROL_DENIED".into());
        }
        if !self.session.connected()
            || self.frame.as_ref().map_or(true, |frame| {
                frame.queued.elapsed() > Duration::from_secs(2)
            })
        {
            return Err("NOT_READY".into());
        }
        if self.action.is_some() {
            return Err("BUSY".into());
        }
        self.observe(request)
    }

    fn start_action(&mut self, request: &Value, id: &Value, unlock: bool) -> Result<(), String> {
        if unlock {
            fields(
                request,
                &["id", "method", "operation_id", "observation_id", "password"],
            )?;
        } else {
            fields(
                request,
                &["id", "method", "operation_id", "observation_id", "action"],
            )?;
        }
        let operation = string(request, "operation_id", 128)?;
        let arguments = json!({
            "observation_id": request.get("observation_id").cloned().unwrap_or(Value::Null),
            "action": if unlock {
                json!({"type": "unlock"})
            } else {
                request.get("action").cloned().unwrap_or(Value::Null)
            },
        })
        .to_string();
        for record in &self.records {
            if record.operation == operation {
                if record.arguments != arguments {
                    return Err("OPERATION_ID_CONFLICT".into());
                }
                let result = record.result.clone();
                self.reply(id, result);
                return Ok(());
            }
        }
        let observation = self.input_observation(request)?;
        let action = request.get("action").cloned().unwrap_or(Value::Null);
        let action_type = if unlock {
            "type_text".to_string()
        } else {
            string(&action, "type", 32)?
        };
        let text_input = self.session.status()["text_input"].as_bool() == Some(true);
        if action_type == "type_text" && !text_input {
            return Err("TEXT_INPUT_UNSUPPORTED".into());
        }
        let mut running = RunningAction {
            id: id.clone(),
            operation: operation.clone(),
            generation: observation.generation,
            epoch: observation.epoch,
            steps: Vec::new(),
            remaining: VecDeque::new(),
            action_index: 0,
            action_count: 1,
            interval_ms: 0,
            sequence: false,
            unacknowledged: false,
            next: 0,
            submitted: false,
            retain_input: false,
            started: Instant::now(),
            total_started: Instant::now(),
            awaiting_ack: None,
        };
        let geometry = InputGeometry {
            width: observation.width,
            height: observation.height,
            source_width: observation.source_width,
            source_height: observation.source_height,
            region: ActionRegion {
                x: observation.region.x,
                y: observation.region.y,
                width: observation.region.width,
                height: observation.region.height,
            },
        };
        if action_type == "sequence" {
            if self.session.has_pressed_input() {
                return Err("INPUT_HELD".into());
            }
            let groups = build_input_sequence(&action, &geometry)?;
            for group in &groups {
                for step in group {
                    if step.kind == StepKind::Text && !text_input {
                        return Err("TEXT_INPUT_UNSUPPORTED".into());
                    }
                }
            }
            running.sequence = true;
            running.action_count = groups.len();
            running.interval_ms = number(&action, "interval_ms", 0, 500, 100)?;
            let mut groups = groups;
            running.steps = if groups.is_empty() {
                Vec::new()
            } else {
                groups.remove(0)
            };
            running.remaining = groups.into_iter().collect();
        } else if unlock {
            let secret = string(request, "password", 256)?;
            let macos = self.session.status()["platform"].as_str() == Some("macos");
            running.steps = build_unlock_steps(&secret, macos)?;
        } else {
            running.steps = build_input_steps(&action, &geometry)?;
        }
        if unlock {
            self.session.release_input();
        }
        running.retain_input = action_type == "key_down" || action_type == "mouse_down";
        if action_type == "type_text" && self.session.has_pressed_input() {
            return Err("INPUT_HELD".into());
        }
        let mut index = 0;
        while index < running.steps.len() {
            let step = &running.steps[index];
            if step.kind == StepKind::Key
                && self.session.key_pressed(step.key)
                && action_type != "key_up"
            {
                let modifier = matches!(step.key, 16 | 17 | 18 | 91);
                if action_type != "key_down" && !modifier {
                    return Err("KEY_ALREADY_HELD".into());
                }
                running.steps.remove(index);
                continue;
            }
            if step.kind == StepKind::Pointer
                && self.session.button_pressed(step.flag)
                && action_type == "mouse_down"
            {
                running.steps.remove(index);
                continue;
            }
            if step.kind == StepKind::Pointer
                && matches!(step.flag, 1 | 3 | 5)
                && self.session.button_pressed(step.flag)
                && action_type != "mouse_down"
            {
                return Err("BUTTON_ALREADY_HELD".into());
            }
            index += 1;
        }
        if action_type == "key_down"
            && !running.steps.is_empty()
            && self.session.status()["held_key_codes"]
                .as_array()
                .map_or(0, Vec::len)
                >= 32
        {
            return Err("INPUT_LIMIT".into());
        }
        while self.records.len() >= 128
            || self
                .records
                .front()
                .is_some_and(|record| record.created.elapsed() > Duration::from_secs(300))
        {
            self.records.pop_front();
        }
        self.records.push_back(Record {
            operation,
            arguments,
            result: json!({"status": "in_progress"}),
            created: Instant::now(),
        });
        self.session.begin_input(true);
        running.started = Instant::now();
        running.total_started = running.started;
        self.action = Some(running);
        Ok(())
    }

    fn read_credential(&self) -> Result<String, String> {
        if !(3..=1024).contains(&self.credential_fd) {
            return Err("CREDENTIAL_CHANNEL_INVALID".into());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut secret = String::new();
        while terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) == 0
            && Instant::now() < deadline
        {
            if !terminal_io::wait_readable(self.credential_fd, 10).unwrap_or(false) {
                continue;
            }
            let mut byte = 0u8;
            let count = terminal_io::read(self.credential_fd, std::slice::from_mut(&mut byte));
            if count == 0 || (count == 1 && byte == b'\n') {
                return Ok(secret);
            }
            if count < 0 {
                let error = std::io::Error::last_os_error().raw_os_error();
                if error == Some(libc::EINTR) || error == Some(libc::EAGAIN) {
                    continue;
                }
                return Err("CREDENTIAL_CHANNEL_FAILED".into());
            }
            if byte == 0 || secret.len() >= 256 {
                return Err("INVALID_CREDENTIAL".into());
            }
            secret.push(char::from(byte));
        }
        Err("CREDENTIAL_TIMEOUT".into())
    }

    fn handle_line(&mut self, line: &str) -> bool {
        let request: Value = match serde_json::from_str(line) {
            Ok(request) => request,
            Err(_) => {
                self.error(None, "INVALID_REQUEST");
                return false;
            }
        };
        self.handle(&request)
    }

    fn handle(&mut self, request: &Value) -> bool {
        if !request.is_object()
            || request
                .get("id")
                .and_then(Value::as_i64)
                .map_or(true, |id| id < 0)
            || request.get("method").and_then(Value::as_str).is_none()
        {
            self.error(None, "INVALID_REQUEST");
            return false;
        }
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request["method"].as_str().unwrap_or_default().to_string();
        match self.dispatch(request, &id) {
            Ok(Flow::Quiet) => false,
            Ok(Flow::Status) => {
                self.pump_video();
                let status = self.status();
                self.reply(&id, status);
                method == "exit"
            }
            Err(code) => {
                self.error(Some(&id), &code);
                false
            }
        }
    }

    fn dispatch(&mut self, request: &Value, id: &Value) -> Result<Flow, String> {
        let method = string(request, "method", 32)?;
        if method == "hello" {
            fields(request, &["id", "method", "protocol"])?;
            if string(request, "protocol", 64)? != "cacrremote-automation/1" {
                return Err("VERSION_MISMATCH".into());
            }
            self.hello = true;
            self.reply(
                id,
                json!({
                    "protocol": "cacrremote-automation/1",
                    "image_formats": ["image/png"],
                    "video_protocols": ["h264-annexb/1", "nv12/1"],
                    "video_decoders": ["auto", "software"],
                    "video_transport": "loopback-websocket/1",
                    "terminal_protocol": "ansi/1",
                    "unlock_protocol": "password/1",
                    "viewer_input_protocol": "events/1",
                    "action_completion": "submitted",
                    "action_sequence_protocol": "sequence/1",
                    "wait_after_frame_supported": true,
                    "max_request_bytes": 65536,
                    "max_response_bytes": MAX_RESPONSE,
                    "operation_cache_entries": 128,
                    "operation_cache_ms": 300000,
                    "human_pause": true,
                }),
            );
            return Ok(Flow::Quiet);
        }
        if !self.hello {
            return Err("HELLO_REQUIRED".into());
        }
        match method.as_str() {
            "connect" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "device",
                        "display",
                        "mode",
                        "decode_path",
                        "decoder",
                    ],
                )?;
                if self.connected_once {
                    return Err("NEW_PROCESS_REQUIRED".into());
                }
                let device = string(request, "device", 9)?;
                if device.len() != 9 || !device.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err("INVALID_DEVICE".into());
                }
                let mode = if request.get("mode").is_some() {
                    string(request, "mode", 8)?
                } else {
                    "observe".into()
                };
                if mode != "observe" && mode != "control" {
                    return Err("INVALID_MODE".into());
                }
                self.options.display = number(request, "display", 0, 63, 0)?;
                let path = if request.get("decode_path").is_some() {
                    string(request, "decode_path", 16)?
                } else {
                    "browser".into()
                };
                let decoder = if request.get("decoder").is_some() {
                    string(request, "decoder", 16)?
                } else {
                    "auto".into()
                };
                if (path != "browser" && path != "minirtc")
                    || (decoder != "auto" && decoder != "software")
                {
                    return Err("INVALID_VIDEO_CONFIG".into());
                }
                self.decode_path = path;
                self.decoder = decoder;
                self.options.hardware_acceleration = self.decoder != "software";
                let credential = self.read_credential()?;
                self.connected_once = true;
                self.paused = false;
                self.allowed = mode == "control";
                let peer = cacrremote_client::controller_peer_config(&self.options);
                cacrremote_client::connect(
                    &mut self.session,
                    self.options.clone(),
                    &device,
                    &credential,
                    &peer,
                )?;
                self.session.set_control(self.allowed);
            }
            "screenshot" | "preview" => {
                self.capture_frame(request, id, method == "preview")?;
                return Ok(Flow::Quiet);
            }
            "action" => {
                self.start_action(request, id, false)?;
                return Ok(Flow::Quiet);
            }
            "release_inputs" => {
                fields(request, &["id", "method"])?;
                if self.human_control {
                    return Err("HUMAN_CONTROL_ACTIVE".into());
                }
                self.finish_action(Some("CANCELLED"));
                self.session.release_input();
            }
            "desktop" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "operation",
                        "operation_id",
                        "pid",
                        "max_nodes",
                        "max_depth",
                        "snapshot_id",
                        "element_id",
                        "application",
                        "url",
                        "value",
                    ],
                )?;
                let command = string(request, "operation", 16)?;
                let write = command != "capabilities" && command != "windows" && command != "tree";
                if write
                    && !matches!(
                        command.as_str(),
                        "activate" | "press" | "focus" | "set_value" | "launch" | "open_url"
                    )
                {
                    return Err("INVALID_ARGUMENT".into());
                }
                let operation = if write {
                    string(request, "operation_id", 128)?
                } else {
                    String::new()
                };
                if write && self.previous_remote(request, id, &operation)? {
                    return Ok(Flow::Quiet);
                }
                if write && (!self.allowed || self.paused || !self.session.control_enabled()) {
                    return Err("CONTROL_DENIED".into());
                }
                if write && (self.action.is_some() || self.session.has_pressed_input()) {
                    return Err("INPUT_HELD".into());
                }
                if self.session.status()["capabilities"]
                    .get("desktop")
                    .and_then(Value::as_bool)
                    != Some(true)
                {
                    return Err("UI_AUTOMATION_UNSUPPORTED".into());
                }
                if self.remote_jobs.len() >= 16 {
                    return Err("BUSY".into());
                }
                let mut arguments = request.clone();
                if let Some(object) = arguments.as_object_mut() {
                    object.remove("id");
                    object.remove("method");
                    object.remove("operation_id");
                }
                let remote = self.session.request_remote("desktop", arguments);
                self.track_remote(request, id, remote, write, &operation)?;
                return Ok(Flow::Quiet);
            }
            "system" => {
                fields(request, &["id", "method", "command", "operation_id"])?;
                let command = string(request, "command", 16)?;
                if !matches!(command.as_str(), "status" | "lock" | "send_sas") {
                    return Err("INVALID_ARGUMENT".into());
                }
                let write = command != "status";
                if write && (!self.allowed || self.paused || !self.session.control_enabled()) {
                    return Err("CONTROL_DENIED".into());
                }
                if self.session.status()["capabilities"]
                    .get("system")
                    .and_then(Value::as_bool)
                    != Some(true)
                {
                    return Err("SYSTEM_UNSUPPORTED".into());
                }
                let operation = if write {
                    string(request, "operation_id", 128)?
                } else {
                    String::new()
                };
                if write && self.previous_remote(request, id, &operation)? {
                    return Ok(Flow::Quiet);
                }
                if self.remote_jobs.len() >= 16 {
                    return Err("BUSY".into());
                }
                let remote = self
                    .session
                    .request_remote("system", json!({"operation": command}));
                self.track_remote(request, id, remote, write, &operation)?;
                return Ok(Flow::Quiet);
            }
            "files" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "operation",
                        "operation_id",
                        "path",
                        "paths",
                        "destination",
                        "request_id",
                        "offset",
                    ],
                )?;
                let operation = string(request, "operation", 16)?;
                let existing = matches!(
                    operation.as_str(),
                    "status" | "cancel" | "list_result" | "list_cancel"
                );
                if !self.allowed || (!existing && (self.paused || !self.session.control_enabled()))
                {
                    return Err("CONTROL_DENIED".into());
                }
                let mut files = request.clone();
                if let Some(object) = files.as_object_mut() {
                    object.remove("id");
                    object.remove("method");
                }
                let result = self.session.files(&files)?;
                self.reply(id, result);
                return Ok(Flow::Quiet);
            }
            "clipboard" => {
                fields(
                    request,
                    &["id", "method", "operation", "operation_id", "text"],
                )?;
                if !self.allowed || self.paused || !self.session.control_enabled() {
                    return Err("CONTROL_DENIED".into());
                }
                if self.session.status()["capabilities"]
                    .get("clipboard")
                    .and_then(Value::as_bool)
                    != Some(true)
                {
                    return Err("CLIPBOARD_UNSUPPORTED".into());
                }
                let operation = string(request, "operation", 8)?;
                if operation != "get" && operation != "set" {
                    return Err("INVALID_ARGUMENT".into());
                }
                let write = operation == "set";
                let operation_id = if write {
                    string(request, "operation_id", 128)?
                } else {
                    String::new()
                };
                if write && self.previous_remote(request, id, &operation_id)? {
                    return Ok(Flow::Quiet);
                }
                if self.remote_jobs.len() >= 16 {
                    return Err("BUSY".into());
                }
                let mut text = String::new();
                if write {
                    let field = request
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or("INVALID_ARGUMENT")?;
                    if field.len() > 16_384 || field.contains('\0') {
                        return Err("INVALID_ARGUMENT".into());
                    }
                    text = field.to_string();
                }
                let remote = self.session.clipboard(write, &text);
                self.track_remote(request, id, remote, write, &operation_id)?;
                return Ok(Flow::Quiet);
            }
            "wait_frame" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "observation_id",
                        "condition",
                        "stable_ms",
                        "timeout_ms",
                        "after_frame_id",
                    ],
                )?;
                let observation = self.observe(request)?;
                let condition = string(request, "condition", 16)?;
                if condition != "changed" && condition != "stable" {
                    return Err("INVALID_ARGUMENT".into());
                }
                if self.frame_waits.len() >= 16 {
                    return Err("BUSY".into());
                }
                let now = Instant::now();
                self.frame_waits.push(FrameWait {
                    id: id.clone(),
                    observation: observation.clone(),
                    stable: condition == "stable",
                    stable_ms: number(request, "stable_ms", 100, 5000, 500)?,
                    signature: observation.signature,
                    frame: 0,
                    after_frame: sequence(request, "after_frame_id", 0)?,
                    deadline: now
                        + Duration::from_millis(
                            number(request, "timeout_ms", 0, 25_000, 5000)? as u64
                        ),
                    changed: now,
                });
                return Ok(Flow::Quiet);
            }
            "unlock_prepare" => {
                fields(request, &["id", "method", "observation_id"])?;
                let observation = self.input_observation(request)?;
                if self.session.status()["text_input"].as_bool() != Some(true) {
                    return Err("TEXT_INPUT_UNSUPPORTED".into());
                }
                self.reply(
                    id,
                    json!({
                        "generation": observation.generation,
                        "geometry_epoch": observation.epoch,
                    }),
                );
                return Ok(Flow::Quiet);
            }
            "unlock" => {
                self.start_action(request, id, true)?;
                return Ok(Flow::Quiet);
            }
            "terminal_frame" => {
                fields(
                    request,
                    &["id", "method", "columns", "rows", "colors", "cell_aspect"],
                )?;
                if self.terminal_encoding.is_some() {
                    return Err("BUSY".into());
                }
                let Some(frame) = self.frame.clone().filter(|frame| {
                    self.session.connected()
                        && frame.generation == self.session.generation()
                        && frame.queued.elapsed() <= Duration::from_secs(2)
                }) else {
                    return Err("NOT_READY".into());
                };
                let colors = number(request, "colors", 8, 256, 24)?;
                if !matches!(colors, 8 | 24 | 256) {
                    return Err("INVALID_REQUEST".into());
                }
                let cell_aspect = match request.get("cell_aspect") {
                    Some(value) => value.as_f64().ok_or("INVALID_REQUEST")?,
                    None => 0.5,
                };
                if !cell_aspect.is_finite() || !(0.2..=2.0).contains(&cell_aspect) {
                    return Err("INVALID_REQUEST".into());
                }
                let viewport = Viewport {
                    columns: number(request, "columns", 1, 160, 80)?,
                    rows: number(request, "rows", 1, 60, 22)?,
                    colors,
                    cell_aspect,
                    detail: AnsiDetail::Quadrant,
                    ..Viewport::default()
                };
                let queued = frame.queued;
                let generation = frame.generation;
                let (sender, receiver) = channel();
                let worker = Arc::clone(&frame);
                thread::spawn(move || {
                    let source = cacrremote_terminal::DecodedFrame {
                        width: worker.width,
                        height: worker.height,
                        nv12: worker.nv12.clone(),
                    };
                    let _ = sender.send(convert(&source, viewport).map_err(str::to_string));
                });
                self.terminal_encoding = Some(TerminalEncoding {
                    id: id.clone(),
                    generation,
                    epoch: self.epoch,
                    queued,
                    cancelled: false,
                    result: receiver,
                });
                return Ok(Flow::Quiet);
            }
            "audio" => {
                fields(request, &["id", "method", "enabled"])?;
                self.finish_audio(Some("CANCELLED"));
                let _ = self.session.set_audio(flag(request, "enabled", false)?);
            }
            "audio_capture" => {
                fields(request, &["id", "method", "duration_ms"])?;
                if !self.session.connected() {
                    return Err("NOT_CONNECTED".into());
                }
                if self.audio_capture.is_some() {
                    return Err("BUSY".into());
                }
                let duration = number(request, "duration_ms", 100, 10_000, 3000)?;
                let restore = self.session.audio_enabled();
                let _ = self.session.set_audio(true);
                self.audio_capture = Some(AudioCapture {
                    id: id.clone(),
                    target: duration as usize * 96,
                    restore_enabled: restore,
                    deadline: Instant::now() + Duration::from_millis(duration as u64 + 3000),
                    pcm: Vec::new(),
                });
                return Ok(Flow::Quiet);
            }
            "control" => {
                fields(request, &["id", "method", "enabled"])?;
                if self.human_control {
                    return Err("HUMAN_CONTROL_ACTIVE".into());
                }
                let enable = flag(request, "enabled", false)?;
                if enable && (!self.allowed || self.paused) {
                    return Err("CONTROL_DENIED".into());
                }
                if !enable {
                    self.finish_action(Some("CONTROL_DISABLED"));
                    self.cancel_remote_jobs("CONTROL_DENIED");
                }
                self.session.set_control(enable);
            }
            "viewer_control" => {
                fields(request, &["id", "method", "operation", "owner"])?;
                let operation = string(request, "operation", 16)?;
                match operation.as_str() {
                    "pause" | "take_over" => {
                        let owner = if operation == "take_over" {
                            string(request, "owner", 128)?
                        } else {
                            String::new()
                        };
                        if operation == "take_over" && !self.allowed {
                            return Err("CONTROL_DENIED".into());
                        }
                        self.paused = true;
                        self.finish_action(Some("USER_PAUSED"));
                        self.cancel_remote_jobs("USER_PAUSED");
                        self.session.release_input();
                        self.human_control = operation == "take_over";
                        self.human_owner = owner;
                        self.human_epoch += 1;
                        self.session.begin_input(false);
                        self.session.set_control(self.human_control);
                    }
                    "resume" => {
                        if !self.allowed {
                            return Err("CONTROL_DENIED".into());
                        }
                        self.paused = false;
                        self.human_control = false;
                        self.human_owner.clear();
                        self.human_epoch += 1;
                        self.session.release_input();
                        self.session.set_control(true);
                    }
                    "disconnect" => {
                        self.stop("CANCELLED");
                        self.session.disconnect();
                    }
                    _ => return Err("INVALID_REQUEST".into()),
                }
            }
            "viewer_input" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "owner",
                        "input_epoch",
                        "generation",
                        "width",
                        "height",
                        "action",
                    ],
                )?;
                if !self.allowed
                    || !self.human_control
                    || string(request, "owner", 128)? != self.human_owner
                {
                    return Err("HUMAN_CONTROL_REQUIRED".into());
                }
                if sequence(request, "input_epoch", 0)? != self.human_epoch {
                    return Err("STALE_CONTROL".into());
                }
                let mut action = request.get("action").cloned().ok_or("INVALID_REQUEST")?;
                let action_type = string(&action, "type", 16)?;
                if action_type == "release" {
                    fields(&action, &["type"])?;
                    self.session.release_input();
                } else {
                    let Some(frame) = self.frame.as_ref() else {
                        self.session.release_input();
                        return Err("STALE_OBSERVATION".into());
                    };
                    if !self.session.connected()
                        || frame.queued.elapsed() > Duration::from_secs(2)
                        || sequence(request, "generation", 0)? != self.session.generation()
                        || number(request, "width", 1, 8192, 0)? != frame.width as i32
                        || number(request, "height", 1, 8192, 0)? != frame.height as i32
                    {
                        self.session.release_input();
                        return Err("STALE_OBSERVATION".into());
                    }
                    if !matches!(
                        action_type.as_str(),
                        "move"
                            | "mouse_down"
                            | "mouse_up"
                            | "scroll"
                            | "key_down"
                            | "key_up"
                            | "type_text"
                    ) {
                        return Err("INVALID_ARGUMENT".into());
                    }
                    if action.get("x").is_some() || action.get("y").is_some() {
                        let x = action
                            .get("x")
                            .and_then(Value::as_f64)
                            .ok_or("INVALID_REQUEST")?;
                        let y = action
                            .get("y")
                            .and_then(Value::as_f64)
                            .ok_or("INVALID_REQUEST")?;
                        if !x.is_finite()
                            || !y.is_finite()
                            || !(0.0..=1.0).contains(&x)
                            || !(0.0..=1.0).contains(&y)
                        {
                            return Err("INVALID_COORDINATE".into());
                        }
                        if let Some(object) = action.as_object_mut() {
                            object.insert(
                                "x".into(),
                                json!(
                                    (x * f64::from(frame.width)).min(f64::from(frame.width) - 1.0)
                                ),
                            );
                            object.insert(
                                "y".into(),
                                json!((y * f64::from(frame.height))
                                    .min(f64::from(frame.height) - 1.0)),
                            );
                        }
                    }
                    let steps = build_input_steps(
                        &action,
                        &InputGeometry {
                            width: frame.width as i32,
                            height: frame.height as i32,
                            source_width: frame.width as i32,
                            source_height: frame.height as i32,
                            region: ActionRegion {
                                x: 0,
                                y: 0,
                                width: frame.width as i32,
                                height: frame.height as i32,
                            },
                        },
                    )?;
                    if action_type == "key_down"
                        && self.session.status()["held_key_codes"]
                            .as_array()
                            .map_or(0, Vec::len)
                            >= 32
                    {
                        return Err("INPUT_LIMIT".into());
                    }
                    if action_type == "type_text" {
                        self.session.release_input();
                    }
                    for step in steps {
                        let sent = match step.kind {
                            StepKind::Pointer => {
                                self.session.pointer(step.x, step.y, step.flag, step.wheel)
                            }
                            StepKind::Key => self.session.key(step.key, step.down),
                            StepKind::Text => self.session.text(&step.text),
                        };
                        if !sent {
                            self.session.release_input();
                            self.error_side(Some(id), "INPUT_FAILED", true);
                            return Ok(Flow::Quiet);
                        }
                    }
                    self.input_lease = Instant::now() + Duration::from_secs(15);
                }
                self.reply(id, json!({"submitted": true}));
                return Ok(Flow::Quiet);
            }
            "video_settings" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "fps",
                        "width",
                        "height",
                        "quality",
                        "max_bitrate_bps",
                    ],
                )?;
                if self.action.is_some() {
                    return Err("BUSY".into());
                }
                if self.human_control {
                    return Err("HUMAN_CONTROL_ACTIVE".into());
                }
                if self.session.has_pressed_input() {
                    return Err("INPUT_HELD".into());
                }
                let status = self.session.status();
                if !self.session.connected() || status["preview_supported"].as_bool() != Some(true)
                {
                    return Err("VIDEO_SETTINGS_UNSUPPORTED".into());
                }
                let fps15 = request
                    .get("fps")
                    .is_some_and(|value| value.as_f64() == Some(15.0));
                if ((request.get("width").is_some() || request.get("height").is_some())
                    && status["preview_resolution_supported"].as_bool() != Some(true))
                    || (request.get("max_bitrate_bps").is_some()
                        && status["preview_bitrate_supported"].as_bool() != Some(true))
                    || (fps15 && status["preview_fps15_supported"].as_bool() != Some(true))
                {
                    return Err("VIDEO_SETTINGS_UNSUPPORTED".into());
                }
                self.session.set_preview(
                    number(
                        request,
                        "fps",
                        1,
                        FRAME_RATES_MAX as i64,
                        status["preview_fps"].as_i64().unwrap_or(30) as i32,
                    )?,
                    number(
                        request,
                        "width",
                        2,
                        3840,
                        status["preview_width"].as_i64().unwrap_or(1920) as i32,
                    )?,
                    number(
                        request,
                        "height",
                        2,
                        2160,
                        status["preview_height"].as_i64().unwrap_or(1080) as i32,
                    )?,
                    number(
                        request,
                        "quality",
                        0,
                        2,
                        status["preview_quality"].as_i64().unwrap_or(2) as i32,
                    )?,
                    number(
                        request,
                        "max_bitrate_bps",
                        128_000,
                        100_000_000,
                        status["preview_bitrate_bps"].as_i64().unwrap_or(6_000_000) as i32,
                    )?,
                )?;
            }
            "display" => {
                fields(request, &["id", "method", "index", "preserve_input"])?;
                if self.human_control {
                    return Err("HUMAN_CONTROL_ACTIVE".into());
                }
                let index = number(request, "index", 0, 63, -1)?;
                let displays = self.session.status()["displays"]
                    .as_array()
                    .map_or(0, Vec::len);
                if !self.session.connected() || index < 0 || index as usize >= displays {
                    return Err("DISPLAY_UNAVAILABLE".into());
                }
                self.stop("SESSION_CHANGED");
                if !self
                    .session
                    .select_display(index, flag(request, "preserve_input", false)?)
                {
                    return Err("DISPLAY_UNAVAILABLE".into());
                }
                self.frame = None;
                self.bump_epoch();
            }
            "cancel" => {
                fields(request, &["id", "method", "request_id"])?;
                let Some(target) = request
                    .get("request_id")
                    .filter(|value| value.is_i64() || value.is_u64())
                    .cloned()
                else {
                    return Err("INVALID_REQUEST".into());
                };
                if self
                    .audio_capture
                    .as_ref()
                    .is_some_and(|capture| capture.id == target)
                {
                    self.finish_audio(Some("CANCELLED"));
                }
                let mut index = 0;
                while index < self.remote_jobs.len() {
                    if self.remote_jobs[index].id == target {
                        let job = self.remote_jobs.remove(index);
                        self.finish_remote(job, Value::Null, Some("CANCELLED"));
                    } else {
                        index += 1;
                    }
                }
                let mut index = 0;
                while index < self.frame_waits.len() {
                    if self.frame_waits[index].id == target {
                        let wait = self.frame_waits.remove(index);
                        self.error(Some(&wait.id), "CANCELLED");
                    } else {
                        index += 1;
                    }
                }
                if self
                    .action
                    .as_ref()
                    .is_some_and(|action| action.id == target)
                {
                    self.finish_action(Some("CANCELLED"));
                }
                if let Some(encoding) = &mut self.encoding {
                    if !encoding.cancelled && encoding.capture.id == target {
                        encoding.cancelled = true;
                        self.error(Some(&target), "CANCELLED");
                    }
                }
                if let Some(encoding) = &mut self.terminal_encoding {
                    if !encoding.cancelled && encoding.id == target {
                        encoding.cancelled = true;
                        self.error(Some(&target), "CANCELLED");
                    }
                }
                let mut index = 0;
                while index < self.captures.len() {
                    if self.captures[index].id == target {
                        if let Some(capture) = self.captures.remove(index) {
                            self.error(Some(&capture.id), "CANCELLED");
                        }
                    } else {
                        index += 1;
                    }
                }
            }
            "disconnect" | "exit" => {
                fields(request, &["id", "method"])?;
                self.stop("CANCELLED");
                self.session.disconnect();
                self.frame = None;
            }
            "video_open" => {
                fields(
                    request,
                    &[
                        "id",
                        "method",
                        "ticket",
                        "view",
                        "view_generation",
                        "session",
                        "origin",
                        "apps",
                    ],
                )?;
                if self.video.is_none() {
                    return Err("VIDEO_CHANNEL_UNAVAILABLE".into());
                }
                if !self.session.connected() {
                    return Err("NOT_READY".into());
                }
                self.pump_video();
                let Some(video) = &self.video else {
                    return Err("VIDEO_CHANNEL_UNAVAILABLE".into());
                };
                video.grant(VideoGrant {
                    ticket: string(request, "ticket", 32)?,
                    view: string(request, "view", 32)?,
                    session: string(request, "session", 32)?,
                    origin: string(request, "origin", 256)?,
                    view_generation: sequence(request, "view_generation", 0)?,
                    apps: flag(request, "apps", false)?,
                })?;
                self.reply(
                    id,
                    json!({
                        "url": video.url(),
                        "transport": "loopback-websocket/1",
                        "protocol": if self.decode_path == "minirtc" { "nv12/1" } else { "h264-annexb/1" },
                        "decoder": self.decoder,
                        "expires_in_ms": 15000,
                    }),
                );
                return Ok(Flow::Quiet);
            }
            "video_revoke" => {
                fields(request, &["id", "method", "view"])?;
                if let Some(video) = &self.video {
                    let view = if request.get("view").is_some() {
                        string(request, "view", 32)?
                    } else {
                        String::new()
                    };
                    video.revoke(&view);
                }
            }
            "status" => {
                fields(request, &["id", "method"])?;
            }
            _ => return Err("UNSUPPORTED_METHOD".into()),
        }
        Ok(Flow::Status)
    }
}

impl Drop for Automation {
    fn drop(&mut self) {
        self.session.disconnect();
    }
}

fn clone_frame(frame: &DecodedFrame) -> DecodedFrame {
    DecodedFrame {
        width: frame.width,
        height: frame.height,
        generation: frame.generation,
        frame_id: frame.frame_id,
        queued: frame.queued,
        nv12: frame.nv12.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Automation, i32) {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let automation =
            Automation::new(fds[1], SessionOptions::default(), 3, false).expect("channel");
        (automation, fds[0])
    }

    fn line(fd: i32) -> Value {
        let mut bytes = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            assert!(
                terminal_io::wait_readable(fd, 1000).unwrap_or(false),
                "timeout"
            );
            let count = terminal_io::read(fd, &mut byte);
            assert_eq!(count, 1, "closed");
            if byte[0] == b'\n' {
                break;
            }
            bytes.push(byte[0]);
        }
        serde_json::from_slice(&bytes).expect("json")
    }

    fn request(automation: &mut Automation, fd: i32, body: &str) -> Value {
        automation.handle_line(body);
        automation.output.pump().expect("pump");
        line(fd)
    }

    const HELLO: &str = r#"{"id":1,"method":"hello","protocol":"cacrremote-automation/1"}"#;

    #[test]
    fn hello_negotiates_the_automation_protocol() {
        let (mut automation, fd) = pair();
        let reply = request(&mut automation, fd, HELLO);
        assert_eq!(reply["id"], json!(1));
        assert_eq!(reply["ok"], json!(true));
        assert_eq!(
            reply["result"]["protocol"],
            json!("cacrremote-automation/1")
        );
        assert_eq!(reply["result"]["max_request_bytes"], json!(65536));
    }

    #[test]
    fn requests_before_hello_are_rejected_with_the_request_id() {
        let (mut automation, fd) = pair();
        let reply = request(&mut automation, fd, r#"{"id":7,"method":"status"}"#);
        assert_eq!(reply["id"], json!(7));
        assert_eq!(reply["error"]["code"], json!("HELLO_REQUIRED"));
        assert_eq!(reply["error"]["retryable"], json!(false));
    }

    #[test]
    fn invalid_ids_reply_with_a_null_id() {
        let (mut automation, fd) = pair();
        let reply = request(&mut automation, fd, r#"{"id":-1,"method":"hello"}"#);
        assert_eq!(reply["id"], Value::Null);
        assert_eq!(reply["error"]["code"], json!("INVALID_REQUEST"));
    }

    #[test]
    fn unknown_fields_and_methods_are_rejected() {
        let (mut automation, fd) = pair();
        request(&mut automation, fd, HELLO);
        let reply = request(
            &mut automation,
            fd,
            r#"{"id":2,"method":"hello","protocol":"cacrremote-automation/1","extra":1}"#,
        );
        assert_eq!(reply["error"]["code"], json!("UNKNOWN_FIELD"));
        let reply = request(&mut automation, fd, r#"{"id":3,"method":"nope"}"#);
        assert_eq!(reply["error"]["code"], json!("UNSUPPORTED_METHOD"));
    }

    #[test]
    fn screenshots_need_a_connected_session() {
        let (mut automation, fd) = pair();
        request(&mut automation, fd, HELLO);
        let reply = request(&mut automation, fd, r#"{"id":4,"method":"screenshot"}"#);
        assert_eq!(reply["id"], json!(4));
        assert_eq!(reply["error"]["code"], json!("NOT_READY"));
    }

    #[test]
    fn exit_replies_with_status_and_quits() {
        let (mut automation, fd) = pair();
        request(&mut automation, fd, HELLO);
        assert!(automation.handle_line(r#"{"id":5,"method":"exit"}"#));
        automation.output.pump().expect("pump");
        let reply = line(fd);
        assert_eq!(reply["ok"], json!(true));
        assert_eq!(reply["result"]["video"]["decode_path"], json!("browser"));
    }
}
