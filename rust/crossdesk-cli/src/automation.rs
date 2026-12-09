//! Port of `apps/cli/automation_protocol.cpp`.
//!
//! Pure validation and translation of automation actions into input steps;
//! no session access or input side effects.

use serde_json::{json, Value};

#[derive(Default)]
pub struct ImageRegion {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Default)]
pub struct InputGeometry {
    pub width: i32,
    pub height: i32,
    pub source_width: i32,
    pub source_height: i32,
    pub region: ImageRegion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Pointer,
    Key,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub kind: StepKind,
    pub delay: i32,
    pub key: i32,
    pub flag: i32,
    pub wheel: i32,
    pub x: f32,
    pub y: f32,
    pub down: bool,
    pub text: String,
}

impl Default for Step {
    fn default() -> Self {
        Self {
            kind: StepKind::Pointer,
            delay: 0,
            key: 0,
            flag: 0,
            wheel: 0,
            x: 0.0,
            y: 0.0,
            down: false,
            text: String::new(),
        }
    }
}

pub fn fields(value: &Value, names: &[&str]) -> Result<(), String> {
    let Value::Object(object) = value else {
        return Err("INVALID_REQUEST".into());
    };
    for key in object.keys() {
        if !names.contains(&key.as_str()) {
            return Err("UNKNOWN_FIELD".into());
        }
    }
    Ok(())
}

pub fn number(value: &Value, key: &str, low: i64, high: i64, fallback: i32) -> Result<i32, String> {
    let Some(field) = value.get(key) else {
        return Ok(fallback);
    };
    let number = field.as_i64().ok_or("INVALID_REQUEST")?;
    if number < low || number > high {
        return Err("INVALID_REQUEST".into());
    }
    Ok(number as i32)
}

pub fn sequence(value: &Value, key: &str, fallback: u64) -> Result<u64, String> {
    let Some(field) = value.get(key) else {
        return Ok(fallback);
    };
    field.as_u64().ok_or("INVALID_REQUEST".into())
}

pub fn flag(value: &Value, key: &str, fallback: bool) -> Result<bool, String> {
    let Some(field) = value.get(key) else {
        return Ok(fallback);
    };
    field.as_bool().ok_or("INVALID_REQUEST".into())
}

pub fn string(value: &Value, key: &str, limit: usize) -> Result<String, String> {
    let field = value.get(key).ok_or("INVALID_REQUEST")?;
    let text = field.as_str().ok_or("INVALID_REQUEST")?;
    if text.is_empty() || text.len() > limit || text.contains('\0') {
        return Err("INVALID_REQUEST".into());
    }
    Ok(text.to_string())
}

fn key_code(key: &str) -> Result<i32, String> {
    let bytes = key.as_bytes();
    if bytes.len() == 1 && (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit()) {
        return Ok(i32::from(bytes[0]));
    }
    let code = match key {
        "BACKSPACE" => 8,
        "TAB" => 9,
        "ENTER" => 13,
        "SHIFT" => 16,
        "CTRL" => 17,
        "ALT" => 18,
        "PAUSE" => 19,
        "CAPS_LOCK" => 20,
        "ESC" => 27,
        "SPACE" => 32,
        "PAGE_UP" => 33,
        "PAGE_DOWN" => 34,
        "END" => 35,
        "HOME" => 36,
        "LEFT" => 37,
        "UP" => 38,
        "RIGHT" => 39,
        "DOWN" => 40,
        "INSERT" => 45,
        "DELETE" => 46,
        "META" => 91,
        "F1" => 112,
        "F2" => 113,
        "F3" => 114,
        "F4" => 115,
        "F5" => 116,
        "F6" => 117,
        "F7" => 118,
        "F8" => 119,
        "F9" => 120,
        "F10" => 121,
        "F11" => 122,
        "F12" => 123,
        "F13" => 124,
        "F14" => 125,
        "F15" => 126,
        "F16" => 127,
        "F17" => 128,
        "F18" => 129,
        "F19" => 130,
        "F20" => 131,
        "F21" => 132,
        "F22" => 133,
        "F23" => 134,
        "F24" => 135,
        "NUMPAD0" => 96,
        "NUMPAD1" => 97,
        "NUMPAD2" => 98,
        "NUMPAD3" => 99,
        "NUMPAD4" => 100,
        "NUMPAD5" => 101,
        "NUMPAD6" => 102,
        "NUMPAD7" => 103,
        "NUMPAD8" => 104,
        "NUMPAD9" => 105,
        "NUM_LOCK" => 144,
        "SCROLL_LOCK" => 145,
        "PRINT_SCREEN" => 44,
        "MENU" => 93,
        "MULTIPLY" => 106,
        "ADD" => 107,
        "SUBTRACT" => 109,
        "DECIMAL" => 110,
        "DIVIDE" => 111,
        "VOLUME_MUTE" => 173,
        "VOLUME_DOWN" => 174,
        "VOLUME_UP" => 175,
        "MEDIA_NEXT" => 176,
        "MEDIA_PREVIOUS" => 177,
        "MEDIA_STOP" => 178,
        "MEDIA_PLAY_PAUSE" => 179,
        "SEMICOLON" => 186,
        "EQUAL" => 187,
        "COMMA" => 188,
        "MINUS" => 189,
        "PERIOD" => 190,
        "SLASH" => 191,
        "BACKQUOTE" => 192,
        "BRACKET_LEFT" => 219,
        "BACKSLASH" => 220,
        "BRACKET_RIGHT" => 221,
        "QUOTE" => 222,
        _ => return Err("INVALID_KEY".into()),
    };
    Ok(code)
}

fn coordinate(
    point: &Value,
    key: &str,
    size: i32,
    offset: i32,
    span: i32,
    source: i32,
) -> Result<f32, String> {
    let value = point
        .get(key)
        .and_then(Value::as_f64)
        .ok_or("INVALID_COORDINATE")?;
    if !value.is_finite() || value < 0.0 || value >= f64::from(size) {
        return Err("INVALID_COORDINATE".into());
    }
    let center = (value + 0.5).min(f64::from(size) - 0.5);
    Ok(
        ((f64::from(offset) + center * f64::from(span) / f64::from(size)) / f64::from(source))
            .clamp(0.0, 1.0) as f32,
    )
}

fn push_point(
    steps: &mut Vec<Step>,
    point: &Value,
    geometry: &InputGeometry,
    delay: i32,
    flag: i32,
    wheel: i32,
) -> Result<(), String> {
    let mut step = Step {
        delay,
        flag,
        wheel,
        ..Step::default()
    };
    step.x = coordinate(
        point,
        "x",
        geometry.width,
        geometry.region.x,
        geometry.region.width,
        geometry.source_width,
    )?;
    step.y = coordinate(
        point,
        "y",
        geometry.height,
        geometry.region.y,
        geometry.region.height,
        geometry.source_height,
    )?;
    steps.push(step);
    Ok(())
}

fn push_key(steps: &mut Vec<Step>, code: i32, down: bool, delay: i32) {
    steps.push(Step {
        kind: StepKind::Key,
        key: code,
        down,
        delay,
        ..Step::default()
    });
}

fn button_flag(value: &Value) -> Result<i32, String> {
    let button = if value.get("button").is_some() {
        string(value, "button", 8)?
    } else {
        "left".to_string()
    };
    let flag = match button.as_str() {
        "left" => 1,
        "right" => 3,
        "middle" => 5,
        _ => return Err("INVALID_BUTTON".into()),
    };
    Ok(flag)
}

pub fn build_input_steps(action: &Value, geometry: &InputGeometry) -> Result<Vec<Step>, String> {
    let action_type = string(action, "type", 32)?;
    let mut steps: Vec<Step> = Vec::new();
    match action_type.as_str() {
        "mouse_down" | "mouse_up" => {
            fields(action, &["type", "x", "y", "button"])?;
            let flag = button_flag(action)?;
            push_point(&mut steps, action, geometry, 0, 0, 0)?;
            push_point(
                &mut steps,
                action,
                geometry,
                10,
                flag + i32::from(action_type == "mouse_up"),
                0,
            )?;
        }
        "key_down" | "key_up" => {
            fields(action, &["type", "key"])?;
            let code = key_code(&string(action, "key", 16)?)?;
            push_key(&mut steps, code, action_type == "key_down", 0);
        }
        "move" | "click" | "double_click" => {
            if action_type == "move" {
                fields(action, &["type", "x", "y", "modifiers"])?;
            } else {
                fields(action, &["type", "x", "y", "button", "modifiers"])?;
            }
            push_point(&mut steps, action, geometry, 0, 0, 0)?;
            if action_type != "move" {
                let flag = button_flag(action)?;
                push_point(&mut steps, action, geometry, 10, flag, 0)?;
                push_point(&mut steps, action, geometry, 40, flag + 1, 0)?;
                if action_type == "double_click" {
                    push_point(&mut steps, action, geometry, 110, flag, 0)?;
                    push_point(&mut steps, action, geometry, 140, flag + 1, 0)?;
                }
            }
        }
        "scroll" => {
            fields(
                action,
                &["type", "x", "y", "direction", "ticks", "modifiers"],
            )?;
            let direction = string(action, "direction", 8)?;
            if !matches!(direction.as_str(), "up" | "down" | "left" | "right") {
                return Err("INVALID_DIRECTION".into());
            }
            let ticks = number(action, "ticks", 1, 10, 1)?;
            push_point(&mut steps, action, geometry, 0, 0, 0)?;
            let horizontal = direction == "left" || direction == "right";
            let sign = if direction == "up" || direction == "right" {
                120
            } else {
                -120
            };
            push_point(
                &mut steps,
                action,
                geometry,
                10,
                if horizontal { 8 } else { 7 },
                sign * ticks,
            )?;
        }
        "drag" => {
            fields(
                action,
                &["type", "path", "duration_ms", "button", "modifiers"],
            )?;
            let flag = button_flag(action)?;
            let path = action.get("path").ok_or("INVALID_PATH")?;
            let path = match path.as_array() {
                Some(path) if (2..=128).contains(&path.len()) => path,
                _ => return Err("INVALID_PATH".into()),
            };
            let duration = number(action, "duration_ms", 100, 30000, 500)?;
            for point in path {
                fields(point, &["x", "y"])?;
            }
            push_point(&mut steps, &path[0], geometry, 0, 0, 0)?;
            push_point(&mut steps, &path[0], geometry, 10, flag, 0)?;
            for (index, point) in path.iter().enumerate().skip(1) {
                let delay =
                    10 + (index as i64 * i64::from(duration) / (path.len() as i64 - 1)) as i32;
                push_point(&mut steps, point, geometry, delay, 0, 0)?;
            }
            push_point(
                &mut steps,
                &path[path.len() - 1],
                geometry,
                duration + 30,
                flag + 1,
                0,
            )?;
        }
        "key_press" => {
            fields(action, &["type", "key", "modifiers", "duration_ms"])?;
            let code = key_code(&string(action, "key", 16)?)?;
            push_key(&mut steps, code, true, 0);
            push_key(
                &mut steps,
                code,
                false,
                number(action, "duration_ms", 10, 30000, 40)?,
            );
        }
        "hotkey" => {
            fields(action, &["type", "keys", "duration_ms"])?;
            let keys = action.get("keys").ok_or("INVALID_KEYS")?;
            let keys = match keys.as_array() {
                Some(keys) if (2..=6).contains(&keys.len()) => keys,
                _ => return Err("INVALID_KEYS".into()),
            };
            let mut seen = std::collections::BTreeSet::new();
            let mut codes = Vec::new();
            for item in keys {
                let name = item.as_str().ok_or("INVALID_KEY")?;
                let code = key_code(name)?;
                if !seen.insert(code) {
                    return Err("DUPLICATE_KEY".into());
                }
                codes.push(code);
            }
            let mut delay = 0;
            for code in &codes {
                push_key(&mut steps, *code, true, delay);
                delay += 15;
            }
            delay += number(action, "duration_ms", 10, 30000, 30)?;
            for code in codes.iter().rev() {
                push_key(&mut steps, *code, false, delay);
                delay += 15;
            }
        }
        "type_text" => {
            fields(action, &["type", "text"])?;
            steps.push(Step {
                kind: StepKind::Text,
                text: string(action, "text", 16384)?,
                ..Step::default()
            });
        }
        _ => return Err("UNSUPPORTED_ACTION".into()),
    }
    if action.get("modifiers").is_some() {
        let modifiers = action.get("modifiers").ok_or("INVALID_KEYS")?;
        let modifiers = match modifiers.as_array() {
            Some(modifiers) if modifiers.len() <= 4 => modifiers,
            _ => return Err("INVALID_KEYS".into()),
        };
        let mut seen = std::collections::BTreeSet::new();
        let mut prefix = Vec::new();
        for item in modifiers {
            let name = item.as_str().ok_or("INVALID_KEY")?;
            if !matches!(name, "CTRL" | "ALT" | "SHIFT" | "META") {
                return Err("INVALID_KEY".into());
            }
            let code = key_code(name)?;
            if !seen.insert(code)
                || (action_type == "key_press" && string(action, "key", 16)? == name)
            {
                return Err("DUPLICATE_KEY".into());
            }
            prefix.push(Step {
                kind: StepKind::Key,
                key: code,
                down: true,
                delay: prefix.len() as i32 * 15,
                ..Step::default()
            });
        }
        let offset = prefix.len() as i32 * 15;
        for step in steps.iter_mut() {
            step.delay += offset;
        }
        let mut merged = prefix.clone();
        merged.append(&mut steps);
        steps = merged;
        let mut delay = steps.last().map(|step| step.delay).unwrap_or(0) + 15;
        for step in prefix.iter().rev() {
            push_key(&mut steps, step.key, false, delay);
            delay += 15;
        }
    }
    Ok(steps)
}

pub fn build_input_sequence(
    action: &Value,
    geometry: &InputGeometry,
) -> Result<Vec<Vec<Step>>, String> {
    fields(action, &["type", "actions", "interval_ms"])?;
    let action_type = string(action, "type", 32)?;
    let actions = action.get("actions").ok_or("INVALID_SEQUENCE")?;
    let actions = match actions.as_array() {
        Some(actions) if (1..=8).contains(&actions.len()) => actions,
        _ => return Err("INVALID_SEQUENCE".into()),
    };
    if action_type != "sequence" {
        return Err("INVALID_SEQUENCE".into());
    }
    let interval = number(action, "interval_ms", 0, 500, 100)?;
    let mut duration = (actions.len() as i32 - 1) * interval;
    let mut text_bytes = 0usize;
    let mut result = Vec::new();
    for item in actions {
        let kind = string(item, "type", 32)?;
        if matches!(
            kind.as_str(),
            "sequence" | "key_down" | "key_up" | "mouse_down" | "mouse_up"
        ) {
            return Err("INVALID_SEQUENCE".into());
        }
        let steps = build_input_steps(item, geometry)?;
        duration += steps.last().map(|step| step.delay).unwrap_or(0);
        for step in &steps {
            text_bytes += step.text.len();
        }
        if duration > 8000 || text_bytes > 16384 {
            return Err("SEQUENCE_LIMIT".into());
        }
        result.push(steps);
    }
    Ok(result)
}

pub fn build_unlock_steps(secret: &str, macos: bool) -> Result<Vec<Step>, String> {
    if secret.is_empty()
        || secret.len() > 256
        || secret.contains('\0')
        || secret.contains(['\r', '\n', '\t'])
    {
        return Err("INVALID_CREDENTIAL".into());
    }
    let geometry = InputGeometry::default();
    let trigger = if macos { "META" } else { "CTRL" };
    let mut steps = build_input_steps(
        &json!({ "type": "hotkey", "keys": [trigger, "A"] }),
        &geometry,
    )?;
    let text = build_input_steps(&json!({ "type": "type_text", "text": secret }), &geometry)?;
    if let Some(first) = text.first() {
        let mut first = first.clone();
        first.delay = 150;
        steps.push(first);
        steps.extend(text.into_iter().skip(1));
    }
    let enter = build_input_steps(&json!({ "type": "key_press", "key": "ENTER" }), &geometry)?;
    for mut step in enter {
        step.delay += 350;
        steps.push(step);
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> InputGeometry {
        InputGeometry {
            width: 100,
            height: 50,
            source_width: 200,
            source_height: 100,
            region: ImageRegion {
                x: 10,
                y: 20,
                width: 50,
                height: 25,
            },
        }
    }

    #[test]
    fn coordinates_map_inside_the_region() {
        let steps = build_input_steps(&json!({"type":"move","x":0,"y":49}), &geometry()).unwrap();
        assert_eq!(steps.len(), 1);
        assert!((steps[0].x - 0.05125).abs() < 1e-6);
        assert!((steps[0].y - 0.4475).abs() < 1e-6);
        assert_eq!(
            build_input_steps(&json!({"type":"move","x":100,"y":0}), &geometry()).unwrap_err(),
            "INVALID_COORDINATE"
        );
    }

    #[test]
    fn unknown_fields_and_keys_are_rejected() {
        assert_eq!(
            build_input_steps(&json!({"type":"key_down","key":"A","extra":1}), &geometry())
                .unwrap_err(),
            "UNKNOWN_FIELD"
        );
        assert_eq!(
            build_input_steps(&json!({"type":"key_down","key":"NOPE"}), &geometry()).unwrap_err(),
            "INVALID_KEY"
        );
        assert_eq!(
            build_input_steps(
                &json!({"type":"hotkey","keys":["CTRL","CTRL"]}),
                &geometry()
            )
            .unwrap_err(),
            "DUPLICATE_KEY"
        );
    }

    #[test]
    fn sequences_reject_nested_actions() {
        let action = json!({"type":"sequence","actions":[{"type":"click","x":1,"y":1}]});
        assert_eq!(build_input_sequence(&action, &geometry()).unwrap().len(), 1);
        let nested = json!({"type":"sequence","actions":[{"type":"sequence"}]});
        assert_eq!(
            build_input_sequence(&nested, &geometry()).unwrap_err(),
            "INVALID_SEQUENCE"
        );
    }

    #[test]
    fn unlock_types_the_secret_then_enter() {
        let steps = build_unlock_steps("secret", true).unwrap();
        assert_eq!(steps[0].key, 91);
        assert_eq!(steps[1].key, i32::from(b'A'));
        assert!(steps
            .iter()
            .any(|step| step.kind == StepKind::Text && step.text == "secret"));
        assert_eq!(steps.last().unwrap().key, 13);
        assert_eq!(
            build_unlock_steps("bad\npass", false).unwrap_err(),
            "INVALID_CREDENTIAL"
        );
    }
}
