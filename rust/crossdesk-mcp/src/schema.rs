//! Port of the zod schemas in `apps/mcp/src/common.ts`.
//!
//! Every failure is `INVALID_ARGUMENT`, matching `parse()`: strict objects
//! reject unknown keys, defaults are filled in, and the union arms validate
//! the same fields as the TypeScript definitions.

use serde_json::{json, Map, Value};

use crate::common::{self, Failure};

fn invalid() -> Failure {
    Failure::new("INVALID_ARGUMENT")
}

type Fields = Map<String, Value>;

fn object(value: &Value, allowed: &[&str]) -> Result<Fields, Failure> {
    let fields = value.as_object().ok_or_else(invalid)?;
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid());
    }
    Ok(fields.clone())
}

fn string<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields.get(key)?.as_str()
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn text_length(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&utf16_len(value))
}

fn boolean(fields: &Fields, key: &str, default: bool) -> bool {
    fields.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn integer(fields: &Fields, key: &str, min: i64, max: i64) -> Option<i64> {
    fields
        .get(key)
        .and_then(Value::as_i64)
        .filter(|value| (min..=max).contains(value))
}

fn optional_integer(
    fields: &Fields,
    key: &str,
    min: i64,
    max: i64,
) -> Result<Option<i64>, Failure> {
    match fields.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|value| (min..=max).contains(value))
            .map(Some)
            .ok_or_else(invalid),
        Some(_) => Err(invalid()),
    }
}

fn required_integer(fields: &Fields, key: &str, min: i64, max: i64) -> Result<i64, Failure> {
    integer(fields, key, min, max).ok_or_else(invalid)
}

fn number(fields: &Fields, key: &str, min: f64, max: f64) -> Option<f64> {
    fields
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value >= min && *value <= max)
}

fn required_number(fields: &Fields, key: &str, min: f64, max: f64) -> Result<f64, Failure> {
    number(fields, key, min, max).ok_or_else(invalid)
}

fn enum_text<'a>(fields: &'a Fields, key: &str, values: &[&'a str]) -> Result<&'a str, Failure> {
    let value = string(fields, key).ok_or_else(invalid)?;
    if values.contains(&value) {
        Ok(value)
    } else {
        Err(invalid())
    }
}

pub fn id(value: &str) -> bool {
    common::is_id(value)
}

/// Alias: 1–80 letters, numbers, spaces and `_ . -`.
pub fn alias(value: &str) -> bool {
    common::is_alias(value)
}

pub fn host(value: &str) -> bool {
    common::is_host(value)
}

pub fn mode(value: &str) -> bool {
    matches!(value, "observe" | "control")
}

pub fn panel(value: &str) -> bool {
    matches!(value, "auto" | "apps" | "browser" | "terminal" | "off")
}

pub fn browser_launch(value: &str) -> bool {
    matches!(value, "auto" | "system" | "host")
}

const KEYS: &[&str] = &[
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "BACKSPACE",
    "TAB",
    "ENTER",
    "SHIFT",
    "CTRL",
    "ALT",
    "PAUSE",
    "CAPS_LOCK",
    "ESC",
    "SPACE",
    "PAGE_UP",
    "PAGE_DOWN",
    "END",
    "HOME",
    "LEFT",
    "UP",
    "RIGHT",
    "DOWN",
    "INSERT",
    "DELETE",
    "META",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "F13",
    "F14",
    "F15",
    "F16",
    "F17",
    "F18",
    "F19",
    "F20",
    "F21",
    "F22",
    "F23",
    "F24",
    "NUMPAD0",
    "NUMPAD1",
    "NUMPAD2",
    "NUMPAD3",
    "NUMPAD4",
    "NUMPAD5",
    "NUMPAD6",
    "NUMPAD7",
    "NUMPAD8",
    "NUMPAD9",
    "NUM_LOCK",
    "SCROLL_LOCK",
    "PRINT_SCREEN",
    "MENU",
    "MULTIPLY",
    "ADD",
    "SUBTRACT",
    "DECIMAL",
    "DIVIDE",
    "VOLUME_MUTE",
    "VOLUME_DOWN",
    "VOLUME_UP",
    "MEDIA_NEXT",
    "MEDIA_PREVIOUS",
    "MEDIA_STOP",
    "MEDIA_PLAY_PAUSE",
    "SEMICOLON",
    "EQUAL",
    "COMMA",
    "MINUS",
    "PERIOD",
    "SLASH",
    "BACKQUOTE",
    "BRACKET_LEFT",
    "BACKSLASH",
    "BRACKET_RIGHT",
    "QUOTE",
];

fn key(fields: &Fields, name: &str) -> Result<String, Failure> {
    let value = string(fields, name).ok_or_else(invalid)?;
    if KEYS.contains(&value) {
        Ok(value.to_string())
    } else {
        Err(invalid())
    }
}

fn button(fields: &Fields) -> Result<Option<String>, Failure> {
    match fields.get("button") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let value = value.as_str().ok_or_else(invalid)?;
            if matches!(value, "left" | "right" | "middle") {
                Ok(Some(value.to_string()))
            } else {
                Err(invalid())
            }
        }
    }
}

fn modifiers(fields: &Fields) -> Result<Option<Vec<String>>, Failure> {
    let Some(value) = fields.get("modifiers").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let list = value.as_array().ok_or_else(invalid)?;
    if list.len() > 4 {
        return Err(invalid());
    }
    let mut seen = Vec::new();
    for item in list {
        let item = item.as_str().ok_or_else(invalid)?;
        if !matches!(item, "CTRL" | "ALT" | "SHIFT" | "META") || seen.contains(&item) {
            return Err(invalid());
        }
        seen.push(item);
    }
    Ok(Some(seen.into_iter().map(str::to_string).collect()))
}

fn point(fields: &Fields) -> Result<(f64, f64), Failure> {
    Ok((
        required_number(fields, "x", 0.0, 8192.0)?,
        required_number(fields, "y", 0.0, 8192.0)?,
    ))
}

fn action_arm(value: &Value) -> Result<Value, Failure> {
    let kind = value
        .as_object()
        .and_then(|fields| fields.get("type"))
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let mut out = Map::new();
    out.insert("type".into(), json!(kind));
    match kind {
        "move" => {
            let fields = object(value, &["type", "x", "y", "modifiers"])?;
            let (x, y) = point(&fields)?;
            out.insert("x".into(), json!(x));
            out.insert("y".into(), json!(y));
            if let Some(list) = modifiers(&fields)? {
                out.insert("modifiers".into(), json!(list));
            }
        }
        "mouse_down" | "mouse_up" => {
            let fields = object(value, &["type", "x", "y", "button"])?;
            let (x, y) = point(&fields)?;
            out.insert("x".into(), json!(x));
            out.insert("y".into(), json!(y));
            if let Some(button) = button(&fields)? {
                out.insert("button".into(), json!(button));
            }
        }
        "key_down" | "key_up" => {
            let fields = object(value, &["type", "key"])?;
            out.insert("key".into(), json!(key(&fields, "key")?));
        }
        "click" | "double_click" => {
            let fields = object(value, &["type", "x", "y", "button", "modifiers"])?;
            let (x, y) = point(&fields)?;
            out.insert("x".into(), json!(x));
            out.insert("y".into(), json!(y));
            if let Some(button) = button(&fields)? {
                out.insert("button".into(), json!(button));
            }
            if let Some(list) = modifiers(&fields)? {
                out.insert("modifiers".into(), json!(list));
            }
        }
        "scroll" => {
            let fields = object(
                value,
                &["type", "x", "y", "direction", "ticks", "modifiers"],
            )?;
            let (x, y) = point(&fields)?;
            out.insert("x".into(), json!(x));
            out.insert("y".into(), json!(y));
            let direction = enum_text(&fields, "direction", &["up", "down", "left", "right"])?;
            out.insert("direction".into(), json!(direction));
            if let Some(ticks) = optional_integer(&fields, "ticks", 1, 10)? {
                out.insert("ticks".into(), json!(ticks));
            }
            if let Some(list) = modifiers(&fields)? {
                out.insert("modifiers".into(), json!(list));
            }
        }
        "drag" => {
            let fields = object(
                value,
                &["type", "path", "duration_ms", "button", "modifiers"],
            )?;
            let path = fields
                .get("path")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if !(2..=128).contains(&path.len()) {
                return Err(invalid());
            }
            let mut points = Vec::new();
            for item in path {
                let fields = object(item, &["x", "y"])?;
                let (x, y) = point(&fields)?;
                points.push(json!({"x": x, "y": y}));
            }
            out.insert("path".into(), json!(points));
            if let Some(duration) = optional_integer(&fields, "duration_ms", 100, 30000)? {
                out.insert("duration_ms".into(), json!(duration));
            }
            if let Some(button) = button(&fields)? {
                out.insert("button".into(), json!(button));
            }
            if let Some(list) = modifiers(&fields)? {
                out.insert("modifiers".into(), json!(list));
            }
        }
        "key_press" => {
            let fields = object(value, &["type", "key", "modifiers", "duration_ms"])?;
            let pressed = key(&fields, "key")?;
            let list = modifiers(&fields)?;
            if list
                .as_ref()
                .is_some_and(|list| list.iter().any(|modifier| modifier == &pressed))
            {
                return Err(invalid());
            }
            out.insert("key".into(), json!(pressed));
            if let Some(list) = list {
                out.insert("modifiers".into(), json!(list));
            }
            if let Some(duration) = optional_integer(&fields, "duration_ms", 10, 30000)? {
                out.insert("duration_ms".into(), json!(duration));
            }
        }
        "hotkey" => {
            let fields = object(value, &["type", "duration_ms", "keys"])?;
            let keys = keys(&fields)?;
            out.insert("keys".into(), json!(keys));
            if let Some(duration) = optional_integer(&fields, "duration_ms", 10, 30000)? {
                out.insert("duration_ms".into(), json!(duration));
            }
        }
        "type_text" => {
            let fields = object(value, &["type", "text"])?;
            let text = string(&fields, "text").ok_or_else(invalid)?;
            if !text_length(text, 1, 16384) || text.len() > 16384 || text.contains('\0') {
                return Err(invalid());
            }
            out.insert("text".into(), json!(text));
        }
        _ => return Err(invalid()),
    }
    Ok(Value::Object(out))
}

fn keys(fields: &Fields) -> Result<Vec<String>, Failure> {
    let list = fields
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if !(2..=6).contains(&list.len()) {
        return Err(invalid());
    }
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let item = { object(&json!({"key": item}), &["key"]).and_then(|f| key(&f, "key"))? };
        if out.contains(&item) {
            return Err(invalid());
        }
        out.push(item);
    }
    Ok(out)
}

/// `action`: one input primitive or a short sequence (1–8 actions).
pub fn action(value: &Value) -> Result<Value, Failure> {
    if value.get("type").and_then(Value::as_str) != Some("sequence") {
        return action_arm(value);
    }
    let fields = object(value, &["type", "actions", "interval_ms"])?;
    let list = fields
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if !(1..=8).contains(&list.len()) {
        return Err(invalid());
    }
    let mut actions = Vec::new();
    let mut text_bytes = 0usize;
    for item in list {
        let arm = action_arm(item)?;
        if matches!(
            arm.get("type").and_then(Value::as_str),
            Some("key_down" | "key_up" | "mouse_down" | "mouse_up")
        ) {
            return Err(invalid());
        }
        if arm.get("type").and_then(Value::as_str) == Some("type_text") {
            text_bytes += arm
                .get("text")
                .and_then(Value::as_str)
                .map(str::len)
                .unwrap_or(0);
        }
        actions.push(arm);
    }
    if text_bytes > 16384 {
        return Err(invalid());
    }
    let interval = optional_integer(&fields, "interval_ms", 0, 500)?.unwrap_or(100);
    Ok(json!({
        "type": "sequence",
        "actions": actions,
        "interval_ms": interval,
    }))
}

/// `actionWait`: a visual region condition or a native UI condition.
pub fn action_wait(value: &Value) -> Result<Value, Failure> {
    let kind = value
        .as_object()
        .and_then(|fields| fields.get("condition"))
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if kind == "ui" {
        let fields = object(value, &["condition", "text", "role", "pid", "timeout_ms"])?;
        if !fields.contains_key("text") && !fields.contains_key("role") {
            return Err(invalid());
        }
        let mut out = json!({"condition": "ui"});
        if let Some(text) = string(&fields, "text") {
            if !text_length(text, 1, 256) {
                return Err(invalid());
            }
            out["text"] = json!(text);
        }
        if let Some(role) = string(&fields, "role") {
            if !text_length(role, 1, 128) {
                return Err(invalid());
            }
            out["role"] = json!(role);
        }
        if let Some(pid) = optional_integer(&fields, "pid", 0, 2147483647)? {
            out["pid"] = json!(pid);
        }
        out["timeout_ms"] =
            json!(optional_integer(&fields, "timeout_ms", 0, 5000)?.unwrap_or(2000));
        return Ok(out);
    }
    if !matches!(kind, "changed" | "stable") {
        return Err(invalid());
    }
    let fields = object(
        value,
        &["condition", "observation_id", "stable_ms", "timeout_ms"],
    )?;
    let observation = match string(&fields, "observation_id") {
        Some(observation) if id(observation) => json!(observation),
        Some(_) => return Err(invalid()),
        None => Value::Null,
    };
    Ok(json!({
        "condition": kind,
        "observation_id": observation,
        "stable_ms": optional_integer(&fields, "stable_ms", 100, 5000)?.unwrap_or(200),
        "timeout_ms": optional_integer(&fields, "timeout_ms", 0, 5000)?.unwrap_or(1000),
    }))
}

/// `screenshot`: session id plus optional region, size, frame and timeout.
pub fn screenshot(value: &Value) -> Result<Value, Failure> {
    let fields = object(
        value,
        &[
            "session_id",
            "region",
            "max_edge",
            "after_frame_id",
            "generation",
            "timeout_ms",
        ],
    )?;
    let session_id = string(&fields, "session_id").ok_or_else(invalid)?;
    if !id(session_id) {
        return Err(invalid());
    }
    let mut out = json!({"session_id": session_id});
    if let Some(region) = fields.get("region").filter(|region| !region.is_null()) {
        let region = object(region, &["x", "y", "width", "height"])?;
        out["region"] = json!({
            "x": required_integer(&region, "x", 0, i64::MAX)?,
            "y": required_integer(&region, "y", 0, i64::MAX)?,
            "width": required_integer(&region, "width", 1, 8192)?,
            "height": required_integer(&region, "height", 1, 8192)?,
        });
    }
    for (key, min, max) in [
        ("max_edge", 64, 2048),
        ("after_frame_id", 0, i64::MAX),
        ("generation", 0, i64::MAX),
        ("timeout_ms", 0, 5000),
    ] {
        if let Some(value) = optional_integer(&fields, key, min, max)? {
            out[key] = json!(value);
        }
    }
    Ok(out)
}

fn viewer_action(value: &Value) -> Result<Value, Failure> {
    let kind = value
        .as_object()
        .and_then(|fields| fields.get("type"))
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let normalized = |fields: &Fields| -> Result<(f64, f64), Failure> {
        Ok((
            required_number(fields, "x", 0.0, 1.0)?,
            required_number(fields, "y", 0.0, 1.0)?,
        ))
    };
    match kind {
        "move" => {
            let fields = object(value, &["type", "x", "y"])?;
            let (x, y) = normalized(&fields)?;
            Ok(json!({"type": "move", "x": x, "y": y}))
        }
        "mouse_down" | "mouse_up" => {
            let fields = object(value, &["type", "x", "y", "button"])?;
            let (x, y) = normalized(&fields)?;
            let mut out = json!({"type": kind, "x": x, "y": y});
            if let Some(button) = button(&fields)? {
                out["button"] = json!(button);
            }
            Ok(out)
        }
        "scroll" => {
            let fields = object(value, &["type", "x", "y", "direction", "ticks"])?;
            let (x, y) = normalized(&fields)?;
            let direction = enum_text(&fields, "direction", &["up", "down", "left", "right"])?;
            Ok(json!({
                "type": "scroll",
                "x": x,
                "y": y,
                "direction": direction,
                "ticks": required_integer(&fields, "ticks", 1, 10)?,
            }))
        }
        "key_down" | "key_up" => {
            let fields = object(value, &["type", "key"])?;
            Ok(json!({"type": kind, "key": key(&fields, "key")?}))
        }
        "type_text" => {
            let fields = object(value, &["type", "text"])?;
            let text = string(&fields, "text").ok_or_else(invalid)?;
            if !text_length(text, 1, 16384) || text.len() > 16384 || text.contains('\0') {
                return Err(invalid());
            }
            Ok(json!({"type": "type_text", "text": text}))
        }
        "release" => {
            object(value, &["type"])?;
            Ok(json!({"type": "release"}))
        }
        _ => Err(invalid()),
    }
}

/// `viewerInput`: the browser panel's normalized pointer/keyboard input.
pub fn viewer_input(value: &Value) -> Result<Value, Failure> {
    let fields = object(
        value,
        &["input_epoch", "generation", "width", "height", "action"],
    )?;
    let action = viewer_action(fields.get("action").ok_or_else(invalid)?)?;
    Ok(json!({
        "input_epoch": required_integer(&fields, "input_epoch", 0, i64::MAX)?,
        "generation": required_integer(&fields, "generation", 0, i64::MAX)?,
        "width": required_integer(&fields, "width", 1, 8192)?,
        "height": required_integer(&fields, "height", 1, 8192)?,
        "action": action,
    }))
}

/// `uiConnect`: one saved alias or a new device id, plus persistence flags.
pub fn ui_connect(value: &Value) -> Result<Value, Failure> {
    let fields = object(
        value,
        &[
            "device_alias",
            "device_id",
            "label",
            "password",
            "mode",
            "display_index",
            "server",
            "port",
            "save_device",
            "remember_password",
            "unlock_password",
            "remember_unlock_password",
            "persistent_authorization",
        ],
    )?;
    let mut out = Map::new();
    if let Some(value) = string(&fields, "device_alias") {
        if !alias(value) {
            return Err(invalid());
        }
        out.insert("device_alias".into(), json!(value));
    }
    if let Some(value) = string(&fields, "device_id") {
        if value.len() != 9 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        out.insert("device_id".into(), json!(value));
    }
    if let Some(value) = string(&fields, "label") {
        if !alias(value) {
            return Err(invalid());
        }
        out.insert("label".into(), json!(value));
    }
    if let Some(value) = string(&fields, "password") {
        if value.len() > 256 || value.contains(['\0', '\r', '\n']) {
            return Err(invalid());
        }
        out.insert("password".into(), json!(value));
    }
    let selected = string(&fields, "mode").unwrap_or("observe");
    if !mode(selected) {
        return Err(invalid());
    }
    out.insert("mode".into(), json!(selected));
    out.insert(
        "display_index".into(),
        json!(optional_integer(&fields, "display_index", 0, 63)?.unwrap_or(0)),
    );
    if let Some(value) = string(&fields, "server") {
        if !host(value) {
            return Err(invalid());
        }
        out.insert("server".into(), json!(value));
    }
    if let Some(port) = optional_integer(&fields, "port", 1, 65535)? {
        out.insert("port".into(), json!(port));
    }
    if let Some(value) = string(&fields, "unlock_password") {
        if !common::is_unlock_password(value) {
            return Err(invalid());
        }
        out.insert("unlock_password".into(), json!(value));
    }
    for key in [
        "save_device",
        "remember_password",
        "remember_unlock_password",
        "persistent_authorization",
    ] {
        out.insert(key.into(), json!(boolean(&fields, key, false)));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_fill_defaults_and_reject_bad_arms() {
        let click = action(&json!({"type": "click", "x": 10, "y": 20})).unwrap();
        assert_eq!(click["button"], Value::Null);
        let sequence = action(&json!({
            "type": "sequence",
            "actions": [
                {"type": "hotkey", "keys": ["META", "L"]},
                {"type": "type_text", "text": "abc"},
            ],
        }))
        .unwrap();
        assert_eq!(sequence["interval_ms"], 100);
        assert_eq!(sequence["actions"][1]["text"], "abc");
        assert!(action(&json!({"type": "key_down", "key": "ENTER", "extra": 1})).is_err());
        assert!(
            action(&json!({"type": "key_press", "key": "CTRL", "modifiers": ["CTRL"]})).is_err()
        );
        assert!(action(&json!({
            "type": "sequence",
            "actions": [{"type": "mouse_down", "x": 1, "y": 2}],
        }))
        .is_err());
        assert!(action(
            &json!({"type": "scroll", "x": 1, "y": 2, "direction": "down", "ticks": 11})
        )
        .is_err());
    }

    #[test]
    fn waits_and_screenshots_keep_their_bounds() {
        let wait = action_wait(&json!({"condition": "stable"})).unwrap();
        assert_eq!(wait["stable_ms"], 200);
        assert_eq!(wait["timeout_ms"], 1000);
        assert!(action_wait(&json!({"condition": "ui"})).is_err());
        let ui = action_wait(&json!({"condition": "ui", "text": "Save"})).unwrap();
        assert_eq!(ui["timeout_ms"], 2000);
        assert!(screenshot(&json!({"session_id": "bad id"})).is_err());
        let shot = screenshot(
            &json!({"session_id": "ok_id", "region": {"x": 0, "y": 0, "width": 10, "height": 10}}),
        )
        .unwrap();
        assert_eq!(shot["region"]["width"], 10);
        assert!(screenshot(&json!({"session_id": "ok_id", "max_edge": 10})).is_err());
    }

    #[test]
    fn viewer_input_and_ui_connect_validate_strictly() {
        let input = viewer_input(&json!({
            "input_epoch": 1, "generation": 2, "width": 100, "height": 50,
            "action": {"type": "mouse_down", "x": 0.5, "y": 0.5},
        }))
        .unwrap();
        assert_eq!(input["action"]["x"], 0.5);
        assert!(viewer_input(&json!({
            "input_epoch": 1, "generation": 2, "width": 100, "height": 50,
            "action": {"type": "scroll", "x": 0.5, "y": 0.5, "direction": "up"},
        }))
        .is_err());
        let connect = ui_connect(&json!({"device_alias": "Mac"})).unwrap();
        assert_eq!(connect["mode"], "observe");
        assert_eq!(connect["display_index"], 0);
        assert!(ui_connect(&json!({"device_id": "12345"})).is_err());
        assert!(ui_connect(&json!({"mode": "root"})).is_err());
        assert!(ui_connect(&json!({"device_alias": "Mac", "unknown": true})).is_err());
    }
}
