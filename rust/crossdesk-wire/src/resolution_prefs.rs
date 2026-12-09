//! Resolution-preference JSON, from `display_resolution_preferences.h`.
//!
//! `parse_display_resolution_preferences` is the JSON-free boundary for native
//! bridges; the `*_json` helpers round-trip `serde_json::Value` for callers that
//! already hold a document.

use serde_json::{json, Value};

use crate::display_resolution::{
    valid_display_resolution_preference, DisplayResolution, DisplayResolutionPreference,
    MAX_RESOLUTION_DISPLAYS,
};

fn read_resolution(value: &Value) -> Option<DisplayResolution> {
    let width = value.get("width")?.as_i64()?;
    let height = value.get("height")?.as_i64()?;
    if !(1..=32768).contains(&width) || !(1..=32768).contains(&height) {
        return None;
    }
    Some(DisplayResolution {
        width: width as i32,
        height: height as i32,
    })
}

fn read_display_pixel_size(value: &Value) -> Result<Option<DisplayResolution>, ()> {
    match value.get("pixel_size") {
        None => Ok(None),
        Some(pixels) => read_resolution(pixels).map(Some).ok_or(()),
    }
}

/// Serializes one preference.
pub fn display_resolution_preference_json(preference: &DisplayResolutionPreference) -> Value {
    let mut value = json!({
        "display_key": preference.display_key,
        "width": preference.resolution.width,
        "height": preference.resolution.height,
    });
    if let Some(pixels) = preference.pixel_size {
        value["pixel_size"] = json!({ "width": pixels.width, "height": pixels.height });
    }
    value
}

/// Serializes a list of preferences.
pub fn display_resolution_preferences_json(preferences: &[DisplayResolutionPreference]) -> Value {
    Value::Array(
        preferences
            .iter()
            .map(display_resolution_preference_json)
            .collect(),
    )
}

/// Parses a JSON array of preferences. Rejects non-arrays, too many entries,
/// duplicate keys, and invalid entries.
pub fn read_display_resolution_preferences(
    values: &Value,
) -> Option<Vec<DisplayResolutionPreference>> {
    let array = values.as_array()?;
    if array.len() > MAX_RESOLUTION_DISPLAYS {
        return None;
    }
    let mut parsed: Vec<DisplayResolutionPreference> = Vec::with_capacity(array.len());
    for value in array {
        let display_key = value.get("display_key")?.as_str()?.to_string();
        let preference = DisplayResolutionPreference {
            display_key,
            resolution: read_resolution(value)?,
            pixel_size: read_display_pixel_size(value).ok()?,
        };
        if !valid_display_resolution_preference(&preference)
            || parsed
                .iter()
                .any(|existing| existing.display_key == preference.display_key)
        {
            return None;
        }
        parsed.push(preference);
    }
    Some(parsed)
}

/// Parses preferences from JSON text (max 65536 bytes).
pub fn parse_display_resolution_preferences(
    text: &str,
) -> Option<Vec<DisplayResolutionPreference>> {
    if text.len() > 65536 {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    read_display_resolution_preferences(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(width: i32, height: i32) -> DisplayResolution {
        DisplayResolution { width, height }
    }

    #[test]
    fn round_trip() {
        let preferences = vec![
            DisplayResolutionPreference {
                display_key: "built-in".into(),
                resolution: res(2560, 1600),
                pixel_size: Some(res(5120, 3200)),
            },
            DisplayResolutionPreference {
                display_key: "external".into(),
                resolution: res(1920, 1080),
                pixel_size: None,
            },
        ];
        let json = display_resolution_preferences_json(&preferences);
        assert_eq!(
            read_display_resolution_preferences(&json),
            Some(preferences)
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(read_display_resolution_preferences(&json!({})).is_none());
        assert!(read_display_resolution_preferences(&json!([])).is_some());
        // width 0 invalid
        assert!(read_display_resolution_preferences(&json!([
            {"display_key": "a", "width": 0, "height": 100}
        ]))
        .is_none());
        // duplicate key
        assert!(read_display_resolution_preferences(&json!([
            {"display_key": "a", "width": 100, "height": 100},
            {"display_key": "a", "width": 200, "height": 200}
        ]))
        .is_none());
        // bad pixel size
        assert!(read_display_resolution_preferences(&json!([
            {"display_key": "a", "width": 100, "height": 100,
             "pixel_size": {"width": 0, "height": 100}}
        ]))
        .is_none());
        // empty key
        assert!(read_display_resolution_preferences(&json!([
            {"display_key": "", "width": 100, "height": 100}
        ]))
        .is_none());
    }

    #[test]
    fn text_parse_and_size_limit() {
        assert_eq!(
            parse_display_resolution_preferences(
                r#"[{"display_key":"k","width":1920,"height":1080}]"#
            )
            .map(|v| v.len()),
            Some(1)
        );
        assert!(parse_display_resolution_preferences("not json").is_none());
        assert!(parse_display_resolution_preferences(&"x".repeat(65537)).is_none());
    }
}
