//! Rust twin of `cpp/main.cpp`.
//!
//! Reads one JSON command per line and prints one canonical JSON result per
//! line. Every line must be byte-identical to the C++ oracle's output; the
//! `run.sh` script runs both over the corpus and diffs them.

use std::io::{self, BufRead, Read, Write};
use std::time::{Duration, Instant};

use cacrremote_cli::automation::{
    build_input_sequence, build_input_steps, build_unlock_steps, ImageRegion, InputGeometry, Step,
    StepKind,
};
use cacrremote_controller::controller_files::ControllerFiles;
use cacrremote_controller::cursor_presentation::{CapturedCursorImage, MobileCursorPresentation};
use cacrremote_controller::device_trust::DeviceTrustIdentity;
use cacrremote_controller::file_browser::{
    destination as fb_destination, directory as fb_directory_fn, page as fb_page,
    parse_cursor as fb_parse_cursor, text as fb_text, wire_directory as fb_wire_directory,
};
use cacrremote_controller::file_transfer_core::{
    Options as TransferOptions, ReceiveState as TransferReceiveState, Session as TransferSession,
};
use cacrremote_controller::game_input::{GameInput, GamePointer};
use cacrremote_controller::game_layout::update_game_layout;
use cacrremote_controller::protocol::{
    display_resolution_message, privacy_message, relative_mouse_message, secure_attention_message,
    video_settings_message,
};
use cacrremote_controller::relative_mouse::RelativeMouseMotion;
use cacrremote_controller::video_timing::video_latency_milliseconds;
use cacrremote_terminal::input::{Input as TermInput, Session as TermSession};
use cacrremote_terminal::render::{
    convert as term_convert, difference as term_difference, image_pixels as term_image_pixels,
    lines as term_lines, map_pointer as term_map_pointer, DecodedFrame,
};
use cacrremote_terminal::Viewport as TermViewport;
use cacrremote_terminal::{
    kitty as term_kitty, kitty_present, kitty_reply, kitty_shared_upload, parse_kitty_ack,
    sixel as term_sixel, sixel_reply,
};
use cacrremote_terminal::{status_lines, StatusBar, TerminalMetrics, Viewport};
use cacrremote_wire::app_version::{
    available_app_update, check_platform_app_update, extract_date_from_version,
    extract_numeric_part, is_newer_date, is_newer_version_with_metadata, is_valid_app_version,
    parse_version_info_json, VersionInfo,
};
use cacrremote_wire::cursor::{
    CursorHiddenReason, CursorPresentation, CursorRenderMode, CursorState, HostPlatform,
    RemoteCursorShape,
};
use cacrremote_wire::display_resolution::{
    DisplayResolution, DisplayResolutionChange, DisplayResolutionInfo, DisplayResolutionPreference,
};
use cacrremote_wire::display_stream_id::{
    is_registered_display_stream_id, resolve_display_stream_id,
};
use cacrremote_wire::file_transfer::{
    decode_file_chunk, decode_file_transfer_ack, encode_file_cancel, encode_file_chunk,
    encode_file_transfer_ack, FileTransferAck,
};
use cacrremote_wire::first_frame_retry::FirstFrameRetry;
use cacrremote_wire::nlohmann_float::to_json_string;
use cacrremote_wire::preview_subscription::PreviewSubscription;
use cacrremote_wire::remote_action::{
    host_supports_relative_mouse, make_host_information, ControlType, CursorImage, HostDisplay,
    HostInfo, Key, KeyFlag, KeyboardState, KeyboardStateKey, MicrophoneControl, MicrophoneState,
    Mouse, MouseFlag, Payload, PenSample, PrivacyCommand, PrivacyCommandFlag, PrivacyState,
    PrivacyStatus, RemoteAction, ServiceCommand, ServiceCommandFlag, ServiceStatus, TouchContact,
    TouchPhase, VideoCodecStatus, VideoSettings, MAX_KEYBOARD_STATE_KEYS,
};
use cacrremote_wire::resolution_prefs::{
    display_resolution_preferences_json, parse_display_resolution_preferences,
};
use cacrremote_wire::web_clipboard::{self, Assembler};
use serde_json::{json, Value};

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    out
}

fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

/// C++ `FromHex`: an odd trailing character is dropped, unknown nibbles are 0.
fn from_hex(hex: &str) -> Vec<u8> {
    let bytes = hex.as_bytes();
    (0..bytes.len() / 2)
        .map(|i| (nibble(bytes[2 * i]) << 4) | nibble(bytes[2 * i + 1]))
        .collect()
}

/// C++ `std::stoul(text, nullptr, 16)` for well-formed input.
fn parse_stoul_hex(text: &str) -> u64 {
    let text = text.trim_start();
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let mut value: u64 = 0;
    for c in text.bytes() {
        let digit = (c as char).to_digit(16);
        match digit {
            Some(digit) => value = value.wrapping_mul(16).wrapping_add(u64::from(digit)),
            None => break,
        }
    }
    if negative {
        value.wrapping_neg()
    } else {
        value
    }
}

/// C++ `ReadFloat`: numbers, plus "nan"/"inf"/"-inf"/"bits:<hex>" strings.
fn read_float(value: &Value, fallback: f32) -> f32 {
    if let Some(number) = value.as_f64() {
        return number as f32;
    }
    if let Some(text) = value.as_str() {
        match text {
            "nan" => return f32::NAN,
            "inf" => return f32::INFINITY,
            "-inf" => return f32::NEG_INFINITY,
            _ => {}
        }
        if let Some(bits) = text.strip_prefix("bits:") {
            return f32::from_bits(parse_stoul_hex(bits) as u32);
        }
    }
    fallback
}

fn ft_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Path relative to the scenario root, always with `/` separators.
fn ft_relative(root: &std::path::Path, path: &std::path::Path) -> String {
    path.strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// Hides staging tokens, subdirectory tokens and conflict timestamps so the two
/// implementations can be compared byte for byte.
fn ft_normalize(path: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in path.split('/') {
        if part.starts_with(".cacrremote-") {
            parts.push(".cacrremote-staging".to_string());
            continue;
        }
        let token = !part.is_empty()
            && part.contains('-')
            && part
                .chars()
                .all(|character| character.is_ascii_digit() || character == '-');
        if token {
            parts.push("token".to_string());
            continue;
        }
        let characters: Vec<char> = part.chars().collect();
        let mut cleaned = String::new();
        let mut index = 0;
        while index < characters.len() {
            if characters[index] == '_' {
                let mut end = index + 1;
                while end < characters.len() && characters[end].is_ascii_digit() {
                    end += 1;
                }
                if end - index > 10 {
                    cleaned.push_str("_stamp");
                    index = end;
                    continue;
                }
            }
            cleaned.push(characters[index]);
            index += 1;
        }
        parts.push(cleaned);
    }
    parts.join("/")
}

fn ft_collect(dir: &std::path::Path, root: &std::path::Path, files: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            ft_collect(&path, root, files);
        } else if path.is_file() {
            // Staging files are private to the session; only published output counts.
            if path.file_name().is_some_and(|name| name == ".partial") {
                continue;
            }
            if let Ok(content) = std::fs::read(&path) {
                files.push((ft_normalize(&ft_relative(root, &path)), content));
            }
        }
    }
}

fn from_base64(text: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(c - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for &c in text {
        if c == b'=' {
            break;
        }
        let Some(v) = value(c) else { continue };
        buffer = (buffer << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

fn kitty_canonical(image: &[u8]) -> Option<Value> {
    let mut payload = Vec::new();
    let mut flags = Vec::new();
    let mut head = Vec::new();
    let mut pos = 0;
    while image.get(pos..pos + 3) == Some(b"\x1b_G") {
        let rel = image[pos + 3..]
            .windows(2)
            .position(|window| window == b"\x1b\\")?;
        let end = pos + 3 + rel;
        let body = &image[pos + 3..end];
        let separator = body.iter().position(|&b| b == b';')?;
        let header = &body[..separator];
        let flag = &header[header.len().saturating_sub(3)..];
        if flag != b"m=0" && flag != b"m=1" {
            return None;
        }
        if pos == 0 {
            let mut trimmed = header.to_vec();
            if let Some(comma) = trimmed.iter().rposition(|&b| b == b',') {
                if trimmed[comma + 1..].starts_with(b"m=") {
                    trimmed.truncate(comma + 1);
                }
            }
            head = trimmed;
        }
        flags.push(String::from_utf8_lossy(flag).to_string());
        payload.extend_from_slice(&body[separator + 1..]);
        pos = end + 2;
    }
    let tail = &image[pos..];
    let head_text = String::from_utf8_lossy(&head);
    let number_after = |key: &str| -> Option<usize> {
        let start = head_text.find(key)? + key.len();
        let digits: String = head_text[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
    };
    let width = number_after("s=")?;
    let height = number_after("v=")?;
    let raw = from_base64(&payload)?;
    let mut decoder = flate2::read::ZlibDecoder::new(&raw[..]);
    let mut rgb = Vec::new();
    decoder.read_to_end(&mut rgb).ok()?;
    if rgb.len() != width * height * 3 {
        return None;
    }
    let framing = flags.last().is_some_and(|flag| flag == "m=0")
        && flags[..flags.len().saturating_sub(1)]
            .iter()
            .all(|flag| flag == "m=1");
    Some(json!({
        "head": to_hex(&head),
        "framing": framing,
        "rgb": to_hex(&rgb),
        "tail": to_hex(tail),
    }))
}

struct RecordingSession {
    events: Vec<String>,
    pointer_ok: bool,
    text_ok: bool,
}

impl TermSession for RecordingSession {
    fn key(&mut self, key: i32, down: bool) {
        self.events.push(format!("key {key} {}", i32::from(down)));
    }

    fn set_control(&mut self, enabled: bool) {
        self.events.push(format!("control {}", i32::from(enabled)));
    }

    fn pointer(&mut self, x: f32, y: f32, flag: i32, wheel: i32) -> bool {
        self.events.push(format!(
            "pointer {} {} {flag} {wheel} {}",
            x.to_bits(),
            y.to_bits(),
            i32::from(self.pointer_ok)
        ));
        self.pointer_ok
    }

    fn text(&mut self, text: &[u8]) -> bool {
        self.events
            .push(format!("text {} {}", to_hex(text), i32::from(self.text_ok)));
        self.text_ok
    }
}

fn read_terminal_viewport(source: &Value) -> TermViewport {
    TermViewport {
        columns: value_i64(source, "columns", 80) as i32,
        rows: value_i64(source, "rows", 23) as i32,
        cell_aspect: value_f64(source, "cell_aspect", 0.5),
        utf8: value_bool(source, "utf8", true),
        colors: value_i64(source, "colors", 24) as i32,
        detail: if value_i64(source, "detail", 0) != 0 {
            cacrremote_terminal::AnsiDetail::Quadrant
        } else {
            cacrremote_terminal::AnsiDetail::Half
        },
        zoom: value_f64(source, "zoom", 1.0),
        center_x: value_f64(source, "center_x", 0.5),
        center_y: value_f64(source, "center_y", 0.5),
        pixel_width: value_i64(source, "pixel_width", 0) as i32,
        pixel_height: value_i64(source, "pixel_height", 0) as i32,
        native: value_bool(source, "native", false),
        pixel_mode: value_bool(source, "pixel_mode", false),
        row_offset: value_i64(source, "row_offset", 0) as i32,
    }
}

fn make_render_frame(width: u32, height: u32, seed: u64) -> DecodedFrame {
    let size = width as usize * height as usize * 3 / 2;
    DecodedFrame {
        width,
        height,
        nv12: (0..size)
            .map(|i| {
                (i.wrapping_mul(37)
                    .wrapping_add(seed.wrapping_mul(11) as usize)) as u8
            })
            .collect(),
    }
}

fn value_i64(value: &Value, key: &str, default: i64) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn value_u64(value: &Value, key: &str, default: u64) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn value_f64(value: &Value, key: &str, default: f64) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn value_bool(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn value_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn read_input_geometry(value: Option<&Value>) -> InputGeometry {
    let value = value.unwrap_or(&Value::Null);
    let region = value.get("region").unwrap_or(&Value::Null);
    InputGeometry {
        width: value_i64(value, "width", 0) as i32,
        height: value_i64(value, "height", 0) as i32,
        source_width: value_i64(value, "source_width", 0) as i32,
        source_height: value_i64(value, "source_height", 0) as i32,
        region: ImageRegion {
            x: value_i64(region, "x", 0) as i32,
            y: value_i64(region, "y", 0) as i32,
            width: value_i64(region, "width", 0) as i32,
            height: value_i64(region, "height", 0) as i32,
        },
    }
}

fn automation_step(step: &Step) -> Value {
    let kind = match step.kind {
        StepKind::Pointer => "pointer",
        StepKind::Key => "key",
        StepKind::Text => "text",
    };
    json!({
        "kind": kind,
        "delay": step.delay,
        "key": step.key,
        "flag": step.flag,
        "wheel": step.wheel,
        "x": step.x.to_bits(),
        "y": step.y.to_bits(),
        "down": step.down,
        "text": to_hex(step.text.as_bytes()),
    })
}

fn automation_steps(steps: &[Step]) -> Value {
    Value::Array(steps.iter().map(automation_step).collect())
}

fn read_float_field(value: &Value, key: &str, default: f32) -> f32 {
    match value.get(key) {
        Some(field) => read_float(field, default),
        None => default,
    }
}

fn platform_value(value: Option<&Value>) -> HostPlatform {
    match value {
        Some(value) => HostPlatform::parse(value.as_str().unwrap_or("")),
        None => HostPlatform::Unknown,
    }
}

/// Copies into a fixed C buffer: stops at NUL, keeps at most `max_bytes`, and
/// never splits a UTF-8 character.
fn copy_c_string(text: &str, max_bytes: usize) -> String {
    let bytes = text.as_bytes();
    let mut size = bytes.len().min(max_bytes);
    if let Some(nul) = bytes.iter().position(|&c| c == 0) {
        size = size.min(nul);
    }
    while size > 0 && size < bytes.len() && (bytes[size] & 0xC0) == 0x80 {
        size -= 1;
    }
    String::from_utf8_lossy(&bytes[..size]).into_owned()
}

fn control_type(value: i32) -> Option<ControlType> {
    use ControlType::*;
    Some(match value {
        -1 => Invalid,
        0 => Mouse,
        1 => Keyboard,
        2 => AudioCapture,
        3 => HostInformation,
        4 => DisplayId,
        5 => ServiceStatus,
        6 => ServiceCommand,
        7 => KeyboardState,
        8 => CursorState,
        9 => PrivacyCommand,
        10 => PrivacyStatus,
        11 => VideoSettings,
        12 => VideoSettingsStatus,
        13 => TextInput,
        14 => VideoCodecStatus,
        15 => DisplayResolution,
        16 => DisplayResolutionStatus,
        17 => TouchFrame,
        18 => MicrophoneRequest,
        19 => MicrophoneStatus,
        20 => CursorImage,
        21 => DisplayWindows,
        _ => return None,
    })
}

fn mouse_flag(value: i32) -> MouseFlag {
    use MouseFlag::*;
    match value {
        1 => LeftDown,
        2 => LeftUp,
        3 => RightDown,
        4 => RightUp,
        5 => MiddleDown,
        6 => MiddleUp,
        7 => WheelVertical,
        8 => WheelHorizontal,
        _ => Move,
    }
}

fn key_flag(value: i32) -> KeyFlag {
    if value == 1 {
        KeyFlag::KeyUp
    } else {
        KeyFlag::KeyDown
    }
}

fn service_command_flag(value: i32) -> ServiceCommandFlag {
    if value == 0 {
        ServiceCommandFlag::SendSas
    } else {
        ServiceCommandFlag::LockWorkstation
    }
}

fn privacy_command_flag(value: i32) -> PrivacyCommandFlag {
    use PrivacyCommandFlag::*;
    match value {
        1 => Enable,
        2 => Disable,
        3 => Lock,
        _ => Query,
    }
}

fn privacy_state(value: i32) -> PrivacyState {
    use PrivacyState::*;
    match value {
        1 => Off,
        2 => Starting,
        3 => On,
        4 => Stopping,
        5 => Failed,
        _ => Unsupported,
    }
}

fn microphone_state(value: i32) -> MicrophoneState {
    use MicrophoneState::*;
    match value {
        1 => Ready,
        2 => Busy,
        3 => Unavailable,
        _ => Off,
    }
}

fn touch_phase(value: i32) -> TouchPhase {
    use TouchPhase::*;
    match value {
        1 => Move,
        2 => Up,
        3 => Cancel,
        4 => Stationary,
        _ => Down,
    }
}

fn read_resolution(value: &Value) -> DisplayResolution {
    DisplayResolution {
        width: value_i64(value, "width", 0) as i32,
        height: value_i64(value, "height", 0) as i32,
    }
}

fn read_change(value: &Value) -> DisplayResolutionChange {
    DisplayResolutionChange {
        display_id: value_i64(value, "display_id", 0) as i32,
        display_key: value_string(value, "display_key"),
        resolution: read_resolution(value),
        request_id: value_u64(value, "request_id", 0) as u32,
        accepted: value_bool(value, "accepted", false),
    }
}

fn read_resolution_infos(values: &Value) -> Vec<DisplayResolutionInfo> {
    let mut result = Vec::new();
    if let Some(array) = values.as_array() {
        for value in array {
            let mut info = DisplayResolutionInfo {
                display_id: value_i64(value, "display_id", 0) as i32,
                display_key: value_string(value, "display_key"),
                current: read_resolution(value),
                ..DisplayResolutionInfo::default()
            };
            if let Some(pixels) = value.get("pixel_size") {
                info.pixel_size = Some(read_resolution(pixels));
            }
            if let Some(modes) = value.get("modes").and_then(Value::as_array) {
                for mode in modes {
                    info.modes.push(read_resolution(mode));
                }
            }
            result.push(info);
        }
    }
    result
}

fn read_preferences(values: &Value) -> Vec<DisplayResolutionPreference> {
    let mut result = Vec::new();
    if let Some(array) = values.as_array() {
        for value in array {
            let mut preference = DisplayResolutionPreference {
                display_key: value_string(value, "display_key"),
                resolution: read_resolution(value),
                ..DisplayResolutionPreference::default()
            };
            if let Some(pixels) = value.get("pixel_size") {
                preference.pixel_size = Some(read_resolution(pixels));
            }
            result.push(preference);
        }
    }
    result
}

/// C++ `ReadCursorState`: same defaults, raw enum values clamped by the port's
/// enum domains.
fn read_cursor_state(value: &Value) -> CursorState {
    CursorState {
        seq: value_u64(value, "seq", 0) as u32,
        visible: value_bool(value, "visible", false),
        shape: RemoteCursorShape::from_wire(value_i64(value, "shape", 0) as i32)
            .unwrap_or_default(),
        position_valid: value_bool(value, "position_valid", false),
        x: match value.get("x") {
            Some(x) => read_float(x, 0.0),
            None => 0.5,
        },
        y: match value.get("y") {
            Some(y) => read_float(y, 0.0),
            None => 0.5,
        },
        visual_offset_x: match value.get("visual_offset_x") {
            Some(x) => read_float(x, 0.0),
            None => 0.0,
        },
        visual_offset_y: match value.get("visual_offset_y") {
            Some(y) => read_float(y, 0.0),
            None => 0.0,
        },
        display_id: value_i64(value, "display_id", -1) as i32,
        position_update: value_bool(value, "position_update", true),
        render_mode: CursorRenderMode::from_wire(value_i64(value, "render_mode", 0) as i32),
        hidden_reason: CursorHiddenReason::from_wire(value_i64(value, "hidden_reason", 0) as i32),
        image_id: value_u64(value, "image_id", 0),
    }
}

fn read_host_info(value: &Value) -> HostInfo {
    let mut info = HostInfo {
        platform: platform_value(value.get("platform")),
        host_name: copy_c_string(&value_string(value, "host_name"), 63),
        app_version: value_string(value, "app_version"),
        ..HostInfo::default()
    };
    info.supports_privacy_screen = value_bool(value, "supports_privacy_screen", false);
    info.supports_video_settings = value_bool(value, "supports_video_settings", false);
    info.supports_microphone = value_bool(value, "supports_microphone", false);
    info.supports_high_frame_rate = value_bool(value, "supports_high_frame_rate", false);
    info.supports_video_codec_status = value_bool(value, "supports_video_codec_status", false);
    info.supports_text_input = value_bool(value, "supports_text_input", false);
    info.supports_relative_mouse = value_bool(value, "supports_relative_mouse", false);
    info.supports_precise_wheel = value_bool(value, "supports_precise_wheel", false);
    info.supports_display_windows = value_bool(value, "supports_display_windows", false);
    info.supports_display_input = value_bool(value, "supports_display_input", false);
    info.supports_separate_display_cursor =
        value_bool(value, "supports_separate_display_cursor", false);
    info.supports_native_touch = value_bool(value, "supports_native_touch", false);
    info.supports_native_pen = value_bool(value, "supports_native_pen", false);
    info.uses_wayland_pointer = value_bool(value, "uses_wayland_pointer", false);
    info.supports_deskhub_preview = value_bool(value, "supports_deskhub_preview", false);
    info.supports_deskhub_resolution = value_bool(value, "supports_deskhub_resolution", false);
    info.supports_deskhub_fps15 = value_bool(value, "supports_deskhub_fps15", false);
    info.supports_deskhub_bandwidth = value_bool(value, "supports_deskhub_bandwidth", false);
    info.supports_file_browser = value_bool(value, "supports_file_browser", false);
    info.supports_chunked_clipboard_text =
        value_bool(value, "supports_chunked_clipboard_text", false);
    info.supports_file_clipboard = value_bool(value, "supports_file_clipboard", false);
    info.file_clipboard_version = value_i64(value, "file_clipboard_version", 0) as i32;
    info.supports_cursor_image = value_bool(value, "supports_cursor_image", false);
    info.wayland_share_ended = value_bool(value, "wayland_share_ended", false);
    if let Some(displays) = value.get("displays").and_then(Value::as_array) {
        for display in displays {
            info.displays.push(HostDisplay {
                name: value_string(display, "name"),
                left: value_i64(display, "left", 0) as i32,
                top: value_i64(display, "top", 0) as i32,
                right: value_i64(display, "right", 0) as i32,
                bottom: value_i64(display, "bottom", 0) as i32,
            });
        }
    }
    info
}

/// C++ `BuildAction`.
fn build_action(spec: &Value) -> RemoteAction {
    let null = Value::Null;
    let mut action = RemoteAction::default();
    let control = control_type(value_i64(spec, "type", -1) as i32);
    action.pointer_sequence = value_u64(spec, "pointer_sequence", 0);
    action.mouse_display = value_i64(spec, "mouse_display", -1) as i32;
    action.separate_display_cursor = value_bool(spec, "separate_display_cursor", false);
    let text = spec.get("text").map(|_| value_string(spec, "text"));
    if let Some(values) = spec.get("window_displays").and_then(Value::as_array) {
        action.window_displays = values
            .iter()
            .map(|value| value.as_i64().unwrap_or(0) as i32)
            .collect();
    }
    if spec.get("touch_display").is_some() {
        action.touch_display = value_i64(spec, "touch_display", 0) as i32;
    }
    if let Some(values) = spec.get("display_resolutions") {
        action.display_resolutions = read_resolution_infos(values);
    }
    if let Some(values) = spec.get("preferred_display_resolutions") {
        action.preferred_display_resolutions = read_preferences(values);
    }
    if let Some(value) = spec.get("resolution_change") {
        action.resolution_change = read_change(value);
    }
    if let Some(value) = spec.get("cursor_bitmap") {
        action.cursor_bitmap = CursorImage {
            image_id: value_u64(value, "image_id", 0),
            width: value_u64(value, "width", 0) as u32,
            height: value_u64(value, "height", 0) as u32,
            hotspot_x: value_i64(value, "hotspot_x", 0) as i32,
            hotspot_y: value_i64(value, "hotspot_y", 0) as i32,
            scale_factor: read_float_field(value, "scale_factor", 1.0),
            data: value_string(value, "data"),
        };
    }
    if let Some(points) = spec.get("contacts").and_then(Value::as_array) {
        for point in points {
            let mut contact = TouchContact {
                id: value_i64(point, "id", 0) as i32,
                phase: touch_phase(value_i64(point, "phase", 0) as i32),
                x: read_float_field(point, "x", 0.0),
                y: read_float_field(point, "y", 0.0),
                pen: None,
            };
            if let Some(pen) = point.get("pen") {
                contact.pen = Some(PenSample {
                    pressure: read_float_field(pen, "pressure", 0.0),
                    tilt_x: value_i64(pen, "tilt_x", 0) as i32,
                    tilt_y: value_i64(pen, "tilt_y", 0) as i32,
                    flags: value_i64(pen, "flags", 0) as i32,
                });
            }
            action.contacts.push(contact);
        }
    }

    action.payload = match control {
        None | Some(ControlType::Invalid) => Payload::Invalid,
        Some(ControlType::Mouse) => {
            let value = spec.get("mouse").unwrap_or(&null);
            Payload::Mouse(Mouse {
                x: read_float_field(value, "x", 0.0),
                y: read_float_field(value, "y", 0.0),
                s: value_i64(value, "s", 0) as i32,
                flag: mouse_flag(value_i64(value, "flag", 0) as i32),
                relative: value_bool(value, "relative", false),
                dx: read_float_field(value, "dx", 0.0),
                dy: read_float_field(value, "dy", 0.0),
                wheel_delta: value_i64(value, "wheel_delta", 0) as i32,
            })
        }
        Some(ControlType::Keyboard) => {
            let value = spec.get("keyboard").unwrap_or(&null);
            Payload::Keyboard(Key {
                key_value: value_u64(value, "key_value", 0),
                scan_code: value_u64(value, "scan_code", 0) as u32,
                extended: value_bool(value, "extended", false),
                flag: key_flag(value_i64(value, "flag", 0) as i32),
            })
        }
        Some(ControlType::KeyboardState) => {
            let value = spec.get("keyboard_state").unwrap_or(&null);
            let mut pressed_keys = Vec::new();
            if let Some(keys) = value.get("pressed_keys").and_then(Value::as_array) {
                for key in keys.iter().take(MAX_KEYBOARD_STATE_KEYS) {
                    pressed_keys.push(KeyboardStateKey {
                        key_value: value_u64(key, "key_value", 0),
                        scan_code: value_u64(key, "scan_code", 0) as u32,
                        extended: value_bool(key, "extended", false),
                    });
                }
            }
            Payload::KeyboardState(KeyboardState {
                seq: value_u64(value, "seq", 0) as u32,
                pressed_keys,
            })
        }
        Some(ControlType::CursorState) => {
            Payload::CursorState(read_cursor_state(spec.get("cursor_state").unwrap_or(&null)))
        }
        Some(ControlType::CursorImage) => Payload::CursorImage(action.cursor_bitmap.clone()),
        Some(ControlType::VideoCodecStatus) => {
            let value = spec.get("video_codec").unwrap_or(&null);
            Payload::VideoCodecStatus(VideoCodecStatus {
                encoder: copy_c_string(&value_string(value, "encoder"), 127),
                hevc_timeout_stream: copy_c_string(
                    &value_string(value, "hevc_timeout_stream"),
                    127,
                ),
            })
        }
        Some(ControlType::AudioCapture) => {
            Payload::AudioCapture(value_bool(spec, "audio_capture", false))
        }
        Some(ControlType::DisplayId) => Payload::DisplayId(value_i64(spec, "display_id", 0) as i32),
        Some(ControlType::ServiceStatus) => {
            let value = spec.get("service_status").unwrap_or(&null);
            Payload::ServiceStatus(ServiceStatus {
                available: value_bool(value, "available", false),
                interactive_stage: copy_c_string(&value_string(value, "interactive_stage"), 31),
            })
        }
        Some(ControlType::ServiceCommand) => {
            let value = spec.get("service_command").unwrap_or(&null);
            Payload::ServiceCommand(ServiceCommand {
                flag: service_command_flag(value_i64(value, "flag", 0) as i32),
            })
        }
        Some(ControlType::PrivacyCommand) => {
            let value = spec.get("privacy_command").unwrap_or(&null);
            Payload::PrivacyCommand(PrivacyCommand {
                flag: privacy_command_flag(value_i64(value, "flag", 0) as i32),
                block_local_input: value_bool(value, "block_local_input", false),
            })
        }
        Some(ControlType::PrivacyStatus) => {
            let value = spec.get("privacy_status").unwrap_or(&null);
            Payload::PrivacyStatus(PrivacyStatus {
                state: privacy_state(value_i64(value, "state", 0) as i32),
                supported: value_bool(value, "supported", false),
                input_block_supported: value_bool(value, "input_block_supported", false),
                overlay_active: value_bool(value, "overlay_active", false),
                input_blocked: value_bool(value, "input_blocked", false),
                remote_paused: value_bool(value, "remote_paused", false),
                revision: value_u64(value, "revision", 0) as u32,
                reason: copy_c_string(&value_string(value, "reason"), 255),
                local_unlock_revision: value_u64(value, "local_unlock_revision", 0) as u32,
            })
        }
        Some(ControlType::VideoSettings) | Some(ControlType::VideoSettingsStatus) => {
            let value = spec.get("video_settings").unwrap_or(&null);
            let settings = VideoSettings {
                quality: value_i64(value, "quality", 0) as i32,
                frame_rate: value_i64(value, "frame_rate", 30) as i32,
                preference: value_i64(value, "preference", 0) as i32,
                request_id: value_u64(value, "request_id", 0) as u32,
                accepted: value_bool(value, "accepted", false),
            };
            if control == Some(ControlType::VideoSettingsStatus) {
                Payload::VideoSettingsStatus(settings)
            } else {
                Payload::VideoSettings(settings)
            }
        }
        Some(ControlType::MicrophoneRequest) | Some(ControlType::MicrophoneStatus) => {
            let value = spec.get("microphone").unwrap_or(&null);
            let microphone = MicrophoneControl {
                request_id: value_u64(value, "request_id", 0) as u32,
                state: microphone_state(value_i64(value, "state", 0) as i32),
            };
            if control == Some(ControlType::MicrophoneRequest) {
                Payload::MicrophoneRequest(microphone)
            } else {
                Payload::MicrophoneStatus(microphone)
            }
        }
        Some(ControlType::DisplayResolution) => {
            Payload::DisplayResolution(action.resolution_change.clone())
        }
        Some(ControlType::DisplayResolutionStatus) => {
            Payload::DisplayResolutionStatus(action.resolution_change.clone())
        }
        Some(ControlType::HostInformation) => {
            Payload::HostInformation(read_host_info(spec.get("host_info").unwrap_or(&null)))
        }
        Some(ControlType::TextInput) => Payload::TextInput(text.unwrap_or_default()),
        Some(ControlType::TouchFrame) => Payload::TouchFrame,
        Some(ControlType::DisplayWindows) => Payload::DisplayWindows,
    };
    action
}

fn fixture_path(value: &str) -> String {
    if value != "@fixture" && value != "@dest" {
        return value.to_string();
    }
    let base = std::env::var("DIFFTEST_FIXTURE").unwrap_or_default();
    if value == "@fixture" {
        base
    } else {
        std::path::Path::new(&base)
            .parent()
            .map(|parent| parent.join("dest").to_string_lossy().into_owned())
            .unwrap_or(base)
    }
}

fn handle(command: &Value) -> Value {
    let null = Value::Null;
    let op = command.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ra_decode" => {
            let action = RemoteAction::from_json(&value_string(command, "json"));
            let ok = action.is_some();
            let out = action.map(|action| action.to_json()).unwrap_or_default();
            json!({ "ok": ok, "out": out })
        }
        "ra_encode" => {
            let action = build_action(command.get("spec").unwrap_or(&null));
            json!({ "out": action.to_json() })
        }
        "ra_make_host" => {
            let mut displays = Vec::new();
            if let Some(values) = command.get("displays").and_then(Value::as_array) {
                for value in values {
                    displays.push(HostDisplay {
                        name: value_string(value, "name"),
                        left: value_i64(value, "left", 0) as i32,
                        top: value_i64(value, "top", 0) as i32,
                        right: value_i64(value, "right", 0) as i32,
                        bottom: value_i64(value, "bottom", 0) as i32,
                    });
                }
            }
            let action = make_host_information(
                &value_string(command, "host_name"),
                &displays,
                value_bool(command, "supports_privacy_screen", false),
                &value_string(command, "app_version"),
                platform_value(command.get("platform")),
            );
            json!({ "out": action.to_json() })
        }
        "ra_relative_mouse" => json!({ "out": host_supports_relative_mouse() }),
        "ver_parse" => match parse_version_info_json(&value_string(command, "json")) {
            Some(info) => json!({
                "ok": true,
                "version": info.version,
                "release_name": info.release_name,
                "release_notes": info.release_notes,
                "release_date": info.release_date,
                "patch": info.patch,
            }),
            None => json!({ "ok": false }),
        },
        "ver_valid" => json!({ "out": is_valid_app_version(&value_string(command, "version")) }),
        "ver_newer" => json!({
            "out": is_newer_version_with_metadata(
                &value_string(command, "current"),
                &value_string(command, "latest"),
                &value_string(command, "date"),
                value_i64(command, "patch", -1) as i32,
            ),
        }),
        "ver_available" => {
            let latest = command.get("latest").unwrap_or(&null);
            let info = VersionInfo {
                version: value_string(latest, "version"),
                release_date: value_string(latest, "release_date"),
                patch: value_i64(latest, "patch", -1) as i32,
                ..VersionInfo::default()
            };
            let result = available_app_update(&value_string(command, "current"), &info);
            json!({ "ok": result.is_some(), "out": result.unwrap_or_default() })
        }
        "ver_platform" => {
            let result = check_platform_app_update(
                &value_string(command, "current"),
                &value_string(command, "manifest"),
                &value_string(command, "platform"),
            );
            json!({ "ok": result.is_some(), "out": result.unwrap_or_default() })
        }
        "ver_numeric" => json!({ "out": extract_numeric_part(&value_string(command, "version")) }),
        "ver_date" => {
            json!({ "out": extract_date_from_version(&value_string(command, "version")) })
        }
        "ver_newer_date" => json!({
            "out": is_newer_date(&value_string(command, "a"), &value_string(command, "b")),
        }),
        "file_encode_chunk" => {
            let data = from_hex(&value_string(command, "data"));
            let name = match command.get("name") {
                Some(value) if !value.is_null() => value.as_str().map(str::to_string),
                _ => None,
            };
            let encoded = encode_file_chunk(
                value_u64(command, "file_id", 0) as u32,
                value_u64(command, "offset", 0),
                value_u64(command, "total", 0),
                &data,
                name.as_deref(),
                value_bool(command, "first", false),
                value_bool(command, "last", false),
            );
            json!({ "out": to_hex(&encoded) })
        }
        "file_decode_chunk" => {
            let bytes = from_hex(&value_string(command, "hex"));
            match decode_file_chunk(&bytes) {
                Some(view) => json!({
                    "ok": true,
                    "file_id": view.header.file_id,
                    "offset": view.header.offset,
                    "total": view.header.total_size,
                    "chunk_size": view.header.chunk_size,
                    "name_len": view.header.name_len,
                    "flags": view.header.flags,
                    "name": to_hex(view.file_name),
                    "payload": to_hex(view.payload),
                }),
                None => json!({ "ok": false }),
            }
        }
        "file_cancel" => json!({
            "out": to_hex(&encode_file_cancel(
                value_u64(command, "file_id", 0) as u32,
                value_u64(command, "total", 0),
            ))
        }),
        "file_ack_encode" => {
            let ack = FileTransferAck {
                magic: value_u64(command, "magic", 0) as u32,
                file_id: value_u64(command, "file_id", 0) as u32,
                acked_offset: value_u64(command, "acked_offset", 0),
                total_size: value_u64(command, "total_size", 0),
                flags: value_u64(command, "flags", 0) as u32,
            };
            json!({ "out": to_hex(&encode_file_transfer_ack(&ack)) })
        }
        "file_ack_decode" => {
            let bytes = from_hex(&value_string(command, "hex"));
            match decode_file_transfer_ack(&bytes) {
                Some(ack) => json!({
                    "ok": true,
                    "magic": ack.magic,
                    "file_id": ack.file_id,
                    "acked_offset": ack.acked_offset,
                    "total_size": ack.total_size,
                    "flags": ack.flags,
                }),
                None => json!({ "ok": false }),
            }
        }
        "preview_parse" => match serde_json::from_str::<Value>(&value_string(command, "json")) {
            Err(_) => json!({ "ok": false }),
            Ok(value) => match PreviewSubscription::parse(&value) {
                Some(sub) => json!({ "ok": true, "out": to_json_string(&sub.to_json()) }),
                None => json!({ "ok": false, "out": "" }),
            },
        },
        "preview_to_json" => {
            let value = command.get("sub").unwrap_or(&null);
            let mut sub = PreviewSubscription {
                request_id: value_u64(value, "request_id", 0) as u32,
                fps: value_i64(value, "fps", 0) as i32,
                quality: value_i64(value, "quality", 0) as i32,
                frame_rate: value_i64(value, "frame_rate", 30) as i32,
                preference: value_i64(value, "preference", 0) as i32,
                audio: value_bool(value, "audio", false),
                width: value_i64(value, "width", 0) as i32,
                height: value_i64(value, "height", 0) as i32,
                version: value_i64(value, "version", 1) as i32,
                ..PreviewSubscription::default()
            };
            if let Some(bitrate) = value.get("max_bitrate_bps") {
                if !bitrate.is_null() {
                    sub.max_bitrate_bps = Some(bitrate.as_i64().unwrap_or(0) as i32);
                }
            }
            json!({ "out": to_json_string(&sub.to_json()) })
        }
        "prefs_parse" => {
            match parse_display_resolution_preferences(&value_string(command, "text")) {
                Some(preferences) => json!({
                    "ok": true,
                    "out": to_json_string(&display_resolution_preferences_json(&preferences)),
                }),
                None => json!({ "ok": false, "out": "" }),
            }
        }
        "webclip_valid" => {
            let bytes = from_hex(&value_string(command, "hex"));
            let limit = value_u64(command, "limit", web_clipboard::MAX_TEXT_BYTES as u64) as usize;
            json!({ "out": web_clipboard::valid_text(&bytes, limit) })
        }
        "webclip_send" => {
            let bytes = from_hex(&value_string(command, "text"));
            let mut frames: Vec<String> = Vec::new();
            let ok = match std::str::from_utf8(&bytes) {
                Ok(text) => web_clipboard::send_text(
                    text,
                    value_u64(command, "id", 0) as u32,
                    value_u64(command, "message_limit", 0) as usize,
                    |frame| {
                        frames.push(to_hex(frame));
                        true
                    },
                ),
                Err(_) => false,
            };
            json!({ "ok": ok, "frames": frames })
        }
        "webclip_receive" => {
            let limit = value_u64(command, "limit", web_clipboard::MAX_TEXT_BYTES as u64) as usize;
            let mut assembler = Assembler::default();
            let mut out = Vec::new();
            if let Some(frames) = command.get("frames").and_then(Value::as_array) {
                for frame in frames {
                    let bytes = from_hex(frame.as_str().unwrap_or(""));
                    out.push(to_hex(&assembler.receive_text(&bytes, limit)));
                }
            }
            json!({ "out": out })
        }
        "stream_resolve" => {
            let reported = match command.get("reported") {
                Some(value) if !value.is_null() => value.as_str(),
                _ => None,
            };
            let out = resolve_display_stream_id(
                reported,
                value_u64(command, "count", 0) as usize,
                value_i64(command, "preferred", -1) as i32,
                &value_string(command, "previous"),
            );
            json!({ "out": out })
        }
        "stream_registered" => json!({
            "out": is_registered_display_stream_id(
                &value_string(command, "id"),
                value_u64(command, "count", 0) as usize,
            ),
        }),
        "cursor_events" => {
            let mut presentation = CursorPresentation::new();
            let mut out = Vec::new();
            if let Some(events) = command.get("events").and_then(Value::as_array) {
                for event in events {
                    let kind = event.get("op").and_then(Value::as_str).unwrap_or("");
                    let now = value_u64(event, "now", 0);
                    match kind {
                        "observe" => presentation
                            .observe(&read_cursor_state(event.get("state").unwrap_or(&null)), now),
                        "note_input" => presentation.note_input(now),
                        "resolve" => out.push(json!(presentation
                            .resolve(now, platform_value(event.get("platform")))
                            .wire())),
                        _ => {}
                    }
                }
            }
            json!({ "out": out })
        }
        "retry_events" => {
            let mut retry = FirstFrameRetry::new();
            let base = Instant::now();
            let mut out = Vec::new();
            if let Some(events) = command.get("events").and_then(Value::as_array) {
                for event in events {
                    let now = base
                        .checked_add(Duration::from_millis(value_u64(event, "now", 0)))
                        .unwrap_or(base);
                    out.push(json!(retry.due(value_bool(event, "waiting", false), now)));
                }
            }
            json!({ "out": out })
        }
        "layout_update" => {
            json!({ "out": update_game_layout(&value_string(command, "request")) })
        }
        "relative_mouse_events" => {
            let mut motion = RelativeMouseMotion::new();
            let mut out = Vec::new();
            if let Some(moves) = command.get("moves").and_then(Value::as_array) {
                for pair in moves {
                    let values = pair.as_array();
                    let dx = values
                        .and_then(|values| values.first())
                        .map(|value| read_float(value, 0.0))
                        .unwrap_or(0.0);
                    let dy = values
                        .and_then(|values| values.get(1))
                        .map(|value| read_float(value, 0.0))
                        .unwrap_or(0.0);
                    out.push(
                        RemoteAction {
                            payload: Payload::Mouse(motion.move_by(dx, dy)),
                            ..RemoteAction::default()
                        }
                        .to_json(),
                    );
                }
            }
            json!({ "out": out })
        }
        "video_timing" => json!({
            "out": video_latency_milliseconds(
                value_u64(command, "captured_us", 0),
                value_u64(command, "received_us", 0),
                value_i64(command, "submitted_us", 0),
            )
        }),
        "proto_privacy" => json!({
            "out": privacy_message(
                value_i64(command, "flag", 0) as i32,
                value_bool(command, "block_local_input", false),
            )
        }),
        "proto_sas" => json!({ "out": secure_attention_message() }),
        "proto_relative_mouse" => {
            let dx = command
                .get("dx")
                .map(|value| read_float(value, 0.0))
                .unwrap_or(0.0);
            let dy = command
                .get("dy")
                .map(|value| read_float(value, 0.0))
                .unwrap_or(0.0);
            json!({
                "out": relative_mouse_message(
                    value_i64(command, "flag", 0) as i32,
                    dx,
                    dy,
                    value_i64(command, "wheel", 0) as i32,
                )
            })
        }
        "proto_video_settings" => json!({
            "out": video_settings_message(
                value_i64(command, "quality", 0) as i32,
                value_i64(command, "frame_rate", 30) as i32,
                value_i64(command, "preference", 0) as i32,
                value_u64(command, "request_id", 0) as u32,
            )
        }),
        "proto_resolution" => json!({
            "out": display_resolution_message(
                value_i64(command, "display_id", 0) as i32,
                &value_string(command, "display_key"),
                value_i64(command, "width", 0) as i32,
                value_i64(command, "height", 0) as i32,
                value_u64(command, "request_id", 0) as u32,
            )
        }),
        "game_input_events" => {
            let mut input = GameInput::new();
            let mut out = Vec::new();
            if let Some(events) = command.get("events").and_then(Value::as_array) {
                for event in events {
                    let pointer = match event.get("pointer") {
                        Some(value) => GamePointer {
                            relative: value_bool(value, "relative", false),
                            x: value
                                .get("x")
                                .map(|value| read_float(value, 0.5))
                                .unwrap_or(0.5),
                            y: value
                                .get("y")
                                .map(|value| read_float(value, 0.5))
                                .unwrap_or(0.5),
                        },
                        None => GamePointer::default(),
                    };
                    let x = event
                        .get("x")
                        .map(|value| read_float(value, 0.0))
                        .unwrap_or(0.0);
                    let y = event
                        .get("y")
                        .map(|value| read_float(value, 0.0))
                        .unwrap_or(0.0);
                    input.update(
                        value_i64(event, "control", 0) as i32,
                        x,
                        y,
                        value_i64(event, "binding", 0) as i32,
                        pointer,
                        &mut |action| out.push(action.to_json()),
                    );
                }
            }
            json!({ "out": out })
        }
        "cursor_display_scale" => {
            let image = CapturedCursorImage {
                width: value_u64(command, "width", 0) as u32,
                height: value_u64(command, "height", 0) as u32,
                hotspot_x: 0,
                hotspot_y: 0,
                scale_factor: 1.0,
                rgba: from_hex(&value_string(command, "rgba")),
            };
            json!({ "out": f64::from(MobileCursorPresentation::display_scale(&image)) })
        }
        "device_trust" => {
            let seed = value_string(command, "seed");
            let device_id = value_string(command, "device_id");
            let name = value_string(command, "name");
            let identity = DeviceTrustIdentity::from_seed(&seed);
            let mut pairing = Value::Null;
            let mut responses = Vec::new();
            if let Some(identity) = &identity {
                if let Some(info) = identity.pairing_info(&device_id, &name) {
                    pairing = json!(info);
                }
                if let Some(challenges) = command.get("challenges").and_then(Value::as_array) {
                    for challenge in challenges.iter().filter_map(Value::as_str) {
                        responses.push(
                            match identity.challenge_response(challenge, &device_id, &name) {
                                Some(response) => json!(response),
                                None => Value::Null,
                            },
                        );
                    }
                }
            }
            let advertise = command
                .get("host")
                .and_then(Value::as_str)
                .and_then(DeviceTrustIdentity::advertise)
                .map_or(Value::Null, |text| json!(text));
            let challenges: Vec<bool> = command
                .get("checks")
                .and_then(Value::as_array)
                .map(|checks| {
                    checks
                        .iter()
                        .filter_map(Value::as_str)
                        .map(DeviceTrustIdentity::is_challenge)
                        .collect()
                })
                .unwrap_or_default();
            let mut secret = value_string(command, "secret");
            DeviceTrustIdentity::clear_secret(&mut secret);
            let generated = DeviceTrustIdentity::generate_private_key();
            let generated_ok = generated.len() == 64
                && generated
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
            json!({
                "ok": identity.is_some(),
                "fingerprint": identity.as_ref().map_or("", DeviceTrustIdentity::fingerprint),
                "pairing": pairing,
                "advertise": advertise,
                "responses": responses,
                "challenges": challenges,
                "secret_cleared": secret.is_empty(),
                "generated_ok": generated_ok,
            })
        }
        "ft_session" => {
            use std::sync::{Arc, Mutex};
            let root = std::env::temp_dir().join(format!(
                "cacrremote-ftrust-{}-{}",
                std::process::id(),
                ft_counter()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let _ = std::fs::create_dir_all(&root);
            if let Some(files) = command.get("files").and_then(Value::as_object) {
                for (path, hex) in files {
                    let target = root.join(path);
                    if let Some(parent) = target.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(target, from_hex(hex.as_str().unwrap_or("")));
                }
            }

            let options = TransferOptions {
                remove_source: value_bool(command, "remove_source", false),
                receive_subdirectory: value_bool(command, "receive_subdirectory", false),
                max_incoming: value_u64(command, "max_incoming", 0) as usize,
            };
            let packets = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
            let events = Arc::new(Mutex::new(Vec::<Value>::new()));
            let receives = Arc::new(Mutex::new(Vec::<Value>::new()));
            let send = {
                let packets = packets.clone();
                Arc::new(move |stream: &str, bytes: &[u8]| {
                    packets
                        .lock()
                        .unwrap()
                        .push((stream.to_string(), bytes.to_vec()));
                    0
                })
            };
            let progress = {
                let events = events.clone();
                let event_root = root.clone();
                Arc::new(
                    move |name: &[u8], value: f64, sending: bool, path: &std::path::Path| {
                        events.lock().unwrap().push(json!({
                            "name": to_hex(name),
                            "value": value,
                            "sending": sending,
                            "path": ft_normalize(&ft_relative(&event_root, path)),
                        }));
                    },
                )
            };
            let receive_progress = {
                let receives = receives.clone();
                Arc::new(move |state: &TransferReceiveState| {
                    receives.lock().unwrap().push(json!({
                        "id": state.id,
                        "name": to_hex(&state.name),
                        "total": state.total,
                        "received": state.received,
                        "status": state.status as i32,
                    }));
                })
            };
            let session =
                TransferSession::new(Some(send), Some(progress), Some(receive_progress), options);
            let base = Instant::now();
            let mut steps = Vec::new();
            if let Some(list) = command.get("steps").and_then(Value::as_array) {
                for step in list {
                    let what = value_string(step, "do");
                    let now = base + Duration::from_millis(value_u64(step, "now", 0));
                    let mut result = json!({ "do": what });
                    match what.as_str() {
                        "start" => {
                            let path = root.join(value_string(step, "path"));
                            let name = value_string(step, "name");
                            result["ret"] = json!(session.start_with_id(
                                &path,
                                name.as_bytes(),
                                now,
                                value_u64(step, "id", 0) as u32
                            ));
                        }
                        "pump" => result["ret"] = json!(session.pump(now)),
                        "ack" => {
                            session.ack(&from_hex(&value_string(step, "hex")), now);
                            result["ret"] = Value::Null;
                        }
                        "receive" => {
                            result["ret"] =
                                json!(session.receive(&from_hex(&value_string(step, "hex")), now));
                        }
                        "receive_fields" => {
                            let payload = from_hex(&value_string(step, "payload"));
                            let name = value_string(step, "name");
                            let first = value_bool(step, "first", false);
                            let chunk = encode_file_chunk(
                                value_u64(step, "file_id", 0) as u32,
                                value_u64(step, "offset", 0),
                                value_u64(step, "total", 0),
                                &payload,
                                if first { Some(&name) } else { None },
                                first,
                                value_bool(step, "last", false),
                            );
                            result["ret"] = json!(session.receive(&chunk, now));
                        }
                        "cancel_receive" => {
                            session.cancel_receive(value_u64(step, "id", 0) as u32);
                            result["ret"] = Value::Null;
                        }
                        "cancel_send" => result["ret"] = json!(session.cancel_send()),
                        "cancel" => {
                            session.cancel();
                            result["ret"] = Value::Null;
                        }
                        "set_directory" => {
                            session.set_directory(root.join(value_string(step, "dir")));
                            result["ret"] = Value::Null;
                        }
                        "reserve" => {
                            let id = value_u64(step, "id", 0) as u32;
                            let dir = root.join(value_string(step, "dir"));
                            result["ret"] = json!(session.reserve_directory(id, dir));
                        }
                        "snapshot" => {
                            let state = session.snapshot();
                            result["state"] = json!({
                                "id": state.id,
                                "total": state.total,
                                "acknowledged": state.acknowledged,
                                "status": state.status as i32,
                            });
                            result["ret"] = Value::Null;
                        }
                        _ => result["error"] = json!("unknown step"),
                    }
                    steps.push(result);
                }
            }

            let mut collected = Vec::new();
            if let Some(list) = command.get("list").and_then(Value::as_array) {
                for dir in list.iter().filter_map(Value::as_str) {
                    ft_collect(&root.join(dir), &root, &mut collected);
                }
            }
            collected.sort_by(|left, right| left.0.cmp(&right.0));
            let files: Vec<Value> = collected
                .into_iter()
                .map(|(path, content)| json!({ "path": path, "content": to_hex(&content) }))
                .collect();
            let state = session.snapshot();
            drop(session);
            let packets: Vec<Value> = packets
                .lock()
                .unwrap()
                .iter()
                .map(|(stream, bytes)| json!({ "stream": stream, "hex": to_hex(bytes) }))
                .collect();
            let events = Value::Array(events.lock().unwrap().clone());
            let receives = Value::Array(receives.lock().unwrap().clone());
            let _ = std::fs::remove_dir_all(&root);
            json!({
                "steps": steps,
                "packets": packets,
                "events": events,
                "receives": receives,
                "state": {
                    "id": state.id,
                    "total": state.total,
                    "acknowledged": state.acknowledged,
                    "status": state.status as i32,
                },
                "files": files,
            })
        }
        "term_status" => {
            let bar = StatusBar {
                progress: from_hex(&value_string(command, "progress")),
                compact_progress: from_hex(&value_string(command, "compact_progress")),
                error: from_hex(&value_string(command, "error")),
                view: from_hex(&value_string(command, "view")),
                network: from_hex(&value_string(command, "network")),
                fps: from_hex(&value_string(command, "fps")),
                control: value_bool(command, "control", false),
                command_mode: value_bool(command, "command_mode", false),
            };
            let lines: Vec<Value> = status_lines(&bar, value_i64(command, "columns", 80) as i32)
                .into_iter()
                .map(|line| json!(to_hex(&line)))
                .collect();
            json!({ "lines": lines })
        }
        "term_metrics" => {
            let mut metrics = TerminalMetrics::default();
            if let Some(events) = command.get("events").and_then(Value::as_array) {
                for event in events {
                    match value_string(event, "do").as_str() {
                        "begin" => metrics.begin_query(),
                        "report" => metrics.report(&from_hex(&value_string(event, "hex"))),
                        _ => {}
                    }
                }
            }
            let mut viewport = Viewport {
                columns: value_i64(command, "columns", 80) as i32,
                rows: value_i64(command, "rows", 23) as i32,
                ..Viewport::default()
            };
            metrics.apply(&mut viewport);
            json!({
                "known": metrics.known(),
                "cell_aspect": viewport.cell_aspect,
                "pixel_width": viewport.pixel_width,
                "pixel_height": viewport.pixel_height,
            })
        }
        "term_render" => {
            let width = value_i64(command, "width", 64) as u32;
            let height = value_i64(command, "height", 48) as u32;
            let seed = value_u64(command, "seed", 0);
            let viewport_json = command.get("viewport").cloned().unwrap_or(Value::Null);
            let viewport = read_terminal_viewport(&viewport_json);
            let grid = match term_convert(&make_render_frame(width, height, seed), viewport) {
                Ok(grid) => grid,
                Err(message) => return json!({ "error": message }),
            };
            let rect = |r: cacrremote_terminal::Rect| json!({"x": r.x, "y": r.y, "width": r.width, "height": r.height});
            let mut cells = Vec::with_capacity(grid.cells.len() * 12);
            for cell in &grid.cells {
                cells.extend_from_slice(&cell.top.to_le_bytes());
                cells.extend_from_slice(&cell.bottom.to_le_bytes());
                cells.extend_from_slice(&cell.glyph.to_le_bytes());
            }
            let lines: Vec<Value> = term_lines(&grid)
                .iter()
                .map(|line| json!(to_hex(line)))
                .collect();
            let previous = match command.get("previous_seed") {
                Some(p) => {
                    let previous_json = command
                        .get("previous_viewport")
                        .cloned()
                        .unwrap_or_else(|| viewport_json.clone());
                    let previous_seed = p.as_u64().unwrap_or(0);
                    match term_convert(
                        &make_render_frame(width, height, previous_seed),
                        read_terminal_viewport(&previous_json),
                    ) {
                        Ok(previous) => Some(previous),
                        Err(message) => return json!({ "error": message }),
                    }
                }
                None => None,
            };
            let difference = term_difference(&grid, previous.as_ref());
            let points: Vec<Value> = command
                .get("points")
                .and_then(Value::as_array)
                .map(|points| {
                    points
                        .iter()
                        .map(|point| {
                            let pair = point.as_array().filter(|pair| pair.len() == 2);
                            let mapped = pair.and_then(|pair| {
                                let x = pair[0].as_i64()? as i32;
                                let y = pair[1].as_i64()? as i32;
                                term_map_pointer(&grid, x, y)
                            });
                            match mapped {
                                Some((x, y)) => json!([x.to_bits(), y.to_bits()]),
                                None => Value::Null,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut result = json!({
                "layout": {
                    "content": rect(grid.content),
                    "source": rect(grid.source),
                    "samples_x": grid.samples_x,
                    "samples_y": grid.samples_y,
                },
                "cells": to_hex(&cells),
                "lines": lines,
                "difference": to_hex(&difference),
                "map": points,
            });
            if value_bool(command, "image", false) {
                match term_image_pixels(&make_render_frame(width, height, seed), &viewport) {
                    Ok(pixels) => {
                        result["pixels"] = json!({
                            "width": pixels.width,
                            "height": pixels.height,
                            "rgb": to_hex(&pixels.rgb),
                        });
                    }
                    Err(message) => return json!({ "error": message }),
                }
            }
            result
        }
        "term_sixel" => {
            let viewport_json = command.get("viewport").cloned().unwrap_or(Value::Null);
            let frame = make_render_frame(
                value_i64(command, "width", 64) as u32,
                value_i64(command, "height", 48) as u32,
                value_u64(command, "seed", 0),
            );
            match term_sixel(&frame, &read_terminal_viewport(&viewport_json)) {
                Ok(bytes) => json!({ "out": to_hex(&bytes) }),
                Err(message) => json!({ "error": message }),
            }
        }
        "sixel_reply" => {
            json!({ "reply": sixel_reply(&from_hex(&value_string(command, "hex"))) })
        }
        "term_input" => {
            let init = command.get("init").cloned().unwrap_or(Value::Null);
            let mut input = TermInput::new();
            input.control = value_bool(&init, "control", false);
            input.command_mode = value_bool(&init, "command_mode", false);
            input.native = value_bool(&init, "native", false);
            input.zoom = value_f64(&init, "zoom", 1.0);
            input.center_x = value_f64(&init, "center_x", 0.5);
            input.center_y = value_f64(&init, "center_y", 0.5);
            let grid = if value_bool(command, "grid", false) {
                let viewport_json = command.get("viewport").cloned().unwrap_or(Value::Null);
                match term_convert(
                    &make_render_frame(
                        value_i64(command, "width", 64) as u32,
                        value_i64(command, "height", 48) as u32,
                        value_u64(command, "seed", 0),
                    ),
                    read_terminal_viewport(&viewport_json),
                ) {
                    Ok(grid) => Some(grid),
                    Err(message) => return json!({ "error": message }),
                }
            } else {
                None
            };
            let mut session = RecordingSession {
                events: Vec::new(),
                pointer_ok: value_bool(command, "pointer_ok", true),
                text_ok: value_bool(command, "text_ok", true),
            };
            if let Some(steps) = command.get("steps").and_then(Value::as_array) {
                for step in steps {
                    let bytes = from_hex(step.as_str().unwrap_or(""));
                    input.feed(&bytes, &mut session, grid.as_ref());
                }
            }
            let kitty_ack = input.kitty_ack.map_or(
                Value::Null,
                |ack| json!({ "image_id": ack.image_id, "ok": ack.ok }),
            );
            json!({
                "events": session.events,
                "exit": input.exit,
                "control": input.control,
                "native": input.native,
                "command_mode": input.command_mode,
                "error": input.error,
                "zoom": input.zoom.to_bits(),
                "center_x": input.center_x.to_bits(),
                "center_y": input.center_y.to_bits(),
                "view_revision": input.view_revision,
                "mouse_reports": input.mouse_reports,
                "mouse_legacy_reports": input.mouse_legacy_reports,
                "mouse_forwarded": input.mouse_forwarded,
                "mouse_send_failures": input.mouse_send_failures,
                "kitty_ack": kitty_ack,
            })
        }
        "fb_directory" => {
            let path = fixture_path(&value_string(command, "path"));
            json!({ "out": fb_directory_fn(&path, None) })
        }
        "fb_page" => {
            let listing = command.get("listing").cloned().unwrap_or(Value::Null);
            let offset = value_u64(command, "offset", 0) as usize;
            let snapshot = value_string(command, "snapshot");
            match fb_page(&listing, offset, &snapshot) {
                Ok(page) => json!({ "out": page }),
                Err(error) => json!({ "error": error }),
            }
        }
        "fb_cursor" => match fb_parse_cursor(&value_string(command, "cursor")) {
            Ok((token, offset)) => json!({ "token": token, "offset": offset }),
            Err(error) => json!({ "error": error }),
        },
        "fb_text" => {
            let value = command.get("value").cloned().unwrap_or(Value::Null);
            let key = value_string(command, "key");
            match fb_text(&value, &key) {
                Ok(text) => json!({ "text": text }),
                Err(error) => json!({ "error": error }),
            }
        }
        "fb_wire" => {
            let relative = std::path::PathBuf::from(value_string(command, "relative"));
            match fb_wire_directory(&relative, value_bool(command, "windows", false)) {
                Ok(out) => json!({ "out": out }),
                Err(error) => json!({ "error": error }),
            }
        }
        "fb_destination" => {
            let root = std::path::PathBuf::from(fixture_path(&value_string(command, "root")));
            let _ = std::fs::remove_dir_all(&root);
            if std::fs::create_dir_all(&root).is_err() {
                json!({ "error": "directory_not_writable" })
            } else {
                let separator = match value_i64(command, "separator", 47) {
                    92 => '\\',
                    0 => '\0',
                    _ => '/',
                };
                match fb_destination(&root, &value_string(command, "relative"), separator) {
                    Ok(created) => {
                        let relative = if created == root {
                            ".".to_string()
                        } else {
                            created
                                .strip_prefix(&root)
                                .map(|path| path.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        };
                        json!({ "path": relative })
                    }
                    Err(error) => json!({ "error": error }),
                }
            }
        }
        "auto_steps" | "auto_sequence" | "auto_unlock" => {
            let geometry = read_input_geometry(command.get("geometry"));
            if op == "auto_unlock" {
                match build_unlock_steps(
                    &value_string(command, "secret"),
                    value_bool(command, "macos", false),
                ) {
                    Ok(steps) => json!({ "steps": automation_steps(&steps) }),
                    Err(error) => json!({ "error": error }),
                }
            } else {
                let action = command.get("action").cloned().unwrap_or(Value::Null);
                if op == "auto_steps" {
                    match build_input_steps(&action, &geometry) {
                        Ok(steps) => json!({ "steps": automation_steps(&steps) }),
                        Err(error) => json!({ "error": error }),
                    }
                } else {
                    match build_input_sequence(&action, &geometry) {
                        Ok(sequences) => {
                            json!({ "out": sequences.iter().map(|steps| automation_steps(steps)).collect::<Vec<_>>() })
                        }
                        Err(error) => json!({ "error": error }),
                    }
                }
            }
        }
        "cf_command" => {
            let files = ControllerFiles::new(std::sync::Arc::new(|_, _| true));
            let mut results = Vec::new();
            if let Some(commands) = command.get("commands").and_then(Value::as_array) {
                for item in commands {
                    match files.command(item) {
                        Ok(out) => results.push(json!({ "out": out })),
                        Err(error) => results.push(json!({ "error": error })),
                    }
                }
            }
            json!({ "results": results })
        }
        "kitty_shared" => {
            match kitty_shared_upload(
                &from_hex(&value_string(command, "name")),
                value_i64(command, "width", 10) as i32,
                value_i64(command, "height", 20) as i32,
                value_bool(command, "alternate", false),
                value_bool(command, "query", false),
            ) {
                Ok(out) => json!({ "out": to_hex(&out) }),
                Err(message) => json!({ "error": message }),
            }
        }
        "kitty_present" => {
            let viewport_json = command.get("viewport").cloned().unwrap_or(Value::Null);
            let out = kitty_present(
                &read_terminal_viewport(&viewport_json),
                value_bool(command, "alternate", false),
            );
            json!({ "out": to_hex(&out) })
        }
        "kitty_ack" => {
            let ack = parse_kitty_ack(&from_hex(&value_string(command, "hex")));
            json!({
                "parsed": ack.is_some(),
                "image_id": ack.map_or(0, |ack| ack.image_id),
                "ok": ack.is_some_and(|ack| ack.ok),
            })
        }
        "kitty_reply" => {
            json!({ "reply": kitty_reply(&from_hex(&value_string(command, "hex"))) })
        }
        "kitty" => {
            let viewport_json = command.get("viewport").cloned().unwrap_or(Value::Null);
            let frame = make_render_frame(
                value_i64(command, "width", 64) as u32,
                value_i64(command, "height", 48) as u32,
                value_u64(command, "seed", 0),
            );
            match term_kitty(
                &frame,
                &read_terminal_viewport(&viewport_json),
                value_bool(command, "alternate", false),
            ) {
                Ok(out) => {
                    kitty_canonical(&out).unwrap_or_else(|| json!({ "error": "kitty structure" }))
                }
                Err(message) => json!({ "error": message }),
            }
        }
        _ => json!({ "error": "unknown op" }),
    }
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.is_empty() {
            continue;
        }
        let result = match serde_json::from_str::<Value>(&line) {
            Ok(command) => handle(&command),
            Err(error) => json!({ "error": error.to_string() }),
        };
        let _ = writeln!(stdout, "{}", to_json_string(&result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_matches_cpp_from_hex() {
        assert_eq!(from_hex("00ff10"), vec![0x00, 0xff, 0x10]);
        // Odd trailing character dropped, unknown nibble reads as zero.
        assert_eq!(from_hex("0f0"), vec![0x0f]);
        assert_eq!(from_hex("zz"), vec![0x00]);
        assert_eq!(to_hex(&[0x00, 0xab, 0xff]), "00abff");
    }

    #[test]
    fn floats_accept_cpp_spellings() {
        assert_eq!(read_float(&json!(0.5), 0.0), 0.5);
        assert!(read_float(&json!("nan"), 0.0).is_nan());
        assert_eq!(read_float(&json!("inf"), 0.0), f32::INFINITY);
        assert_eq!(read_float(&json!("bits:3f800000"), 0.0), 1.0);
        assert_eq!(read_float(&json!("nope"), 7.0), 7.0);
    }

    #[test]
    fn c_string_copy_stops_at_nul_and_boundary() {
        assert_eq!(copy_c_string("abc", 31), "abc");
        assert_eq!(copy_c_string("a\0b", 31), "a");
        // 10 x 3-byte characters: 31 bytes would split the 11th byte.
        let text = "字".repeat(10);
        assert_eq!(copy_c_string(&text, 31), "字".repeat(10));
        assert_eq!(copy_c_string(&text, 32), "字".repeat(10));
        assert_eq!(copy_c_string(&text, 30), "字".repeat(10));
        assert_eq!(copy_c_string(&text, 29), "字".repeat(9));
    }
}
