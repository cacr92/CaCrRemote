//! Display stream identifiers, from `display_stream_id.h`.
//!
//! MiniRTC stream identifiers are wire-facing logical identifiers. They stay
//! independent from platform display handles and user-visible names, both of
//! which may change or contain duplicate/Unicode text.

/// The registered stream id for a zero-based display index (`"Display1"`, ...).
pub fn make_display_stream_id(display_index: usize) -> String {
    format!("Display{}", display_index + 1)
}

/// True when `stream_id` names a display in `0..display_count`.
pub fn is_registered_display_stream_id(stream_id: &str, display_count: usize) -> bool {
    if stream_id.is_empty() {
        return false;
    }
    (0..display_count).any(|index| stream_id == make_display_stream_id(index))
}

/// Resolves a backend-reported identifier to a stream registered with MiniRTC.
///
/// Backends should report [`make_display_stream_id`]; the fallbacks keep older
/// capture plugins and hotplug transitions safe.
pub fn resolve_display_stream_id(
    reported_id: Option<&str>,
    display_count: usize,
    preferred_index: i32,
    previous_id: &str,
) -> String {
    let candidate = reported_id.unwrap_or("");
    if is_registered_display_stream_id(candidate, display_count) {
        return candidate.to_string();
    }
    if preferred_index >= 0 && (preferred_index as usize) < display_count {
        return make_display_stream_id(preferred_index as usize);
    }
    if is_registered_display_stream_id(previous_id, display_count) {
        return previous_id.to_string();
    }
    if display_count == 1 {
        return make_display_stream_id(0);
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_one_based() {
        assert_eq!(make_display_stream_id(0), "Display1");
        assert_eq!(make_display_stream_id(2), "Display3");
    }

    #[test]
    fn registration_and_fallback() {
        assert!(is_registered_display_stream_id("Display2", 2));
        assert!(!is_registered_display_stream_id("Display3", 2));
        assert!(!is_registered_display_stream_id("", 2));
        assert_eq!(resolve_display_stream_id(None, 1, -1, ""), "Display1");
        assert_eq!(
            resolve_display_stream_id(Some("invalid"), 3, 1, ""),
            "Display2"
        );
        assert_eq!(
            resolve_display_stream_id(Some("Display2"), 3, 0, ""),
            "Display2"
        );
        assert_eq!(
            resolve_display_stream_id(Some("bad"), 3, -1, "Display3"),
            "Display3"
        );
        assert_eq!(resolve_display_stream_id(Some("bad"), 3, -1, "bad"), "");
    }
}
