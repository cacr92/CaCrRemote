//! Display resolution negotiation types, from `display_resolution.h`.

/// Maximum number of displays a peer may report.
pub const MAX_RESOLUTION_DISPLAYS: usize = 32;
/// Maximum number of modes a single display may report.
pub const MAX_DISPLAY_RESOLUTION_MODES: usize = 256;

/// A width/height pair in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayResolution {
    pub width: i32,
    pub height: i32,
}

/// A resolution is valid when both edges are positive and at most 32768.
pub fn valid_display_resolution(mode: &DisplayResolution) -> bool {
    mode.width > 0 && mode.height > 0 && mode.width <= 32768 && mode.height <= 32768
}

/// Persisted preference: the native identity, never the display's session position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayResolutionPreference {
    pub display_key: String,
    pub resolution: DisplayResolution,
    pub pixel_size: Option<DisplayResolution>,
}

/// One display's current resolution and the modes it supports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayResolutionInfo {
    pub display_id: i32,
    /// Opaque native identity: reject requests for a replaced/hot-unplugged screen.
    pub display_key: String,
    pub current: DisplayResolution,
    pub modes: Vec<DisplayResolution>,
    pub pixel_size: Option<DisplayResolution>,
}

impl DisplayResolutionInfo {
    /// The preference describing this display's current state.
    pub fn current_preference(&self) -> DisplayResolutionPreference {
        DisplayResolutionPreference {
            display_key: self.display_key.clone(),
            resolution: self.current,
            pixel_size: self.pixel_size,
        }
    }
}

/// A requested resolution change, or its status reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayResolutionChange {
    pub display_id: i32,
    pub display_key: String,
    pub resolution: DisplayResolution,
    pub request_id: u32,
    pub accepted: bool,
}

/// Validates a persisted preference: non-empty bounded key, valid resolutions.
pub fn valid_display_resolution_preference(preference: &DisplayResolutionPreference) -> bool {
    !preference.display_key.is_empty()
        && preference.display_key.len() <= 1024
        && !preference.display_key.contains('\0')
        && valid_display_resolution(&preference.resolution)
        && preference
            .pixel_size
            .as_ref()
            .map(valid_display_resolution)
            .unwrap_or(true)
}

/// True when `change` targets this display (same id and key) and its mode list.
pub fn supports_display_resolution(
    display: &DisplayResolutionInfo,
    change: &DisplayResolutionChange,
) -> bool {
    display.display_id == change.display_id
        && display.display_key == change.display_key
        && display.modes.contains(&change.resolution)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(w: i32, h: i32) -> DisplayResolution {
        DisplayResolution {
            width: w,
            height: h,
        }
    }

    #[test]
    fn validity_bounds() {
        assert!(!valid_display_resolution(&res(0, 100)));
        assert!(!valid_display_resolution(&res(100, 0)));
        assert!(!valid_display_resolution(&res(-1, 100)));
        assert!(valid_display_resolution(&res(1, 1)));
        assert!(valid_display_resolution(&res(32768, 32768)));
        assert!(!valid_display_resolution(&res(32769, 100)));
    }

    #[test]
    fn preference_validation() {
        let mut pref = DisplayResolutionPreference {
            display_key: "key".into(),
            resolution: res(1920, 1080),
            pixel_size: None,
        };
        assert!(valid_display_resolution_preference(&pref));
        pref.pixel_size = Some(res(3840, 2160));
        assert!(valid_display_resolution_preference(&pref));
        pref.pixel_size = Some(res(0, 0));
        assert!(!valid_display_resolution_preference(&pref));
        pref.pixel_size = None;
        pref.display_key = String::new();
        assert!(!valid_display_resolution_preference(&pref));
        pref.display_key = "x".repeat(1025);
        assert!(!valid_display_resolution_preference(&pref));
        pref.display_key = "a\0b".into();
        assert!(!valid_display_resolution_preference(&pref));
    }

    #[test]
    fn supports_matches_id_key_and_modes() {
        let display = DisplayResolutionInfo {
            display_id: 1,
            display_key: "d1".into(),
            current: res(1920, 1080),
            modes: vec![res(1280, 720), res(1920, 1080)],
            pixel_size: None,
        };
        let ok = DisplayResolutionChange {
            display_id: 1,
            display_key: "d1".into(),
            resolution: res(1280, 720),
            request_id: 1,
            accepted: false,
        };
        assert!(supports_display_resolution(&display, &ok));
        let mut wrong_mode = ok.clone();
        wrong_mode.resolution = res(800, 600);
        assert!(!supports_display_resolution(&display, &wrong_mode));
        let mut wrong_key = ok.clone();
        wrong_key.display_key = "d2".into();
        assert!(!supports_display_resolution(&display, &wrong_key));
    }
}
