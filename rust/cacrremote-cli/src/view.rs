//! `view` mode from `apps/cli/main.cpp`: an interactive ANSI/Kitty/Sixel viewer.

use std::time::{Duration, Instant};

use cacrremote_controller::controller_session::{ControllerSession, SessionOptions};
use cacrremote_terminal::{
    convert, difference, image_pixels, kitty, kitty_present, kitty_reply, kitty_shared_upload,
    layout_frame, parse_kitty_ack, sixel, sixel_reply, sixel_viewport, status_lines, AnsiDetail,
    Grid, Input, TerminalMetrics, Viewport,
};
use serde_json::{json, Value};

use crate::bridge::{Output, Terminal};
use crate::terminal_io;

const TERMINAL_SIZE_QUERY: &[u8] = b"\x1b[16t\x1b[14t\x1b[18t";
const KITTY_QUERY: &str = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";
const KITTY_DELETE: &str = "\x1b_Ga=d,d=I,i=31,q=2\x1b\\\x1b_Ga=d,d=I,i=32,q=2\x1b\\";

pub struct ViewOptions {
    pub renderer: String,
    pub control: bool,
    pub detail: AnsiDetail,
    pub zoom: f64,
    pub native: bool,
    pub cell_aspect: f64,
    pub fps_explicit: bool,
}

struct Tty {
    out: i32,
    sixel: bool,
    _raw: terminal_io::RawTerminal,
}

impl Tty {
    fn new(input: i32, out: i32) -> Result<Self, String> {
        let raw = terminal_io::RawTerminal::new(input)?;
        let start = b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[?1000h\x1b[?1002h\
                      \x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b[2J";
        write_all(out, start);
        Ok(Self {
            out,
            sixel: false,
            _raw: raw,
        })
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        // Cancel any incomplete string/control sequence before restoration.
        let mut end = Vec::from(b"\x18\x1b\\".as_slice());
        end.extend_from_slice(KITTY_DELETE.as_bytes());
        if self.sixel {
            end.extend_from_slice(b"\x1b[?80r");
        }
        end.extend_from_slice(
            b"\x1b[0m\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l\x1b[?1004l\
              \x1b[?2004l\x1b[?7h\x1b[?25h\x1b[?1049l",
        );
        // A full PTY can reject even this small cleanup after an interrupted
        // image; retry short writes without blocking exit on a stalled reader.
        let Ok(_mode) = terminal_io::NonBlocking::new(self.out) else {
            return;
        };
        let until = Instant::now() + Duration::from_millis(500);
        let mut offset = 0;
        while offset < end.len() && Instant::now() < until {
            let count = terminal_io::write(self.out, &end[offset..]);
            if count > 0 {
                offset += count as usize;
            } else if count < 0 {
                let error = std::io::Error::last_os_error().raw_os_error();
                if error != Some(libc::EAGAIN) && error != Some(libc::EINTR) {
                    break;
                }
                terminal_io::wait_io(-1, self.out, 10);
            }
        }
    }
}

fn write_all(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let count = terminal_io::write(fd, data);
        if count > 0 {
            data = &data[count as usize..];
        } else if count < 0 {
            let error = std::io::Error::last_os_error().raw_os_error();
            if error != Some(libc::EAGAIN) && error != Some(libc::EINTR) {
                return;
            }
            terminal_io::wait_io(-1, fd, 10);
        } else {
            return;
        }
    }
}

fn environment(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn terminal_size(metrics: Option<&TerminalMetrics>, cell_aspect: f64) -> (Viewport, i32) {
    let window = terminal_io::get_terminal_size(0);
    let reserved_rows = (window.rows - 1).clamp(0, 3);
    let mut viewport = Viewport {
        columns: (window.columns - 1).clamp(1, 240),
        rows: (window.rows - reserved_rows).clamp(1, 100),
        row_offset: i32::from(reserved_rows > 0),
        ..Viewport::default()
    };
    if window.columns > 0 && window.rows > 0 {
        viewport.pixel_width = window.pixel_width * viewport.columns / window.columns;
        viewport.pixel_height = window.pixel_height * viewport.rows / window.rows;
    }
    if window.pixel_width > 0 && window.pixel_height > 0 && window.columns > 0 && window.rows > 0 {
        viewport.cell_aspect = (f64::from(window.pixel_width) * f64::from(window.rows)
            / (f64::from(window.pixel_height) * f64::from(window.columns)))
        .clamp(0.2, 2.0);
    }
    if let Some(metrics) = metrics {
        metrics.apply(&mut viewport);
    }
    if cell_aspect > 0.0 {
        viewport.cell_aspect = cell_aspect;
    }
    let locale = [
        environment("LC_ALL"),
        environment("LC_CTYPE"),
        environment("LANG"),
    ]
    .into_iter()
    .find(|value| !value.is_empty())
    .unwrap_or_default();
    viewport.utf8 = locale.contains("UTF-8") || locale.contains("utf8") || locale.contains("utf-8");
    let color = environment("COLORTERM");
    viewport.colors = if color == "truecolor" || color == "24bit" {
        24
    } else if environment("TERM").contains("256color") {
        256
    } else {
        8
    };
    (viewport, reserved_rows)
}

fn waiting_screen(viewport: &Viewport, title: &str, message: &str) -> String {
    let lines = [title, message, "Ctrl+] then q to quit"];
    let count = viewport.rows.min(3);
    let top = viewport.row_offset + (viewport.rows - count) / 2 + 1;
    let mut out = String::new();
    for (index, line) in lines.iter().take(count as usize).enumerate() {
        let bytes = line.as_bytes();
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(viewport.columns as usize)]);
        let column = (viewport.columns - text.len() as i32) / 2 + 1;
        out.push_str(&format!(
            "\x1b[{};1H\x1b[0m\x1b[K\x1b[{}G{}",
            top + index as i32,
            column,
            text
        ));
    }
    out
}

struct AdaptivePreview {
    fps: i32,
    candidate: i32,
    enabled: bool,
    service_ms: f64,
    samples: u64,
    adjustments: u64,
    candidate_since: Option<Instant>,
}

impl AdaptivePreview {
    fn new(fps: i32, enabled: bool) -> Self {
        Self {
            fps,
            candidate: fps,
            enabled,
            service_ms: 0.0,
            samples: 0,
            adjustments: 0,
            candidate_since: None,
        }
    }

    fn reset(&mut self) {
        self.service_ms = 0.0;
        self.samples = 0;
        self.candidate = self.fps;
        self.candidate_since = None;
    }

    fn observe(&mut self, ms: f64, now: Instant, fps15: bool, accepted: bool) -> Option<i32> {
        self.service_ms = if self.samples > 0 {
            self.service_ms + 0.2 * (ms - self.service_ms)
        } else {
            ms
        };
        self.samples += 1;
        if !self.enabled || !accepted {
            self.candidate_since = None;
            return None;
        }
        let capacity = 1000.0 / self.service_ms.max(0.001);
        let next = if self.fps > 8 && capacity <= 6.4 {
            8
        } else if self.fps == 30 && fps15 && capacity <= 12.0 {
            15
        } else if self.fps < 30 && capacity >= 13.5 {
            30
        } else if self.fps == 8 && capacity >= 7.2 {
            if fps15 {
                15
            } else {
                30
            }
        } else {
            self.fps
        };
        if next == self.fps {
            self.candidate_since = None;
            return None;
        }
        if next != self.candidate || self.candidate_since.is_none() {
            self.candidate = next;
            self.candidate_since = Some(now);
        }
        let hold = Duration::from_secs(if next < self.fps { 2 } else { 4 });
        if self.samples < 8 || now.duration_since(self.candidate_since?) < hold {
            return None;
        }
        self.fps = next;
        self.adjustments += 1;
        self.candidate_since = None;
        Some(self.fps)
    }
}

struct LastFrame {
    frame: cacrremote_terminal::DecodedFrame,
    generation: u64,
    queued: Instant,
}

pub fn view(
    options: SessionOptions,
    device: &str,
    fd: i32,
    view: ViewOptions,
) -> Result<i32, String> {
    if !terminal_io::is_tty(0) || !terminal_io::is_tty(fd) || environment("TERM") == "dumb" {
        return Err(
            "connecting needs an interactive ANSI terminal; use bridge --stdio for a host".into(),
        );
    }
    let secret = terminal_io::read_password()?;
    if interrupted() {
        return Ok(130);
    }
    let mut tty = Tty::new(0, fd)?;
    let mut output = Output::new(fd);
    let mut kitty_mode = false;
    let mut sixel_mode = false;
    if view.renderer != "ansi" && environment("TMUX").is_empty() && environment("STY").is_empty() {
        let mut probe = if view.renderer == "sixel" {
            Vec::new()
        } else {
            KITTY_QUERY.as_bytes().to_vec()
        };
        probe.extend_from_slice(b"\x1b[c");
        if !output.put_bytes(probe) {
            return Err("output budget exceeded".into());
        }
        let mut reply = Vec::new();
        let until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < until && !interrupted() {
            output.pump();
            let _ = terminal_io::wait_readable(0, 10);
            let mut bytes = [0u8; 1024];
            let count = terminal_io::read(0, &mut bytes);
            if count > 0 && reply.len() < 8192 {
                reply.extend_from_slice(&bytes[..count as usize]);
            }
        }
        kitty_mode = view.renderer != "sixel" && kitty_reply(&reply);
        sixel_mode = view.renderer != "kitty" && !kitty_mode && sixel_reply(&reply);
    }
    if view.renderer == "kitty" && !kitty_mode {
        return Err("Kitty probe failed or multiplexer active; use --renderer ansi".into());
    }
    if view.renderer == "sixel" && !sixel_mode {
        return Err("Sixel probe failed or multiplexer active; use --renderer ansi".into());
    }
    if sixel_mode {
        // DECSDM reset places graphics at the cursor; restore the user's mode
        // on exit, including interrupted image writes.
        if !output.put_bytes(b"\x1b[?80s\x1b[?80l".to_vec()) {
            return Err("output budget exceeded".into());
        }
        tty.sixel = true;
    }
    let local_terminal = environment("SSH_CONNECTION").is_empty()
        && environment("SSH_CLIENT").is_empty()
        && environment("SSH_TTY").is_empty();
    if local_terminal {
        output.set_byte_rate(8.0 * 1024.0 * 1024.0);
    }
    let mut shared_image = terminal_io::SharedImage::new();
    let mut shared_enabled = false;
    if kitty_mode && local_terminal && output.idle() && shared_image.assign(&[0, 0, 0]) {
        let upload = kitty_shared_upload(shared_image.name().as_bytes(), 1, 1, false, true)
            .map_err(str::to_string)?;
        if !output.put_bytes(upload) {
            return Err("output budget exceeded".into());
        }
        let mut reply = Vec::new();
        let until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < until && !interrupted() {
            output.pump();
            let _ = terminal_io::wait_readable(0, 10);
            let mut bytes = [0u8; 1024];
            let count = terminal_io::read(0, &mut bytes);
            if count > 0 && reply.len() < 8192 {
                reply.extend_from_slice(&bytes[..count as usize]);
            }
            if let Some(ack) = parse_kitty_reply(&reply) {
                shared_enabled = ack.ok;
                break;
            }
        }
        shared_image.reset();
    }
    let mut options = options;
    if !view.fps_explicit {
        options.fps = 30;
    }
    let mut preview = AdaptivePreview::new(options.fps, !view.fps_explicit);
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(options.fps.max(1)));
    let mut session = ControllerSession::new();
    let mut input = Input::new();
    input.control = view.control;
    input.zoom = view.zoom;
    input.native = view.native;
    let started = Instant::now();
    let peer_config = cacrremote_client::controller_peer_config(&options);
    cacrremote_client::connect(&mut session, options.clone(), device, &secret, &peer_config)?;
    session.set_control(view.control);
    let mut displayed: Option<Grid> = None;
    let mut pending: Option<Grid> = None;
    let mut pending_frame = false;
    let mut frame_started: Option<Instant> = None;
    let mut shared_upload = false;
    let mut shared_deadline: Option<Instant> = None;
    let mut pending_clear = String::new();
    let mut shared_fallbacks = 0u64;
    let mut rendered = 0u64;
    let mut shared_acks = 0u64;
    let mut render_ms = 0.0f64;
    let mut shared_ack_ms = 0.0f64;
    let (mut last_view, mut last_status_rows) =
        terminal_size(Some(&input.terminal_metrics), view.cell_aspect);
    let mut last_frame: Option<LastFrame> = None;
    let mut view_revision = input.view_revision;
    let mut redraw = true;
    let mut submitted = 0u64;
    let mut fps_submitted = 0u64;
    let mut fps_sample_at = started;
    let mut output_fps = 0i64;
    let mut connected_at: Option<Instant> = None;
    let mut first_frame_at: Option<Instant> = None;
    let mut first_output_at: Option<Instant> = None;
    let mut waiting_visible = false;
    let mut queue_ms = 0.0f64;
    let mut next = Instant::now();
    let mut status_tick = next;
    let mut size_query_tick = next;
    while !interrupted() && !input.exit {
        session.tick(Instant::now());
        if session.connected() && connected_at.is_none() {
            connected_at = Some(Instant::now());
            status_tick = Instant::now();
        }
        let mut bytes = [0u8; 8192];
        let count = terminal_io::read(0, &mut bytes);
        let previous_command = input.command_mode;
        let previous_control = input.control;
        let previous_error = input.error.clone();
        {
            let mut terminal = Terminal(&mut session);
            let text: &[u8] = if count > 0 {
                &bytes[..count as usize]
            } else {
                &[]
            };
            input.feed(text, &mut terminal, displayed.as_ref());
        }
        if input.exit || interrupted() {
            break;
        }
        if previous_command != input.command_mode
            || previous_control != input.control
            || previous_error != input.error
        {
            status_tick = Instant::now();
        }
        if output.pump() {
            if shared_upload {
                shared_deadline = Some(Instant::now() + Duration::from_millis(500));
            } else if pending_frame {
                displayed = pending.take();
                pending_frame = false;
                submitted += 1;
                complete_sample(&mut session, &mut preview, &mut frame_started, &options);
                if first_output_at.is_none() {
                    first_output_at = Some(Instant::now());
                    status_tick = Instant::now();
                }
            }
        }
        if session.finished() {
            break;
        }
        let now = Instant::now();
        if shared_upload {
            if let Some(deadline) = shared_deadline {
                let replied = input
                    .kitty_ack
                    .is_some_and(|ack| ack.image_id == if submitted % 2 == 1 { 32 } else { 31 });
                if replied || now >= deadline {
                    let ack = input.kitty_ack;
                    if ack.is_some_and(|ack| ack.ok) {
                        shared_ack_ms += now
                            .duration_since(deadline - Duration::from_millis(500))
                            .as_secs_f64()
                            * 1000.0;
                        shared_acks += 1;
                        shared_upload = false;
                        shared_deadline = None;
                        shared_image.reset();
                        // Display only an acknowledged upload. A missing or
                        // failed upload leaves the previous image intact.
                        let present = pending.as_ref().map_or_else(Vec::new, |grid| {
                            kitty_present(&grid.viewport, submitted % 2 != 0)
                        });
                        let mut text = pending_clear.clone().into_bytes();
                        text.extend_from_slice(&present);
                        if output.put_bytes(text) {
                            pending_frame = true;
                            waiting_visible = false;
                        }
                    } else {
                        shared_enabled = false;
                        shared_upload = false;
                        shared_deadline = None;
                        shared_image.reset();
                        shared_fallbacks += 1;
                        frame_started = None;
                        preview.reset();
                        pending = None;
                        redraw = true;
                        next = now;
                    }
                    pending_clear.clear();
                }
            }
        }
        input.kitty_ack = None;
        let (mut v, status_rows) = terminal_size(Some(&input.terminal_metrics), view.cell_aspect);
        v.detail = view.detail;
        v.native = input.native;
        v.pixel_mode = kitty_mode || sixel_mode;
        v.zoom = input.zoom;
        v.center_x = input.center_x;
        v.center_y = input.center_y;
        if sixel_mode {
            if let Ok(limited) = sixel_viewport(v) {
                v = limited;
            }
        }
        if input.view_revision != view_revision {
            view_revision = input.view_revision;
            redraw = true;
            preview.reset();
        }
        let grid_resized = v.columns != last_view.columns || v.rows != last_view.rows;
        if output.idle()
            && !shared_upload
            && (grid_resized
                || v.cell_aspect != last_view.cell_aspect
                || v.pixel_width != last_view.pixel_width
                || v.pixel_height != last_view.pixel_height
                || status_rows != last_status_rows)
        {
            output.put_bytes(b"\x1b[2J".to_vec());
            displayed = None;
            last_view = v;
            last_status_rows = status_rows;
            redraw = true;
            preview.reset();
            status_tick = now;
            if grid_resized {
                size_query_tick = now;
            }
        }
        // Query through the terminal byte stream so this also works over SSH.
        // Never wait for a reply or interrupt a partially written video frame.
        if output.idle() && !shared_upload && now >= size_query_tick {
            input.terminal_metrics.begin_query();
            output.put_bytes(TERMINAL_SIZE_QUERY.to_vec());
            size_query_tick = now + Duration::from_secs(2);
        }
        if output.idle() && !shared_upload && now >= status_tick {
            let fps_seconds = now.duration_since(fps_sample_at).as_secs_f64();
            if fps_seconds >= 1.0 {
                output_fps = ((submitted - fps_submitted) as f64 / fps_seconds).round() as i64;
                fps_submitted = submitted;
                fps_sample_at = now;
            }
            let status = session.status();
            let last_state = status["state"].as_str().unwrap_or_default().to_string();
            let mut progress = if first_output_at.is_some() {
                "Displaying".to_string()
            } else if session.connected() {
                "Connected, waiting for first frame".to_string()
            } else if last_state == "registering" {
                "Connecting to server".to_string()
            } else {
                "Connecting to device".to_string()
            };
            let elapsed = format!(
                "{}s",
                now.duration_since(connected_at.unwrap_or(started))
                    .as_secs()
            );
            if first_output_at.is_none() {
                progress.push_str(&format!(" ({elapsed})"));
            }
            let mut bar = cacrremote_terminal::StatusBar {
                progress: progress.into_bytes(),
                compact_progress: if first_output_at.is_some() {
                    b"LIVE".to_vec()
                } else if session.connected() {
                    format!("WAIT {elapsed}").into_bytes()
                } else {
                    format!("CONNECT {elapsed}").into_bytes()
                },
                error: input.error.clone().into_bytes(),
                control: input.control,
                command_mode: input.command_mode,
                fps: format!("FPS {output_fps}").into_bytes(),
                ..cacrremote_terminal::StatusBar::default()
            };
            if first_output_at.is_some() && input.control && !input.command_mode {
                let reports = input.mouse_reports.to_string();
                bar.progress
                    .extend_from_slice(format!(" | Mouse RX {reports}").as_bytes());
                bar.compact_progress
                    .extend_from_slice(format!(" M:{reports}").as_bytes());
            }
            let mode = if kitty_mode {
                "KITTY"
            } else if sixel_mode {
                "SIXEL"
            } else if view.detail == AnsiDetail::Quadrant {
                "QUAD"
            } else {
                "HALF"
            };
            let mut label = format!(
                "{mode} | {} x{}",
                if input.native { "Detail" } else { "Zoom" },
                view.zoom as i32
            );
            if let Some(frame) = &last_frame {
                label.push_str(&format!(" | {}x{}", frame.frame.width, frame.frame.height));
            }
            bar.view = label.into_bytes();
            let bps = status["network"]["video_bps"].as_u64().unwrap_or(0);
            let traversal = status["network"]["traversal"].as_i64().unwrap_or(2);
            let prefix = match traversal {
                0 => "P2P  ",
                1 => "RELAY  ",
                _ => "Video  ",
            };
            let rate = if bps < 1000 {
                format!("{bps} bps")
            } else if bps < 1_000_000 {
                format!("{} kbps", bps / 1000)
            } else {
                format!("{}.{} Mbps", bps / 1_000_000, bps / 100_000 % 10)
            };
            bar.network = format!("{prefix}{rate}").into_bytes();
            let mut screen = String::new();
            if last_frame.is_none() && first_output_at.is_none() {
                screen = waiting_screen(
                    &v,
                    &String::from_utf8_lossy(&bar.progress),
                    if session.connected() {
                        "The connection is established; waiting for video."
                    } else {
                        "Establishing a secure connection..."
                    },
                );
                waiting_visible = true;
            }
            let lines = status_lines(&bar, v.columns);
            for row in 0..status_rows {
                let line = lines.get(row as usize).map_or(&[][..], Vec::as_slice);
                let position = if row == 0 {
                    1
                } else {
                    v.row_offset + v.rows + row
                };
                screen.push_str(&format!(
                    "\x1b[{position};1H\x1b[0m\x1b[K{}\x1b[0m",
                    if row == 0 { "\x1b[7m" } else { "" }
                ));
                screen.push_str(&String::from_utf8_lossy(line));
            }
            output.put_bytes(screen.into_bytes());
            status_tick = now + Duration::from_secs(1);
        }
        if output.idle() && !shared_upload && now >= next {
            let generation = session.generation();
            let mut recycle = last_frame
                .as_mut()
                .map(|frame| std::mem::take(&mut frame.frame.nv12));
            let taken = session.take_frame(recycle.as_mut());
            let mut fresh = false;
            let mut consumed = false;
            if let Some(frame) = taken {
                if frame.generation == generation {
                    if last_frame
                        .as_ref()
                        .is_some_and(|previous| previous.generation != frame.generation)
                    {
                        preview.reset();
                    }
                    last_frame = Some(LastFrame {
                        frame: cacrremote_terminal::DecodedFrame {
                            width: frame.width,
                            height: frame.height,
                            nv12: frame.nv12,
                        },
                        generation,
                        queued: frame.queued,
                    });
                    fresh = true;
                    consumed = true;
                    if first_frame_at.is_none() {
                        first_frame_at = Some(frame.queued);
                    }
                }
            }
            if !consumed {
                if let Some(previous) = last_frame.as_mut() {
                    if previous.frame.nv12.is_empty() {
                        previous.frame.nv12 = recycle.unwrap_or_default();
                    }
                }
            }
            if last_frame
                .as_ref()
                .is_some_and(|frame| frame.generation != generation)
            {
                last_frame = None;
            }
            if let Some(frame) = last_frame.as_ref().filter(|_| fresh || redraw) {
                let render_started = Instant::now();
                // Keep cadence when only slightly late, skip missed slots after
                // a stall, and never consume a slot while waiting for a source.
                next = if render_started > next + frame_interval {
                    render_started + frame_interval
                } else {
                    next + frame_interval
                };
                if fresh {
                    frame_started = Some(render_started);
                    queue_ms = now.duration_since(frame.queued).as_secs_f64() * 1000.0;
                }
                let grid = if v.pixel_mode {
                    layout_frame(&frame.frame, v)
                } else {
                    convert(&frame.frame, v)
                };
                pending = grid.ok();
                // Clear waiting text and image margins without erasing the
                // status bars.
                let mut clear = String::new();
                if waiting_visible {
                    for row in 0..v.rows {
                        clear
                            .push_str(&format!("\x1b[{};1H\x1b[0m\x1b[2K", v.row_offset + row + 1));
                    }
                }
                if shared_enabled {
                    let pixels = image_pixels(&frame.frame, &v).ok();
                    if let Some(pixels) = pixels.filter(|pixels| shared_image.assign(&pixels.rgb)) {
                        let upload = kitty_shared_upload(
                            shared_image.name().as_bytes(),
                            pixels.width,
                            pixels.height,
                            submitted % 2 != 0,
                            false,
                        )
                        .ok();
                        if let Some(upload) = upload {
                            output.put_bytes(upload);
                            shared_upload = true;
                            pending_clear = clear.clone();
                        } else {
                            shared_enabled = false;
                            shared_fallbacks += 1;
                            frame_started = None;
                            preview.reset();
                        }
                    } else {
                        shared_enabled = false;
                        shared_fallbacks += 1;
                        frame_started = None;
                        preview.reset();
                        shared_image.reset();
                    }
                }
                if !shared_upload {
                    if fresh && frame_started.is_none() {
                        frame_started = Some(Instant::now());
                    }
                    let mut text = clear.into_bytes();
                    if kitty_mode {
                        if let Ok(rendered) = kitty(&frame.frame, &v, submitted % 2 != 0) {
                            text.extend_from_slice(&rendered);
                        }
                    } else if sixel_mode {
                        if let Ok(rendered) = sixel(&frame.frame, &v) {
                            text.extend_from_slice(&rendered);
                        }
                    } else if let Some(grid) = pending.as_ref() {
                        text.extend_from_slice(&difference(grid, displayed.as_ref()));
                    }
                    output.put_bytes(text);
                    waiting_visible = false;
                    pending_frame = true;
                }
                render_ms += render_started.elapsed().as_secs_f64() * 1000.0;
                rendered += 1;
                redraw = false;
                if output.idle() && !shared_upload {
                    displayed = pending.take();
                    pending_frame = false;
                    complete_sample(&mut session, &mut preview, &mut frame_started, &options);
                }
            }
        }
        let wait_ms = next.saturating_duration_since(Instant::now()).as_millis() as i64;
        let timeout = if output.idle() && !shared_upload && wait_ms > 0 {
            wait_ms.min(5) as i32
        } else {
            5
        };
        output.wait_with_timeout(0, timeout);
    }
    let final_status = session.status();
    session.disconnect();
    let until = Instant::now() + Duration::from_secs(2);
    while !output.idle() && Instant::now() < until {
        output.pump();
        output.wait_with_timeout(-1, 5);
    }
    // These diagnostics go to the private file, never through the active screen.
    let elapsed_ms = |time: Option<Instant>| -> Value {
        time.map_or(Value::Null, |time| {
            json!(time.duration_since(started).as_secs_f64() * 1000.0)
        })
    };
    eprintln!(
        "{}",
        json!({
            "session": final_status,
            "startup_ms": {
                "connected": elapsed_ms(connected_at),
                "first_frame": elapsed_ms(first_frame_at),
                "first_output": elapsed_ms(first_output_at),
            },
            "mouse_reports": input.mouse_reports,
            "mouse_legacy_reports": input.mouse_legacy_reports,
            "mouse_forwarded": input.mouse_forwarded,
            "mouse_send_failures": input.mouse_send_failures,
            "terminal_geometry": {
                "cell_aspect": last_view.cell_aspect,
                "pixel_width": last_view.pixel_width,
                "pixel_height": last_view.pixel_height,
                "reported": input.terminal_metrics.known(),
                "manual_aspect": view.cell_aspect > 0.0,
            },
            "submitted": submitted,
            "renderer": if kitty_mode { "kitty" } else if sixel_mode { "sixel" } else { "ansi" },
            "kitty_transport": if !kitty_mode { "none" } else if shared_enabled { "shared_memory" } else { "inline" },
            "target_fps": options.fps,
            "adaptive_preview": !view.fps_explicit,
            "preview_fps": preview.fps,
            "preview_adjustments": preview.adjustments,
            "frame_service_ms": preview.service_ms,
            "frame_processing_ms": if rendered > 0 { render_ms / rendered as f64 } else { 0.0 },
            "shared_ack_ms": if shared_acks > 0 { shared_ack_ms / shared_acks as f64 } else { 0.0 },
            "shared_fallbacks": shared_fallbacks,
            "output_bytes_per_second": output.byte_rate(),
            "output_bytes": output.bytes,
            "last_queue_ms": queue_ms,
            "elapsed_seconds": started.elapsed().as_secs_f64(),
            "submitted_fps": submitted as f64
                / started.elapsed().as_secs_f64().max(0.001),
        })
    );
    if final_status["state"].as_str() == Some("failed") {
        return Err(final_status["error"]
            .as_str()
            .unwrap_or("connection_lost")
            .to_string());
    }
    Ok(if interrupted() { 130 } else { 0 })
}

fn interrupted() -> bool {
    terminal_io::INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) != 0
}

fn parse_kitty_reply(reply: &[u8]) -> Option<cacrremote_terminal::KittyAck> {
    let start = reply
        .windows(8)
        .position(|window| window == b"\x1b_Gi=33;")?;
    let end = reply[start..]
        .windows(2)
        .position(|window| window == b"\x1b\\")?;
    parse_kitty_ack(&reply[start..start + end + 2])
}

fn complete_sample(
    session: &mut ControllerSession,
    preview: &mut AdaptivePreview,
    frame_started: &mut Option<Instant>,
    options: &SessionOptions,
) {
    let Some(started) = frame_started.take() else {
        return;
    };
    let now = Instant::now();
    let ms = now.duration_since(started).as_secs_f64() * 1000.0;
    if let Some(fps) = preview.observe(
        ms,
        now,
        session.supports_preview_fps15(),
        session.connected() && session.preview_accepted(),
    ) {
        let _ = session.set_preview(
            fps,
            options.preview_width,
            options.preview_height,
            options.quality,
            options.max_bitrate_bps,
        );
        eprintln!(
            "{}",
            json!({
                "event": "preview_fps",
                "target_fps": options.fps,
                "requested_fps": fps,
                "frame_service_ms": preview.service_ms,
            })
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_preview_raises_the_request_after_a_sustained_fast_series() {
        let mut preview = AdaptivePreview::new(8, true);
        let start = Instant::now();
        let mut last = None;
        for sample in 0..9 {
            last = preview.observe(0.5, start + Duration::from_millis(sample * 500), true, true);
        }
        assert_eq!(last, Some(30));
        assert_eq!(preview.fps, 30);
        assert_eq!(preview.adjustments, 1);
    }

    #[test]
    fn adaptive_preview_keeps_a_fixed_explicit_target() {
        let mut preview = AdaptivePreview::new(30, false);
        let start = Instant::now();
        for sample in 0..20 {
            assert_eq!(
                preview.observe(
                    50.0,
                    start + Duration::from_millis(sample * 500),
                    true,
                    true
                ),
                None
            );
        }
        assert_eq!(preview.fps, 30);
    }

    #[test]
    fn kitty_probe_acknowledgement_is_extracted_from_terminal_noise() {
        let reply = b"\x1b[?62;4c\x1b_Gi=33;OK\x1b\\rest";
        assert_eq!(
            parse_kitty_reply(reply),
            Some(cacrremote_terminal::KittyAck {
                image_id: 33,
                ok: true
            })
        );
        assert_eq!(parse_kitty_reply(b"no acknowledgement"), None);
    }
}
