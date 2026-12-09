//! Cursor semantics: shapes, render-mode policy, and the bounded image cache.
//! From `remote_cursor_shape.h`, `remote_cursor_presentation.h`,
//! `remote_cursor_bitmap.h` and the cursor parts of `remote_action.h`.

/// Semantic cursor shape carried on the wire (aligned with Slint's MouseCursor).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum RemoteCursorShape {
    #[default]
    Default = 0,
    None = 1,
    Help = 2,
    Pointer = 3,
    Progress = 4,
    Wait = 5,
    Crosshair = 6,
    Text = 7,
    Alias = 8,
    Copy = 9,
    Move = 10,
    NoDrop = 11,
    NotAllowed = 12,
    Grab = 13,
    Grabbing = 14,
    ColResize = 15,
    RowResize = 16,
    NResize = 17,
    EResize = 18,
    SResize = 19,
    WResize = 20,
    NeResize = 21,
    NwResize = 22,
    SeResize = 23,
    SwResize = 24,
    EwResize = 25,
    NsResize = 26,
    NeswResize = 27,
    NwseResize = 28,
}

impl RemoteCursorShape {
    /// Decodes a wire value; `None` when out of range.
    pub fn from_wire(value: i32) -> Option<Self> {
        use RemoteCursorShape::*;
        Some(match value {
            0 => Default,
            1 => None,
            2 => Help,
            3 => Pointer,
            4 => Progress,
            5 => Wait,
            6 => Crosshair,
            7 => Text,
            8 => Alias,
            9 => Copy,
            10 => Move,
            11 => NoDrop,
            12 => NotAllowed,
            13 => Grab,
            14 => Grabbing,
            15 => ColResize,
            16 => RowResize,
            17 => NResize,
            18 => EResize,
            19 => SResize,
            20 => WResize,
            21 => NeResize,
            22 => NwResize,
            23 => SeResize,
            24 => SwResize,
            25 => EwResize,
            26 => NsResize,
            27 => NeswResize,
            28 => NwseResize,
            _ => return Option::None,
        })
    }

    /// The wire value.
    pub fn wire(self) -> i32 {
        self as i32
    }
}

/// Presentation metadata: how the host's cursor is rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CursorRenderMode {
    #[default]
    Legacy = 0,
    Separate = 1,
    Embedded = 2,
    Hidden = 3,
    Unknown = 4,
}

impl CursorRenderMode {
    /// Decodes a wire value, falling back to `Legacy` for unknown extensions.
    pub fn from_wire(value: i32) -> Self {
        match value {
            0 => Self::Legacy,
            1 => Self::Separate,
            2 => Self::Embedded,
            3 => Self::Hidden,
            4 => Self::Unknown,
            _ => Self::Legacy,
        }
    }
}

/// Why the host's cursor is hidden.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CursorHiddenReason {
    #[default]
    Unspecified = 0,
    SystemHidden = 1,
    SystemSuppressed = 2,
    NoPointingDevice = 3,
    SamplingFailed = 4,
    SecureDesktopPending = 5,
}

impl CursorHiddenReason {
    /// Decodes a wire value, falling back to `Unspecified`.
    pub fn from_wire(value: i32) -> Self {
        match value {
            0 => Self::Unspecified,
            1 => Self::SystemHidden,
            2 => Self::SystemSuppressed,
            3 => Self::NoPointingDevice,
            4 => Self::SamplingFailed,
            5 => Self::SecureDesktopPending,
            _ => Self::Unspecified,
        }
    }
}

/// Host operating system, as advertised in host information.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostPlatform {
    #[default]
    Unknown,
    Windows,
    MacOS,
    Linux,
    IOS,
    Android,
    HarmonyOS,
}

impl HostPlatform {
    /// The canonical wire string.
    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::MacOS => "macos",
            Self::Linux => "linux",
            Self::IOS => "ios",
            Self::Android => "android",
            Self::HarmonyOS => "harmonyos",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a wire string; unrecognized values are `Unknown`.
    pub fn parse(value: &str) -> Self {
        match value {
            "windows" => Self::Windows,
            "macos" => Self::MacOS,
            "linux" => Self::Linux,
            "ios" => Self::IOS,
            "android" => Self::Android,
            "harmonyos" => Self::HarmonyOS,
            _ => Self::Unknown,
        }
    }
}

/// One cursor-state message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorState {
    pub seq: u32,
    pub visible: bool,
    pub shape: RemoteCursorShape,
    pub position_valid: bool,
    pub x: f32,
    pub y: f32,
    pub visual_offset_x: f32,
    pub visual_offset_y: f32,
    pub display_id: i32,
    pub position_update: bool,
    pub render_mode: CursorRenderMode,
    pub hidden_reason: CursorHiddenReason,
    pub image_id: u64,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            seq: 0,
            visible: false,
            shape: RemoteCursorShape::Default,
            position_valid: false,
            x: 0.5,
            y: 0.5,
            visual_offset_x: 0.0,
            visual_offset_y: 0.0,
            display_id: -1,
            position_update: true,
            render_mode: CursorRenderMode::Legacy,
            hidden_reason: CursorHiddenReason::Unspecified,
            image_id: 0,
        }
    }
}

/// A decoded cursor bitmap ready to present.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedCursorImage {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub scale_factor: f32,
    /// Top-down, straight RGBA8888.
    pub rgba: Vec<u8>,
}

/// Cache admission order follows cursor-image messages so both peers evict the
/// same entry without coupling bitmap delivery to cursor-state timing.
#[derive(Clone, Debug, Default)]
pub struct CursorImageCache<V> {
    entries: std::collections::VecDeque<(u64, V)>,
}

impl<V> CursorImageCache<V> {
    const CAPACITY: usize = 64;

    /// Looks up an entry without promoting it.
    pub fn find(&self, id: u64) -> Option<&V> {
        self.entries
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, v)| v)
    }

    /// Promotes an entry to the front; false when absent.
    pub fn touch(&mut self, id: u64) -> bool {
        if let Some(index) = self.entries.iter().position(|(key, _)| *key == id) {
            let entry = self.entries.remove(index).expect("index from position");
            self.entries.push_front(entry);
            true
        } else {
            false
        }
    }

    /// Inserts or replaces an entry, evicting the oldest past 64.
    pub fn insert(&mut self, id: u64, value: V) {
        if self.touch(id) {
            self.entries.front_mut().expect("just touched").1 = value;
            return;
        }
        self.entries.push_front((id, value));
        if self.entries.len() > Self::CAPACITY {
            self.entries.pop_back();
        }
    }

    /// Empties the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Local cursor presentation policy, from `CursorPresentation`.
///
/// All times are monotonic milliseconds. The owning session guards this with a
/// cursor mutex against the transport and UI threads.
#[derive(Clone, Debug)]
pub struct CursorPresentation {
    sample_unavailable: bool,
    hidden_reason: CursorHiddenReason,
    mac_locator_allowed: bool,
    fallback_engaged: bool,
    stale_at: Option<u64>,
    last_input: Option<u64>,
    held_shape: RemoteCursorShape,
    last_visible_shape: RemoteCursorShape,
}

impl Default for CursorPresentation {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorPresentation {
    /// Three 500ms heartbeats.
    pub const STATE_TIMEOUT_MS: u64 = 1500;
    /// Input considered "recent" for this long.
    pub const INPUT_ACTIVITY_MS: u64 = 1500;

    /// Builds a fresh policy.
    pub fn new() -> Self {
        Self {
            sample_unavailable: false,
            hidden_reason: CursorHiddenReason::Unspecified,
            mac_locator_allowed: true,
            fallback_engaged: false,
            stale_at: None,
            last_input: None,
            held_shape: RemoteCursorShape::Default,
            last_visible_shape: RemoteCursorShape::Default,
        }
    }

    /// Records a host cursor-state sample.
    pub fn observe(&mut self, state: &CursorState, now: u64) {
        if state.render_mode == CursorRenderMode::Unknown {
            // Repeated unavailable samples must not extend the recovery deadline.
            if !self.sample_unavailable {
                self.stale_at = Some(now + Self::STATE_TIMEOUT_MS);
            }
            self.sample_unavailable = true;
            return;
        }
        self.sample_unavailable = false;
        self.stale_at = Some(now + Self::STATE_TIMEOUT_MS);
        let separate = state.render_mode == CursorRenderMode::Separate
            || (state.render_mode == CursorRenderMode::Legacy && state.visible);
        self.hidden_reason = if state.render_mode == CursorRenderMode::Hidden {
            state.hidden_reason
        } else {
            CursorHiddenReason::Unspecified
        };
        if separate {
            self.mac_locator_allowed = state.shape != RemoteCursorShape::None;
        } else if self.hidden_reason != CursorHiddenReason::SystemHidden {
            // Embedded cursors and other hiding policies end the separate-cursor
            // history. A later system_hidden sample must not revive that overlay.
            self.mac_locator_allowed = false;
        }
        self.held_shape = if separate {
            state.shape
        } else {
            RemoteCursorShape::None
        };
        if self.held_shape != RemoteCursorShape::None {
            self.last_visible_shape = self.held_shape;
        }
        if self.hidden_reason != CursorHiddenReason::NoPointingDevice {
            self.fallback_engaged = false;
        }
    }

    /// True when the cursor must be suppressed: embedded in video, or resolved to none.
    pub fn suppress_cursor(state: &CursorState, resolved_shape: RemoteCursorShape) -> bool {
        state.render_mode == CursorRenderMode::Embedded || resolved_shape == RemoteCursorShape::None
    }

    /// Records local input activity at `now`.
    pub fn note_input(&mut self, now: u64) {
        self.last_input = Some(now);
    }

    /// Chooses the cursor shape to draw locally.
    pub fn resolve(&mut self, now: u64, remote_platform: HostPlatform) -> RemoteCursorShape {
        let Some(stale_at) = self.stale_at else {
            return RemoteCursorShape::Default;
        };

        // macOS can keep its system cursor hidden after typing even while remote
        // mouse events move it. Keep a previously separate desktop locator across
        // those heartbeats; the video has no pointer to fall back to.
        if remote_platform == HostPlatform::MacOS
            && self.hidden_reason == CursorHiddenReason::SystemHidden
            && self.mac_locator_allowed
        {
            return self.last_visible_shape;
        }

        // C++ compares unsigned `now - last`; a backwards clock is not "recent".
        let recent_input = matches!(self.last_input, Some(last) if now.wrapping_sub(last) < Self::INPUT_ACTIVITY_MS);
        // Windows may keep the cursor suppressed after touch or pen input even
        // while a remote mouse is moving. Give that controller a local pointer.
        if remote_platform == HostPlatform::Windows
            && recent_input
            && !self.sample_unavailable
            && self.hidden_reason == CursorHiddenReason::SystemSuppressed
        {
            return RemoteCursorShape::Default;
        }
        let can_recover = now >= stale_at
            || (!self.sample_unavailable
                && self.hidden_reason == CursorHiddenReason::NoPointingDevice);
        if can_recover && recent_input {
            self.fallback_engaged = true;
        }
        // Once needed, retain the locator while idle until a good
        // non-compatibility sample arrives. Otherwise it would blink off
        // whenever input pauses.
        if self.fallback_engaged {
            self.last_visible_shape
        } else {
            self.held_shape
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn separate_state(shape: RemoteCursorShape) -> CursorState {
        CursorState {
            render_mode: CursorRenderMode::Separate,
            visible: true,
            shape,
            ..CursorState::default()
        }
    }

    #[test]
    fn shape_wire_values_are_stable() {
        assert_eq!(RemoteCursorShape::Default.wire(), 0);
        assert_eq!(RemoteCursorShape::Pointer.wire(), 3);
        assert_eq!(RemoteCursorShape::NwseResize.wire(), 28);
        assert_eq!(
            RemoteCursorShape::from_wire(28),
            Some(RemoteCursorShape::NwseResize)
        );
        assert_eq!(RemoteCursorShape::from_wire(29), None);
    }

    #[test]
    fn render_mode_and_reason_fallbacks() {
        assert_eq!(CursorRenderMode::from_wire(9), CursorRenderMode::Legacy);
        assert_eq!(
            CursorHiddenReason::from_wire(9),
            CursorHiddenReason::Unspecified
        );
        assert_eq!(CursorRenderMode::from_wire(4), CursorRenderMode::Unknown);
    }

    #[test]
    fn platform_names_round_trip() {
        for p in [
            "windows",
            "macos",
            "linux",
            "ios",
            "android",
            "harmonyos",
            "unknown",
        ] {
            assert_eq!(HostPlatform::parse(p).name(), p);
        }
        assert_eq!(HostPlatform::parse("future-os"), HostPlatform::Unknown);
    }

    #[test]
    fn resolve_without_samples_is_default() {
        let mut p = CursorPresentation::new();
        assert_eq!(
            p.resolve(0, HostPlatform::Linux),
            RemoteCursorShape::Default
        );
    }

    #[test]
    fn held_shape_after_separate_sample() {
        let mut p = CursorPresentation::new();
        p.observe(&separate_state(RemoteCursorShape::Text), 100);
        assert_eq!(p.resolve(200, HostPlatform::Linux), RemoteCursorShape::Text);
    }

    #[test]
    fn mac_system_hidden_keeps_locator() {
        let mut p = CursorPresentation::new();
        p.observe(&separate_state(RemoteCursorShape::Grab), 100);
        let hidden = CursorState {
            render_mode: CursorRenderMode::Hidden,
            hidden_reason: CursorHiddenReason::SystemHidden,
            ..CursorState::default()
        };
        p.observe(&hidden, 200);
        assert_eq!(p.resolve(300, HostPlatform::MacOS), RemoteCursorShape::Grab);
    }

    #[test]
    fn suppress_rules() {
        let embedded = CursorState {
            render_mode: CursorRenderMode::Embedded,
            ..CursorState::default()
        };
        assert!(CursorPresentation::suppress_cursor(
            &embedded,
            RemoteCursorShape::Default
        ));
        assert!(CursorPresentation::suppress_cursor(
            &CursorState::default(),
            RemoteCursorShape::None
        ));
        assert!(!CursorPresentation::suppress_cursor(
            &CursorState::default(),
            RemoteCursorShape::Pointer
        ));
    }

    #[test]
    fn cache_lru_eviction_and_touch() {
        let mut cache = CursorImageCache::default();
        for id in 0..64u64 {
            cache.insert(id, id as u8);
        }
        assert_eq!(cache.len(), 64);
        assert_eq!(cache.find(0), Some(&0));
        assert!(cache.touch(0));
        // Insert a new entry; the oldest untouched (id 1) is evicted.
        cache.insert(100, 100);
        assert_eq!(cache.len(), 64);
        assert_eq!(cache.find(1), None);
        assert_eq!(cache.find(0), Some(&0));
        assert_eq!(cache.find(100), Some(&100));
        // Replacing an existing id keeps size.
        cache.insert(100, 101);
        assert_eq!(cache.find(100), Some(&101));
        assert_eq!(cache.len(), 64);
        cache.clear();
        assert!(cache.is_empty());
    }
}
