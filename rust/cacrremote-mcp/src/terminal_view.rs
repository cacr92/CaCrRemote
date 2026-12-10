//! Port of `apps/mcp/src/terminal-view.ts`: the interactive terminal viewer
//! behind `cacrremote-mcp view`.
//!
//! shortcut: the viewer is Unix-only until the Windows named-pipe channel
//! lands with the platform unit; signals are polled through a flag instead of
//! aborting in-flight panel calls.

use serde_json::{json, Map, Value};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::common::Failure;
use crate::terminal::TerminalClient;

const DEFAULT_TIMEOUT: u64 = 45_000;
const LOCAL_TIMEOUT: u64 = 7_000;
const FRAME_INTERVAL: Duration = Duration::from_millis(125);

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
pub fn terminal_view(directory: &str, view: &str, cell_aspect: f64) -> Result<(), Failure> {
    if !cell_aspect.is_finite() || !(0.2..=2.0).contains(&cell_aspect) {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    // SAFETY: isatty only inspects the descriptor.
    if unsafe { libc::isatty(0) } != 1
        || unsafe { libc::isatty(1) } != 1
        || std::env::var("TERM").as_deref() == Ok("dumb")
    {
        return Err(Failure::new("VIEW_REQUIRES_TERMINAL"));
    }
    let client = TerminalClient::attach(directory, view)?;
    INTERRUPTED.store(false, Ordering::SeqCst);
    install_signals();
    let mut raw = RawMode::new()?;
    let outcome = run(&client, cell_aspect, &mut raw);
    raw.restore();
    let _ = client.call("detach", &json!({}), 1000);
    restore_signals();
    outcome
}

#[cfg(not(unix))]
pub fn terminal_view(_directory: &str, _view: &str, _cell_aspect: f64) -> Result<(), Failure> {
    Err(Failure::new("PLATFORM_UNSUPPORTED"))
}

#[cfg(unix)]
fn run(client: &TerminalClient, aspect: f64, raw: &mut RawMode) -> Result<(), Failure> {
    let status = client.call("status", &json!({}), LOCAL_TIMEOUT)?;
    if status.get("session_id").and_then(Value::as_str).is_none() {
        connect(client)?;
    }
    raw.enable()?;
    write_out("\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J")?;
    let outcome = render_loop(client, aspect, raw);
    write_out("\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l")?;
    outcome
}

#[cfg(unix)]
fn connect(client: &TerminalClient) -> Result<(), Failure> {
    let listing = client.call("devices", &json!({}), DEFAULT_TIMEOUT)?;
    let devices = listing
        .get("devices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let defaults = listing
        .get("defaults")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let status = client.call("status", &json!({}), LOCAL_TIMEOUT)?;
    let current = status
        .get("device_alias")
        .and_then(Value::as_str)
        .unwrap_or("");
    write_out("CaCrRemote MCP · 终端画面\n")?;
    for device in &devices {
        let alias = device
            .get("device_alias")
            .and_then(Value::as_str)
            .unwrap_or("");
        let id = device
            .get("device_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        write_out(&format!("{alias} ({id})\n"))?;
    }
    let label = if current.is_empty() {
        "设备别名或 9 位 ID：".to_string()
    } else {
        format!("设备别名或 9 位 ID [{current}]：")
    };
    let mut selected = ask(&label, false)?.unwrap_or_default();
    if selected.is_empty() {
        selected = current.to_string();
    }
    let device = devices.iter().find(|device| {
        device.get("device_alias").and_then(Value::as_str) == Some(selected.as_str())
    });
    let mut args = Map::new();
    match device {
        Some(_) => {
            args.insert("device_alias".into(), json!(selected));
        }
        None => {
            args.insert("device_id".into(), json!(selected));
            let server = ask(
                &format!(
                    "服务器 [{}]：",
                    defaults.get("server").and_then(Value::as_str).unwrap_or("")
                ),
                false,
            )?
            .unwrap_or_default();
            args.insert(
                "server".into(),
                if server.is_empty() {
                    defaults.get("server").cloned().unwrap_or(json!(""))
                } else {
                    json!(server)
                },
            );
            let port = ask(
                &format!(
                    "端口 [{}]：",
                    defaults.get("port").and_then(Value::as_u64).unwrap_or(0)
                ),
                false,
            )?
            .unwrap_or_default();
            args.insert(
                "port".into(),
                match port.parse::<u64>() {
                    Ok(port) => json!(port),
                    Err(_) => defaults.get("port").cloned().unwrap_or(json!(0)),
                },
            );
        }
    }
    let control = ask("允许 Agent 操作？[y/N]：", false)?
        .unwrap_or_default()
        .to_lowercase()
        == "y";
    args.insert(
        "mode".into(),
        json!(if control { "control" } else { "observe" }),
    );
    let display = ask("显示器索引 [0]：", false)?.unwrap_or_default();
    args.insert(
        "display_index".into(),
        json!(display.parse::<u32>().unwrap_or(0)),
    );
    let saved = device.is_some_and(|device| {
        device.get("credential_provider").and_then(Value::as_str) != Some("none")
    });
    let reuse = saved
        && ask("使用已保存凭据？[Y/n]：", false)?
            .unwrap_or_default()
            .to_lowercase()
            != "n";
    if !reuse {
        let password = ask("访问密码（隐藏输入，可为空）：", true)?.unwrap_or_default();
        args.insert("password".into(), json!(password));
    }
    write_out("正在连接…\n")?;
    client.call("connect", &Value::Object(args), DEFAULT_TIMEOUT)?;
    Ok(())
}

#[cfg(unix)]
fn unlock(
    client: &TerminalClient,
    request_id: &str,
    device: Option<&str>,
) -> Result<String, Failure> {
    let password = ask(
        "Agent 请求解锁远程系统。请确认远端系统密码框已聚焦。\n系统锁屏密码（隐藏输入，留空取消）：",
        true,
    )?
    .unwrap_or_default();
    let mut args = Map::new();
    args.insert("request_id".into(), json!(request_id));
    let mut cancel = password.is_empty();
    if !cancel {
        args.insert("password".into(), json!(password));
        if let Some(device) = device {
            let listing = client.call("devices", &json!({}), DEFAULT_TIMEOUT)?;
            let saved = listing
                .get("devices")
                .and_then(Value::as_array)
                .is_some_and(|devices| {
                    devices.iter().any(|entry| {
                        entry.get("device_alias").and_then(Value::as_str) == Some(device)
                    })
                });
            if saved {
                match ask("保存到系统凭据库并允许以后自动解锁？[y/N]：", false)?
                {
                    Some(answer) => {
                        args.insert(
                            "remember_password".into(),
                            json!(answer.to_lowercase() == "y"),
                        );
                    }
                    None => cancel = true,
                }
            }
        }
    }
    if cancel {
        args.remove("password");
        args.insert("cancel".into(), json!(true));
    }
    let result = client.call("unlock", &Value::Object(args), DEFAULT_TIMEOUT)?;
    let unlock = result.get("unlock");
    Ok(unlock
        .and_then(|value| value.get("error"))
        .and_then(|value| value.get("code"))
        .and_then(Value::as_str)
        .or_else(|| {
            unlock
                .and_then(|value| value.get("persistence_error"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string())
}

#[cfg(unix)]
fn render_loop(client: &TerminalClient, aspect: f64, raw: &mut RawMode) -> Result<(), Failure> {
    let colors = color_depth(
        std::env::var("COLORTERM").ok().as_deref(),
        std::env::var("TERM").ok().as_deref(),
    );
    let mut status = Value::Object(Map::new());
    let mut status_at: Option<Instant> = None;
    let mut size = String::new();
    let mut prompted = String::new();
    let mut message = String::new();
    let mut stopped = false;
    while !stopped {
        if INTERRUPTED.load(Ordering::SeqCst) {
            break;
        }
        let started = Instant::now();
        if status_at.map_or(true, |at| {
            started.duration_since(at) >= Duration::from_millis(500)
        }) {
            status = client.call("status", &json!({}), LOCAL_TIMEOUT)?;
            status_at = Some(Instant::now());
            if matches!(
                status.get("state").and_then(Value::as_str),
                Some("closed" | "failed" | "disconnected")
            ) {
                break;
            }
        }
        let awaiting = status
            .get("unlock")
            .filter(|unlock| {
                unlock.get("state").and_then(Value::as_str) == Some("awaiting_password")
            })
            .and_then(|unlock| unlock.get("request_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(request_id) = awaiting.filter(|id| *id != prompted) {
            prompted = request_id.clone();
            raw.disable();
            write_out("\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l")?;
            let device = status
                .get("device_alias")
                .and_then(Value::as_str)
                .map(str::to_string);
            message = match unlock(client, &request_id, device.as_deref()) {
                Ok(code) => code,
                Err(error) => error.code,
            };
            raw.enable()?;
            write_out("\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J")?;
            status_at = None;
            size.clear();
            continue;
        }
        // Leave a spare column so terminals with unusual wrap behavior stay safe.
        let (columns, rows) = viewport();
        let next_size = format!("{columns}:{rows}");
        let mut screen = if next_size != size {
            "\x1b[2J".to_string()
        } else {
            String::new()
        };
        size = next_size;
        match client.call(
            "frame",
            &json!({"columns": columns, "rows": rows, "colors": colors, "cell_aspect": aspect}),
            LOCAL_TIMEOUT,
        ) {
            Ok(frame) => {
                if !frame_matches(&frame, columns, rows) {
                    return Err(Failure::new("INVALID_FRAME"));
                }
                for (index, line) in frame["lines"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                {
                    let line = line.as_str().unwrap_or("");
                    screen.push_str(&format!("\x1b[{};1H{line}\x1b[0m\x1b[K", index + 1));
                }
                let cursor = frame.get("cursor").filter(|value| value.is_object());
                let column = cursor
                    .and_then(|value| value.get("column"))
                    .and_then(Value::as_u64);
                let row = cursor
                    .and_then(|value| value.get("row"))
                    .and_then(Value::as_u64);
                if let (Some(column), Some(row)) = (column, row) {
                    if column < columns && row < rows {
                        screen.push_str(&format!(
                            "\x1b[{};{}H\x1b[97;44m↖\x1b[0m",
                            row + 1,
                            column + 1
                        ));
                    }
                }
            }
            Err(error) => {
                if !matches!(
                    error.code.as_str(),
                    "NOT_READY" | "BUSY" | "FRAME_TIMEOUT" | "STALE_OBSERVATION"
                ) {
                    return Err(error);
                }
            }
        }
        let label = match (
            status.get("human_paused").and_then(Value::as_bool) == Some(true),
            status.get("control").and_then(Value::as_bool) == Some(true),
        ) {
            (true, _) => "PAUSED",
            (false, true) => "AGENT CONTROL",
            (false, false) => "OBSERVE",
        };
        let mut bar = format!("{label} | p pause / r resume / d disconnect / q close view");
        if !message.is_empty() {
            bar.push_str(&format!(" | {message}"));
        }
        // No remote strings or credentials are interpolated into terminal control output.
        let bar: String = bar
            .chars()
            .filter(|character| character.is_ascii() && !character.is_ascii_control())
            .take(columns as usize)
            .collect();
        screen.push_str(&format!("\x1b[{};1H\x1b[0m{bar}\x1b[K", rows + 1));
        write_out(&screen)?;
        let remaining = FRAME_INTERVAL.saturating_sub(started.elapsed());
        pump_keys(client, remaining, &mut stopped, &mut message);
    }
    Ok(())
}

#[cfg(unix)]
fn pump_keys(client: &TerminalClient, timeout: Duration, stopped: &mut bool, message: &mut String) {
    let mut poll = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll inspects one valid descriptor for the given timeout.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as i32) };
    if ready <= 0 {
        return;
    }
    let mut buffer = [0u8; 64];
    // SAFETY: the buffer is valid for its declared length.
    let count = unsafe { libc::read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
    if count <= 0 {
        return;
    }
    for key in keys(&buffer[..count as usize]) {
        match key {
            Key::Quit => {
                *stopped = true;
                return;
            }
            Key::Pause => control(client, "pause", message),
            Key::Resume => control(client, "resume", message),
            Key::Disconnect => {
                control(client, "disconnect", message);
                *stopped = true;
                return;
            }
        }
    }
}

#[cfg(unix)]
fn control(client: &TerminalClient, operation: &str, message: &mut String) {
    match client.call("control", &json!({"operation": operation}), LOCAL_TIMEOUT) {
        Ok(_) => message.clear(),
        Err(error) => *message = error.code,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Quit,
    Pause,
    Resume,
    Disconnect,
}

/// Single-byte keys, skipping escape sequences so cursor and function keys do
/// not read as commands.
fn keys(bytes: &[u8]) -> Vec<Key> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == 0x1b {
            index += 1;
            if matches!(bytes.get(index), Some(b'[') | Some(b'O')) {
                index += 1;
                while index < bytes.len() && !(0x40..=0x7e).contains(&bytes[index]) {
                    index += 1;
                }
                index += 1;
            }
            continue;
        }
        if let Some(key) = interpret(byte) {
            found.push(key);
        }
        index += 1;
    }
    found
}

fn interpret(byte: u8) -> Option<Key> {
    match byte {
        0x03 | b'q' => Some(Key::Quit),
        b'p' => Some(Key::Pause),
        b'r' => Some(Key::Resume),
        b'd' => Some(Key::Disconnect),
        _ => None,
    }
}

fn color_depth(colorterm: Option<&str>, term: Option<&str>) -> u64 {
    let colorterm = colorterm.unwrap_or("").to_lowercase();
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        return 24;
    }
    if term.unwrap_or("").to_lowercase().contains("256color") {
        return 256;
    }
    8
}

#[cfg(unix)]
fn viewport() -> (u64, u64) {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ fills the provided winsize for the stdout terminal.
    let filled = unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } == 0;
    let columns = if !filled || size.ws_col == 0 {
        80
    } else {
        u64::from(size.ws_col)
    };
    let rows = if !filled || size.ws_row == 0 {
        24
    } else {
        u64::from(size.ws_row)
    };
    (
        columns.saturating_sub(1).clamp(1, 160),
        rows.saturating_sub(2).clamp(1, 60),
    )
}

/// Only renderer-generated SGR sequences and single-width block glyphs.
fn valid_frame_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            if bytes.get(index + 1) != Some(&b'[') {
                return false;
            }
            index += 2;
            while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b';') {
                index += 1;
            }
            if bytes.get(index) != Some(&b'm') {
                return false;
            }
            index += 1;
            continue;
        }
        let Some(character) = line[index..].chars().next() else {
            return false;
        };
        if !(character == ' ' || ('\u{2580}'..='\u{259f}').contains(&character)) {
            return false;
        }
        index += character.len_utf8();
    }
    true
}

fn frame_matches(frame: &Value, columns: u64, rows: u64) -> bool {
    let Some(lines) = frame.get("lines").and_then(Value::as_array) else {
        return false;
    };
    frame.get("columns").and_then(Value::as_u64) == Some(columns)
        && frame.get("rows").and_then(Value::as_u64) == Some(rows)
        && lines.len() as u64 == rows
        && lines
            .iter()
            .all(|line| line.as_str().is_some_and(valid_frame_line))
}

fn write_out(text: &str) -> Result<(), Failure> {
    let mut output = std::io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .and_then(|_| output.flush())
        .map_err(|_| Failure::new("VIEW_IO_ERROR"))
}

#[cfg(unix)]
pub fn ask(label: &str, hidden: bool) -> Result<Option<String>, Failure> {
    write_out(label)?;
    let previous = set_echo(!hidden);
    let line = read_line();
    if let Some(previous) = previous {
        // SAFETY: the saved termios came from this descriptor.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &previous) };
    }
    if hidden {
        write_out("\n")?;
    }
    match line {
        Ok(Some(text)) => Ok(Some(if hidden {
            text
        } else {
            text.trim().to_string()
        })),
        Ok(None) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => Ok(None),
        Err(_) => Err(Failure::new("VIEW_INPUT_FAILED")),
    }
}

#[cfg(unix)]
fn set_echo(echo: bool) -> Option<libc::termios> {
    // SAFETY: termios structs are filled by tcgetattr before use.
    unsafe {
        let mut current: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut current) != 0 {
            return None;
        }
        let previous = current;
        if echo {
            current.c_lflag |= libc::ECHO;
        } else {
            current.c_lflag &= !libc::ECHO;
        }
        if libc::tcsetattr(0, libc::TCSAFLUSH, &current) != 0 {
            return None;
        }
        Some(previous)
    }
}

#[cfg(unix)]
fn read_line() -> std::io::Result<Option<String>> {
    let mut text = Vec::new();
    let mut byte = 0u8;
    loop {
        // SAFETY: reading one byte into a valid buffer.
        let count = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
        if count == 1 {
            match byte {
                b'\n' => break,
                b'\r' => {}
                byte => text.push(byte),
            }
        } else if count == 0 {
            return Ok(None);
        } else {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                return Err(error);
            }
            if error.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            return Err(error);
        }
    }
    Ok(Some(String::from_utf8_lossy(&text).to_string()))
}

#[cfg(unix)]
extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores an atomic flag.
        unsafe { libc::signal(signal, interrupted as *const () as libc::sighandler_t) };
    }
}

#[cfg(unix)]
fn restore_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: restoring the default disposition for the same signals.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

#[cfg(unix)]
struct RawMode {
    previous: libc::termios,
    enabled: bool,
}

#[cfg(unix)]
impl RawMode {
    fn new() -> Result<Self, Failure> {
        // SAFETY: tcgetattr fills the zeroed struct for stdin.
        unsafe {
            let mut previous: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut previous) != 0 {
                return Err(Failure::new("VIEW_REQUIRES_TERMINAL"));
            }
            Ok(Self {
                previous,
                enabled: false,
            })
        }
    }

    fn enable(&mut self) -> Result<(), Failure> {
        let mut settings = self.previous;
        // SAFETY: cfmakeraw only mutates the local copy.
        unsafe { libc::cfmakeraw(&mut settings) };
        self.apply(&settings)?;
        self.enabled = true;
        Ok(())
    }

    fn disable(&mut self) {
        if self.enabled {
            let _ = self.apply(&self.previous);
            self.enabled = false;
        }
    }

    fn restore(&mut self) {
        self.disable();
    }

    fn apply(&self, settings: &libc::termios) -> Result<(), Failure> {
        // SAFETY: settings came from tcgetattr or a copy of it.
        if unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, settings) } != 0 {
            return Err(Failure::new("VIEW_REQUIRES_TERMINAL"));
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for RawMode {
    fn drop(&mut self) {
        self.disable();
    }
}

#[cfg(test)]
mod tests {
    use super::{color_depth, frame_matches, keys, valid_frame_line, Key};
    use serde_json::json;

    #[test]
    fn frame_lines_accept_only_renderer_output() {
        assert!(valid_frame_line(""));
        assert!(valid_frame_line("  \u{2590}\u{2584} "));
        assert!(valid_frame_line("\x1b[38;5;16m\u{2580}\x1b[0m"));
        assert!(!valid_frame_line("text"));
        assert!(!valid_frame_line("\x1b[2J"));
        assert!(!valid_frame_line("\x1b[31"));
        assert!(!valid_frame_line("\u{2580}\n"));
        assert!(!valid_frame_line("\x1b]0;title\x07"));
    }

    #[test]
    fn frames_must_match_the_requested_viewport() {
        let frame = json!({"columns": 3, "rows": 2, "lines": ["\u{2580}\u{2580}\u{2580}", "   "]});
        assert!(frame_matches(&frame, 3, 2));
        assert!(!frame_matches(&frame, 4, 2));
        assert!(!frame_matches(
            &json!({"columns": 3, "rows": 2, "lines": ["x"]}),
            3,
            2
        ));
    }

    #[test]
    fn commands_skip_escape_sequences() {
        assert_eq!(keys(b"q"), vec![Key::Quit]);
        assert_eq!(keys(b"\x03"), vec![Key::Quit]);
        assert_eq!(keys(b"prd"), vec![Key::Pause, Key::Resume, Key::Disconnect]);
        assert_eq!(keys(b"\x1b[A"), vec![]);
        assert_eq!(keys(b"\x1b[1;5P"), vec![]);
        assert_eq!(keys(b"\x1bq"), vec![Key::Quit]);
    }

    #[test]
    fn color_depth_follows_the_environment() {
        assert_eq!(color_depth(Some("truecolor"), Some("xterm")), 24);
        assert_eq!(color_depth(Some("24BIT"), None), 24);
        assert_eq!(color_depth(None, Some("xterm-256color")), 256);
        assert_eq!(color_depth(None, Some("xterm")), 8);
        assert_eq!(color_depth(None, None), 8);
    }
}
