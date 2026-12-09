//! Control-message JSON, from `remote_action.h` / `remote_action.cpp`.
//!
//! Every control message on the wire is a JSON object tagged by `type`. This
//! module reproduces the C++ encoder and decoder byte for byte: the same
//! validations, the same defaults, the same omission rules. Keys are emitted in
//! sorted order by `serde_json`'s `BTreeMap`, matching `nlohmann::json`.

use serde_json::{json, Map, Value};

use crate::constants::{is_video_frame_rate, VIDEO_FRAME_RATES};
use crate::cursor::{
    CursorHiddenReason, CursorRenderMode, CursorState, HostPlatform, RemoteCursorShape,
};
use crate::display_resolution::{
    valid_display_resolution, DisplayResolution, DisplayResolutionChange, DisplayResolutionInfo,
    DisplayResolutionPreference, MAX_DISPLAY_RESOLUTION_MODES, MAX_RESOLUTION_DISPLAYS,
};
use crate::resolution_prefs::{
    display_resolution_preference_json, display_resolution_preferences_json,
    read_display_resolution_preferences,
};

/// Largest relative displacement accepted from one packet, in host pixels.
pub const MAX_RELATIVE_MOUSE_DELTA: f32 = 10000.0;
/// Maximum simultaneous touch contacts.
pub const MAX_TOUCH_CONTACTS: usize = 10;
/// Maximum keys in a keyboard-state message.
pub const MAX_KEYBOARD_STATE_KEYS: usize = 32;
/// Maximum cursor bitmap edge.
pub const MAX_CURSOR_IMAGE_EDGE: u32 = 256;
/// Maximum base64 cursor bitmap payload.
pub const MAX_CURSOR_IMAGE_BASE64: usize = 64 * 1024;
/// Maximum committed text input in bytes.
pub const MAX_TEXT_INPUT_BYTES: usize = 16 * 1024;

/// Wire control-message type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ControlType {
    Invalid = -1,
    Mouse = 0,
    Keyboard = 1,
    AudioCapture = 2,
    HostInformation = 3,
    DisplayId = 4,
    ServiceStatus = 5,
    ServiceCommand = 6,
    KeyboardState = 7,
    CursorState = 8,
    PrivacyCommand = 9,
    PrivacyStatus = 10,
    VideoSettings = 11,
    VideoSettingsStatus = 12,
    TextInput = 13,
    VideoCodecStatus = 14,
    DisplayResolution = 15,
    DisplayResolutionStatus = 16,
    TouchFrame = 17,
    MicrophoneRequest = 18,
    MicrophoneStatus = 19,
    CursorImage = 20,
    DisplayWindows = 21,
}

impl ControlType {
    fn from_wire(value: i32) -> Option<Self> {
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

    fn wire(self) -> i32 {
        self as i32
    }
}

/// Microphone control state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum MicrophoneState {
    #[default]
    Off = 0,
    Ready = 1,
    Busy = 2,
    Unavailable = 3,
}

impl MicrophoneState {
    fn from_wire(value: i32) -> Option<Self> {
        Some(match value {
            0 => Self::Off,
            1 => Self::Ready,
            2 => Self::Busy,
            3 => Self::Unavailable,
            _ => return None,
        })
    }
}

/// Microphone request/status payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicrophoneControl {
    pub request_id: u32,
    pub state: MicrophoneState,
}

/// Mouse event kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum MouseFlag {
    #[default]
    Move = 0,
    LeftDown = 1,
    LeftUp = 2,
    RightDown = 3,
    RightUp = 4,
    MiddleDown = 5,
    MiddleUp = 6,
    WheelVertical = 7,
    WheelHorizontal = 8,
}

impl MouseFlag {
    fn from_wire(value: i32) -> Option<Self> {
        Some(match value {
            0 => Self::Move,
            1 => Self::LeftDown,
            2 => Self::LeftUp,
            3 => Self::RightDown,
            4 => Self::RightUp,
            5 => Self::MiddleDown,
            6 => Self::MiddleUp,
            7 => Self::WheelVertical,
            8 => Self::WheelHorizontal,
            _ => return None,
        })
    }
}

/// Key event kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum KeyFlag {
    #[default]
    KeyDown = 0,
    KeyUp = 1,
}

/// Service command flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum ServiceCommandFlag {
    #[default]
    SendSas = 0,
    LockWorkstation = 1,
}

/// Touch phase; `Stationary` appears only in reconstructed host frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum TouchPhase {
    #[default]
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
    Stationary = 4,
}

impl TouchPhase {
    fn from_wire(value: i32) -> Option<Self> {
        Some(match value {
            0 => Self::Down,
            1 => Self::Move,
            2 => Self::Up,
            3 => Self::Cancel,
            4 => Self::Stationary,
            _ => return None,
        })
    }
}

/// Pen barrel-button flag.
pub const PEN_BARREL: i32 = 1;
/// Pen eraser flag.
pub const PEN_ERASER: i32 = 2;

/// One pen sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PenSample {
    /// Normalized to [0, 1].
    pub pressure: f32,
    /// Degrees from perpendicular, in display coordinates.
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub flags: i32,
}

/// One changed touch contact.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TouchContact {
    pub id: i32,
    pub phase: TouchPhase,
    /// Normalized within the selected display.
    pub x: f32,
    pub y: f32,
    pub pen: Option<PenSample>,
}

/// A mouse event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mouse {
    pub x: f32,
    pub y: f32,
    pub s: i32,
    pub flag: MouseFlag,
    /// Position-free packet: the host must not warp the pointer to (x, y).
    pub relative: bool,
    /// Displacement in host display pixels, read when `relative && flag == Move`.
    pub dx: f32,
    pub dy: f32,
    /// Signed 1/120-notch units for precise scrolling. Zero uses legacy steps.
    pub wheel_delta: i32,
}

impl Default for Mouse {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            s: 0,
            flag: MouseFlag::Move,
            relative: false,
            dx: 0.0,
            dy: 0.0,
            wheel_delta: 0,
        }
    }
}

/// A key event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Key {
    pub key_value: u64,
    pub scan_code: u32,
    pub extended: bool,
    pub flag: KeyFlag,
}

/// One pressed key in a keyboard-state message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardStateKey {
    pub key_value: u64,
    pub scan_code: u32,
    pub extended: bool,
}

/// A full keyboard-state snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyboardState {
    pub seq: u32,
    pub pressed_keys: Vec<KeyboardStateKey>,
}

/// Service availability and interactive stage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    pub available: bool,
    pub interactive_stage: String,
}

/// Service command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServiceCommand {
    pub flag: ServiceCommandFlag,
}

/// Privacy-screen state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum PrivacyState {
    #[default]
    Unsupported = 0,
    Off = 1,
    Starting = 2,
    On = 3,
    Stopping = 4,
    Failed = 5,
}

/// Privacy command flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum PrivacyCommandFlag {
    #[default]
    Query = 0,
    Enable = 1,
    Disable = 2,
    Lock = 3,
}

/// Privacy command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivacyCommand {
    pub flag: PrivacyCommandFlag,
    pub block_local_input: bool,
}

/// Privacy status report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyStatus {
    pub state: PrivacyState,
    pub supported: bool,
    pub input_block_supported: bool,
    pub overlay_active: bool,
    pub input_blocked: bool,
    pub remote_paused: bool,
    pub revision: u32,
    pub reason: String,
    /// Monotonic event counter retained across status heartbeats and recovery.
    pub local_unlock_revision: u32,
}

/// Video settings request/status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoSettings {
    /// 0 low, 1 medium, 2 high.
    pub quality: i32,
    /// One of [`VIDEO_FRAME_RATES`].
    pub frame_rate: i32,
    /// 0 frame rate, 1 quality, 2 balanced.
    pub preference: i32,
    pub request_id: u32,
    /// Only meaningful in `video_settings_status`.
    pub accepted: bool,
}

/// True when the video settings are in range.
pub fn valid_video_settings(settings: &VideoSettings) -> bool {
    (0..=2).contains(&settings.quality)
        && is_video_frame_rate(i64::from(settings.frame_rate))
        && (0..=2).contains(&settings.preference)
}

/// Encoder name and optional HEVC timeout stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoCodecStatus {
    pub encoder: String,
    pub hevc_timeout_stream: String,
}

/// A base64-encoded PNG cursor bitmap.
#[derive(Clone, Debug, PartialEq)]
pub struct CursorImage {
    pub image_id: u64,
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub scale_factor: f32,
    /// Base64-encoded PNG.
    pub data: String,
}

impl Default for CursorImage {
    fn default() -> Self {
        Self {
            image_id: 0,
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            scale_factor: 1.0,
            data: String::new(),
        }
    }
}

/// One display advertised in host information; bounds are virtual-desktop pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostDisplay {
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Host information advertised on every new connection.
#[derive(Clone, Debug, PartialEq)]
pub struct HostInfo {
    pub host_name: String,
    pub app_version: String,
    pub platform: HostPlatform,
    pub displays: Vec<HostDisplay>,
    pub supports_privacy_screen: bool,
    pub supports_video_settings: bool,
    pub supports_microphone: bool,
    pub supports_high_frame_rate: bool,
    pub supports_video_codec_status: bool,
    pub supports_text_input: bool,
    pub supports_relative_mouse: bool,
    pub supports_precise_wheel: bool,
    pub supports_display_windows: bool,
    pub supports_display_input: bool,
    pub supports_separate_display_cursor: bool,
    /// The host explicitly advertised support or lack of it.
    pub display_windows_reported: bool,
    pub supports_native_touch: bool,
    pub supports_native_pen: bool,
    /// True only when the active mouse controller uses the Wayland portal.
    pub uses_wayland_pointer: bool,
    pub supports_deskhub_preview: bool,
    pub supports_deskhub_resolution: bool,
    pub supports_deskhub_fps15: bool,
    pub supports_deskhub_bandwidth: bool,
    pub supports_file_browser: bool,
    pub supports_chunked_clipboard_text: bool,
    pub supports_file_clipboard: bool,
    pub file_clipboard_version: i32,
    pub supports_cursor_image: bool,
    /// The host needs a new portal session to resume capture.
    pub wayland_share_ended: bool,
}

impl Default for HostInfo {
    fn default() -> Self {
        Self {
            host_name: String::new(),
            app_version: String::new(),
            platform: HostPlatform::Unknown,
            displays: Vec::new(),
            supports_privacy_screen: false,
            supports_video_settings: false,
            supports_microphone: false,
            supports_high_frame_rate: false,
            supports_video_codec_status: false,
            supports_text_input: false,
            supports_relative_mouse: false,
            supports_precise_wheel: false,
            supports_display_windows: false,
            supports_display_input: false,
            supports_separate_display_cursor: false,
            display_windows_reported: false,
            supports_native_touch: false,
            supports_native_pen: false,
            uses_wayland_pointer: false,
            supports_deskhub_preview: false,
            supports_deskhub_resolution: false,
            supports_deskhub_fps15: false,
            supports_deskhub_bandwidth: false,
            supports_file_browser: false,
            supports_chunked_clipboard_text: false,
            supports_file_clipboard: false,
            file_clipboard_version: 0,
            supports_cursor_image: false,
            wayland_share_ended: false,
        }
    }
}

/// The payload of a control message, tagged by [`ControlType`].
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    Invalid,
    Mouse(Mouse),
    Keyboard(Key),
    AudioCapture(bool),
    HostInformation(HostInfo),
    DisplayId(i32),
    ServiceStatus(ServiceStatus),
    ServiceCommand(ServiceCommand),
    KeyboardState(KeyboardState),
    CursorState(CursorState),
    PrivacyCommand(PrivacyCommand),
    PrivacyStatus(PrivacyStatus),
    VideoSettings(VideoSettings),
    VideoSettingsStatus(VideoSettings),
    TextInput(String),
    VideoCodecStatus(VideoCodecStatus),
    DisplayResolution(DisplayResolutionChange),
    DisplayResolutionStatus(DisplayResolutionChange),
    TouchFrame,
    MicrophoneRequest(MicrophoneControl),
    MicrophoneStatus(MicrophoneControl),
    CursorImage(CursorImage),
    DisplayWindows,
}

impl Payload {
    fn control_type(&self) -> ControlType {
        match self {
            Payload::Invalid => ControlType::Invalid,
            Payload::Mouse(_) => ControlType::Mouse,
            Payload::Keyboard(_) => ControlType::Keyboard,
            Payload::AudioCapture(_) => ControlType::AudioCapture,
            Payload::HostInformation(_) => ControlType::HostInformation,
            Payload::DisplayId(_) => ControlType::DisplayId,
            Payload::ServiceStatus(_) => ControlType::ServiceStatus,
            Payload::ServiceCommand(_) => ControlType::ServiceCommand,
            Payload::KeyboardState(_) => ControlType::KeyboardState,
            Payload::CursorState(_) => ControlType::CursorState,
            Payload::PrivacyCommand(_) => ControlType::PrivacyCommand,
            Payload::PrivacyStatus(_) => ControlType::PrivacyStatus,
            Payload::VideoSettings(_) => ControlType::VideoSettings,
            Payload::VideoSettingsStatus(_) => ControlType::VideoSettingsStatus,
            Payload::TextInput(_) => ControlType::TextInput,
            Payload::VideoCodecStatus(_) => ControlType::VideoCodecStatus,
            Payload::DisplayResolution(_) => ControlType::DisplayResolution,
            Payload::DisplayResolutionStatus(_) => ControlType::DisplayResolutionStatus,
            Payload::TouchFrame => ControlType::TouchFrame,
            Payload::MicrophoneRequest(_) => ControlType::MicrophoneRequest,
            Payload::MicrophoneStatus(_) => ControlType::MicrophoneStatus,
            Payload::CursorImage(_) => ControlType::CursorImage,
            Payload::DisplayWindows => ControlType::DisplayWindows,
        }
    }
}

/// A control message with all optional side-channel fields.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteAction {
    pub payload: Payload,
    /// Optional order of pointer events across the motion and reliable streams.
    pub pointer_sequence: u64,
    /// An absolute pointer target, or the host-selected display (-1 default).
    pub mouse_display: i32,
    pub cursor_bitmap: CursorImage,
    pub window_displays: Vec<i32>,
    pub separate_display_cursor: bool,
    /// Changed contacts in one sampling frame. An empty frame cancels the gesture.
    pub contacts: Vec<TouchContact>,
    pub touch_display: i32,
    /// Optional host information extension, also returned with resolution status.
    pub display_resolutions: Vec<DisplayResolutionInfo>,
    pub resolution_change: DisplayResolutionChange,
    /// Controller preferences sent with its initial host information.
    pub preferred_display_resolutions: Vec<DisplayResolutionPreference>,
}

impl Default for RemoteAction {
    fn default() -> Self {
        Self {
            payload: Payload::Invalid,
            pointer_sequence: 0,
            mouse_display: -1,
            cursor_bitmap: CursorImage::default(),
            window_displays: Vec::new(),
            separate_display_cursor: false,
            contacts: Vec::new(),
            touch_display: 0,
            display_resolutions: Vec::new(),
            resolution_change: DisplayResolutionChange::default(),
            preferred_display_resolutions: Vec::new(),
        }
    }
}

impl RemoteAction {
    /// The message's control type.
    pub fn control_type(&self) -> ControlType {
        self.payload.control_type()
    }

    /// Encodes to JSON; empty when the message is invalid.
    pub fn to_json(&self) -> String {
        match self.encode() {
            Some(value) => crate::nlohmann_float::to_json_string(&value),
            None => String::new(),
        }
    }

    /// Decodes from JSON; `None` when malformed or an unknown type.
    pub fn from_json(json_string: &str) -> Option<Self> {
        let object: Value = serde_json::from_str(json_string).ok()?;
        Self::decode(&object, json_string.len())
    }

    fn encode(&self) -> Option<Value> {
        let mut object = Map::new();
        object.insert("type".into(), json!(self.control_type().wire()));
        match &self.payload {
            Payload::Invalid => return None,
            Payload::TouchFrame => {
                if self.touch_display < 0 || self.contacts.len() > MAX_TOUCH_CONTACTS {
                    return None;
                }
                let mut points = Vec::with_capacity(self.contacts.len());
                let mut used: u32 = 0;
                for p in &self.contacts {
                    if p.id < 0
                        || p.id > 31
                        || (used & (1u32 << p.id)) != 0
                        || (p.phase as i32) < TouchPhase::Down as i32
                        || (p.phase as i32) > TouchPhase::Cancel as i32
                        || !p.x.is_finite()
                        || !p.y.is_finite()
                        || !(0.0..=1.0).contains(&p.x)
                        || !(0.0..=1.0).contains(&p.y)
                    {
                        return None;
                    }
                    used |= 1u32 << p.id;
                    match &p.pen {
                        Some(pen) => {
                            if self.contacts.len() != 1
                                || !pen.pressure.is_finite()
                                || !(0.0..=1.0).contains(&pen.pressure)
                                || !(-90..=90).contains(&pen.tilt_x)
                                || !(-90..=90).contains(&pen.tilt_y)
                                || (pen.flags & !(PEN_BARREL | PEN_ERASER)) != 0
                            {
                                return None;
                            }
                            points.push(json!([
                                p.id,
                                p.phase as i32,
                                p.x,
                                p.y,
                                pen.pressure,
                                pen.tilt_x,
                                pen.tilt_y,
                                pen.flags
                            ]));
                        }
                        None => points.push(json!([p.id, p.phase as i32, p.x, p.y])),
                    }
                }
                object.insert("contacts".into(), Value::Array(points));
                object.insert("display".into(), json!(self.touch_display));
            }
            Payload::Mouse(m) => {
                let mut mouse = Map::new();
                mouse.insert("x".into(), f32_value(m.x)?);
                mouse.insert("y".into(), f32_value(m.y)?);
                mouse.insert("s".into(), json!(m.s));
                mouse.insert("flag".into(), json!(m.flag as i32));
                if (m.flag == MouseFlag::WheelVertical || m.flag == MouseFlag::WheelHorizontal)
                    && m.wheel_delta != 0
                {
                    mouse.insert("wheel_delta".into(), json!(m.wheel_delta));
                }
                if m.relative {
                    mouse.insert("relative".into(), json!(true));
                    if m.flag == MouseFlag::Move {
                        mouse.insert("dx".into(), f32_value(m.dx)?);
                        mouse.insert("dy".into(), f32_value(m.dy)?);
                    }
                }
                if self.mouse_display != -1 {
                    if m.relative
                        || self.mouse_display < 0
                        || self.mouse_display >= MAX_RESOLUTION_DISPLAYS as i32
                    {
                        return None;
                    }
                    mouse.insert("display".into(), json!(self.mouse_display));
                }
                if self.pointer_sequence != 0 {
                    mouse.insert("seq".into(), json!(self.pointer_sequence));
                }
                object.insert("mouse".into(), Value::Object(mouse));
            }
            Payload::TextInput(text) => {
                if text.is_empty() || text.len() > MAX_TEXT_INPUT_BYTES || text.contains('\0') {
                    return None;
                }
                object.insert("text".into(), json!(text));
            }
            Payload::Keyboard(k) => {
                object.insert(
                    "keyboard".into(),
                    json!({
                        "key_value": k.key_value,
                        "scan_code": k.scan_code,
                        "extended": k.extended,
                        "flag": k.flag as i32,
                    }),
                );
            }
            Payload::KeyboardState(ks) => {
                let count = ks.pressed_keys.len().min(MAX_KEYBOARD_STATE_KEYS);
                let keys: Vec<Value> = ks.pressed_keys[..count]
                    .iter()
                    .map(|key| {
                        json!({
                            "key_value": key.key_value,
                            "scan_code": key.scan_code,
                            "extended": key.extended,
                        })
                    })
                    .collect();
                object.insert(
                    "keyboard_state".into(),
                    json!({ "seq": ks.seq, "pressed_keys": keys }),
                );
            }
            Payload::CursorState(cs) => {
                let mut state = Map::new();
                state.insert("seq".into(), json!(cs.seq));
                state.insert("visible".into(), json!(cs.visible));
                state.insert("shape".into(), json!(cs.shape.wire()));
                state.insert("position_valid".into(), json!(cs.position_valid));
                state.insert("x".into(), f32_value(cs.x)?);
                state.insert("y".into(), f32_value(cs.y)?);
                state.insert("visual_offset_x".into(), f32_value(cs.visual_offset_x)?);
                state.insert("visual_offset_y".into(), f32_value(cs.visual_offset_y)?);
                state.insert("display_id".into(), json!(cs.display_id));
                state.insert("position_update".into(), json!(cs.position_update));
                state.insert("render_mode".into(), json!(cs.render_mode as u8));
                state.insert("hidden_reason".into(), json!(cs.hidden_reason as u8));
                if cs.image_id != 0 {
                    state.insert("image_id".into(), json!(cs.image_id.to_string()));
                }
                object.insert("cursor_state".into(), Value::Object(state));
            }
            Payload::CursorImage(image) => {
                if !valid_cursor_image(image)
                    || image.hotspot_x < 0
                    || image.hotspot_y < 0
                    || image.hotspot_x > image.width as i32
                    || image.hotspot_y > image.height as i32
                {
                    return None;
                }
                object.insert("image_id".into(), json!(image.image_id.to_string()));
                object.insert("width".into(), json!(image.width));
                object.insert("height".into(), json!(image.height));
                object.insert("hotspot_x".into(), json!(image.hotspot_x));
                object.insert("hotspot_y".into(), json!(image.hotspot_y));
                object.insert("scale_factor".into(), f32_value(image.scale_factor)?);
                object.insert("encoding".into(), json!("png"));
                object.insert("data".into(), json!(image.data));
            }
            Payload::VideoCodecStatus(vcs) => {
                let mut codec = Map::new();
                codec.insert("encoder".into(), json!(vcs.encoder));
                if !vcs.hevc_timeout_stream.is_empty() {
                    codec.insert("hevc_timeout_stream".into(), json!(vcs.hevc_timeout_stream));
                }
                object.insert("video_codec".into(), Value::Object(codec));
            }
            Payload::DisplayResolution(change) | Payload::DisplayResolutionStatus(change) => {
                if !valid_display_resolution(&change.resolution)
                    || change.request_id == 0
                    || change.display_id < 0
                    || change.display_id >= MAX_RESOLUTION_DISPLAYS as i32
                    || change.display_key.is_empty()
                    || change.display_key.len() > 1024
                    || change.display_key.contains('\0')
                {
                    return None;
                }
                object.insert(
                    "display_resolution".into(),
                    json!({
                        "display_id": change.display_id,
                        "display_key": change.display_key,
                        "width": change.resolution.width,
                        "height": change.resolution.height,
                        "request_id": change.request_id,
                        "accepted": change.accepted,
                    }),
                );
                if matches!(self.payload, Payload::DisplayResolutionStatus(_)) {
                    object.insert(
                        "display_resolutions".into(),
                        display_resolutions_json(&self.display_resolutions),
                    );
                }
            }
            Payload::VideoSettings(vs) | Payload::VideoSettingsStatus(vs) => {
                if !valid_video_settings(vs) {
                    return None;
                }
                object.insert(
                    "video_settings".into(),
                    json!({
                        "quality": vs.quality,
                        "frame_rate": vs.frame_rate,
                        "preference": vs.preference,
                        "request_id": vs.request_id,
                        "accepted": vs.accepted,
                    }),
                );
            }
            Payload::AudioCapture(capture) => {
                object.insert("audio_capture".into(), json!(capture));
            }
            Payload::MicrophoneRequest(mic) | Payload::MicrophoneStatus(mic) => {
                object.insert(
                    "microphone".into(),
                    json!({ "request_id": mic.request_id, "state": mic.state as i32 }),
                );
            }
            Payload::DisplayWindows => {
                object.insert("displays".into(), json!(self.window_displays));
                if self.separate_display_cursor {
                    object.insert("separate_cursor".into(), json!(true));
                }
            }
            Payload::DisplayId(display_id) => {
                object.insert("display_id".into(), json!(display_id));
            }
            Payload::ServiceStatus(status) => {
                object.insert(
                    "service_status".into(),
                    json!({
                        "available": status.available,
                        "interactive_stage": status.interactive_stage,
                    }),
                );
            }
            Payload::ServiceCommand(command) => {
                object.insert(
                    "service_command".into(),
                    json!({ "flag": command.flag as i32 }),
                );
            }
            Payload::PrivacyCommand(command) => {
                object.insert(
                    "privacy_command".into(),
                    json!({
                        "flag": command.flag as i32,
                        "block_local_input": command.block_local_input,
                    }),
                );
            }
            Payload::PrivacyStatus(status) => {
                object.insert(
                    "privacy_status".into(),
                    json!({
                        "state": status.state as i32,
                        "supported": status.supported,
                        "input_block_supported": status.input_block_supported,
                        "overlay_active": status.overlay_active,
                        "input_blocked": status.input_blocked,
                        "remote_paused": status.remote_paused,
                        "revision": status.revision,
                        "reason": status.reason,
                        "local_unlock_revision": status.local_unlock_revision,
                    }),
                );
            }
            Payload::HostInformation(info) => {
                object.insert("host_info".into(), self.host_info_json(info));
            }
        }
        Some(Value::Object(object))
    }

    fn host_info_json(&self, info: &HostInfo) -> Value {
        let displays: Vec<Value> = info
            .displays
            .iter()
            .map(|display| {
                json!({
                    "name": display.name,
                    "left": display.left,
                    "top": display.top,
                    "right": display.right,
                    "bottom": display.bottom,
                })
            })
            .collect();
        let mut host = Map::new();
        host.insert("host_name".into(), json!(info.host_name));
        host.insert("app_version".into(), json!(info.app_version));
        host.insert("platform".into(), json!(info.platform.name()));
        host.insert("display_num".into(), json!(info.displays.len()));
        host.insert("displays".into(), Value::Array(displays));
        host.insert(
            "supports_privacy_screen".into(),
            json!(info.supports_privacy_screen),
        );
        host.insert(
            "supports_video_settings".into(),
            json!(info.supports_video_settings),
        );
        host.insert(
            "supports_microphone".into(),
            json!(info.supports_microphone),
        );
        host.insert(
            "supports_high_frame_rate".into(),
            json!(info.supports_high_frame_rate),
        );
        host.insert(
            "supports_video_codec_status".into(),
            json!(info.supports_video_codec_status),
        );
        host.insert(
            "supports_text_input".into(),
            json!(info.supports_text_input),
        );
        host.insert(
            "supports_native_touch".into(),
            json!(info.supports_native_touch),
        );
        host.insert(
            "supports_native_pen".into(),
            json!(info.supports_native_pen),
        );
        host.insert(
            "supports_display_windows".into(),
            json!(info.supports_display_windows),
        );
        host.insert(
            "supports_display_input".into(),
            json!(info.supports_display_input),
        );
        host.insert(
            "supports_separate_display_cursor".into(),
            json!(info.supports_separate_display_cursor),
        );
        host.insert(
            "supports_relative_mouse".into(),
            json!(info.supports_relative_mouse),
        );
        host.insert(
            "supports_precise_wheel".into(),
            json!(info.supports_precise_wheel),
        );
        host.insert(
            "supports_deskhub_preview".into(),
            json!(info.supports_deskhub_preview),
        );
        host.insert(
            "supports_deskhub_resolution".into(),
            json!(info.supports_deskhub_resolution),
        );
        host.insert(
            "supports_deskhub_fps15".into(),
            json!(info.supports_deskhub_fps15),
        );
        host.insert(
            "supports_deskhub_bandwidth".into(),
            json!(info.supports_deskhub_bandwidth),
        );
        host.insert(
            "supports_file_browser".into(),
            json!(info.supports_file_browser),
        );
        host.insert(
            "supports_chunked_clipboard_text".into(),
            json!(info.supports_chunked_clipboard_text),
        );
        host.insert(
            "supports_file_clipboard".into(),
            json!(info.supports_file_clipboard),
        );
        host.insert(
            "file_clipboard_version".into(),
            json!(info.file_clipboard_version),
        );
        host.insert(
            "supports_cursor_image".into(),
            json!(info.supports_cursor_image),
        );
        if info.uses_wayland_pointer {
            host.insert("uses_wayland_pointer".into(), json!(true));
        }
        if info.wayland_share_ended {
            host.insert("wayland_share_ended".into(), json!(true));
        }
        if !self.display_resolutions.is_empty() {
            host.insert(
                "display_resolutions".into(),
                display_resolutions_json(&self.display_resolutions),
            );
        }
        if !self.preferred_display_resolutions.is_empty() {
            host.insert(
                "preferred_display_resolutions".into(),
                display_resolution_preferences_json(&self.preferred_display_resolutions),
            );
        }
        Value::Object(host)
    }

    fn decode(object: &Value, json_len: usize) -> Option<Self> {
        let type_value = object.get("type")?.as_i64()?;
        let control_type = ControlType::from_wire(i32::try_from(type_value).ok()?)?;
        if control_type == ControlType::Invalid {
            return None;
        }
        let mut action = RemoteAction::default();
        match control_type {
            ControlType::DisplayResolution | ControlType::DisplayResolutionStatus => {
                let value = object.get("display_resolution")?;
                let mut change = DisplayResolutionChange::default();
                read_display_key(value, &mut change.display_id, &mut change.display_key)?;
                change.resolution = read_resolution(value)?;
                let request_id = read_integer(value, "request_id", 1, u32::MAX as i64)?;
                change.request_id = request_id as u32;
                change.accepted = false;
                if control_type == ControlType::DisplayResolutionStatus {
                    change.accepted = value.get("accepted")?.as_bool()?;
                    action.display_resolutions =
                        read_display_resolutions(object.get("display_resolutions")?)?;
                }
                action.payload = if control_type == ControlType::DisplayResolutionStatus {
                    Payload::DisplayResolutionStatus(change)
                } else {
                    Payload::DisplayResolution(change)
                };
            }
            ControlType::TouchFrame => {
                let points = object.get("contacts")?.as_array()?;
                let display = read_integer(object, "display", 0, i32::MAX as i64)?;
                if points.len() > MAX_TOUCH_CONTACTS {
                    return None;
                }
                action.touch_display = display as i32;
                let mut used: u32 = 0;
                for point in points {
                    let values = point.as_array()?;
                    if values.len() != 4 && values.len() != 8 {
                        return None;
                    }
                    let id = values[0].as_i64()?;
                    let phase = values[1].as_i64()?;
                    let x = values[2].as_f64()?;
                    let y = values[3].as_f64()?;
                    if !(0..=31).contains(&id)
                        || !(0..=3).contains(&phase)
                        || !(0.0..=1.0).contains(&x)
                        || !(0.0..=1.0).contains(&y)
                    {
                        return None;
                    }
                    if (used & (1u32 << id)) != 0 {
                        return None;
                    }
                    used |= 1u32 << id;
                    let mut contact = TouchContact {
                        id: id as i32,
                        phase: TouchPhase::from_wire(phase as i32)?,
                        x: x as f32,
                        y: y as f32,
                        pen: None,
                    };
                    if values.len() == 8 {
                        let pressure = values[4].as_f64()?;
                        let tilt_x = values[5].as_i64()?;
                        let tilt_y = values[6].as_i64()?;
                        let flags = values[7].as_i64()?;
                        if points.len() != 1
                            || !(0.0..=1.0).contains(&pressure)
                            || !(-90..=90).contains(&tilt_x)
                            || !(-90..=90).contains(&tilt_y)
                            || !(0..=i64::from(PEN_BARREL | PEN_ERASER)).contains(&flags)
                        {
                            return None;
                        }
                        contact.pen = Some(PenSample {
                            pressure: pressure as f32,
                            tilt_x: tilt_x as i32,
                            tilt_y: tilt_y as i32,
                            flags: flags as i32,
                        });
                    }
                    action.contacts.push(contact);
                }
                action.payload = Payload::TouchFrame;
            }
            ControlType::Mouse => {
                let mouse = object.get("mouse")?;
                action.pointer_sequence = match mouse.get("seq") {
                    Some(value) => value.as_u64()?,
                    None => 0,
                };
                let flag_value = read_integer(
                    mouse,
                    "flag",
                    MouseFlag::Move as i64,
                    MouseFlag::WheelHorizontal as i64,
                )?;
                let mut m = Mouse {
                    x: mouse.get("x")?.as_f64()? as f32,
                    y: mouse.get("y")?.as_f64()? as f32,
                    s: mouse.get("s")?.as_i64()? as i32,
                    flag: MouseFlag::from_wire(flag_value as i32)?,
                    ..Mouse::default()
                };
                let mut wheel_delta = 0i64;
                if mouse.get("wheel_delta").is_some() {
                    if m.flag != MouseFlag::WheelVertical && m.flag != MouseFlag::WheelHorizontal {
                        return None;
                    }
                    wheel_delta = read_integer(
                        mouse,
                        "wheel_delta",
                        i64::from(i16::MIN),
                        i64::from(i16::MAX),
                    )?;
                }
                m.wheel_delta = wheel_delta as i32;
                m.relative = match mouse.get("relative") {
                    Some(value) => value.as_bool()?,
                    None => false,
                };
                let mut display = -1i64;
                if mouse.get("display").is_some() {
                    if m.relative {
                        return None;
                    }
                    display =
                        read_integer(mouse, "display", 0, MAX_RESOLUTION_DISPLAYS as i64 - 1)?;
                }
                action.mouse_display = display as i32;
                m.dx = read_mouse_delta(mouse, "dx")?;
                m.dy = read_mouse_delta(mouse, "dy")?;
                action.payload = Payload::Mouse(m);
            }
            ControlType::TextInput => {
                let text = object.get("text")?.as_str()?.to_string();
                if text.is_empty() || text.len() > MAX_TEXT_INPUT_BYTES || text.contains('\0') {
                    return None;
                }
                action.payload = Payload::TextInput(text);
            }
            ControlType::Keyboard => {
                let keyboard = object.get("keyboard")?;
                action.payload = Payload::Keyboard(Key {
                    key_value: keyboard.get("key_value")?.as_u64()?,
                    scan_code: match keyboard.get("scan_code") {
                        Some(value) => value.as_u64()? as u32,
                        None => 0,
                    },
                    extended: match keyboard.get("extended") {
                        Some(value) => value.as_bool()?,
                        None => false,
                    },
                    flag: key_flag_from_wire(keyboard.get("flag")?.as_i64()?),
                });
            }
            ControlType::KeyboardState => {
                let state = object.get("keyboard_state")?;
                let seq = match state.get("seq") {
                    Some(value) => value.as_u64()?,
                    None => 0,
                };
                let mut pressed = Vec::new();
                if let Some(keys) = state.get("pressed_keys") {
                    let keys = keys.as_array()?;
                    for key in keys.iter().take(MAX_KEYBOARD_STATE_KEYS) {
                        pressed.push(KeyboardStateKey {
                            key_value: key.get("key_value")?.as_u64()?,
                            scan_code: match key.get("scan_code") {
                                Some(value) => value.as_u64()? as u32,
                                None => 0,
                            },
                            extended: match key.get("extended") {
                                Some(value) => value.as_bool()?,
                                None => false,
                            },
                        });
                    }
                }
                action.payload = Payload::KeyboardState(KeyboardState {
                    seq: seq as u32,
                    pressed_keys: pressed,
                });
            }
            ControlType::CursorImage => {
                if json_len > MAX_CURSOR_IMAGE_BASE64 + 1024 {
                    return None;
                }
                if object.get("encoding")?.as_str()? != "png" {
                    return None;
                }
                let image_id = read_cursor_image_id(object.get("image_id")?)?;
                let width = read_integer(object, "width", 1, i64::from(MAX_CURSOR_IMAGE_EDGE))?;
                let height = read_integer(object, "height", 1, i64::from(MAX_CURSOR_IMAGE_EDGE))?;
                let x = read_integer(
                    object,
                    "hotspot_x",
                    i64::from(i32::MIN),
                    i64::from(i32::MAX),
                )?;
                let y = read_integer(
                    object,
                    "hotspot_y",
                    i64::from(i32::MIN),
                    i64::from(i32::MAX),
                )?;
                let image = CursorImage {
                    image_id,
                    width: width as u32,
                    height: height as u32,
                    hotspot_x: x.clamp(0, width) as i32,
                    hotspot_y: y.clamp(0, height) as i32,
                    scale_factor: match object.get("scale_factor") {
                        Some(value) => value.as_f64()? as f32,
                        None => 1.0,
                    },
                    data: object.get("data")?.as_str()?.to_string(),
                };
                if !valid_cursor_image(&image) {
                    return None;
                }
                action.payload = Payload::CursorImage(image.clone());
                action.cursor_bitmap = image;
            }
            ControlType::CursorState => {
                let state = object.get("cursor_state")?;
                let shape = state.get("shape")?.as_i64()?;
                let shape = RemoteCursorShape::from_wire(i32::try_from(shape).ok()?)?;
                let image_id = match state.get("image_id") {
                    Some(value) => read_cursor_image_id(value).unwrap_or(0),
                    None => 0,
                };
                let mut cs = CursorState {
                    seq: state.get("seq")?.as_u64()? as u32,
                    visible: state.get("visible")?.as_bool()?,
                    shape,
                    image_id,
                    render_mode: CursorRenderMode::from_wire(
                        optional_i64(state, "render_mode")? as i32
                    ),
                    hidden_reason: CursorHiddenReason::from_wire(optional_i64(
                        state,
                        "hidden_reason",
                    )? as i32),
                    position_valid: optional_bool(state, "position_valid")?,
                    x: optional_f64_default(state, "x", 0.5)? as f32,
                    y: optional_f64_default(state, "y", 0.5)? as f32,
                    visual_offset_x: optional_f64(state, "visual_offset_x")? as f32,
                    visual_offset_y: optional_f64(state, "visual_offset_y")? as f32,
                    display_id: match state.get("display_id") {
                        Some(value) => value.as_i64()? as i32,
                        None => -1,
                    },
                    position_update: optional_bool_default(state, "position_update", true)?,
                };
                if !cs.x.is_finite()
                    || !cs.y.is_finite()
                    || !cs.visual_offset_x.is_finite()
                    || !cs.visual_offset_y.is_finite()
                {
                    return None;
                }
                cs.x = cs.x.clamp(0.0, 1.0);
                cs.y = cs.y.clamp(0.0, 1.0);
                cs.visual_offset_x = cs.visual_offset_x.clamp(-1.0, 1.0);
                cs.visual_offset_y = cs.visual_offset_y.clamp(-1.0, 1.0);
                action.payload = Payload::CursorState(cs);
            }
            ControlType::VideoCodecStatus => {
                let codec = object.get("video_codec")?;
                let encoder = codec.get("encoder")?.as_str()?.to_string();
                if encoder.len() >= 128 || encoder.bytes().any(|c| !(32..=126).contains(&c)) {
                    return None;
                }
                let stream = optional_str(codec, "hevc_timeout_stream")?.to_string();
                if stream.len() >= 128 || stream.contains('\0') {
                    return None;
                }
                action.payload = Payload::VideoCodecStatus(VideoCodecStatus {
                    encoder,
                    hevc_timeout_stream: stream,
                });
            }
            ControlType::VideoSettings | ControlType::VideoSettingsStatus => {
                let settings = object.get("video_settings")?;
                for field in ["quality", "frame_rate", "preference"] {
                    let value = settings.get(field)?.as_i64()?;
                    if value < 0 || value > i64::from(*VIDEO_FRAME_RATES.last().expect("non-empty"))
                    {
                        return None;
                    }
                }
                let mut vs = VideoSettings {
                    quality: settings.get("quality")?.as_i64()? as i32,
                    frame_rate: settings.get("frame_rate")?.as_i64()? as i32,
                    preference: settings.get("preference")?.as_i64()? as i32,
                    ..VideoSettings::default()
                };
                if !valid_video_settings(&vs) {
                    return None;
                }
                let request_id = settings.get("request_id")?.as_i64()?;
                if !(0..=u32::MAX as i64).contains(&request_id) {
                    return None;
                }
                vs.request_id = request_id as u32;
                vs.accepted = optional_bool(settings, "accepted")?;
                action.payload = if control_type == ControlType::VideoSettingsStatus {
                    Payload::VideoSettingsStatus(vs)
                } else {
                    Payload::VideoSettings(vs)
                };
            }
            ControlType::AudioCapture => {
                action.payload = Payload::AudioCapture(object.get("audio_capture")?.as_bool()?);
            }
            ControlType::MicrophoneRequest | ControlType::MicrophoneStatus => {
                let mic = object.get("microphone")?;
                let max_state = if control_type == ControlType::MicrophoneRequest {
                    MicrophoneState::Ready
                } else {
                    MicrophoneState::Unavailable
                };
                let request_id = read_integer(mic, "request_id", 1, u32::MAX as i64)?;
                let state = read_integer(mic, "state", 0, max_state as i64)?;
                let control = MicrophoneControl {
                    request_id: request_id as u32,
                    state: MicrophoneState::from_wire(state as i32)?,
                };
                action.payload = if control_type == ControlType::MicrophoneRequest {
                    Payload::MicrophoneRequest(control)
                } else {
                    Payload::MicrophoneStatus(control)
                };
            }
            ControlType::DisplayWindows => {
                let displays = object.get("displays")?.as_array()?;
                if displays.len() > MAX_RESOLUTION_DISPLAYS {
                    return None;
                }
                let mut slots = Vec::with_capacity(displays.len());
                for value in displays {
                    let slot = value.as_i64()?;
                    if !(0..MAX_RESOLUTION_DISPLAYS as i64).contains(&slot) {
                        return None;
                    }
                    slots.push(slot as i32);
                }
                slots.sort_unstable();
                if slots.windows(2).any(|w| w[0] == w[1]) {
                    return None;
                }
                action.window_displays = slots;
                action.separate_display_cursor = optional_bool(object, "separate_cursor")?;
                action.payload = Payload::DisplayWindows;
            }
            ControlType::DisplayId => {
                action.payload = Payload::DisplayId(object.get("display_id")?.as_i64()? as i32);
            }
            ControlType::ServiceStatus => {
                let status = object.get("service_status")?;
                action.payload = Payload::ServiceStatus(ServiceStatus {
                    available: optional_bool(status, "available")?,
                    // C++ copies into a 32-byte buffer with strncpy.
                    interactive_stage: copy_c_string(
                        optional_str(status, "interactive_stage")?,
                        31,
                    ),
                });
            }
            ControlType::ServiceCommand => {
                let flag = object.get("service_command")?.get("flag")?.as_i64()?;
                action.payload = Payload::ServiceCommand(ServiceCommand {
                    flag: if flag == 0 {
                        ServiceCommandFlag::SendSas
                    } else {
                        ServiceCommandFlag::LockWorkstation
                    },
                });
            }
            ControlType::PrivacyCommand => {
                let command = object.get("privacy_command")?;
                let flag = command.get("flag")?.as_i64()?;
                if !(0..=3).contains(&flag) {
                    return None;
                }
                action.payload = Payload::PrivacyCommand(PrivacyCommand {
                    flag: privacy_flag_from_wire(flag as i32),
                    block_local_input: command.get("block_local_input")?.as_bool()?,
                });
            }
            ControlType::PrivacyStatus => {
                let status = object.get("privacy_status")?;
                let state = status.get("state")?.as_i64()?;
                let reason = status.get("reason")?.as_str()?.to_string();
                if !(0..=5).contains(&state) || reason.len() >= 256 || reason.contains('\0') {
                    return None;
                }
                let local_unlock_revision = match status.get("local_unlock_revision") {
                    Some(value) => {
                        let revision = value.as_i64()?;
                        if !(0..=u32::MAX as i64).contains(&revision) {
                            return None;
                        }
                        revision as u32
                    }
                    None => 0,
                };
                let ps = PrivacyStatus {
                    state: privacy_state_from_wire(state as i32),
                    supported: status.get("supported")?.as_bool()?,
                    input_block_supported: status.get("input_block_supported")?.as_bool()?,
                    overlay_active: status.get("overlay_active")?.as_bool()?,
                    input_blocked: status.get("input_blocked")?.as_bool()?,
                    remote_paused: status.get("remote_paused")?.as_bool()?,
                    revision: status.get("revision")?.as_u64()? as u32,
                    reason,
                    local_unlock_revision,
                };
                // Never render a contradictory success from a malformed peer.
                if ps.state == PrivacyState::On
                    && (!ps.supported || !ps.overlay_active || ps.remote_paused)
                {
                    return None;
                }
                action.payload = Payload::PrivacyStatus(ps);
            }
            ControlType::HostInformation => {
                let host = object.get("host_info")?;
                let mut info = HostInfo::default();
                // A corrupt optional preference must not prevent a connection.
                if let Some(preferences) = host.get("preferred_display_resolutions") {
                    if let Some(parsed) = read_display_resolution_preferences(preferences) {
                        action.preferred_display_resolutions = parsed;
                    }
                }
                if let Some(modes) = host.get("display_resolutions") {
                    action.display_resolutions = read_display_resolutions(modes)?;
                }
                if let Some(platform) = host.get("platform") {
                    if let Some(text) = platform.as_str() {
                        info.platform = HostPlatform::parse(text);
                    }
                }
                if let Some(version) = host.get("app_version") {
                    if let Some(text) = version.as_str() {
                        if text.len() < 64 && !text.contains('\0') {
                            info.app_version = text.to_string();
                        }
                    }
                }
                info.supports_privacy_screen = host
                    .get("supports_privacy_screen")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                info.supports_text_input = bool_field(host, "supports_text_input")?;
                info.supports_native_touch = bool_field(host, "supports_native_touch")?;
                info.supports_native_pen = bool_field(host, "supports_native_pen")?;
                info.uses_wayland_pointer = bool_field(host, "uses_wayland_pointer")?;
                info.wayland_share_ended = bool_field(host, "wayland_share_ended")?;
                info.supports_display_input = bool_field(host, "supports_display_input")?;
                info.supports_separate_display_cursor =
                    bool_field(host, "supports_separate_display_cursor")?;
                info.display_windows_reported = host.get("supports_display_windows").is_some();
                info.supports_display_windows = bool_field(host, "supports_display_windows")?;
                info.supports_precise_wheel = bool_field(host, "supports_precise_wheel")?;
                info.supports_relative_mouse = bool_field(host, "supports_relative_mouse")?;
                info.supports_high_frame_rate = bool_field(host, "supports_high_frame_rate")?;
                info.supports_video_settings = bool_field(host, "supports_video_settings")?;
                info.supports_microphone = bool_field(host, "supports_microphone")?;
                info.supports_video_codec_status = bool_field(host, "supports_video_codec_status")?;
                info.supports_deskhub_preview = bool_field(host, "supports_deskhub_preview")?;
                info.supports_deskhub_resolution = bool_field(host, "supports_deskhub_resolution")?;
                info.supports_deskhub_fps15 = bool_field(host, "supports_deskhub_fps15")?;
                info.supports_deskhub_bandwidth = bool_field(host, "supports_deskhub_bandwidth")?;
                info.supports_file_browser = bool_field(host, "supports_file_browser")?;
                info.supports_chunked_clipboard_text =
                    bool_field(host, "supports_chunked_clipboard_text")?;
                info.supports_file_clipboard = bool_field(host, "supports_file_clipboard")?;
                info.file_clipboard_version = optional_i64(host, "file_clipboard_version")? as i32;
                info.supports_cursor_image = bool_field(host, "supports_cursor_image")?;
                let host_name = host.get("host_name")?.as_str()?.to_string();
                info.host_name = copy_host_name(&host_name);

                let displays = host.get("displays")?.as_array()?;
                let display_num = host.get("display_num")?.as_u64()?;
                if display_num != displays.len() as u64 {
                    return None;
                }
                for display in displays {
                    info.displays.push(HostDisplay {
                        name: display.get("name")?.as_str()?.to_string(),
                        left: display.get("left")?.as_i64()? as i32,
                        top: display.get("top")?.as_i64()? as i32,
                        right: display.get("right")?.as_i64()? as i32,
                        bottom: display.get("bottom")?.as_i64()? as i32,
                    });
                }
                action.payload = Payload::HostInformation(info);
            }
            ControlType::Invalid => return None,
        }
        Some(action)
    }
}

/// nlohmann writes a non-finite float as `null`, keeping the field.
fn f32_value(value: f32) -> Option<Value> {
    match serde_json::Number::from_f64(f64::from(value)) {
        Some(number) => Some(Value::Number(number)),
        None => Some(Value::Null),
    }
}

fn bool_field(object: &Value, key: &str) -> Option<bool> {
    match object.get(key) {
        Some(value) => value.as_bool(),
        None => Some(false),
    }
}

/// Reads an optional integer field, defaulting to 0 when absent.
fn optional_i64(object: &Value, key: &str) -> Option<i64> {
    match object.get(key) {
        Some(value) => value.as_i64(),
        None => Some(0),
    }
}

/// Reads an optional boolean field, defaulting to false when absent.
fn optional_bool(object: &Value, key: &str) -> Option<bool> {
    match object.get(key) {
        Some(value) => value.as_bool(),
        None => Some(false),
    }
}

/// Reads an optional boolean field with an explicit default.
fn optional_bool_default(object: &Value, key: &str, default: bool) -> Option<bool> {
    match object.get(key) {
        Some(value) => value.as_bool(),
        None => Some(default),
    }
}

/// Reads an optional number field, defaulting to 0.0 when absent.
fn optional_f64(object: &Value, key: &str) -> Option<f64> {
    optional_f64_default(object, key, 0.0)
}

/// Reads an optional number field with an explicit default.
fn optional_f64_default(object: &Value, key: &str, default: f64) -> Option<f64> {
    match object.get(key) {
        Some(value) => value.as_f64(),
        None => Some(default),
    }
}

/// Reads an optional string field, defaulting to empty when absent.
fn optional_str<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    match object.get(key) {
        Some(value) => value.as_str(),
        None => Some(""),
    }
}

fn key_flag_from_wire(value: i64) -> KeyFlag {
    if value == 1 {
        KeyFlag::KeyUp
    } else {
        KeyFlag::KeyDown
    }
}

fn privacy_flag_from_wire(value: i32) -> PrivacyCommandFlag {
    match value {
        0 => PrivacyCommandFlag::Query,
        1 => PrivacyCommandFlag::Enable,
        2 => PrivacyCommandFlag::Disable,
        _ => PrivacyCommandFlag::Lock,
    }
}

fn privacy_state_from_wire(value: i32) -> PrivacyState {
    match value {
        0 => PrivacyState::Unsupported,
        1 => PrivacyState::Off,
        2 => PrivacyState::Starting,
        3 => PrivacyState::On,
        4 => PrivacyState::Stopping,
        _ => PrivacyState::Failed,
    }
}

/// True when a cursor image carries valid metadata.
pub fn valid_cursor_image(image: &CursorImage) -> bool {
    image.image_id != 0
        && image.width > 0
        && image.height > 0
        && image.width <= MAX_CURSOR_IMAGE_EDGE
        && image.height <= MAX_CURSOR_IMAGE_EDGE
        && image.scale_factor.is_finite()
        && image.scale_factor > 0.0
        && !image.data.is_empty()
        && image.data.len() <= MAX_CURSOR_IMAGE_BASE64
}

fn read_integer(object: &Value, key: &str, min: i64, max: i64) -> Option<i64> {
    let value = object.get(key)?;
    let result = if let Some(unsigned) = value.as_u64() {
        if unsigned > max as u64 {
            return None;
        }
        unsigned as i64
    } else {
        value.as_i64()?
    };
    if result < min || result > max {
        None
    } else {
        Some(result)
    }
}

fn read_cursor_image_id(value: &Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    // C++ parses with std::from_chars, which rejects a leading '+'.
    let text = value.as_str()?;
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn read_mouse_delta(mouse: &Value, key: &str) -> Option<f32> {
    match mouse.get(key) {
        None => Some(0.0),
        Some(value) => {
            let delta = value.as_f64()? as f32;
            if delta.is_finite() {
                Some(delta)
            } else {
                None
            }
        }
    }
}

fn read_display_key(object: &Value, id: &mut i32, key: &mut String) -> Option<()> {
    let index = read_integer(object, "display_id", 0, MAX_RESOLUTION_DISPLAYS as i64 - 1)?;
    let text = object.get("display_key")?.as_str()?.to_string();
    if text.is_empty() || text.len() > 1024 || text.contains('\0') {
        return None;
    }
    *id = index as i32;
    *key = text;
    Some(())
}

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

fn read_display_pixel_size(value: &Value) -> Option<Option<DisplayResolution>> {
    match value.get("pixel_size") {
        None => Some(None),
        Some(pixels) => read_resolution(pixels).map(Some),
    }
}

fn read_display_resolutions(values: &Value) -> Option<Vec<DisplayResolutionInfo>> {
    let array = values.as_array()?;
    if array.len() > MAX_RESOLUTION_DISPLAYS {
        return None;
    }
    let mut result: Vec<DisplayResolutionInfo> = Vec::with_capacity(array.len());
    for value in array {
        let mut display = DisplayResolutionInfo::default();
        read_display_key(value, &mut display.display_id, &mut display.display_key)?;
        display.current = read_resolution(value)?;
        display.pixel_size = read_display_pixel_size(value)?;
        if result
            .iter()
            .any(|existing| existing.display_id == display.display_id)
        {
            return None;
        }
        let modes = value.get("modes")?.as_array()?;
        if modes.len() > MAX_DISPLAY_RESOLUTION_MODES {
            return None;
        }
        for mode in modes {
            let parsed = read_resolution(mode)?;
            if !display.modes.contains(&parsed) {
                display.modes.push(parsed);
            }
        }
        result.push(display);
    }
    Some(result)
}

/// Serializes display resolution info for host information and status replies.
pub fn display_resolutions_json(displays: &[DisplayResolutionInfo]) -> Value {
    let values: Vec<Value> = displays
        .iter()
        .map(|display| {
            let modes: Vec<Value> = display
                .modes
                .iter()
                .map(|mode| json!({ "width": mode.width, "height": mode.height }))
                .collect();
            let mut value = display_resolution_preference_json(&display.current_preference());
            value["display_id"] = json!(display.display_id);
            value["modes"] = Value::Array(modes);
            value
        })
        .collect();
    Value::Array(values)
}

/// Copies a string into a fixed C buffer: stops at an embedded NUL, keeps at
/// most `max_bytes`, and never splits a UTF-8 character.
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

/// Truncates a host name to 63 bytes without splitting a UTF-8 character or
/// keeping an embedded NUL.
fn copy_host_name(host_name: &str) -> String {
    copy_c_string(host_name, 63)
}

/// Builds the host-information message advertised on every new connection.
///
/// `host_name` is UTF-8 and truncated at a character boundary to fit the wire
/// field. Missing or oversized app versions are advertised as unknown (empty).
pub fn make_host_information(
    host_name: &str,
    displays: &[HostDisplay],
    supports_privacy_screen: bool,
    app_version: &str,
    platform: HostPlatform,
) -> RemoteAction {
    let mut info = HostInfo {
        host_name: copy_host_name(host_name),
        platform,
        displays: displays.to_vec(),
        supports_privacy_screen,
        ..HostInfo::default()
    };
    // Never advertise a truncated version as a different, valid release.
    if app_version.len() < 64 && !app_version.contains('\0') {
        info.app_version = app_version.to_string();
    }
    RemoteAction {
        payload: Payload::HostInformation(info),
        ..RemoteAction::default()
    }
}

/// True only on hosts whose mouse controller injects position-free packets.
pub fn host_supports_relative_mouse() -> bool {
    cfg!(any(
        target_os = "windows",
        target_os = "macos",
        all(
            target_os = "linux",
            not(target_os = "android"),
            not(target_env = "ohos")
        )
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_type_values_are_stable() {
        assert_eq!(ControlType::Invalid.wire(), -1);
        assert_eq!(ControlType::Mouse.wire(), 0);
        assert_eq!(ControlType::CursorImage.wire(), 20);
        assert_eq!(
            ControlType::from_wire(21),
            Some(ControlType::DisplayWindows)
        );
        assert_eq!(ControlType::from_wire(999), None);
    }

    #[test]
    fn invalid_is_not_serialized() {
        let action = RemoteAction::default();
        assert!(action.to_json().is_empty());
        assert!(RemoteAction::from_json("{\"type\":-1}").is_none());
    }

    #[test]
    fn mouse_round_trip() {
        let action = RemoteAction {
            payload: Payload::Mouse(Mouse {
                x: 0.25,
                y: 0.75,
                s: -1,
                flag: MouseFlag::WheelVertical,
                ..Mouse::default()
            }),
            ..RemoteAction::default()
        };
        let json = action.to_json();
        let parsed = RemoteAction::from_json(&json).expect("decodes");
        match parsed.payload {
            Payload::Mouse(m) => {
                assert_eq!(m.x, 0.25);
                assert_eq!(m.y, 0.75);
                assert_eq!(m.s, -1);
                assert_eq!(m.flag, MouseFlag::WheelVertical);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cursor_state_round_trip() {
        let cs = CursorState {
            seq: 42,
            visible: true,
            shape: RemoteCursorShape::Pointer,
            position_valid: true,
            x: 0.25,
            y: 0.75,
            visual_offset_x: 0.001,
            visual_offset_y: -0.002,
            display_id: 1,
            position_update: true,
            render_mode: CursorRenderMode::Separate,
            hidden_reason: CursorHiddenReason::Unspecified,
            image_id: u64::MAX,
        };
        let action = RemoteAction {
            payload: Payload::CursorState(cs),
            ..RemoteAction::default()
        };
        let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
        assert_eq!(parsed.payload, Payload::CursorState(cs));
    }

    #[test]
    fn legacy_cursor_state_defaults() {
        let parsed = RemoteAction::from_json(
            "{\"type\":8,\"cursor_state\":{\"seq\":1,\"visible\":true,\"shape\":0}}",
        )
        .expect("decodes");
        match parsed.payload {
            Payload::CursorState(cs) => {
                assert!(!cs.position_valid);
                assert!(cs.position_update);
                assert_eq!(cs.display_id, -1);
                assert_eq!(cs.image_id, 0);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cursor_image_round_trip_and_validation() {
        let image = CursorImage {
            image_id: u64::MAX,
            width: 32,
            height: 24,
            hotspot_x: 6,
            hotspot_y: 24,
            scale_factor: 1.5,
            data: "aGVsbG8=".into(),
        };
        let action = RemoteAction {
            payload: Payload::CursorImage(image.clone()),
            cursor_bitmap: image.clone(),
            ..RemoteAction::default()
        };
        let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
        match parsed.payload {
            Payload::CursorImage(got) => assert_eq!(got, image),
            other => panic!("unexpected {other:?}"),
        }

        // Numeric id, clamped hotspots, default scale.
        let parsed = RemoteAction::from_json(
            r#"{"type":20,"image_id":18446744073709551615,"width":32,"height":24,"hotspot_x":-1,"hotspot_y":25,"encoding":"png","data":"AAAA"}"#,
        )
        .expect("decodes");
        match parsed.payload {
            Payload::CursorImage(got) => {
                assert_eq!(got.image_id, u64::MAX);
                assert_eq!(got.hotspot_x, 0);
                assert_eq!(got.hotspot_y, 24);
                assert_eq!(got.scale_factor, 1.0);
            }
            other => panic!("unexpected {other:?}"),
        }

        for bad in [
            r#"{"type":20,"image_id":"18446744073709551616","width":32,"height":24,"hotspot_x":0,"hotspot_y":0,"encoding":"png","data":"AAAA"}"#,
            r#"{"type":20,"image_id":"0","width":32,"height":24,"hotspot_x":0,"hotspot_y":0,"encoding":"png","data":"AAAA"}"#,
            r#"{"type":20,"image_id":"1","width":257,"height":24,"hotspot_x":0,"hotspot_y":0,"encoding":"png","data":"AAAA"}"#,
            r#"{"type":20,"image_id":"1","width":32,"height":24,"hotspot_x":0,"hotspot_y":0,"encoding":"gif","data":"AAAA"}"#,
        ] {
            assert!(RemoteAction::from_json(bad).is_none(), "{bad}");
        }

        let oversize = CursorImage {
            data: "A".repeat(MAX_CURSOR_IMAGE_BASE64 + 1),
            ..image
        };
        let action = RemoteAction {
            payload: Payload::CursorImage(oversize.clone()),
            ..RemoteAction::default()
        };
        assert!(action.to_json().is_empty());
        let oversized_json = format!(
            r#"{{"type":20,"image_id":"1","width":32,"height":24,"hotspot_x":0,"hotspot_y":0,"encoding":"png","data":"{}"}}"#,
            oversize.data
        );
        assert!(RemoteAction::from_json(&oversized_json).is_none());
    }

    #[test]
    fn service_command_round_trip() {
        let action = RemoteAction {
            payload: Payload::ServiceCommand(ServiceCommand {
                flag: ServiceCommandFlag::SendSas,
            }),
            ..RemoteAction::default()
        };
        let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
        assert_eq!(
            parsed.payload,
            Payload::ServiceCommand(ServiceCommand {
                flag: ServiceCommandFlag::SendSas
            })
        );
    }

    #[test]
    fn host_information_round_trip() {
        let mut info = HostInfo {
            host_name: "Test Mac".into(),
            app_version: "1.5.3-2-20260928".into(),
            platform: HostPlatform::MacOS,
            displays: vec![HostDisplay {
                name: "Built-in Display".into(),
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1600,
            }],
            ..HostInfo::default()
        };
        info.supports_privacy_screen = true;
        let action = RemoteAction {
            payload: Payload::HostInformation(info.clone()),
            ..RemoteAction::default()
        };
        let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
        match parsed.payload {
            Payload::HostInformation(got) => {
                assert_eq!(got.host_name, "Test Mac");
                assert_eq!(got.app_version, "1.5.3-2-20260928");
                assert_eq!(got.platform, HostPlatform::MacOS);
                assert_eq!(got.displays.len(), 1);
                assert_eq!(got.displays[0].name, "Built-in Display");
                assert_eq!(got.displays[0].right, 2560);
                assert_eq!(got.displays[0].bottom, 1600);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn make_host_information_advertises() {
        let mut action =
            make_host_information("Host", &[], true, "1.5.3-20260928", HostPlatform::Unknown);
        if let Payload::HostInformation(info) = &mut action.payload {
            info.supports_cursor_image = true;
            info.supports_separate_display_cursor = true;
            info.uses_wayland_pointer = true;
        }
        let json = action.to_json();
        assert!(json.contains("\"platform\":\"unknown\""));
        let parsed = RemoteAction::from_json(&json).expect("decodes");
        match parsed.payload {
            Payload::HostInformation(got) => {
                assert_eq!(got.app_version, "1.5.3-20260928");
                assert!(got.supports_cursor_image);
                assert!(got.supports_separate_display_cursor);
                assert!(got.uses_wayland_pointer);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn platform_strings_round_trip() {
        for platform in [
            "windows",
            "linux",
            "macos",
            "ios",
            "android",
            "harmonyos",
            "unknown",
        ] {
            let action = make_host_information(
                "Host",
                &[],
                true,
                "1.5.3-20260928",
                HostPlatform::parse(platform),
            );
            let message = action.to_json();
            assert!(
                message.contains(&format!("\"platform\":\"{platform}\"")),
                "{message}"
            );
            let parsed = RemoteAction::from_json(&message).expect("decodes");
            match parsed.payload {
                Payload::HostInformation(got) => assert_eq!(got.platform.name(), platform),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn invalid_platform_is_unknown_without_losing_info() {
        for platform_field in [
            "",
            ",\"platform\":null",
            ",\"platform\":123",
            ",\"platform\":true",
            ",\"platform\":[]",
            ",\"platform\":{}",
            ",\"platform\":\"\"",
            ",\"platform\":\"future-os\"",
            ",\"platform\":\"windows\\u0000extra\"",
        ] {
            let message = format!(
                "{{\"type\":3,\"host_info\":{{\"host_name\":\"Legacy\",\"display_num\":1,\"displays\":[{{\"name\":\"Screen\",\"left\":0,\"top\":0,\"right\":1920,\"bottom\":1080}}]{platform_field}}}}}"
            );
            let parsed = RemoteAction::from_json(&message).expect("decodes");
            match parsed.payload {
                Payload::HostInformation(got) => {
                    assert_eq!(got.platform, HostPlatform::Unknown);
                    assert!(!got.supports_cursor_image);
                    assert!(!got.supports_separate_display_cursor);
                    assert!(!got.uses_wayland_pointer);
                    assert_eq!(got.host_name, "Legacy");
                    assert_eq!(got.displays.len(), 1);
                    assert_eq!(got.displays[0].right, 1920);
                    assert_eq!(got.displays[0].bottom, 1080);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn display_windows_preserve_cursor_modes() {
        for separate in [true, false] {
            let action = RemoteAction {
                payload: Payload::DisplayWindows,
                window_displays: vec![1],
                separate_display_cursor: separate,
                ..RemoteAction::default()
            };
            let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
            assert_eq!(parsed.window_displays, vec![1]);
            assert_eq!(parsed.separate_display_cursor, separate);
        }
    }

    #[test]
    fn unknown_optional_app_version_stays_empty() {
        for version_field in [
            "",
            ",\"app_version\":null",
            ",\"app_version\":123",
            ",\"app_version\":\"\"",
            ",\"app_version\":\"1.5.3\\u0000unexpected\"",
            ",\"app_version\":\"1111111111111111111111111111111111111111111111111111111111111111\"",
        ] {
            let message = format!(
                "{{\"type\":3,\"host_info\":{{\"host_name\":\"Legacy\",\"display_num\":0,\"displays\":[]{version_field}}}}}"
            );
            let parsed = RemoteAction::from_json(&message).expect("decodes");
            match parsed.payload {
                Payload::HostInformation(got) => {
                    assert!(got.app_version.is_empty(), "{version_field}")
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let oversized =
            make_host_information("Host", &[], false, &"1".repeat(64), HostPlatform::Unknown);
        match oversized.payload {
            Payload::HostInformation(got) => assert!(got.app_version.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn keyboard_state_round_trip() {
        let action = RemoteAction {
            payload: Payload::KeyboardState(KeyboardState {
                seq: 42,
                pressed_keys: vec![
                    KeyboardStateKey {
                        key_value: 65,
                        scan_code: 30,
                        extended: false,
                    },
                    KeyboardStateKey {
                        key_value: 0xA3,
                        scan_code: 29,
                        extended: true,
                    },
                ],
            }),
            ..RemoteAction::default()
        };
        let parsed = RemoteAction::from_json(&action.to_json()).expect("decodes");
        match parsed.payload {
            Payload::KeyboardState(ks) => {
                assert_eq!(ks.seq, 42);
                assert_eq!(ks.pressed_keys.len(), 2);
                assert_eq!(ks.pressed_keys[0].key_value, 65);
                assert_eq!(ks.pressed_keys[0].scan_code, 30);
                assert!(!ks.pressed_keys[0].extended);
                assert_eq!(ks.pressed_keys[1].key_value, 0xA3);
                assert_eq!(ks.pressed_keys[1].scan_code, 29);
                assert!(ks.pressed_keys[1].extended);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
