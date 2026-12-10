//! Secure input helper commands, ported from
//! `platform/windows/service/session_helper_main.cpp` (`ParseSecure*`) and
//! `secure_text_input.h`.
//!
//! The GUI sends these lines to the secure input helper; the helper must never
//! let a malformed line reach `SendInput`. Parsing is pure; the Windows-only
//! `injection` submodule binds the target desktop and calls `SendInput`.

use cacrremote_wire::remote_action::MAX_TEXT_INPUT_BYTES;

use super::helper::json_string;
use super::{
    SECURE_INPUT_CAPTURE_PREFIX, SECURE_INPUT_CAPTURE_START_PREFIX, SECURE_INPUT_KEYBOARD_PREFIX,
    SECURE_INPUT_MOUSE_PREFIX, SECURE_INPUT_RELATIVE_MOUSE_PREFIX,
    SERVICE_PRECISE_WHEEL_HORIZONTAL, SERVICE_PRECISE_WHEEL_VERTICAL,
};

#[cfg(target_os = "windows")]
pub mod injection;
#[cfg(target_os = "windows")]
pub use injection::{inject_keyboard, inject_mouse, inject_text, ScopedInteractiveDesktop};

pub const SECURE_TEXT_INPUT_PREFIX: &str = "text:";
/// JSON can escape each text byte as six ASCII bytes. Leave room for metadata.
pub const SECURE_INPUT_COMMAND_BUFFER_BYTES: usize = 6 * MAX_TEXT_INPUT_BYTES + 1024;

const ERROR_GEN_FAILURE: u32 = 31;

/// `std::stoi` / `std::stoul` parse a numeric prefix and ignore the rest;
/// keep that behavior so existing senders are not rejected. The byte offset
/// where the number ends lets the virtual-display parser require a full match.
pub(super) fn parse_long_prefix(text: &str) -> Option<(i64, usize)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    // C `isspace` in the default locale, including vertical tab.
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
    {
        index += 1;
    }
    let mut negative = false;
    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        negative = bytes[index] == b'-';
        index += 1;
    }
    let digits_start = index;
    let mut magnitude: u64 = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        magnitude = magnitude * 10 + u64::from(bytes[index] - b'0');
        if magnitude > 1 << 40 {
            // Anything this large is out of range for both stoi and stoul.
            return None;
        }
        index += 1;
    }
    if index == digits_start {
        return None;
    }
    let value = if negative {
        -(magnitude as i64)
    } else {
        magnitude as i64
    };
    Some((value, index))
}

fn parse_int_prefix(text: &str) -> Option<i32> {
    i32::try_from(parse_long_prefix(text)?.0).ok()
}

pub(super) fn parse_uint_prefix(text: &str) -> Option<u32> {
    let (value, _) = parse_long_prefix(text)?;
    // stoul keeps the sign wrap: "-1" is 0xFFFFFFFF once stored in a DWORD.
    let magnitude = u32::try_from(value.unsigned_abs()).ok()?;
    Some(if value < 0 {
        magnitude.wrapping_neg()
    } else {
        magnitude
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecureKeyboardCommand {
    pub key_code: i32,
    pub is_down: bool,
    pub scan_code: u32,
    pub extended: bool,
    pub interactive_stage: String,
    pub interactive_desktop: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecureMouseRequest {
    pub relative: bool,
    pub x: i32,
    pub y: i32,
    pub wheel: i32,
    pub flag: i32,
    pub interactive_stage: String,
    pub interactive_desktop: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecureCaptureRequest {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub show_cursor: bool,
    /// Only `capture-start:` sets this; a one-shot `capture:` leaves it 0.
    pub fps: i32,
    pub interactive_stage: String,
    pub interactive_desktop: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecureTextInputRequest {
    pub text: String,
    pub stage: String,
    pub desktop: String,
}

/// `stage[:desktop]`; the desktop part may itself contain colons.
pub fn parse_interaction_tail(tail: &str) -> (String, String) {
    match tail.find(':') {
        Some(index) => (tail[..index].to_string(), tail[index + 1..].to_string()),
        None => (tail.to_string(), String::new()),
    }
}

fn split_optional(rest: &str) -> (&str, Option<&str>) {
    match rest.split_once(':') {
        Some((value, tail)) => (value, Some(tail)),
        None => (rest, None),
    }
}

/// `keyboard:<key>:<up|down|1|0>[:<scan>[:<extended>[:<stage>[:<desktop>]]]]`
pub fn parse_secure_input_keyboard(command: &str) -> Option<SecureKeyboardCommand> {
    let body = command.strip_prefix(SECURE_INPUT_KEYBOARD_PREFIX)?;
    let (key, rest) = body.split_once(':')?;
    let key_code = parse_int_prefix(key)?;
    let (state, rest) = split_optional(rest);
    let is_down = match state {
        "1" | "down" => true,
        "0" | "up" => false,
        _ => return None,
    };
    let mut parsed = SecureKeyboardCommand {
        key_code,
        is_down,
        ..Default::default()
    };
    let Some(rest) = rest else {
        return Some(parsed);
    };
    let (scan, rest) = split_optional(rest);
    parsed.scan_code = parse_uint_prefix(scan)?;
    let Some(rest) = rest else {
        return Some(parsed);
    };
    let (extended, tail) = split_optional(rest);
    parsed.extended = match extended {
        "1" | "true" => true,
        "0" | "false" => false,
        _ => return None,
    };
    if let Some(tail) = tail {
        (parsed.interactive_stage, parsed.interactive_desktop) = parse_interaction_tail(tail);
    }
    Some(parsed)
}

/// `mouse:<x>:<y>:<wheel>:<flag>[:<stage>[:<desktop>]]`, or the same with
/// `relative-mouse:` for relative motion.
pub fn parse_secure_input_mouse(command: &str) -> Option<SecureMouseRequest> {
    let (relative, body) = match command.strip_prefix(SECURE_INPUT_RELATIVE_MOUSE_PREFIX) {
        Some(body) => (true, body),
        None => (false, command.strip_prefix(SECURE_INPUT_MOUSE_PREFIX)?),
    };
    let (x, rest) = body.split_once(':')?;
    let x = parse_int_prefix(x)?;
    let (y, rest) = rest.split_once(':')?;
    let y = parse_int_prefix(y)?;
    let (wheel, rest) = rest.split_once(':')?;
    let wheel = parse_int_prefix(wheel)?;
    let (flag, tail) = split_optional(rest);
    let flag = parse_int_prefix(flag)?;
    let mut parsed = SecureMouseRequest {
        relative,
        x,
        y,
        wheel,
        flag,
        ..Default::default()
    };
    if let Some(tail) = tail {
        (parsed.interactive_stage, parsed.interactive_desktop) = parse_interaction_tail(tail);
    }
    Some(parsed)
}

/// Shared shape of `capture:` (five values) and `capture-start:` (six).
fn parse_capture_values<const N: usize>(body: &str) -> Option<([i32; N], Option<&str>)> {
    let mut values = [0i32; N];
    let mut rest = body;
    for (index, value) in values.iter_mut().enumerate() {
        let (token, remainder) = split_optional(rest);
        if token.is_empty() {
            return None;
        }
        *value = parse_int_prefix(token)?;
        match remainder {
            Some(remainder) => rest = remainder,
            None if index + 1 == N => return Some((values, None)),
            None => return None,
        }
    }
    Some((values, Some(rest)))
}

/// `capture:<left>:<top>:<width>:<height>:<show_cursor>[:<stage>[:<desktop>]]`
pub fn parse_secure_input_capture(command: &str) -> Option<SecureCaptureRequest> {
    let body = command.strip_prefix(SECURE_INPUT_CAPTURE_PREFIX)?;
    let ([left, top, width, height, show_cursor], tail) = parse_capture_values::<5>(body)?;
    let width = width & !1;
    let height = height & !1;
    if width <= 0 || height <= 0 {
        return None;
    }
    let (interactive_stage, interactive_desktop) =
        tail.map(parse_interaction_tail).unwrap_or_default();
    Some(SecureCaptureRequest {
        left,
        top,
        width,
        height,
        show_cursor: show_cursor != 0,
        fps: 0,
        interactive_stage,
        interactive_desktop,
    })
}

/// `capture-start:<left>:<top>:<width>:<height>:<show_cursor>:<fps>[...]`
pub fn parse_secure_input_capture_start(command: &str) -> Option<SecureCaptureRequest> {
    let body = command.strip_prefix(SECURE_INPUT_CAPTURE_START_PREFIX)?;
    let ([left, top, width, height, show_cursor, fps], tail) = parse_capture_values::<6>(body)?;
    let width = width & !1;
    let height = height & !1;
    if width <= 0 || height <= 0 {
        return None;
    }
    let (interactive_stage, interactive_desktop) =
        tail.map(parse_interaction_tail).unwrap_or_default();
    Some(SecureCaptureRequest {
        left,
        top,
        width,
        height,
        show_cursor: show_cursor != 0,
        fps: if fps > 0 { fps } else { 30 },
        interactive_stage,
        interactive_desktop,
    })
}

/// Length bound before the `text:` payload is decoded as JSON.
pub fn secure_text_command_fits(command: &str) -> bool {
    command.len() <= SECURE_INPUT_COMMAND_BUFFER_BYTES
}

/// Field rules from `ParseSecureTextInputCommand`; the JSON decode itself is
/// the caller's job.
pub fn validate_secure_text_input(
    text: &str,
    stage: &str,
    desktop: &str,
) -> Option<SecureTextInputRequest> {
    if text.is_empty()
        || text.len() > MAX_TEXT_INPUT_BYTES
        || text.contains('\0')
        || stage.len() > 64
        || desktop.len() > 256
        || stage.contains('\0')
        || desktop.contains('\0')
    {
        return None;
    }
    Some(SecureTextInputRequest {
        text: text.to_string(),
        stage: stage.to_string(),
        desktop: desktop.to_string(),
    })
}

/// `BuildSecureTextInputCommand`: nlohmann dumps object keys alphabetically.
pub fn build_secure_text_input_command(text: &str, stage: &str, desktop: &str) -> String {
    format!(
        "{SECURE_TEXT_INPUT_PREFIX}{{\"desktop\":{},\"stage\":{},\"text\":{}}}",
        json_string(desktop),
        json_string(stage),
        json_string(text)
    )
}

/// `ParseSecureTextInputCommand`: same length bound and required string
/// fields; the caller never gets to choose the desktop it was not asked for.
pub fn parse_secure_text_input_command(command: &str) -> Option<SecureTextInputRequest> {
    if !secure_text_command_fits(command) {
        return None;
    }
    let body = command.strip_prefix(SECURE_TEXT_INPUT_PREFIX)?;
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let object = value.as_object()?;
    let text = object.get("text")?.as_str()?;
    let stage = object.get("stage")?.as_str()?;
    let desktop = object.get("desktop")?.as_str()?;
    validate_secure_text_input(text, stage, desktop)
}

/// `BuildSecureInputHelperKeyboardCommand`: the GUI's observed stage and
/// desktop are appended only when the service has them.
pub fn build_secure_keyboard_command(
    key_code: i32,
    is_down: bool,
    scan_code: u32,
    extended: bool,
    stage: &str,
    desktop: &str,
) -> String {
    let mut command = format!(
        "{SECURE_INPUT_KEYBOARD_PREFIX}{key_code}:{}:{scan_code}:{}",
        i32::from(is_down),
        i32::from(extended)
    );
    if !stage.is_empty() {
        command.push(':');
        command.push_str(stage);
        if !desktop.is_empty() {
            command.push(':');
            command.push_str(desktop);
        }
    }
    command
}

/// `BuildSecureInputHelperMouseCommand`.
pub fn build_secure_mouse_command(
    x: i32,
    y: i32,
    wheel: i32,
    flag: i32,
    relative: bool,
    stage: &str,
    desktop: &str,
) -> String {
    let mut command = format!(
        "{}{x}:{y}:{wheel}:{flag}",
        if relative {
            SECURE_INPUT_RELATIVE_MOUSE_PREFIX
        } else {
            SECURE_INPUT_MOUSE_PREFIX
        }
    );
    if !stage.is_empty() {
        command.push(':');
        command.push_str(stage);
        if !desktop.is_empty() {
            command.push(':');
            command.push_str(desktop);
        }
    }
    command
}

/// The helper prefixes secure desktop input with the GUI's observed stage so a
/// stale transition still reaches the right desktop.
pub fn desktop_name_for_interactive_stage<'a>(
    interactive_stage: &str,
    interactive_desktop: &'a str,
) -> Option<&'a str> {
    if !interactive_desktop.is_empty() {
        return Some(interactive_desktop);
    }
    match interactive_stage {
        "credential-ui" | "secure-desktop" => Some("Winlogon"),
        "lock-screen" => Some("Default"),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopSwitchDetails {
    pub stage: String,
    pub target_desktop: String,
    pub current_desktop: String,
    pub error_code: u32,
}

pub fn desktop_switch_details(
    interactive_stage: &str,
    interactive_desktop: &str,
    current_desktop: &str,
) -> DesktopSwitchDetails {
    DesktopSwitchDetails {
        stage: interactive_stage.to_string(),
        target_desktop: desktop_name_for_interactive_stage(interactive_stage, interactive_desktop)
            .unwrap_or("input-or-Winlogon")
            .to_string(),
        current_desktop: current_desktop.to_string(),
        error_code: 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    /// Relative move by `(x, y)`.
    RelativeMove,
    LeftDown,
    LeftUp,
    RightDown,
    RightUp,
    MiddleDown,
    MiddleUp,
    Wheel {
        horizontal: bool,
        precise: bool,
    },
}

/// What `BuildMouseInputs` sends for a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePlan {
    /// Send an absolute move to `(x, y)` before the action.
    pub absolute_move: bool,
    /// The click or wheel action; `None` when only the pointer moves.
    pub action: Option<MouseAction>,
}

pub fn mouse_plan(relative: bool, flag: i32) -> Option<MousePlan> {
    let action = match flag {
        0 if relative => Some(MouseAction::RelativeMove),
        0 => None,
        1 => Some(MouseAction::LeftDown),
        2 => Some(MouseAction::LeftUp),
        3 => Some(MouseAction::RightDown),
        4 => Some(MouseAction::RightUp),
        5 => Some(MouseAction::MiddleDown),
        6 => Some(MouseAction::MiddleUp),
        7 => Some(MouseAction::Wheel {
            horizontal: false,
            precise: false,
        }),
        8 => Some(MouseAction::Wheel {
            horizontal: true,
            precise: false,
        }),
        SERVICE_PRECISE_WHEEL_VERTICAL => Some(MouseAction::Wheel {
            horizontal: false,
            precise: true,
        }),
        SERVICE_PRECISE_WHEEL_HORIZONTAL => Some(MouseAction::Wheel {
            horizontal: true,
            precise: true,
        }),
        _ => return None,
    };
    Some(MousePlan {
        absolute_move: !relative,
        action,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecureInputResult {
    pub ok: bool,
    pub error: String,
    pub error_code: u32,
    pub desktop: DesktopSwitchDetails,
}

impl SecureInputResult {
    pub fn success(desktop: DesktopSwitchDetails) -> Self {
        Self {
            ok: true,
            error: String::new(),
            error_code: 0,
            desktop,
        }
    }

    /// A zero code becomes `ERROR_GEN_FAILURE`, like `BuildInputFailure`.
    pub fn failure(error: &str, error_code: u32, mut desktop: DesktopSwitchDetails) -> Self {
        let error_code = if error_code == 0 {
            ERROR_GEN_FAILURE
        } else {
            error_code
        };
        desktop.error_code = error_code;
        Self {
            ok: false,
            error: error.to_string(),
            error_code,
            desktop,
        }
    }
}

/// `BuildInputFailureJson`: alphabetical keys, as nlohmann dumps them.
pub fn secure_input_failure_json(result: &SecureInputResult) -> String {
    format!(
        "{{\"code\":{},\"current_desktop\":{},\"error\":{},\"ok\":{},\
         \"stage\":{},\"target_desktop\":{}}}",
        result.error_code,
        json_string(&result.desktop.current_desktop),
        json_string(&result.error),
        result.ok,
        json_string(&result.desktop.stage),
        json_string(&result.desktop.target_desktop),
    )
}

pub fn secure_keyboard_response_json(
    command: &SecureKeyboardCommand,
    current_desktop: &str,
) -> String {
    format!(
        "{{\"desktop\":{},\"extended\":{},\"injected\":\"keyboard\",\
         \"interactive_desktop\":{},\"is_down\":{},\"key_code\":{},\"ok\":true,\
         \"scan_code\":{},\"stage\":{}}}",
        json_string(current_desktop),
        command.extended,
        json_string(&command.interactive_desktop),
        command.is_down,
        command.key_code,
        command.scan_code,
        json_string(&command.interactive_stage),
    )
}

pub fn secure_mouse_response_json(request: &SecureMouseRequest, current_desktop: &str) -> String {
    format!(
        "{{\"desktop\":{},\"flag\":{},\"injected\":\"mouse\",\
         \"interactive_desktop\":{},\"ok\":true,\"stage\":{},\"wheel\":{},\"x\":{},\"y\":{}}}",
        json_string(current_desktop),
        request.flag,
        json_string(&request.interactive_desktop),
        json_string(&request.interactive_stage),
        request.wheel,
        request.x,
        request.y,
    )
}

pub const SECURE_TEXT_INPUT_RESPONSE: &str = "{\"ok\":true,\"injected\":\"text\"}";
pub const SECURE_INPUT_PING_RESPONSE: &str = "{\"ok\":true,\"reply\":\"pong\"}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_command_parses_every_field() {
        let command =
            parse_secure_input_keyboard("keyboard:65:down:30:true:credential-ui:Winlogon").unwrap();
        assert_eq!(command.key_code, 65);
        assert!(command.is_down);
        assert_eq!(command.scan_code, 30);
        assert!(command.extended);
        assert_eq!(command.interactive_stage, "credential-ui");
        assert_eq!(command.interactive_desktop, "Winlogon");

        let minimal = parse_secure_input_keyboard("keyboard:17:up").unwrap();
        assert_eq!(minimal.key_code, 17);
        assert!(!minimal.is_down);
        assert_eq!(minimal.scan_code, 0);
        assert!(!minimal.extended);
        assert!(minimal.interactive_stage.is_empty());
    }

    #[test]
    fn keyboard_command_rejects_malformed_lines() {
        for command in [
            "",
            "mouse:1:2:0:0",
            "keyboard:",
            "keyboard:65",
            "keyboard:abc:down",
            "keyboard:65:maybe",
            "keyboard:65:down:abc",
            "keyboard:65:down:30:maybe",
            "keyboard:65:down::1",
            "keyboard:2147483648:down",
        ] {
            assert!(parse_secure_input_keyboard(command).is_none(), "{command}");
        }
    }

    #[test]
    fn numeric_prefixes_follow_stoi_and_stoul() {
        // stoi ignores leading space and trailing garbage.
        let command = parse_secure_input_keyboard("keyboard: 65abc:1").unwrap();
        assert_eq!(command.key_code, 65);
        assert!(command.is_down);
        // stoul wraps a negative scan code like unsigned long.
        let command = parse_secure_input_keyboard("keyboard:65:1:-1").unwrap();
        assert_eq!(command.scan_code, u32::MAX);
        let command = parse_secure_input_keyboard("keyboard:65:1:4294967295").unwrap();
        assert_eq!(command.scan_code, u32::MAX);
        assert!(parse_secure_input_keyboard("keyboard:65:1:4294967296").is_none());
    }

    #[test]
    fn mouse_command_parses_absolute_and_relative() {
        let absolute =
            parse_secure_input_mouse("mouse:100:-20:-120:7:lock-screen:Default").unwrap();
        assert!(!absolute.relative);
        assert_eq!(
            (absolute.x, absolute.y, absolute.wheel, absolute.flag),
            (100, -20, -120, 7)
        );
        assert_eq!(absolute.interactive_stage, "lock-screen");
        assert_eq!(absolute.interactive_desktop, "Default");

        let relative = parse_secure_input_mouse("relative-mouse:3:4:0:0").unwrap();
        assert!(relative.relative);
        assert_eq!(relative.wheel, 0);
        assert!(relative.interactive_stage.is_empty());
    }

    #[test]
    fn mouse_command_rejects_malformed_lines() {
        for command in [
            "",
            "keyboard:65:1",
            "mouse:1:2:0",
            "mouse:1:2",
            "mouse:x:2:0:0",
            "mouse:1:2:0:flag",
            "relative-mouse:1:2:0",
        ] {
            assert!(parse_secure_input_mouse(command).is_none(), "{command}");
        }
        // A desktop name may keep its colons.
        let parsed = parse_secure_input_mouse("mouse:1:2:0:0:stage:desk:top").unwrap();
        assert_eq!(parsed.interactive_stage, "stage");
        assert_eq!(parsed.interactive_desktop, "desk:top");
    }

    #[test]
    fn capture_commands_mask_dimensions() {
        let capture = parse_secure_input_capture("capture:-8:6:101:99:1").unwrap();
        assert_eq!(
            (capture.left, capture.top, capture.width, capture.height),
            (-8, 6, 100, 98)
        );
        assert!(capture.show_cursor);
        assert_eq!(capture.fps, 0);

        let start =
            parse_secure_input_capture_start("capture-start:0:0:1920:1080:0:0:secure-desktop")
                .unwrap();
        assert_eq!((start.width, start.height), (1920, 1080));
        assert!(!start.show_cursor);
        assert_eq!(start.fps, 30);
        assert_eq!(start.interactive_stage, "secure-desktop");

        let start = parse_secure_input_capture_start("capture-start:0:0:1920:1080:1:60").unwrap();
        assert_eq!(start.fps, 60);
    }

    #[test]
    fn capture_commands_reject_malformed_lines() {
        for command in [
            "capture:0:0:0:100:1",
            "capture:0:0:100:-2:1",
            "capture:0:0:1:100:1",
            "capture:0:0:100:100",
            "capture::0:100:100:1",
            "capture-start:0:0:100:100:1",
            "capture-start:0:0:100:100:1:x",
            "capture-start:0:0:0:0:1:30",
            "capture-x:0:0:100:100:1",
        ] {
            assert!(parse_secure_input_capture(command).is_none(), "{command}");
            assert!(
                parse_secure_input_capture_start(command).is_none(),
                "{command}"
            );
        }
        // The shared prefix must not accept a capture-start line.
        assert!(parse_secure_input_capture("capture-start:0:0:100:100:1:30").is_none());
        // A trailing separator selects an empty interaction tail.
        let capture = parse_secure_input_capture("capture:0:0:100:100:1:").unwrap();
        assert!(capture.interactive_stage.is_empty());
        assert!(capture.interactive_desktop.is_empty());
    }

    #[test]
    fn interaction_tail_splits_once() {
        assert_eq!(
            parse_interaction_tail("lock-screen"),
            ("lock-screen".to_string(), String::new())
        );
        assert_eq!(
            parse_interaction_tail("credential-ui:Winlogon"),
            ("credential-ui".to_string(), "Winlogon".to_string())
        );
        assert_eq!(parse_interaction_tail(""), (String::new(), String::new()));
    }

    #[test]
    fn text_input_rules_bound_every_field() {
        assert!(validate_secure_text_input("hi", "", "").is_some());
        assert!(validate_secure_text_input("", "", "").is_none());
        assert!(validate_secure_text_input("a\0b", "", "").is_none());
        let long = "a".repeat(MAX_TEXT_INPUT_BYTES);
        assert!(validate_secure_text_input(&long, "", "").is_some());
        let too_long = "a".repeat(MAX_TEXT_INPUT_BYTES + 1);
        assert!(validate_secure_text_input(&too_long, "", "").is_none());
        assert!(validate_secure_text_input("x", &"s".repeat(64), "").is_some());
        assert!(validate_secure_text_input("x", &"s".repeat(65), "").is_none());
        assert!(validate_secure_text_input("x", "", &"d".repeat(256)).is_some());
        assert!(validate_secure_text_input("x", "", &"d".repeat(257)).is_none());
        assert!(validate_secure_text_input("x", "s\0", "").is_none());
        assert!(validate_secure_text_input("x", "", "d\0").is_none());
        assert_eq!(SECURE_INPUT_COMMAND_BUFFER_BYTES, 6 * 16 * 1024 + 1024);
        assert!(secure_text_command_fits(
            &"a".repeat(SECURE_INPUT_COMMAND_BUFFER_BYTES)
        ));
        assert!(!secure_text_command_fits(
            &"a".repeat(SECURE_INPUT_COMMAND_BUFFER_BYTES + 1)
        ));
    }

    #[test]
    fn text_command_round_trips_through_the_gui_builder() {
        assert_eq!(
            build_secure_text_input_command("pä\"ss", "credential-ui", "Winlogon"),
            "text:{\"desktop\":\"Winlogon\",\"stage\":\"credential-ui\",\
             \"text\":\"pä\\\"ss\"}"
        );
        assert!(build_secure_text_input_command("x", "", "")
            .starts_with("text:{\"desktop\":\"\",\"stage\":\"\""));
    }

    #[test]
    fn text_command_parses_back_into_the_request() {
        let command = build_secure_text_input_command("pä\"ss", "credential-ui", "Winlogon");
        let request = parse_secure_text_input_command(&command).unwrap();
        assert_eq!(request.text, "pä\"ss");
        assert_eq!(request.stage, "credential-ui");
        assert_eq!(request.desktop, "Winlogon");
        assert!(parse_secure_text_input_command("text:not-json").is_none());
        assert!(parse_secure_text_input_command("text:{\"text\":\"x\"}").is_none());
        assert!(parse_secure_text_input_command(
            "text:{\"desktop\":\"\",\"stage\":\"\",\"text\":\"\"}"
        )
        .is_none());
        assert!(parse_secure_text_input_command("keyboard:65:1").is_none());
    }

    #[test]
    fn helper_commands_append_only_the_known_tail() {
        assert_eq!(
            build_secure_keyboard_command(65, true, 30, false, "", ""),
            "keyboard:65:1:30:0"
        );
        assert_eq!(
            build_secure_keyboard_command(65, false, 30, true, "credential-ui", ""),
            "keyboard:65:0:30:1:credential-ui"
        );
        assert_eq!(
            build_secure_keyboard_command(65, true, 0, false, "secure-desktop", "Winlogon"),
            "keyboard:65:1:0:0:secure-desktop:Winlogon"
        );
        assert_eq!(
            build_secure_mouse_command(10, 20, 120, 7, false, "lock-screen", "Default"),
            "mouse:10:20:120:7:lock-screen:Default"
        );
        assert_eq!(
            build_secure_mouse_command(-3, 4, 0, 0, true, "", ""),
            "relative-mouse:-3:4:0:0"
        );
    }

    #[test]
    fn stage_selects_the_fallback_desktop() {
        assert_eq!(
            desktop_name_for_interactive_stage("credential-ui", ""),
            Some("Winlogon")
        );
        assert_eq!(
            desktop_name_for_interactive_stage("secure-desktop", ""),
            Some("Winlogon")
        );
        assert_eq!(
            desktop_name_for_interactive_stage("lock-screen", ""),
            Some("Default")
        );
        assert_eq!(desktop_name_for_interactive_stage("user-desktop", ""), None);
        assert_eq!(
            desktop_name_for_interactive_stage("lock-screen", "Winlogon"),
            Some("Winlogon")
        );
        let details = desktop_switch_details("user-desktop", "", "Default");
        assert_eq!(details.target_desktop, "input-or-Winlogon");
        assert_eq!(details.current_desktop, "Default");
    }

    #[test]
    fn mouse_flags_map_to_input_actions() {
        assert_eq!(
            mouse_plan(false, 0),
            Some(MousePlan {
                absolute_move: true,
                action: None
            })
        );
        assert_eq!(
            mouse_plan(true, 0),
            Some(MousePlan {
                absolute_move: false,
                action: Some(MouseAction::RelativeMove)
            })
        );
        assert_eq!(
            mouse_plan(false, 1).unwrap().action,
            Some(MouseAction::LeftDown)
        );
        assert_eq!(
            mouse_plan(false, 6).unwrap().action,
            Some(MouseAction::MiddleUp)
        );
        assert_eq!(
            mouse_plan(false, 7).unwrap().action,
            Some(MouseAction::Wheel {
                horizontal: false,
                precise: false
            })
        );
        assert_eq!(
            mouse_plan(false, 8).unwrap().action,
            Some(MouseAction::Wheel {
                horizontal: true,
                precise: false
            })
        );
        assert_eq!(
            mouse_plan(false, 9).unwrap().action,
            Some(MouseAction::Wheel {
                horizontal: false,
                precise: true
            })
        );
        assert_eq!(
            mouse_plan(false, 10).unwrap().action,
            Some(MouseAction::Wheel {
                horizontal: true,
                precise: true
            })
        );
        assert_eq!(mouse_plan(false, 11), None);
        assert_eq!(mouse_plan(true, -1), None);
    }

    #[test]
    fn failures_default_to_generic_error_and_keep_desktop_details() {
        let desktop = desktop_switch_details("credential-ui", "", "Winlogon");
        let result = SecureInputResult::failure("send_input_failed", 0, desktop);
        assert!(!result.ok);
        assert_eq!(result.error_code, 31);
        assert_eq!(result.desktop.error_code, 31);
        assert_eq!(
            secure_input_failure_json(&result),
            "{\"code\":31,\"current_desktop\":\"Winlogon\",\"error\":\"send_input_failed\",\
             \"ok\":false,\"stage\":\"credential-ui\",\"target_desktop\":\"Winlogon\"}"
        );

        let success =
            SecureInputResult::success(desktop_switch_details("lock-screen", "Default", "Default"));
        assert!(success.ok);
    }

    #[test]
    fn success_responses_name_the_injected_device() {
        let keyboard = SecureKeyboardCommand {
            key_code: 65,
            is_down: true,
            scan_code: 30,
            extended: false,
            interactive_stage: "credential-ui".to_string(),
            interactive_desktop: "Winlogon".to_string(),
        };
        assert_eq!(
            secure_keyboard_response_json(&keyboard, "Winlogon"),
            "{\"desktop\":\"Winlogon\",\"extended\":false,\"injected\":\"keyboard\",\
             \"interactive_desktop\":\"Winlogon\",\"is_down\":true,\"key_code\":65,\
             \"ok\":true,\"scan_code\":30,\"stage\":\"credential-ui\"}"
        );

        let mouse = SecureMouseRequest {
            relative: false,
            x: 10,
            y: 20,
            wheel: -120,
            flag: 7,
            interactive_stage: "secure-desktop".to_string(),
            interactive_desktop: String::new(),
        };
        assert_eq!(
            secure_mouse_response_json(&mouse, "Winlogon"),
            "{\"desktop\":\"Winlogon\",\"flag\":7,\"injected\":\"mouse\",\
             \"interactive_desktop\":\"\",\"ok\":true,\"stage\":\"secure-desktop\",\
             \"wheel\":-120,\"x\":10,\"y\":20}"
        );

        assert_eq!(
            SECURE_TEXT_INPUT_RESPONSE,
            "{\"ok\":true,\"injected\":\"text\"}"
        );
        assert_eq!(
            SECURE_INPUT_PING_RESPONSE,
            "{\"ok\":true,\"reply\":\"pong\"}"
        );
    }
}
