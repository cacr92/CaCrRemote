//! Port of `libs/terminal/src/input.cpp`.

use std::time::{Duration, Instant};

use crate::kitty::{parse_kitty_ack, KittyAck};
use crate::metrics::TerminalMetrics;
use crate::render::{layout, map_pointer, Grid};

/// The remote-input surface `Input` drives. `ControllerSession` implements it
/// in the desktop app; tests record the calls instead.
pub trait Session {
    fn key(&mut self, key: i32, down: bool);
    fn set_control(&mut self, enabled: bool);
    fn pointer(&mut self, x: f32, y: f32, flag: i32, wheel: i32) -> bool;
    fn text(&mut self, text: &[u8]) -> bool;
}

pub struct Input {
    pub exit: bool,
    pub control: bool,
    pub native: bool,
    pub command_mode: bool,
    pub error: String,
    pub zoom: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub view_revision: u64,
    pub mouse_reports: u64,
    pub mouse_legacy_reports: u64,
    pub mouse_forwarded: u64,
    pub mouse_send_failures: u64,
    pub terminal_metrics: TerminalMetrics,
    pub kitty_ack: Option<KittyAck>,
    pending: Vec<u8>,
    last_input: Option<Instant>,
    pasting: bool,
    mouse_buttons: u32,
    pointer_x: f32,
    pointer_y: f32,
    mouse_column: i32,
    mouse_row: i32,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            exit: false,
            control: false,
            native: false,
            command_mode: false,
            error: String::new(),
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            view_revision: 0,
            mouse_reports: 0,
            mouse_legacy_reports: 0,
            mouse_forwarded: 0,
            mouse_send_failures: 0,
            terminal_metrics: TerminalMetrics::default(),
            kitty_ack: None,
            pending: Vec::new(),
            last_input: None,
            pasting: false,
            mouse_buttons: 0,
            pointer_x: 0.5,
            pointer_y: 0.5,
            mouse_column: -1,
            mouse_row: -1,
        }
    }
}

impl Input {
    pub fn new() -> Self {
        Self::default()
    }

    fn tap<S: Session>(session: &mut S, key: i32, modifier: i32) {
        if modifier != 0 {
            session.key(modifier, true);
        }
        session.key(key, true);
        session.key(key, false);
        if modifier != 0 {
            session.key(modifier, false);
        }
    }

    fn local_key<S: Session>(&mut self, key: i32, session: &mut S, grid: Option<&Grid>) -> bool {
        if key == 29 {
            if self.command_mode {
                self.command_mode = false;
                session.set_control(self.control);
                if self.control {
                    Self::tap(session, 0xDD, 17); // VK_OEM_6: right bracket.
                }
            } else {
                self.command_mode = true;
                // Release held buttons and suspend remote input while choosing a command.
                session.set_control(false);
                self.mouse_buttons = 0;
            }
            return true;
        }
        if self.control && !self.command_mode {
            return false;
        }
        if key == i32::from(b'?') {
            self.command_mode = true;
            session.set_control(false);
            self.mouse_buttons = 0;
            return true;
        }
        if self.command_mode && (key == 27 || key == 3) {
            self.command_mode = false;
            session.set_control(self.control);
            return true;
        }
        let key_byte = u8::try_from(key).ok().filter(|_| (0..=255).contains(&key));
        match key_byte {
            Some(b'q') | Some(3) => {
                self.exit = true;
                self.command_mode = false;
                self.control = false;
            }
            Some(b'c') => self.control = !self.control,
            Some(b'+') | Some(b'=') | Some(b'-') | Some(b'f') | Some(b'i') | Some(b'j')
            | Some(b'k') | Some(b'l') => {
                self.navigate(char::from(key_byte.unwrap()), grid);
            }
            _ if !self.command_mode => return false,
            _ => self.error = "Unknown local command; ? for help".to_string(),
        }
        session.set_control(self.control && !self.command_mode);
        if !self.control || self.command_mode {
            self.mouse_buttons = 0;
        }
        true
    }

    fn zoom_to(&mut self, next_zoom: f64, grid: Option<&Grid>) {
        if next_zoom == self.zoom {
            return;
        }
        if let Some(grid) = grid {
            if self.mouse_column >= 0 && self.mouse_row >= 0 {
                let mut v = grid.viewport;
                v.zoom = self.zoom;
                v.native = self.native;
                v.center_x = self.center_x;
                v.center_y = self.center_y;
                // Rebuild from the requested view so queued key/wheel repeats compose
                // even when the terminal is still displaying an earlier frame.
                let before = layout(grid.source_width, grid.source_height, v).ok();
                if let Some(before) = before {
                    if let Some(anchor) = map_pointer(&before, self.mouse_column, self.mouse_row) {
                        v.zoom = next_zoom;
                        if let Ok(after) = layout(grid.source_width, grid.source_height, v) {
                            if let Some(moved) =
                                map_pointer(&after, self.mouse_column, self.mouse_row)
                            {
                                let center = |origin: i32, size: i32, extent: u32, shift: f64| {
                                    let half = f64::from(size) * 0.5 / f64::from(extent);
                                    ((f64::from(origin)
                                        + f64::from(size) * 0.5
                                        + shift * f64::from(extent - 1))
                                        / f64::from(extent))
                                    .clamp(half, 1.0 - half)
                                };
                                // Use the actual, clamped crop center and the same source-pixel
                                // mapping as remote input. Letterboxing and status rows stay aligned.
                                self.center_x = center(
                                    after.source.x,
                                    after.source.width,
                                    after.source_width,
                                    f64::from(anchor.0) - f64::from(moved.0),
                                );
                                self.center_y = center(
                                    after.source.y,
                                    after.source.height,
                                    after.source_height,
                                    f64::from(anchor.1) - f64::from(moved.1),
                                );
                            }
                        }
                    }
                }
            }
        }
        self.zoom = next_zoom;
    }

    fn navigate(&mut self, key: char, grid: Option<&Grid>) {
        if key == '+' || key == '=' {
            self.zoom_to((self.zoom * 2.0).min(32.0), grid);
        }
        if key == '-' {
            self.zoom_to((self.zoom / 2.0).max(1.0), grid);
        }
        if key == 'f' {
            self.native = false;
            self.zoom = 1.0;
            self.center_x = 0.5;
            self.center_y = 0.5;
        }
        // Use the displayed crop as the pan step, including native pixel mode.
        let dx = grid
            .filter(|grid| grid.source_width != 0)
            .map_or(1.0 / self.zoom, |grid| {
                f64::from(grid.source.width) / f64::from(grid.source_width)
            });
        let dy = grid
            .filter(|grid| grid.source_height != 0)
            .map_or(1.0 / self.zoom, |grid| {
                f64::from(grid.source.height) / f64::from(grid.source_height)
            });
        if matches!(key, 'i' | 'j' | 'k' | 'l') {
            self.center_x = self.center_x.clamp(dx / 2.0, 1.0 - dx / 2.0);
            self.center_y = self.center_y.clamp(dy / 2.0, 1.0 - dy / 2.0);
        }
        if key == 'j' {
            self.center_x -= 0.2 * dx;
        }
        if key == 'l' {
            self.center_x += 0.2 * dx;
        }
        if key == 'i' {
            self.center_y -= 0.2 * dy;
        }
        if key == 'k' {
            self.center_y += 0.2 * dy;
        }
        self.center_x = self.center_x.clamp(0.0, 1.0);
        self.center_y = self.center_y.clamp(0.0, 1.0);
        self.view_revision += 1;
    }

    fn mouse<S: Session>(
        &mut self,
        b: i32,
        x: i32,
        y: i32,
        release: bool,
        session: &mut S,
        grid: Option<&Grid>,
    ) {
        self.mouse_reports += 1;
        // Extra mouse buttons must not alias the three supported remote buttons.
        if !(0..128).contains(&b) || x <= 0 || y <= 0 {
            return;
        }
        // Track terminal coordinates even in local command mode. Re-map them for
        // every zoom; a stationary mouse must follow subsequent view changes.
        self.mouse_column = x - 1;
        self.mouse_row = y - 1;
        let Some(grid) = grid else { return };
        if self.command_mode {
            return;
        }
        let pos = map_pointer(grid, self.mouse_column, self.mouse_row);
        if !self.control {
            if let Some(pos) = pos {
                if !release {
                    if b & 64 != 0 {
                        self.navigate(if b & 1 != 0 { '-' } else { '+' }, Some(grid));
                    } else if b == 0 {
                        self.center_x = f64::from(pos.0);
                        self.center_y = f64::from(pos.1);
                        self.native = true;
                        self.zoom = 1.0;
                        self.view_revision += 1;
                    }
                }
            }
            return;
        }
        if pos.is_none() && !release {
            return;
        }
        if let Some(pos) = pos {
            self.pointer_x = pos.0;
            self.pointer_y = pos.1;
        }
        // Linux/X11 only positions the cursor on move events. A click or wheel
        // report can arrive without prior motion, including over an SSH terminal.
        // Always position before a button/scroll event; still release on failure.
        if pos.is_some() && !self.send(session, 0, 0) && !release {
            return;
        }
        if b & 64 != 0 {
            if !release {
                let wheel = if b & 1 != 0 { -120 } else { 120 };
                self.send(session, if b & 2 != 0 { 8 } else { 7 }, wheel);
            }
            return;
        }
        if b & 32 != 0 {
            return;
        }
        let base = b & 3;
        if base == 3 {
            // Legacy reports identify a release, but not which button was released.
            if release {
                for index in 0..3u32 {
                    if self.mouse_buttons & (1 << index) != 0
                        && self.send(session, 2 + index as i32 * 2, 0)
                    {
                        self.mouse_buttons &= !(1 << index);
                    }
                }
            }
            return;
        }
        let index = if base == 0 {
            0
        } else if base == 1 {
            2
        } else {
            1
        };
        if self.send(session, 1 + index * 2 + i32::from(release), 0) {
            if release {
                self.mouse_buttons &= !(1 << index);
            } else {
                self.mouse_buttons |= 1 << index;
            }
        }
    }

    fn send<S: Session>(&mut self, session: &mut S, flag: i32, wheel: i32) -> bool {
        if session.pointer(self.pointer_x, self.pointer_y, flag, wheel) {
            self.mouse_forwarded += 1;
            true
        } else {
            self.mouse_send_failures += 1;
            false
        }
    }

    pub fn feed<S: Session>(&mut self, bytes: &[u8], session: &mut S, grid: Option<&Grid>) {
        if self.exit {
            return;
        }
        if self.pending.len() + bytes.len() > 32768 {
            self.pending.clear();
            self.pasting = false;
            session.set_control(false);
            self.mouse_buttons = 0;
            self.control = false;
            return;
        }
        if !bytes.is_empty() {
            self.last_input = Some(Instant::now());
            self.error.clear();
        }
        if bytes.is_empty()
            && self.pending.as_slice() == b"\x1b"
            && self
                .last_input
                .map_or(true, |last| last.elapsed() > Duration::from_millis(80))
        {
            if !self.local_key(27, session, grid) {
                Self::tap(session, 27, 0);
            }
            self.pending.clear();
            return;
        }
        self.pending.extend_from_slice(bytes);
        while !self.pending.is_empty() {
            if self.pasting {
                let Some(end) = find(&self.pending, b"\x1b[201~") else {
                    return; // bounded by 32 KiB; one UTF-8 transaction
                };
                // Drop local-mode paste without leaving the mode or running commands.
                if self.control && !self.command_mode && !session.text(&self.pending[..end]) {
                    self.error = "Remote UTF-8 text input unavailable".to_string();
                }
                self.pending.drain(..end + 6);
                self.pasting = false;
                continue;
            }
            let c = self.pending[0];
            if c == 29 {
                self.local_key(i32::from(c), session, grid);
                self.pending.drain(..1);
                continue;
            }
            if c == 27 {
                if self.pending.len() < 2 {
                    return;
                }
                if self.pending.starts_with(b"\x1b[200~") {
                    self.pasting = true;
                    self.pending.drain(..6);
                    continue;
                }
                if self.pending[1] == b'_' {
                    let Some(end) = find(&self.pending[2..], b"\x1b\\").map(|at| at + 2) else {
                        return;
                    };
                    if let Some(ack) = parse_kitty_ack(&self.pending[..end + 2]) {
                        self.kitty_ack = Some(ack);
                    }
                    self.pending.drain(..end + 2);
                    continue;
                }
                if self.pending[1] == b'[' || self.pending[1] == b'O' {
                    if self.pending.starts_with(b"\x1b[M") {
                        // Normal (non-SGR) reports have three raw bytes after CSI M.
                        // Keep the whole packet buffered across reads so its coordinates
                        // cannot become keystrokes or local commands.
                        if self.pending.len() < 6 {
                            return;
                        }
                        let b = i32::from(self.pending[3]) - 32;
                        let x = i32::from(self.pending[4]) - 32;
                        let y = i32::from(self.pending[5]) - 32;
                        self.pending.drain(..6);
                        if b >= 0 && x > 0 && y > 0 {
                            self.mouse_legacy_reports += 1;
                            let release = (b & 3) == 3 && (b & (32 | 64)) == 0;
                            self.mouse(b, x, y, release, session, grid);
                        }
                        continue;
                    }
                    let mut end = 2;
                    while end < self.pending.len()
                        && !(self.pending[end] >= b'@' && self.pending[end] <= b'~')
                    {
                        end += 1;
                    }
                    if end == self.pending.len() {
                        return;
                    }
                    let seq = self.pending[..end + 1].to_vec();
                    self.pending.drain(..end + 1);
                    if seq.last() == Some(&b't') {
                        self.terminal_metrics.report(&seq);
                        continue;
                    }
                    if seq == b"\x1b[O" {
                        self.control = false;
                        session.set_control(false);
                        self.mouse_buttons = 0;
                        self.mouse_column = -1;
                        self.mouse_row = -1;
                        continue;
                    }
                    let key = match seq.as_slice() {
                        b"\x1b[A" | b"\x1bOA" => 38,
                        b"\x1b[B" | b"\x1bOB" => 40,
                        b"\x1b[C" | b"\x1bOC" => 39,
                        b"\x1b[D" | b"\x1bOD" => 37,
                        b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" | b"\x1b[7~" => 36,
                        b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" | b"\x1b[8~" => 35,
                        b"\x1b[3~" => 46,
                        b"\x1b[5~" => 33,
                        b"\x1b[6~" => 34,
                        b"\x1bOP" => 112,
                        b"\x1bOQ" => 113,
                        b"\x1bOR" => 114,
                        b"\x1bOS" => 115,
                        _ => 0,
                    };
                    if key != 0 {
                        if (!self.control || self.command_mode) && (37..=40).contains(&key) {
                            self.local_key(
                                i32::from(match key {
                                    37 => b'j',
                                    38 => b'i',
                                    39 => b'l',
                                    _ => b'k',
                                }),
                                session,
                                grid,
                            );
                            continue;
                        }
                        if self.command_mode {
                            self.local_key(0, session, grid);
                        } else {
                            Self::tap(session, key, 0);
                        }
                        continue;
                    }
                    let action = *seq.last().unwrap_or(&0);
                    let mut mouse =
                        seq.starts_with(b"\x1b[<") && (action == b'M' || action == b'm');
                    let mut values = [0i32; 3];
                    let mut cur = 3.min(seq.len());
                    let limit = seq.len() - 1;
                    for (position, value) in values.iter_mut().enumerate() {
                        if !mouse {
                            break;
                        }
                        match parse_int(&seq, &mut cur, limit) {
                            Some(parsed) if (0..=10000).contains(&parsed) => *value = parsed,
                            _ => {
                                mouse = false;
                                break;
                            }
                        }
                        if position != 2 {
                            mouse = mouse && cur < limit && seq[cur] == b';';
                            if mouse {
                                cur += 1;
                            }
                        } else {
                            mouse = mouse && cur == limit;
                        }
                    }
                    if mouse {
                        self.mouse(
                            values[0],
                            values[1],
                            values[2],
                            action == b'm',
                            session,
                            grid,
                        );
                    }
                    continue;
                }
                // Alt+ASCII letter: a tap with explicit modifier release.
                if self.command_mode {
                    self.local_key(0, session, grid);
                } else if self.pending[1].is_ascii_lowercase() {
                    Self::tap(session, i32::from(self.pending[1] - b'a' + b'A'), 18);
                }
                self.pending.drain(..2);
                continue;
            }
            if c < 32 || c == 127 {
                self.pending.drain(..1);
                if self.local_key(i32::from(c), session, grid) {
                    if self.exit {
                        return;
                    }
                } else if c == 13 || c == 10 {
                    Self::tap(session, 13, 0);
                } else if c == 9 {
                    Self::tap(session, 9, 0);
                } else if c == 127 || c == 8 {
                    Self::tap(session, 8, 0);
                } else if (1..=26).contains(&c) {
                    Self::tap(session, i32::from(b'A' + c - 1), 17);
                }
                continue;
            }
            let n = if c < 128 {
                1
            } else if c & 0xe0 == 0xc0 {
                2
            } else if c & 0xf0 == 0xe0 {
                3
            } else if c & 0xf8 == 0xf0 {
                4
            } else {
                1
            };
            if self.pending.len() < n {
                return;
            }
            let text = self.pending[..n].to_vec();
            self.pending.drain(..n);
            if self.local_key(i32::from(c), session, grid) {
                if self.exit {
                    return;
                }
            } else if self.control && !session.text(&text) {
                self.error = "Remote UTF-8 text input unavailable".to_string();
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// `std::from_chars` for an integer between `start` and `limit`.
fn parse_int(bytes: &[u8], start: &mut usize, limit: usize) -> Option<i32> {
    let mut cur = *start;
    let negative = bytes.get(cur) == Some(&b'-');
    if negative || bytes.get(cur) == Some(&b'+') {
        cur += 1;
    }
    let digits = cur;
    let mut value: i64 = 0;
    while cur < limit && bytes[cur].is_ascii_digit() {
        value = value * 10 + i64::from(bytes[cur] - b'0');
        if value > i64::from(i32::MAX) + 1 {
            return None;
        }
        cur += 1;
    }
    if cur == digits {
        return None;
    }
    *start = cur;
    let signed = if negative { -value } else { value };
    i32::try_from(signed).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        events: Vec<String>,
        pointer_ok: bool,
        text_ok: bool,
    }

    impl Recorder {
        fn ok() -> Self {
            Self {
                pointer_ok: true,
                text_ok: true,
                ..Self::default()
            }
        }
    }

    impl Session for Recorder {
        fn key(&mut self, key: i32, down: bool) {
            self.events.push(format!("key {key} {down}"));
        }

        fn set_control(&mut self, enabled: bool) {
            self.events.push(format!("control {enabled}"));
        }

        fn pointer(&mut self, x: f32, y: f32, flag: i32, wheel: i32) -> bool {
            self.events.push(format!("pointer {x} {y} {flag} {wheel}"));
            self.pointer_ok
        }

        fn text(&mut self, text: &[u8]) -> bool {
            self.events
                .push(format!("text {}", String::from_utf8_lossy(text)));
            self.text_ok
        }
    }

    #[test]
    fn taps_alt_letters_and_buffers_escape() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"\x1b[", &mut recorder, None);
        assert!(recorder.events.is_empty());
        input.feed(b"A", &mut recorder, None);
        input.feed(b"\x1ba", &mut recorder, None);
        assert_eq!(
            recorder.events,
            vec![
                "control false",
                "key 18 true",
                "key 65 true",
                "key 65 false",
                "key 18 false"
            ]
        );
    }

    #[test]
    fn local_commands_toggle_modes() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"c", &mut recorder, None);
        assert!(input.control);
        input.feed(b"q", &mut recorder, None);
        assert!(!input.exit);
        input.feed(b"\x1d", &mut recorder, None);
        input.feed(b"q", &mut recorder, None);
        assert!(input.exit);
        assert!(!input.control);
    }

    #[test]
    fn command_mode_restores_control() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"c", &mut recorder, None);
        input.feed(b"\x1d", &mut recorder, None);
        assert!(input.command_mode);
        input.feed(b"\x1d", &mut recorder, None);
        assert!(!input.command_mode);
        assert!(recorder.events.iter().any(|event| event == "key 221 true"));
    }

    #[test]
    fn reports_local_errors_for_unknown_commands() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"?", &mut recorder, None);
        input.feed(b"z", &mut recorder, None);
        assert_eq!(input.error, "Unknown local command; ? for help");
    }

    #[test]
    fn forwards_text_and_reports_failures() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"c", &mut recorder, None);
        input.feed(b"hi", &mut recorder, None);
        assert!(recorder.events.iter().any(|event| event == "text h"));
        let mut failing = Recorder::default();
        let mut input = Input::new();
        input.feed(b"c", &mut failing, None);
        input.feed(b"x", &mut failing, None);
        assert_eq!(input.error, "Remote UTF-8 text input unavailable");
    }

    #[test]
    fn forwards_sgr_mouse_and_counts() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        let frame = crate::render::DecodedFrame {
            width: 16,
            height: 16,
            nv12: vec![0; 16 * 16 * 3 / 2],
        };
        let grid = crate::render::convert(&frame, crate::Viewport::default()).unwrap();
        input.feed(b"c", &mut recorder, Some(&grid));
        input.feed(b"\x1b[<0;20;5M", &mut recorder, Some(&grid));
        assert_eq!(input.mouse_reports, 1);
        assert!(input.mouse_forwarded >= 1);
    }

    #[test]
    fn buffers_partial_sequences() {
        let mut input = Input::new();
        let mut recorder = Recorder::ok();
        input.feed(b"\x1b[", &mut recorder, None);
        assert!(recorder.events.is_empty());
        input.feed(b"A", &mut recorder, None);
        assert!(!recorder.events.is_empty());
    }
}
