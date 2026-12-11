//! Controller session: signaling, capability negotiation, preview control,
//! input and clipboard, ported from `libs/controller/src/controller_session.cpp`.
//!
//! Library callbacks only enqueue bounded events; [`ControllerSession::tick`]
//! runs on the owner thread. Native access is behind [`Transport`], so the
//! desktop window supplies its MiniRTC peer while tests use a recorder.
//! Session events go to the audited `transport.log` (see [`crate::diagnostics`]).
//!
//! shortcut: MiniRTC's own log records are not forwarded yet; its logging ABI
//! lands with the peer log hook.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cacrremote_wire::constants::{
    is_video_frame_rate, AUDIO_STREAM, CLIPBOARD_STREAM, CONTROL_STREAM, FILE_FEEDBACK_STREAM,
    FILE_STREAM, MAX_CLIPBOARD_BYTES, MICROPHONE_STREAM, VIDEO_FRAME_RATES, WEB_CONTROL_STREAM,
};
use cacrremote_wire::cursor::HostPlatform;
use cacrremote_wire::display_resolution::{
    supports_display_resolution, DisplayResolution, DisplayResolutionChange, DisplayResolutionInfo,
    DisplayResolutionPreference,
};
use cacrremote_wire::display_stream_id::make_display_stream_id;
use cacrremote_wire::first_frame_retry::FirstFrameRetry;
use cacrremote_wire::preview_subscription::PreviewSubscription;
use cacrremote_wire::privacy_control::privacy_control_state;
use cacrremote_wire::remote_action::{
    make_host_information, valid_video_settings, HostDisplay, HostInfo, Key, KeyFlag,
    MicrophoneControl, MicrophoneState, Mouse, MouseFlag, Payload, PrivacyCommand,
    PrivacyCommandFlag, PrivacyState, PrivacyStatus, RemoteAction, VideoSettings,
    MAX_TEXT_INPUT_BYTES,
};
use cacrremote_wire::web_clipboard;
use serde_json::{json, Value};

use crate::controller_files::ControllerFiles;
use crate::device_trust::DeviceTrustIdentity;
use crate::encoded_video::{EncodedVideoFrame, EncodedVideoTap};
use crate::file_transfer_core::{Options as TransferOptions, Session as TransferSession};
use crate::latest_frame::{DecodedFrame, FrameInput, LatestFrame};
use crate::macos_modifier_swap::{self, MacosModifierSwap};

/// Maximum pending automation results.
const MAX_REMOTE_RESULTS: usize = 512;
/// Maximum queued callback events before the session fails.
const MAX_EVENTS: usize = 64;
/// Bounded native clipboard queue; one 4 MiB text is at most 256 chunks.
const MAX_NATIVE_CLIPBOARD_PACKETS: usize = 256;

/// Signaling carries small JSON messages; announcements pages are the largest.
const MAX_SIGNAL_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_SIGNAL_MESSAGES: usize = 64;
/// Files a controller may queue for the host's receive directory.
const MAX_PUSH_FILES: usize = 256;
/// Bounded audio queue (48 kHz mono s16le).
const MAX_AUDIO_BYTES: usize = 96_000;
/// Largest PCM callback payload.
const MAX_AUDIO_FRAME: usize = 11_520;

/// How the peer may use TURN; mirrors the host's saved `turn_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RelayMode {
    #[default]
    AutoUdpTcp,
    Disabled,
    ForceUdp,
    ForceTcp,
    ForceUdpTcp,
}

/// Controller connection settings; defaults match the CLI.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub host: String,
    pub port: i32,
    pub display: i32,
    pub fps: i32,
    pub preview_width: i32,
    pub preview_height: i32,
    pub quality: i32,
    pub max_bitrate_bps: i32,
    pub hardware_acceleration: bool,
    pub timeout: Duration,
    pub log_directory: String,
    pub diagnostic_directory: String,
    pub network_proxy: String,
    pub proxy_username: String,
    pub proxy_credential: String,
    pub relay_mode: RelayMode,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 9099,
            display: 0,
            fps: 8,
            preview_width: 1920,
            preview_height: 1080,
            quality: 2,
            max_bitrate_bps: 6_000_000,
            hardware_acceleration: false,
            timeout: Duration::from_secs(30),
            log_directory: String::new(),
            diagnostic_directory: String::new(),
            network_proxy: String::new(),
            proxy_username: String::new(),
            proxy_credential: String::new(),
            relay_mode: RelayMode::AutoUdpTcp,
        }
    }
}

/// Native peer calls used by the session. The desktop supplies MiniRTC.
pub trait Transport: Send {
    fn join(&self, transmission_id: &str) -> bool;
    fn leave(&self, transmission_id: &str);
    fn send(&self, stream: &str, payload: &[u8]) -> bool;
    fn request_video_keyframe(&self, device: &str, stream: &str);
    /// Application signaling (announcements, presence), not media.
    fn signal(&self, message: &[u8]) -> bool;
    /// One 10 ms microphone frame on the audio transport.
    fn send_audio(&self, _stream: &str, _pcm: &[u8]) -> bool {
        false
    }
}

/// One queued library callback.
enum Event {
    Signal(SignalStatus, String),
    Connection(ConnectionStatus),
    Clipboard(Vec<u8>),
    NativeClipboard(Vec<u8>),
    Control(Vec<u8>),
    File(Vec<u8>, bool),
    SignalMessage(Vec<u8>),
}

/// Signaling/login event, mirroring `MiniRtcSignalStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalStatus {
    Connecting,
    Connected,
    Failed,
    Closed,
    Reconnecting,
    ServerClosed,
    TlsCertError,
    ServerRestarting,
}

/// Connection event, mirroring `MiniRtcConnectionStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Connecting,
    Connected,
    Gathering,
    Disconnected,
    Failed,
    Closed,
    IncorrectPassword,
    NoSuchTransmissionId,
    RemoteUnavailable,
    ProxyRelayUnavailable,
}

/// Traversal mode reported with network stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TraversalMode {
    #[default]
    Unknown,
    Direct,
    Relay,
}

/// Native traffic counters copied in the network callback.
#[derive(Debug, Clone, Default)]
pub struct NetStatus {
    pub video_inbound_bitrate: u32,
    pub total_inbound_bitrate: u32,
    pub total_outbound_bitrate: u32,
    pub rtt_ms: f64,
    pub srtp: bool,
    pub video_decoder: String,
    pub local_endpoint: String,
    pub remote_endpoint: String,
}

/// One decoded remote frame.
pub struct AudioFrame {
    pub generation: u64,
    pub sequence: u64,
    pub pcm: Vec<u8>,
}

struct CallbackData {
    stopping: bool,
    overflow: bool,
    events: VecDeque<Event>,
    network: NetStatus,
    traversal: TraversalMode,
    generation: u64,
    display: i32,
    first_frame: bool,
    audio_enabled: bool,
    audio_bytes: usize,
    audio_sequence: u64,
    audio_dropped: u64,
    audio: VecDeque<AudioFrame>,
    frames: LatestFrame,
    video: EncodedVideoTap,
}

struct Shared {
    data: Mutex<CallbackData>,
    transport: Mutex<Option<Box<dyn Transport>>>,
    connected: AtomicBool,
}

impl Shared {
    fn send(&self, stream: &str, payload: &[u8]) -> bool {
        if !self.connected.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(transport) = self.transport.lock() else {
            return false;
        };
        transport
            .as_ref()
            .is_some_and(|transport| transport.send(stream, payload))
    }

    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        if !self.connected.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(transport) = self.transport.lock() else {
            return false;
        };
        transport
            .as_ref()
            .is_some_and(|transport| transport.send_audio(stream, pcm))
    }

    fn enqueue(&self, event: Event) {
        let Ok(mut data) = self.data.lock() else {
            return;
        };
        if data.stopping {
            return;
        }
        if data.events.len() == MAX_EVENTS {
            data.overflow = true;
            return;
        }
        data.events.push_back(event);
    }
}

/// Library callbacks; clone into the desktop's `PeerEvents` implementation.
#[derive(Clone)]
pub struct SessionCallbacks {
    shared: Arc<Shared>,
}

impl SessionCallbacks {
    pub fn signal(&self, status: SignalStatus, peer_id: &str) {
        self.shared
            .enqueue(Event::Signal(status, peer_id.chars().take(255).collect()));
    }

    pub fn connection(&self, status: ConnectionStatus) {
        self.shared.enqueue(Event::Connection(status));
    }

    /// One application signaling message; oversized payloads are dropped
    /// before they enter the bounded queue.
    pub fn signal_message(&self, message: &[u8]) {
        if !message.is_empty() && message.len() <= MAX_SIGNAL_MESSAGE_BYTES {
            self.shared.enqueue(Event::SignalMessage(message.to_vec()));
        }
    }

    pub fn data(&self, data: &[u8], stream: &str) {
        if data.is_empty() || stream.len() >= 64 {
            return;
        }
        if (stream == FILE_STREAM || stream == FILE_FEEDBACK_STREAM) && data.len() <= 256 * 1024 {
            self.shared
                .enqueue(Event::File(data.to_vec(), stream == FILE_FEEDBACK_STREAM));
        } else if stream == web_clipboard::STREAM
            && data.len() <= web_clipboard::HEADER_BYTES + web_clipboard::CHUNK_BYTES
        {
            self.shared.enqueue(Event::Clipboard(data.to_vec()));
        } else if stream == CLIPBOARD_STREAM && data.len() <= MAX_CLIPBOARD_BYTES {
            self.shared.enqueue(Event::NativeClipboard(data.to_vec()));
        } else if (stream == CONTROL_STREAM || stream == WEB_CONTROL_STREAM) && data.len() <= 65_536
        {
            self.shared.enqueue(Event::Control(data.to_vec()));
        }
    }

    pub fn video(&self, width: u32, height: u32, data: &[u8], stream: &str) {
        let Ok(mut state) = self.shared.data.lock() else {
            return;
        };
        if state.stopping || stream != make_display_stream_id(state.display as usize) {
            return;
        }
        let input = FrameInput {
            width,
            height,
            data,
            has_native_frame: false,
        };
        let generation = state.generation;
        if state.frames.submit(&input, generation) {
            state.first_frame = true;
        }
    }

    pub fn audio(&self, data: &[u8], stream: &str) {
        if stream != AUDIO_STREAM
            || data.is_empty()
            || data.len() > MAX_AUDIO_FRAME
            || data.len() & 1 != 0
        {
            return;
        }
        let Ok(mut state) = self.shared.data.lock() else {
            return;
        };
        if state.stopping || !state.audio_enabled {
            return;
        }
        while !state.audio.is_empty() && state.audio_bytes + data.len() > MAX_AUDIO_BYTES {
            if let Some(dropped) = state.audio.pop_front() {
                state.audio_bytes -= dropped.pcm.len();
                state.audio_dropped += 1;
            }
        }
        state.audio_sequence += 1;
        state.audio_bytes += data.len();
        let generation = state.generation;
        let sequence = state.audio_sequence;
        state.audio.push_back(AudioFrame {
            generation,
            sequence,
            pcm: data.to_vec(),
        });
    }

    pub fn network(&self, stats: NetStatus, mode: TraversalMode) {
        if let Ok(mut state) = self.shared.data.lock() {
            state.network = stats;
            state.traversal = mode;
        }
    }

    /// Returns true when MiniRTC should request a keyframe.
    pub fn encoded_video(&self, data: &[u8], stream: &str, now: Instant) -> bool {
        let Ok(mut state) = self.shared.data.lock() else {
            return false;
        };
        if state.stopping {
            return false;
        }
        let display = state.display;
        let generation = state.generation;
        state
            .video
            .on_access_unit(data, stream, display, generation, now)
    }
}

/// The controller side of one remote session.
/// Progress of the controller's last outgoing file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilePushProgress {
    pub name: String,
    /// 0..=0.99 while sending, 1.0 completed, -1.0 failed or cancelled.
    pub percent: f64,
    pub sending: bool,
}

/// What the window may show and do for the host's privacy screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyView {
    pub status: PrivacyStatus,
    pub received: bool,
    pub active: bool,
    pub enabled: bool,
    pub off: bool,
    pub unsupported: bool,
    pub can_toggle: bool,
    pub can_lock: bool,
    pub unlock_notice: bool,
}

/// Microphone sharing requested from this controller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MicrophoneView {
    /// The host advertises microphone forwarding.
    pub supported: bool,
    /// Last state the host reported for the current request.
    pub state: MicrophoneState,
    /// A request is waiting for the host's status.
    pub pending: bool,
    /// The host accepted; capture may run and frames may be sent.
    pub active: bool,
    pub request_id: u32,
    /// Local capture or transport failure, as a window-facing reason.
    pub error: String,
}

/// How long to wait for the host's microphone status; Windows hosts can be
/// installing the audio driver and asking for elevation.
fn microphone_timeout(platform: HostPlatform) -> Duration {
    if platform == HostPlatform::Windows {
        Duration::from_secs(150)
    } else {
        Duration::from_secs(5)
    }
}

/// Microphone state names, as the window and status JSON report them.
pub fn microphone_state_name(state: MicrophoneState) -> &'static str {
    match state {
        MicrophoneState::Off => "off",
        MicrophoneState::Ready => "ready",
        MicrophoneState::Busy => "busy",
        MicrophoneState::Unavailable => "unavailable",
    }
}

pub struct ControllerSession {
    shared: Arc<Shared>,
    options: SessionOptions,
    state: &'static str,
    error: String,
    device: String,
    credential: String,
    client_id: String,
    remote_capabilities: Value,
    remote_sequence: u64,
    capability_request: u64,
    remote_results: BTreeMap<u64, Option<Value>>,
    input_requests: VecDeque<u64>,
    input_result: &'static str,
    input_ack_active: bool,
    input_ack_transport: bool,
    clipboard_ready: bool,
    clipboard_assembler: web_clipboard::Assembler,
    native_clipboard: VecDeque<Vec<u8>>,
    signal_messages: VecDeque<Vec<u8>>,
    clipboard_chunked: bool,
    files: Option<ControllerFiles>,
    push: Mutex<Option<Arc<TransferSession>>>,
    push_queue: VecDeque<PathBuf>,
    push_progress: Arc<Mutex<FilePushProgress>>,
    /// Signs the host's device-trust challenge; `None` leaves it unanswered.
    device_trust: Option<DeviceTrustIdentity>,
    local_id: String,
    local_name: String,
    preview_request: u32,
    preview_ack: u32,
    control: bool,
    preview_supported: bool,
    resolution: bool,
    preferred_display_resolutions: Vec<DisplayResolutionPreference>,
    high_frame_rate: bool,
    fps15: bool,
    bandwidth: bool,
    text_supported: bool,
    preview_accepted: bool,
    host_platform: HostPlatform,
    privacy_status: PrivacyStatus,
    privacy_received: bool,
    privacy_status_at: Instant,
    privacy_command_pending: bool,
    privacy_command_at: Instant,
    privacy_request_revision: u32,
    privacy_unlock_notice: bool,
    microphone_supported: bool,
    microphone_state: MicrophoneState,
    microphone_request: u32,
    microphone_counter: u32,
    microphone_pending: bool,
    microphone_active: bool,
    microphone_requested_at: Instant,
    microphone_error: String,
    modifier_swap: MacosModifierSwap,
    modifier_swap_enabled: bool,
    host_name: String,
    displays: Vec<HostDisplay>,
    /// Remote display modes from the host's latest host information.
    resolution_displays: Vec<DisplayResolutionInfo>,
    resolution_request: DisplayResolutionChange,
    resolution_pending: bool,
    resolution_failed: bool,
    resolution_request_at: Instant,
    /// Set when the host confirms a change (or the current mode is picked);
    /// the owner saves it to its per-device store.
    resolution_confirmed: Option<DisplayResolutionPreference>,
    video_settings_supported: bool,
    video_settings: VideoSettings,
    applied_video_settings: VideoSettings,
    video_settings_pending: bool,
    video_settings_failed: bool,
    video_settings_save_failed: bool,
    video_settings_request_at: Instant,
    initial_video_settings_request: u32,
    video_settings_confirmed: Option<VideoSettings>,
    /// Per-host settings supplied by the owner before the first host information.
    saved_video_settings: Option<VideoSettings>,
    keys: BTreeSet<i32>,
    buttons: BTreeSet<i32>,
    action_keys: BTreeSet<i32>,
    action_buttons: BTreeSet<i32>,
    pointer: (f32, f32),
    deadline: Instant,
    first_frame_retry: FirstFrameRetry,
}

impl Default for ControllerSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Host defaults for live encoder settings.
fn default_video_settings() -> VideoSettings {
    VideoSettings {
        quality: 2,
        frame_rate: 60,
        preference: 1,
        ..VideoSettings::default()
    }
}

impl ControllerSession {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                data: Mutex::new(CallbackData {
                    stopping: true,
                    overflow: false,
                    events: VecDeque::new(),
                    network: NetStatus::default(),
                    traversal: TraversalMode::Unknown,
                    generation: 0,
                    display: 0,
                    first_frame: false,
                    audio_enabled: false,
                    audio_bytes: 0,
                    audio_sequence: 0,
                    audio_dropped: 0,
                    audio: VecDeque::new(),
                    frames: LatestFrame::new(),
                    video: EncodedVideoTap::new(),
                }),
                transport: Mutex::new(None),
                connected: AtomicBool::new(false),
            }),
            options: SessionOptions::default(),
            state: "idle",
            error: String::new(),
            device: String::new(),
            credential: String::new(),
            client_id: String::new(),
            remote_capabilities: Value::Object(Default::default()),
            remote_sequence: 0,
            capability_request: 0,
            remote_results: BTreeMap::new(),
            input_requests: VecDeque::new(),
            input_result: "applied",
            input_ack_active: false,
            input_ack_transport: false,
            clipboard_ready: false,
            clipboard_assembler: web_clipboard::Assembler::default(),
            native_clipboard: VecDeque::new(),
            signal_messages: VecDeque::new(),
            clipboard_chunked: false,
            files: None,
            push: Mutex::new(None),
            push_queue: VecDeque::new(),
            push_progress: Arc::new(Mutex::new(FilePushProgress::default())),
            device_trust: None,
            local_id: String::new(),
            local_name: String::new(),
            preview_request: 0,
            preview_ack: 0,
            control: false,
            preview_supported: false,
            resolution: false,
            preferred_display_resolutions: Vec::new(),
            high_frame_rate: false,
            fps15: false,
            bandwidth: false,
            text_supported: false,
            preview_accepted: false,
            host_platform: HostPlatform::Unknown,
            privacy_status: PrivacyStatus::default(),
            privacy_received: false,
            privacy_status_at: Instant::now(),
            privacy_command_pending: false,
            privacy_command_at: Instant::now(),
            privacy_request_revision: 0,
            privacy_unlock_notice: false,
            microphone_supported: false,
            microphone_state: MicrophoneState::Off,
            microphone_request: 0,
            microphone_counter: 0,
            microphone_pending: false,
            microphone_active: false,
            microphone_requested_at: Instant::now(),
            microphone_error: String::new(),
            modifier_swap: MacosModifierSwap::default(),
            modifier_swap_enabled: false,
            host_name: String::new(),
            displays: Vec::new(),
            resolution_displays: Vec::new(),
            resolution_request: DisplayResolutionChange::default(),
            resolution_pending: false,
            resolution_failed: false,
            resolution_request_at: Instant::now(),
            resolution_confirmed: None,
            video_settings_supported: false,
            video_settings: default_video_settings(),
            applied_video_settings: default_video_settings(),
            video_settings_pending: false,
            video_settings_failed: false,
            video_settings_save_failed: false,
            video_settings_request_at: Instant::now(),
            initial_video_settings_request: 0,
            video_settings_confirmed: None,
            saved_video_settings: None,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            action_keys: BTreeSet::new(),
            action_buttons: BTreeSet::new(),
            pointer: (0.5, 0.5),
            deadline: Instant::now(),
            first_frame_retry: FirstFrameRetry::new(),
        }
    }

    pub fn callbacks(&self) -> SessionCallbacks {
        SessionCallbacks {
            shared: Arc::clone(&self.shared),
        }
    }

    pub fn connect(
        &mut self,
        options: SessionOptions,
        device: String,
        credential: String,
        transport: Box<dyn Transport>,
    ) -> Result<(), String> {
        self.disconnect();
        if device.len() != 9 || !device.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("device ID must contain 9 digits".into());
        }
        if credential.len() > 256 || credential.contains('\0') {
            return Err("invalid credential length or encoding".into());
        }
        Self::check_options(&options)?;
        self.begin(options, device, credential, transport, "registering")
    }

    /// Starts a controller session for an authenticated IP-direct channel.
    ///
    /// The direct channel has already authenticated both peers, so no
    /// signaling login or join is sent; the peer's connected event drives the
    /// handshake. `remote_id` identifies the host peer.
    pub fn connect_direct(
        &mut self,
        options: SessionOptions,
        remote_id: String,
        transport: Box<dyn Transport>,
    ) -> Result<(), String> {
        self.disconnect();
        if remote_id.is_empty() || remote_id.len() >= 256 || remote_id.contains('\0') {
            return Err("invalid LAN peer id".into());
        }
        Self::check_options(&options)?;
        self.begin(options, remote_id, String::new(), transport, "connecting")
    }

    fn check_options(options: &SessionOptions) -> Result<(), String> {
        if options.network_proxy.is_empty()
            && (!options.proxy_username.is_empty() || !options.proxy_credential.is_empty())
        {
            return Err("proxy credentials require a network proxy".into());
        }
        if options.host.is_empty()
            || options.host.len() >= 256
            || !(1..=65535).contains(&options.port)
            || options.log_directory.is_empty()
            || options.log_directory.len() >= 256
            || !(0..=63).contains(&options.display)
        {
            return Err("invalid server, log directory or display index".into());
        }
        Ok(())
    }

    fn begin(
        &mut self,
        options: SessionOptions,
        device: String,
        credential: String,
        transport: Box<dyn Transport>,
        state: &'static str,
    ) -> Result<(), String> {
        self.options = options;
        self.device = device;
        self.credential = credential;
        self.state = state;
        crate::diagnostics::initialize(std::path::Path::new(&self.options.log_directory))?;
        self.log("Session registering");
        self.error.clear();
        self.remote_capabilities = Value::Object(Default::default());
        self.remote_results.clear();
        self.input_requests.clear();
        self.capability_request = 0;
        self.clipboard_ready = false;
        self.clipboard_assembler = web_clipboard::Assembler::default();
        self.native_clipboard.clear();
        self.signal_messages.clear();
        self.clipboard_chunked = false;
        self.displays.clear();
        self.host_platform = HostPlatform::Unknown;
        self.reset_microphone();
        self.modifier_swap = MacosModifierSwap::default();
        self.host_name.clear();
        self.preview_supported = false;
        self.resolution = false;
        self.high_frame_rate = false;
        self.fps15 = false;
        self.bandwidth = false;
        self.text_supported = false;
        self.preview_request = 0;
        self.preview_ack = 0;
        self.preview_accepted = false;
        self.deadline = Instant::now() + self.options.timeout;
        self.client_id.clear();
        if let Ok(mut state) = self.shared.data.lock() {
            state.stopping = false;
            state.overflow = false;
            state.events.clear();
            state.network = NetStatus::default();
            state.traversal = TraversalMode::Unknown;
            state.generation = state.generation.wrapping_add(1);
            state.display = self.options.display;
            state.first_frame = false;
            let generation = state.generation;
            state.frames.reset(generation);
            state.audio.clear();
            state.audio_bytes = 0;
            state.video.set_stopping(false);
            state.video.reset();
        }
        self.first_frame_retry = FirstFrameRetry::new();
        self.shared.connected.store(false, Ordering::Relaxed);
        *self
            .shared
            .transport
            .lock()
            .map_err(|_| "Session unavailable".to_string())? = Some(transport);
        Ok(())
    }

    /// Runs one owner-thread step of callback events and scheduled retries.
    pub fn tick(&mut self, now: Instant) {
        let (mut pending, overflow) = match self.shared.data.lock() {
            Ok(mut state) => (std::mem::take(&mut state.events), state.overflow),
            Err(_) => return,
        };
        if self.finished() || self.state == "idle" {
            return;
        }
        if overflow {
            self.fail("control_event_overflow");
            return;
        }
        if !self.connected() && now >= self.deadline {
            self.fail(if self.state == "registering" {
                "signaling_timeout"
            } else {
                "connection_timeout"
            });
            return;
        }
        while let Some(event) = pending.pop_front() {
            if self.finished() {
                break;
            }
            match event {
                Event::Signal(status, peer_id) => self.handle_signal(status, &peer_id),
                Event::Connection(status) => self.handle_connection(status),
                Event::Clipboard(data) => self.handle_clipboard(&data),
                Event::NativeClipboard(data) => {
                    if self.connected()
                        && self.native_clipboard.len() < MAX_NATIVE_CLIPBOARD_PACKETS
                    {
                        self.native_clipboard.push_back(data);
                    }
                }
                Event::SignalMessage(message) => {
                    if self.signal_messages.len() < MAX_SIGNAL_MESSAGES {
                        self.signal_messages.push_back(message);
                    }
                }
                Event::Control(data) => self.handle_control(&data),
                Event::File(data, feedback) => {
                    if self.connected() {
                        if feedback {
                            if let Ok(push) = self.push.lock() {
                                if let Some(session) = push.as_ref() {
                                    session.ack(&data, now);
                                }
                            }
                        } else if let Some(files) = &self.files {
                            files.receive(&data, feedback);
                        }
                    }
                }
            }
        }
        if self.resolution_pending
            && now.duration_since(self.resolution_request_at) >= Duration::from_secs(10)
        {
            self.resolution_pending = false;
            self.resolution_failed = true;
        }
        if self.microphone_pending
            && now.duration_since(self.microphone_requested_at)
                >= microphone_timeout(self.host_platform)
        {
            self.microphone_pending = false;
            self.microphone_error = "connection_timeout".into();
            let request = std::mem::take(&mut self.microphone_request);
            if request != 0 && self.connected() {
                self.send_microphone_control(request, MicrophoneState::Off);
            }
        }
        if self.connected() && self.options.fps > 0 {
            let waiting = match self.shared.data.lock() {
                Ok(state) => {
                    !state.first_frame
                        || (state.video.output_enabled() && state.video.waiting_keyframe())
                }
                Err(_) => false,
            };
            if self.first_frame_retry.due(waiting, now) {
                let stream = make_display_stream_id(self.options.display as usize);
                if let Ok(transport) = self.shared.transport.lock() {
                    if let Some(transport) = transport.as_ref() {
                        transport.request_video_keyframe(&self.device, &stream);
                    }
                }
            }
        }
        if let Some(files) = &self.files {
            files.tick();
        }
        self.pump_push(now);
    }

    fn log(&mut self, message: &str) {
        crate::diagnostics::write(message);
    }

    fn handle_signal(&mut self, status: SignalStatus, peer_id: &str) {
        self.log(&format!("Signal status: {status:?}"));
        match status {
            SignalStatus::TlsCertError => return self.fail("tls_certificate_error"),
            SignalStatus::Failed => return self.fail("signaling_login_failed"),
            _ => {}
        }
        // The initial signaling transport may recover before join is sent.
        if matches!(
            status,
            SignalStatus::Reconnecting | SignalStatus::ServerRestarting
        ) && self.state == "registering"
        {
            return;
        }
        match status {
            SignalStatus::Closed | SignalStatus::ServerClosed | SignalStatus::Reconnecting => {
                return self.fail("signaling_disconnected")
            }
            SignalStatus::ServerRestarting => return self.fail("server_restarting"),
            SignalStatus::Connected => {}
            _ => return,
        }
        if self.state != "registering" {
            return;
        }
        let valid = peer_id.len() == 13
            && peer_id.starts_with("cli-")
            && peer_id[4..].bytes().all(|byte| byte.is_ascii_digit());
        if !valid {
            return self.fail("cli_identity_not_supported");
        }
        self.client_id = peer_id.to_string();
        self.state = "connecting";
        let join = format!("{}@{}", self.device, self.credential);
        let joined = self
            .shared
            .transport
            .lock()
            .ok()
            .and_then(|transport| transport.as_ref().map(|transport| transport.join(&join)))
            .unwrap_or(false);
        self.credential.clear();
        if !joined {
            self.fail("join_request_failed");
        }
    }

    fn handle_connection(&mut self, status: ConnectionStatus) {
        self.log(&format!(
            "Connection status: {status:?} (session {})",
            self.state
        ));
        match status {
            ConnectionStatus::Connected if !self.connected() => {
                self.state = "connected";
                self.shared.connected.store(true, Ordering::Relaxed);
                let mut hello =
                    make_host_information("CaCrRemote CLI", &[], false, "", HostPlatform::Unknown);
                // The controller assembles chunked clipboard text, like the
                // desktop viewer, so the host may exceed one legacy packet.
                if let Payload::HostInformation(info) = &mut hello.payload {
                    info.supports_chunked_clipboard_text = true;
                }
                hello.preferred_display_resolutions = self.preferred_display_resolutions.clone();
                let hello = hello.to_json();
                self.send(CONTROL_STREAM, hello.as_bytes());
                let mute = RemoteAction {
                    payload: Payload::AudioCapture(false),
                    ..RemoteAction::default()
                };
                self.send(CONTROL_STREAM, mute.to_json().as_bytes());
                self.capability_request = self.request_remote("capabilities", Value::Null);
            }
            ConnectionStatus::IncorrectPassword => self.fail("incorrect_credential"),
            ConnectionStatus::NoSuchTransmissionId => self.fail("device_not_found"),
            ConnectionStatus::RemoteUnavailable => self.fail("device_offline_or_unavailable"),
            ConnectionStatus::ProxyRelayUnavailable => self.fail("proxy_relay_unavailable"),
            ConnectionStatus::Failed => self.fail(if self.connected() {
                "connection_lost"
            } else {
                "connection_failed"
            }),
            ConnectionStatus::Closed | ConnectionStatus::Disconnected => {
                self.fail("remote_disconnected")
            }
            _ => {}
        }
    }

    fn handle_clipboard(&mut self, data: &[u8]) {
        if !self.connected() || data.len() < web_clipboard::HEADER_BYTES {
            return;
        }
        let kind = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let id = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        if kind == web_clipboard::READY && id == 0 {
            self.clipboard_ready = true;
            return;
        }
        if id == 0 {
            return;
        }
        let Some(slot) = self.remote_results.get_mut(&u64::from(id)) else {
            return;
        };
        match kind {
            web_clipboard::APPLIED | web_clipboard::REJECTED => {
                let applied = kind == web_clipboard::APPLIED;
                *slot = Some(json!({
                    "ok": applied,
                    "result": {"applied": applied},
                    "error": "CLIPBOARD_REJECTED",
                }));
            }
            web_clipboard::EMPTY => {
                *slot = Some(json!({"ok": true, "result": {"text": ""}}));
            }
            web_clipboard::TEXT => {
                let frame = self.clipboard_assembler.receive(data);
                if !frame.is_empty() {
                    let text = String::from_utf8_lossy(&frame[web_clipboard::HEADER_BYTES..]);
                    *slot = Some(json!({"ok": true, "result": {"text": text}}));
                }
            }
            _ => {}
        }
    }

    /// Signs the host's device-trust challenge with this device's pairing key.
    /// `None` leaves challenges unanswered, as a peer without the key does.
    pub fn set_device_trust(
        &mut self,
        identity: Option<DeviceTrustIdentity>,
        device_id: &str,
        name: &str,
    ) {
        self.device_trust = identity;
        self.local_id = device_id.to_string();
        self.local_name = name.to_string();
    }

    fn handle_device_trust(&mut self, data: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(data) else {
            return false;
        };
        if DeviceTrustIdentity::is_challenge(text) {
            if let Some(identity) = &self.device_trust {
                if let Some(proof) =
                    identity.challenge_response(text, &self.local_id, &self.local_name)
                {
                    if proof.is_empty() {
                        return true;
                    }
                    let proof = match serde_json::from_str::<Value>(&proof) {
                        Ok(mut value) => {
                            value["supports_rejection_notice"] = Value::Bool(true);
                            value.to_string()
                        }
                        Err(_) => proof,
                    };
                    self.send(CONTROL_STREAM, proof.as_bytes());
                }
            }
            return true;
        }
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            if value.get("type").and_then(Value::as_str) == Some("device_trust_rejected") {
                self.fail("public_key_not_trusted");
                return true;
            }
        }
        false
    }

    fn handle_control(&mut self, data: &[u8]) {
        if !self.connected() {
            return;
        }
        if self.handle_device_trust(data) {
            return;
        }
        let Some(message) = crate::latest_frame::parse_bounded_json(&String::from_utf8_lossy(data))
            .as_object()
            .cloned()
        else {
            return;
        };
        let message = Value::Object(message);
        match message.get("type").and_then(Value::as_str) {
            Some("file_browser") => {
                if let Some(files) = &self.files {
                    files.message(message, self.host_platform);
                }
                return;
            }
            Some("automation_result") => {
                if message.get("version").and_then(Value::as_u64) == Some(1) {
                    if let Some(id) = message.get("id").and_then(Value::as_u64) {
                        self.accept_automation_result(id, message);
                    }
                }
                return;
            }
            Some("deskhub_preview_status") => {
                if message.get("request_id").and_then(Value::as_u64)
                    == Some(u64::from(self.preview_request))
                {
                    if let Some(accepted) = message.get("accepted").and_then(Value::as_bool) {
                        self.preview_ack = self.preview_request;
                        self.preview_accepted = accepted;
                    }
                }
                return;
            }
            _ => {}
        }
        let Some(action) = RemoteAction::from_json(&message.to_string()) else {
            return;
        };
        match &action.payload {
            Payload::HostInformation(info) => {
                self.apply_host_information(info, action.display_resolutions.clone());
            }
            Payload::DisplayResolutionStatus(change) => {
                self.apply_resolution_status(change, action.display_resolutions.clone());
            }
            Payload::VideoSettingsStatus(settings) => self.apply_video_settings_status(*settings),
            Payload::PrivacyStatus(status) => self.apply_privacy_status(status.clone()),
            Payload::MicrophoneStatus(status) => self.apply_microphone_status(*status),
            _ => {}
        }
    }

    fn apply_host_information(&mut self, info: &HostInfo, displays: Vec<DisplayResolutionInfo>) {
        self.host_platform = info.platform;
        self.host_name = crate::latest_frame::safe_text(&info.host_name, 160);
        self.displays = info
            .displays
            .iter()
            .take(64)
            .map(|display| HostDisplay {
                name: crate::latest_frame::safe_text(&display.name, 160),
                left: display.left,
                top: display.top,
                right: display.right,
                bottom: display.bottom,
            })
            .collect();
        self.resolution_displays = displays;
        self.preview_supported = info.supports_deskhub_preview;
        self.resolution = info.supports_deskhub_resolution;
        self.fps15 = info.supports_deskhub_fps15;
        self.high_frame_rate = info.supports_high_frame_rate;
        self.bandwidth = info.supports_deskhub_bandwidth;
        self.text_supported = info.supports_text_input;
        self.microphone_supported = info.supports_microphone;
        self.clipboard_chunked = info.supports_chunked_clipboard_text;
        // Live video settings are negotiated once per connection: the first
        // host information that advertises them sends the remembered values.
        let restore = info.supports_video_settings && !self.video_settings_supported;
        if restore {
            let next = self.video_settings.request_id.wrapping_add(1);
            self.video_settings = self
                .saved_video_settings
                .unwrap_or_else(default_video_settings);
            self.video_settings.request_id = next;
            self.initial_video_settings_request = next;
            self.applied_video_settings = default_video_settings();
            self.video_settings_save_failed = false;
        }
        if !self.high_frame_rate {
            self.video_settings.frame_rate = self.video_settings.frame_rate.min(60);
            self.applied_video_settings.frame_rate = self.applied_video_settings.frame_rate.min(60);
        }
        self.video_settings_supported = info.supports_video_settings;
        if restore {
            self.video_settings_pending = true;
            self.video_settings_request_at = Instant::now();
            let action = RemoteAction {
                payload: Payload::VideoSettings(self.video_settings),
                ..RemoteAction::default()
            };
            self.send(CONTROL_STREAM, action.to_json().as_bytes());
        }
        if !self.select_display(self.options.display, false) {
            self.fail("display_not_available");
        } else {
            self.preview();
        }
    }

    fn apply_resolution_status(
        &mut self,
        response: &DisplayResolutionChange,
        displays: Vec<DisplayResolutionInfo>,
    ) {
        if response.request_id != self.resolution_request.request_id
            || response.display_id != self.resolution_request.display_id
            || response.display_key != self.resolution_request.display_key
            || response.resolution != self.resolution_request.resolution
        {
            return;
        }
        self.resolution_displays = displays;
        self.resolution_pending = false;
        self.resolution_failed = !response.accepted;
        if response.accepted {
            let confirmed = self.resolution_displays.iter().find(|display| {
                display.display_id == response.display_id
                    && display.display_key == response.display_key
                    && display.current == response.resolution
            });
            match confirmed {
                Some(display) => self.resolution_confirmed = Some(display.current_preference()),
                None => self.resolution_failed = true,
            }
        }
    }

    fn apply_video_settings_status(&mut self, settings: VideoSettings) {
        if !self.video_settings_supported
            || (settings.frame_rate > 60 && !self.high_frame_rate)
            || settings.request_id < self.initial_video_settings_request
            || settings.request_id > self.video_settings.request_id
        {
            return;
        }
        if settings.accepted
            && (!self.applied_video_settings.accepted
                || settings.request_id > self.applied_video_settings.request_id)
        {
            self.applied_video_settings = settings;
            if settings.request_id != self.initial_video_settings_request {
                self.video_settings_confirmed = Some(VideoSettings {
                    request_id: 0,
                    accepted: false,
                    ..settings
                });
            }
        }
        if settings.request_id != self.video_settings.request_id {
            return;
        }
        self.video_settings_pending = false;
        self.video_settings_failed = !settings.accepted;
        if settings.accepted {
            self.video_settings = settings;
            self.applied_video_settings = settings;
        } else {
            let request_id = self.video_settings.request_id;
            self.video_settings = self.applied_video_settings;
            self.video_settings.request_id = request_id;
        }
    }

    /// Accepts the host's newest privacy report; an out-of-order or older
    /// revision never rolls the state back.
    fn apply_privacy_status(&mut self, status: PrivacyStatus) {
        if self.privacy_received
            && (status.revision.wrapping_sub(self.privacy_status.revision) as i32) < 0
        {
            return;
        }
        if self.privacy_received
            && status.local_unlock_revision > self.privacy_status.local_unlock_revision
        {
            self.privacy_unlock_notice = true;
        }
        if status.state == PrivacyState::On {
            self.privacy_unlock_notice = false;
        }
        self.privacy_status = status;
        self.privacy_received = true;
        self.privacy_status_at = Instant::now();
        // The acknowledgment is any newer settled state; Starting and
        // Stopping only repeat the pending command.
        if self
            .privacy_status
            .revision
            .wrapping_sub(self.privacy_request_revision) as i32
            > 0
            && !matches!(
                self.privacy_status.state,
                PrivacyState::Starting | PrivacyState::Stopping
            )
        {
            self.privacy_command_pending = false;
        }
    }

    /// The privacy state the window shows and the command admission.
    pub fn privacy(&self, now: Instant) -> PrivacyView {
        let status_age = now.saturating_duration_since(self.privacy_status_at);
        let command_age = now.saturating_duration_since(self.privacy_command_at);
        let controls = privacy_control_state(
            &self.privacy_status,
            self.privacy_received,
            self.privacy_command_pending,
            status_age.as_millis() as u64,
            command_age.as_millis() as u64,
        );
        let connected = self.connected();
        PrivacyView {
            status: self.privacy_status.clone(),
            received: self.privacy_received,
            active: controls.active,
            enabled: controls.enabled,
            off: controls.off,
            unsupported: controls.unsupported,
            can_toggle: connected && self.control && controls.can_toggle,
            // A view-only session may not move the local input block either.
            can_lock: connected
                && self.control
                && self.privacy_received
                && self.privacy_status.supported
                && status_age <= Duration::from_secs(5)
                && (!self.privacy_command_pending || command_age >= Duration::from_secs(15)),
            unlock_notice: connected && self.privacy_unlock_notice,
        }
    }

    /// Sends enable/disable (or relock) with local input blocking. Returns
    /// false when the current state does not admit the command or the send
    /// failed.
    pub fn toggle_privacy(&mut self, relock: bool, now: Instant) -> bool {
        let view = self.privacy(now);
        if if relock {
            !view.can_lock
        } else {
            !view.can_toggle
        } {
            return false;
        }
        let command = PrivacyCommand {
            flag: if relock {
                PrivacyCommandFlag::Lock
            } else if view.active {
                PrivacyCommandFlag::Disable
            } else {
                PrivacyCommandFlag::Enable
            },
            block_local_input: true,
        };
        let message = RemoteAction {
            payload: Payload::PrivacyCommand(command),
            ..RemoteAction::default()
        }
        .to_json();
        if !self.send(CONTROL_STREAM, message.as_bytes()) {
            self.privacy_command_pending = false;
            if !relock {
                self.privacy_received = false;
            }
            return false;
        }
        self.privacy_command_pending = true;
        self.privacy_command_at = now;
        self.privacy_request_revision = self.privacy_status.revision;
        true
    }

    pub fn dismiss_privacy_unlock(&mut self) {
        self.privacy_unlock_notice = false;
    }

    fn accept_automation_result(&mut self, id: u64, message: Value) {
        if !self.remote_results.contains_key(&id) {
            return;
        }
        if id == self.capability_request {
            if message.get("ok").and_then(Value::as_bool) == Some(true) {
                if let Some(result) = message.get("result").filter(|value| value.is_object()) {
                    self.remote_capabilities = result.clone();
                }
            }
            let clipboard = self.remote_capabilities["clipboard"].as_bool() == Some(true);
            let files = self.remote_capabilities["files"].as_bool() == Some(true);
            let hello =
                web_clipboard::frame(web_clipboard::HELLO, 0, web_clipboard::VERSION, 0, &[]);
            if clipboard {
                self.send(web_clipboard::STREAM, &hello);
            }
            if files {
                let shared = Arc::clone(&self.shared);
                self.files = Some(ControllerFiles::new(Arc::new(move |stream, message| {
                    shared.send(stream, message.as_bytes())
                })));
            }
            self.remote_results.remove(&id);
            return;
        }
        if let Some(slot) = self.remote_results.get_mut(&id) {
            *slot = Some(message);
        }
    }

    fn send(&self, stream: &str, payload: &[u8]) -> bool {
        !payload.is_empty() && self.shared.send(stream, payload)
    }

    /// Ends the session with an error reported outside the peer callbacks,
    /// such as a LAN manager authentication or listener failure.
    pub fn abort(&mut self, reason: &str) {
        if self.finished() || self.state == "idle" {
            return;
        }
        self.log(&format!("Session aborted: {reason} (stage {})", self.state));
        self.release_input();
        self.error = reason.to_string();
        self.state = "failed";
        self.control = false;
        self.close_peers();
        self.keys.clear();
        self.buttons.clear();
    }

    fn fail(&mut self, reason: &'static str) {
        self.log(&format!("Session failed: {reason} (stage {})", self.state));
        self.release_input();
        self.error = reason.to_string();
        self.state = "failed";
        self.control = false;
        self.close_peers();
        self.keys.clear();
        self.buttons.clear();
    }

    fn close_peers(&mut self) {
        self.files = None;
        self.reset_microphone();
        self.resolution_displays.clear();
        self.resolution_request = DisplayResolutionChange::default();
        self.resolution_pending = false;
        self.resolution_failed = false;
        self.resolution_confirmed = None;
        self.video_settings_supported = false;
        self.applied_video_settings.accepted = false;
        self.video_settings_pending = false;
        self.video_settings_failed = false;
        self.video_settings_save_failed = false;
        self.initial_video_settings_request = 0;
        self.video_settings_confirmed = None;
        if let Ok(mut push) = self.push.lock() {
            if let Some(session) = push.take() {
                session.cancel();
            }
        }
        self.push_queue.clear();
        self.native_clipboard.clear();
        self.signal_messages.clear();
        self.clipboard_chunked = false;
        if let Ok(mut state) = self.shared.data.lock() {
            state.stopping = true;
            state.audio_enabled = false;
            state.audio.clear();
            state.audio_bytes = 0;
            state.generation = state.generation.wrapping_add(1);
            let generation = state.generation;
            state.frames.reset(generation);
            state.video.set_stopping(true);
            state.video.reset();
        }
        let transport = self
            .shared
            .transport
            .lock()
            .ok()
            .and_then(|mut transport| transport.take());
        if let Some(transport) = transport {
            transport.leave(&self.device);
            drop(transport);
        }
        self.shared.connected.store(false, Ordering::Relaxed);
        self.credential.clear();
    }

    pub fn disconnect(&mut self) {
        if self.state == "closed" && !self.control {
            return;
        }
        self.release_input();
        self.control = false;
        self.close_peers();
        self.keys.clear();
        self.buttons.clear();
        self.privacy_status = PrivacyStatus::default();
        self.privacy_received = false;
        self.privacy_status_at = Instant::now();
        self.privacy_command_pending = false;
        self.privacy_command_at = Instant::now();
        self.privacy_request_revision = 0;
        self.privacy_unlock_notice = false;
        self.state = "closed";
    }

    pub fn select_display(&mut self, index: i32, preserve_input: bool) -> bool {
        if !self.connected() || index < 0 || index as usize >= self.displays.len() {
            return false;
        }
        if !preserve_input {
            self.release_input();
        }
        self.options.display = index;
        if let Ok(mut state) = self.shared.data.lock() {
            state.display = index;
            state.first_frame = false;
            state.generation = state.generation.wrapping_add(1);
            let generation = state.generation;
            state.frames.reset(generation);
        }
        self.first_frame_retry = FirstFrameRetry::new();
        let action = RemoteAction {
            payload: Payload::DisplayId(index),
            ..RemoteAction::default()
        };
        self.send(CONTROL_STREAM, action.to_json().as_bytes())
    }

    /// Seeds the settings the owner remembered for this host. Applied when the
    /// first host information advertises video settings support.
    pub fn set_saved_video_settings(&mut self, settings: Option<VideoSettings>) {
        self.saved_video_settings = settings.filter(valid_video_settings);
    }

    /// Remembered per-display modes the host should restore on connect.
    pub fn set_preferred_display_resolutions(
        &mut self,
        preferences: Vec<DisplayResolutionPreference>,
    ) {
        self.preferred_display_resolutions = preferences;
    }

    /// Asks the host to switch the streamed display to `width`x`height`.
    /// Choosing the current mode only records the preference.
    pub fn change_resolution(
        &mut self,
        display: i32,
        width: i32,
        height: i32,
        now: Instant,
    ) -> bool {
        if !self.connected() || self.resolution_pending || display != self.options.display {
            return false;
        }
        let mode = DisplayResolution { width, height };
        let Some(info) = self
            .resolution_displays
            .iter()
            .find(|info| info.display_id == display)
        else {
            return false;
        };
        let selection = DisplayResolutionChange {
            display_id: display,
            display_key: info.display_key.clone(),
            resolution: mode,
            ..DisplayResolutionChange::default()
        };
        if !supports_display_resolution(info, &selection) {
            return false;
        }
        if info.current == mode {
            self.resolution_confirmed = Some(info.current_preference());
            return true;
        }
        let mut next = self.resolution_request.request_id.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        let change = DisplayResolutionChange {
            request_id: next,
            ..selection
        };
        self.resolution_request = change.clone();
        self.resolution_pending = true;
        self.resolution_failed = false;
        self.resolution_request_at = now;
        let action = RemoteAction {
            payload: Payload::DisplayResolution(change),
            ..RemoteAction::default()
        };
        if self.send(CONTROL_STREAM, action.to_json().as_bytes()) {
            return true;
        }
        self.resolution_pending = false;
        self.resolution_failed = true;
        false
    }

    /// Takes a preference the owner should persist (confirmed change or an
    /// explicit choice of the current mode).
    pub fn take_resolution_preference(&mut self) -> Option<DisplayResolutionPreference> {
        self.resolution_confirmed.take()
    }

    /// Asks the host to apply live encoder settings.
    pub fn change_video_settings(
        &mut self,
        quality: i32,
        frame_rate: i32,
        preference: i32,
        now: Instant,
    ) -> bool {
        if !self.connected() || !self.video_settings_supported {
            return false;
        }
        let settings = VideoSettings {
            quality,
            frame_rate,
            preference,
            request_id: self.video_settings.request_id.wrapping_add(1),
            accepted: false,
        };
        if !valid_video_settings(&settings) || (frame_rate > 60 && !self.high_frame_rate) {
            return false;
        }
        let action = RemoteAction {
            payload: Payload::VideoSettings(settings),
            ..RemoteAction::default()
        };
        if !self.send(CONTROL_STREAM, action.to_json().as_bytes()) {
            return false;
        }
        self.video_settings = settings;
        self.video_settings_pending = true;
        self.video_settings_failed = false;
        self.video_settings_request_at = now;
        true
    }

    /// Takes settings the host accepted and the owner should persist. The
    /// automatic request sent at connection time is not persisted.
    pub fn take_video_settings_confirmation(&mut self) -> Option<VideoSettings> {
        self.video_settings_confirmed.take()
    }

    /// Reports whether the owner could persist a confirmation.
    pub fn mark_video_settings_saved(&mut self, saved: bool) {
        self.video_settings_save_failed = !saved;
    }

    pub fn set_video_output(&self, enabled: bool, request_keyframe: bool) {
        if let Ok(mut state) = self.shared.data.lock() {
            state.video.set_output(enabled, request_keyframe);
        }
    }

    pub fn take_encoded_video(&self) -> Option<EncodedVideoFrame> {
        self.shared.data.lock().ok()?.video.take()
    }

    pub fn set_preview(
        &mut self,
        fps: i32,
        width: i32,
        height: i32,
        quality: i32,
        bitrate: i32,
    ) -> Result<(), String> {
        if fps < 0
            || (fps > 60 && !is_video_frame_rate(i64::from(fps)))
            || width < 2
            || height < 2
            || width & 1 != 0
            || height & 1 != 0
            || width > 3840
            || height > 2160
            || !(-1..=2).contains(&quality)
            || !(-1..=100_000_000).contains(&bitrate)
        {
            return Err("preview out of range".into());
        }
        if fps > 60 && !self.high_frame_rate {
            return Err("VIDEO_SETTINGS_UNSUPPORTED".into());
        }
        let quality = if quality < 0 {
            self.options.quality
        } else {
            quality
        };
        let bitrate = if bitrate < 0 {
            self.options.max_bitrate_bps
        } else {
            bitrate
        };
        if self.options.fps == fps
            && self.options.preview_width == width
            && self.options.preview_height == height
            && self.options.quality == quality
            && self.options.max_bitrate_bps == bitrate
        {
            return Ok(());
        }
        if self.options.fps == 0 && fps > 0 {
            if let Ok(mut state) = self.shared.data.lock() {
                state.first_frame = false;
            }
            self.first_frame_retry = FirstFrameRetry::new();
        }
        self.options.fps = fps;
        self.options.preview_width = width;
        self.options.preview_height = height;
        self.options.quality = quality;
        self.options.max_bitrate_bps = bitrate;
        self.preview();
        Ok(())
    }

    fn preview(&mut self) {
        if !self.connected() || !self.preview_supported {
            return;
        }
        self.preview_request = self.preview_request.wrapping_add(1);
        self.preview_accepted = false;
        let mut subscription = PreviewSubscription {
            request_id: self.preview_request,
            fps: if self.options.fps == 0 {
                0
            } else if self.options.fps > 15 {
                60
            } else if self.options.fps <= 1 {
                1
            } else if self.options.fps <= 8 || !self.fps15 {
                8
            } else {
                15
            },
            quality: self.options.quality,
            frame_rate: if self.options.fps <= 30 { 30 } else { 60 },
            preference: 1,
            audio: self.audio_enabled(),
            ..PreviewSubscription::default()
        };
        if self.options.fps > 60 && self.high_frame_rate {
            subscription.frame_rate = self.options.fps;
        }
        if self.resolution {
            subscription.version = 2;
            subscription.width = self.options.preview_width;
            subscription.height = self.options.preview_height;
        }
        if self.bandwidth {
            subscription.max_bitrate_bps = Some(self.options.max_bitrate_bps);
        }
        self.send(
            CONTROL_STREAM,
            subscription.to_json().to_string().as_bytes(),
        );
    }

    pub fn set_audio(&mut self, enabled: bool) -> Result<(), String> {
        if !self.connected() {
            return Err("NOT_CONNECTED".into());
        }
        if let Ok(mut state) = self.shared.data.lock() {
            state.audio_enabled = enabled;
            state.audio.clear();
            state.audio_bytes = 0;
        }
        let action = RemoteAction {
            payload: Payload::AudioCapture(enabled),
            ..RemoteAction::default()
        };
        self.send(CONTROL_STREAM, action.to_json().as_bytes());
        self.preview();
        Ok(())
    }

    pub fn audio_enabled(&self) -> bool {
        self.shared
            .data
            .lock()
            .map(|state| state.audio_enabled)
            .unwrap_or(false)
    }

    pub fn take_audio(&self) -> Option<AudioFrame> {
        let mut state = self.shared.data.lock().ok()?;
        let frame = state.audio.pop_front()?;
        state.audio_bytes -= frame.pcm.len();
        Some(frame)
    }

    /// Current microphone sharing state for the window and the ticker.
    pub fn microphone(&self) -> MicrophoneView {
        MicrophoneView {
            supported: self.microphone_supported,
            state: self.microphone_state,
            pending: self.microphone_pending,
            active: self.microphone_active,
            request_id: self.microphone_request,
            error: self.microphone_error.clone(),
        }
    }

    /// Starts or stops sharing this controller's microphone. Idempotent, so
    /// the window may call it from a checkbox without tracking wire states.
    pub fn set_microphone(&mut self, enabled: bool) -> Result<(), String> {
        if !self.connected() {
            return Err("NOT_CONNECTED".into());
        }
        if enabled {
            if !self.microphone_supported {
                return Err("NOT_SUPPORTED".into());
            }
            if self.microphone_request != 0 {
                return Ok(());
            }
            let request = self.next_microphone_request();
            self.microphone_request = request;
            self.microphone_pending = true;
            self.microphone_active = false;
            self.microphone_requested_at = Instant::now();
            self.microphone_error.clear();
            if !self.send_microphone_control(request, MicrophoneState::Ready) {
                self.microphone_request = 0;
                self.microphone_pending = false;
                self.microphone_error = "connection_error".into();
                return Err("CONNECTION_LOST".into());
            }
            return Ok(());
        }
        let request = std::mem::take(&mut self.microphone_request);
        self.microphone_pending = false;
        self.microphone_active = false;
        self.microphone_state = MicrophoneState::Off;
        self.microphone_error.clear();
        if request != 0 && self.connected() {
            self.send_microphone_control(request, MicrophoneState::Off);
        }
        Ok(())
    }

    /// Sends one captured 10 ms frame while sharing is active.
    pub fn send_microphone_frame(&self, pcm: &[u8]) -> bool {
        self.microphone_active
            && self.microphone_request != 0
            && self.shared.send_audio(MICROPHONE_STREAM, pcm)
    }

    /// Reports a local capture or transport failure and stops sharing.
    pub fn microphone_failed(&mut self, reason: &'static str) {
        if self.microphone_request == 0 && !self.microphone_pending {
            return;
        }
        self.microphone_error = reason.to_string();
        self.microphone_active = false;
        self.microphone_pending = false;
        self.microphone_state = MicrophoneState::Off;
        let request = std::mem::take(&mut self.microphone_request);
        if request != 0 && self.connected() {
            self.send_microphone_control(request, MicrophoneState::Off);
        }
    }

    fn next_microphone_request(&mut self) -> u32 {
        // Zero means no request, so wrap past it like the C++ counter.
        let mut request = self.microphone_counter.wrapping_add(1);
        if request == 0 {
            request = 1;
        }
        self.microphone_counter = request;
        request
    }

    fn send_microphone_control(&self, request_id: u32, state: MicrophoneState) -> bool {
        let action = RemoteAction {
            payload: Payload::MicrophoneRequest(MicrophoneControl { request_id, state }),
            ..RemoteAction::default()
        };
        let message = action.to_json();
        !message.is_empty() && self.send(CONTROL_STREAM, message.as_bytes())
    }

    fn apply_microphone_status(&mut self, status: MicrophoneControl) {
        // A late reply for an earlier request must not revive sharing.
        if self.microphone_request == 0 || status.request_id != self.microphone_request {
            return;
        }
        self.microphone_pending = false;
        self.microphone_state = status.state;
        match status.state {
            MicrophoneState::Ready => {
                self.microphone_active = true;
                self.microphone_error.clear();
            }
            MicrophoneState::Off => {
                self.microphone_active = false;
                self.microphone_request = 0;
            }
            MicrophoneState::Busy | MicrophoneState::Unavailable => {
                self.microphone_active = false;
                let request = std::mem::take(&mut self.microphone_request);
                if self.connected() {
                    self.send_microphone_control(request, MicrophoneState::Off);
                }
            }
        }
    }

    fn reset_microphone(&mut self) {
        self.microphone_supported = false;
        self.microphone_state = MicrophoneState::Off;
        self.microphone_request = 0;
        self.microphone_pending = false;
        self.microphone_active = false;
        self.microphone_error.clear();
    }

    pub fn set_control(&mut self, enabled: bool) {
        if !enabled {
            self.release_input();
        }
        if self.control != enabled {
            self.log(&format!("Remote control: {enabled}"));
        }
        self.control = enabled;
    }

    pub fn release_input(&mut self) {
        let buttons = self.buttons.clone();
        for button in buttons {
            self.pointer(self.pointer.0, self.pointer.1, button + 1, 0);
        }
        let keys: Vec<i32> = self.keys.iter().rev().copied().collect();
        for key in keys {
            self.key(key, false);
        }
    }

    pub fn key_pressed(&self, key: i32) -> bool {
        self.keys.contains(&key)
    }

    /// Swaps Ctrl and Command for the opposite OS family, like
    /// `MacosModifierSwap` in the C++ client.
    pub fn set_macos_modifier_swap(&mut self, enabled: bool) {
        self.modifier_swap_enabled = enabled;
    }

    pub fn button_pressed(&self, flag: i32) -> bool {
        self.buttons.contains(&flag)
    }

    pub fn has_pressed_input(&self) -> bool {
        !self.keys.is_empty() || !self.buttons.is_empty()
    }

    pub fn text(&mut self, text: &str) -> bool {
        if !self.control
            || !self.connected()
            || !self.text_supported
            || text.is_empty()
            || text.len() > MAX_TEXT_INPUT_BYTES
        {
            return false;
        }
        let action = RemoteAction {
            payload: Payload::TextInput(text.to_string()),
            ..RemoteAction::default()
        };
        self.send_input(cacrremote_wire::constants::KEYBOARD_STREAM, &action)
    }

    pub fn key(&mut self, key: i32, down: bool) -> bool {
        self.key_with_scan(key, down, 0, false)
    }

    /// A key edge with its physical scan code, so the host injects the key the
    /// sender's layout expects; `key` carries the virtual-key value.
    pub fn key_with_scan(&mut self, key: i32, down: bool, scan_code: u32, extended: bool) -> bool {
        if (!self.control && (down || !self.keys.contains(&key)))
            || !self.connected()
            || !(0..=255).contains(&key)
        {
            return false;
        }
        let mut action = RemoteAction {
            payload: Payload::Keyboard(Key {
                key_value: key as u64,
                scan_code,
                extended,
                flag: if down {
                    KeyFlag::KeyDown
                } else {
                    KeyFlag::KeyUp
                },
            }),
            ..RemoteAction::default()
        };
        self.modifier_swap.apply(
            &mut action,
            self.modifier_swap_enabled && macos_modifier_swap::applies_to(self.host_platform),
        );
        if down {
            self.keys.insert(key);
        }
        let sent = self.send_input(cacrremote_wire::constants::KEYBOARD_STREAM, &action);
        if sent && !down {
            self.keys.remove(&key);
        }
        sent
    }

    pub fn release_action_input(&mut self) {
        let buttons = self.buttons.clone();
        for button in buttons {
            if !self.action_buttons.contains(&button) {
                self.pointer(self.pointer.0, self.pointer.1, button + 1, 0);
            }
        }
        let keys: Vec<i32> = self.keys.iter().rev().copied().collect();
        for key in keys {
            if !self.action_keys.contains(&key) {
                self.key(key, false);
            }
        }
    }

    pub fn pointer(&mut self, x: f32, y: f32, flag: i32, wheel: i32) -> bool {
        let releasing =
            (2..=6).contains(&flag) && flag & 1 == 0 && self.buttons.contains(&(flag - 1));
        if (!self.control && !releasing)
            || !self.connected()
            || !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
            || !(0..=8).contains(&flag)
            || wheel.unsigned_abs() > 1200
        {
            return false;
        }
        let action = RemoteAction {
            payload: Payload::Mouse(Mouse {
                x,
                y,
                s: wheel,
                flag: mouse_flag(flag),
                ..Mouse::default()
            }),
            ..RemoteAction::default()
        };
        self.pointer = (x, y);
        if (1..=6).contains(&flag) && flag & 1 == 1 {
            self.buttons.insert(flag);
        }
        let sent = self.send_input(cacrremote_wire::constants::MOUSE_STREAM, &action);
        if sent && (2..=6).contains(&flag) && flag & 1 == 0 {
            self.buttons.remove(&(flag - 1));
        }
        sent
    }

    pub fn request_remote(&mut self, method: &str, arguments: Value) -> u64 {
        if !self.connected() || self.remote_results.len() >= MAX_REMOTE_RESULTS {
            return 0;
        }
        let id = self.remote_sequence + 1;
        self.remote_sequence = id;
        self.remote_results.insert(id, None);
        let message = json!({
            "type": "automation",
            "version": 1,
            "id": id,
            "method": method,
            "arguments": arguments,
        })
        .to_string();
        if !self.send(CONTROL_STREAM, message.as_bytes()) {
            self.remote_results.remove(&id);
            return 0;
        }
        id
    }

    pub fn take_remote_result(&mut self, request: u64) -> Option<Value> {
        let value = self.remote_results.get(&request)?.clone()?;
        self.remote_results.remove(&request);
        Some(value)
    }

    pub fn forget_remote_request(&mut self, request: u64) {
        self.remote_results.remove(&request);
    }

    pub fn clipboard(&mut self, write: bool, text: &str) -> u64 {
        if !self.connected()
            || !self.control
            || !self.clipboard_ready
            || self.remote_results.len() >= MAX_REMOTE_RESULTS
            || self.remote_sequence >= u64::from(u32::MAX)
            || (write
                && !text.is_empty()
                && !web_clipboard::valid_text(text.as_bytes(), web_clipboard::MAX_TEXT_BYTES))
        {
            return 0;
        }
        let id = (self.remote_sequence + 1) as u32;
        self.remote_sequence += 1;
        self.remote_results.insert(u64::from(id), None);
        let stream = web_clipboard::STREAM;
        let sent = if write && !text.is_empty() {
            web_clipboard::send_text(text, id, 16 * 1024, |frame| self.send(stream, frame))
        } else {
            let kind = if write {
                web_clipboard::CLEAR
            } else {
                web_clipboard::READ
            };
            self.send(stream, &web_clipboard::frame(kind, id, 0, 0, &[]))
        };
        if !sent {
            self.remote_results.remove(&u64::from(id));
            return 0;
        }
        u64::from(id)
    }

    /// Drains native clipboard packets received on the legacy `clipboard`
    /// stream; the owner thread reassembles them into text.
    pub fn take_native_clipboard(&mut self) -> Vec<Vec<u8>> {
        self.native_clipboard.drain(..).collect()
    }

    /// Drains application signaling messages (announcements, presence).
    pub fn take_signal_messages(&mut self) -> Vec<Vec<u8>> {
        self.signal_messages.drain(..).collect()
    }

    /// Sends one application signaling message through the peer.
    pub fn send_signal_message(&self, message: &[u8]) -> bool {
        !message.is_empty()
            && message.len() <= MAX_SIGNAL_MESSAGE_BYTES
            && self
                .shared
                .transport
                .lock()
                .ok()
                .and_then(|transport| transport.as_ref().map(|t| t.signal(message)))
                .unwrap_or(false)
    }

    /// Sends one native clipboard packet to the host.
    pub fn send_native_clipboard(&self, packet: &[u8]) -> bool {
        !packet.is_empty()
            && packet.len() <= MAX_CLIPBOARD_BYTES
            && self.send(CLIPBOARD_STREAM, packet)
    }

    /// Queues local files for the host's receive directory; one is sent at a
    /// time, like the desktop manager. Returns how many paths were accepted.
    pub fn queue_files(&mut self, paths: &[PathBuf]) -> usize {
        if !self.connected() {
            return 0;
        }
        let mut accepted = 0;
        for path in paths {
            if self.push_queue.len() >= MAX_PUSH_FILES {
                break;
            }
            let Ok(metadata) = std::fs::metadata(path) else {
                continue;
            };
            if !metadata.is_file() || path.file_name().is_none() {
                continue;
            }
            self.push_queue.push_back(path.clone());
            accepted += 1;
        }
        accepted
    }

    /// Stops the outgoing file and drops everything still queued.
    pub fn cancel_files(&mut self) {
        self.push_queue.clear();
        if let Ok(push) = self.push.lock() {
            if let Some(session) = push.as_ref() {
                session.cancel_send();
            }
        }
    }

    pub fn file_progress(&self) -> FilePushProgress {
        self.push_progress
            .lock()
            .map(|progress| progress.clone())
            .unwrap_or_default()
    }

    fn push_session(&self) -> Arc<TransferSession> {
        let mut push = self
            .push
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(session) = push.as_ref() {
            return Arc::clone(session);
        }
        let shared = Arc::clone(&self.shared);
        let progress = Arc::clone(&self.push_progress);
        let session = Arc::new(TransferSession::new(
            Some(Arc::new(
                move |stream: &str, data: &[u8]| {
                    if shared.send(stream, data) {
                        0
                    } else {
                        -1
                    }
                },
            )),
            Some(Arc::new(
                move |name: &[u8], value: f64, sending: bool, _path: &Path| {
                    if let Ok(mut current) = progress.lock() {
                        *current = FilePushProgress {
                            name: String::from_utf8_lossy(name).into_owned(),
                            percent: value,
                            sending,
                        };
                    }
                },
            )),
            None,
            TransferOptions::default(),
        ));
        *push = Some(Arc::clone(&session));
        session
    }

    fn pump_push(&mut self, now: Instant) {
        let session = self
            .push
            .lock()
            .ok()
            .and_then(|push| push.as_ref().map(Arc::clone));
        if let Some(session) = session.as_ref() {
            session.pump(now);
        }
        if !self.connected() || self.push_queue.is_empty() {
            return;
        }
        if session.is_some_and(|session| session.sending()) {
            return;
        }
        let Some(path) = self.push_queue.pop_front() else {
            // INFALLIBLE: the queue was checked above on this thread.
            return;
        };
        let session = self.push_session();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        session.start(&path, name.as_bytes(), now);
    }

    /// Whether the host announced chunked clipboard text support.
    pub fn clipboard_chunked(&self) -> bool {
        self.clipboard_chunked
    }

    /// Remote host name from the latest host information, for history records.
    pub fn host_name(&self) -> String {
        self.host_name.clone()
    }

    pub fn host_platform(&self) -> HostPlatform {
        self.host_platform
    }

    pub fn files(&self, request: &Value) -> Result<Value, String> {
        if !self.connected() {
            return Err("NOT_READY".into());
        }
        let files = self.files.as_ref().ok_or("FILES_UNSUPPORTED")?;
        files.command(request)
    }

    pub fn begin_input(&mut self, acknowledge: bool) {
        self.action_keys = self.keys.clone();
        self.action_buttons = self.buttons.clone();
        for id in self.input_requests.drain(..) {
            self.remote_results.remove(&id);
        }
        self.input_result = "applied";
        self.input_ack_transport = self.input_acknowledged();
        self.input_ack_active = acknowledge && self.input_ack_transport;
    }

    fn send_input(&mut self, stream: &str, action: &RemoteAction) -> bool {
        if !self.input_ack_transport {
            return self.send(stream, action.to_json().as_bytes());
        }
        let Ok(arguments) = serde_json::from_str(&action.to_json()) else {
            return false;
        };
        let id = self.request_remote("input", arguments);
        if id == 0 {
            return false;
        }
        if self.input_ack_active {
            self.input_requests.push_back(id);
        } else {
            self.remote_results.remove(&id);
        }
        true
    }

    pub fn input_result(&mut self) -> &'static str {
        if !self.input_ack_active {
            return "unsupported";
        }
        while let Some(&request) = self.input_requests.front() {
            let Some(reply) = self.take_remote_result(request) else {
                break;
            };
            let applied = reply.get("ok").and_then(Value::as_bool) == Some(true)
                && reply
                    .get("result")
                    .and_then(|result| result.get("state"))
                    .and_then(Value::as_str)
                    == Some("applied");
            if !applied {
                self.input_result = "failed";
            }
            self.input_requests.pop_front();
        }
        if self.input_requests.is_empty() {
            self.input_result
        } else {
            "pending"
        }
    }

    pub fn input_acknowledged(&self) -> bool {
        self.remote_capabilities["input_ack"].as_bool() == Some(true)
    }

    pub fn take_frame(&self, recycle: Option<&mut Vec<u8>>) -> Option<DecodedFrame> {
        self.shared.data.lock().ok()?.frames.take(recycle)
    }

    pub fn connected(&self) -> bool {
        self.state == "connected" && self.shared.connected.load(Ordering::Relaxed)
    }

    pub fn control_enabled(&self) -> bool {
        self.control
    }

    pub fn preview_accepted(&self) -> bool {
        self.preview_accepted
    }

    pub fn supports_preview_fps15(&self) -> bool {
        self.fps15
    }

    pub fn finished(&self) -> bool {
        self.state == "failed" || self.state == "closed"
    }

    pub fn generation(&self) -> u64 {
        self.shared
            .data
            .lock()
            .map(|state| state.generation)
            .unwrap_or(0)
    }

    pub fn status(&self) -> Value {
        let displays: Vec<Value> = self
            .displays
            .iter()
            .enumerate()
            .map(|(index, display)| {
                json!({
                    "index": index,
                    "name": display.name,
                    "left": display.left,
                    "top": display.top,
                    "right": display.right,
                    "bottom": display.bottom,
                })
            })
            .collect();
        let resolution_displays: Vec<Value> = self
            .resolution_displays
            .iter()
            .map(|display| {
                let modes: Vec<Value> = display
                    .modes
                    .iter()
                    .map(|mode| json!({"width": mode.width, "height": mode.height}))
                    .collect();
                json!({
                    "display_id": display.display_id,
                    "display_key": display.display_key,
                    "current": {
                        "width": display.current.width,
                        "height": display.current.height,
                    },
                    "modes": modes,
                    "pixel_size": display.pixel_size.map(|size| json!({
                        "width": size.width,
                        "height": size.height,
                    })),
                })
            })
            .collect();
        let display_resolution = json!({
            "supported": !self.resolution_displays.is_empty(),
            "displays": resolution_displays,
            "pending": self.resolution_pending,
            "failed": self.resolution_failed,
            "request_id": self.resolution_request.request_id,
        });
        let video_settings = json!({
            "supported": self.video_settings_supported,
            "quality": self.video_settings.quality,
            "frame_rate": self.video_settings.frame_rate,
            "preference": self.video_settings.preference,
            "pending": self.video_settings_pending,
            "failed": self.video_settings_failed,
            "save_failed": self.video_settings_save_failed,
            "request_id": self.video_settings.request_id,
            "applied": {
                "quality": self.applied_video_settings.quality,
                "frame_rate": self.applied_video_settings.frame_rate,
                "preference": self.applied_video_settings.preference,
            },
            "frame_rates": VIDEO_FRAME_RATES,
        });
        let Ok(state) = self.shared.data.lock() else {
            return Value::Null;
        };
        let frames = state.frames.stats();
        json!({
            "state": self.state,
            "client_id": self.client_id,
            "device": self.device,
            "error": self.error,
            "generation": state.generation,
            "control": self.control,
            "held_key_codes": self.keys,
            "held_mouse_flags": self.buttons,
            "displays": displays,
            "platform": self.host_platform.name(),
            "display": self.options.display,
            "text_input": self.text_supported,
            "audio": {
                "enabled": state.audio_enabled,
                "sample_rate": 48000,
                "channels": 1,
                "format": "s16le",
                "received": state.audio_sequence,
                "dropped": state.audio_dropped,
            },
            "microphone": {
                "supported": self.microphone_supported,
                "state": microphone_state_name(self.microphone_state),
                "pending": self.microphone_pending,
                "active": self.microphone_active,
                "request_id": self.microphone_request,
                "error": self.microphone_error,
            },
            "capabilities": self.remote_capabilities,
            "clipboard_ready": self.clipboard_ready,
            "preview_supported": self.preview_supported,
            "preview_resolution_supported": self.resolution,
            "preview_bitrate_supported": self.bandwidth,
            "preview_fps15_supported": self.fps15,
            "high_frame_rate_supported": self.high_frame_rate,
            "preview_request": self.preview_request,
            "preview_ack": self.preview_ack,
            "preview_accepted": self.preview_accepted,
            "preview_width": self.options.preview_width,
            "preview_fps": self.options.fps,
            "preview_height": self.options.preview_height,
            "preview_quality": self.options.quality,
            "preview_bitrate_bps": self.options.max_bitrate_bps,
            "display_resolution": display_resolution,
            "video_settings": video_settings,
            "native_video_decoder": state.network.video_decoder,
            "frames": {
                "received": frames.received,
                "replaced": frames.replaced,
                "invalid": frames.invalid,
                "pending": u8::from(frames.pending),
            },
            "video_output": {
                "enabled": state.video.output_enabled(),
                "received": state.video.received(),
                "queued": state.video.queued_frames(),
                "queued_bytes": state.video.queued_bytes(),
                "waiting_keyframe": state.video.waiting_keyframe(),
                "has_sps": state.video.has_parameter_sets(),
                "has_pps": state.video.has_parameter_sets(),
            },
            "network": {
                "video_bps": state.network.video_inbound_bitrate,
                "inbound_bps": state.network.total_inbound_bitrate,
                "outbound_bps": state.network.total_outbound_bitrate,
                "rtt_ms": state.network.rtt_ms,
                "srtp": state.network.srtp,
                // MiniRTC enum order: P2P 0, Relay 1, Unknown 2.
                "traversal": match state.traversal {
                    TraversalMode::Direct => 0,
                    TraversalMode::Relay => 1,
                    TraversalMode::Unknown => 2,
                },
                "local_endpoint": state.network.local_endpoint,
                "remote_endpoint": state.network.remote_endpoint,
            },
        })
    }
}

fn mouse_flag(flag: i32) -> MouseFlag {
    match flag {
        0 => MouseFlag::Move,
        1 => MouseFlag::LeftDown,
        2 => MouseFlag::LeftUp,
        3 => MouseFlag::RightDown,
        4 => MouseFlag::RightUp,
        5 => MouseFlag::MiddleDown,
        6 => MouseFlag::MiddleUp,
        7 => MouseFlag::WheelVertical,
        8 => MouseFlag::WheelHorizontal,
        _ => MouseFlag::Move,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        sent: Mutex<Vec<(String, String)>>,
        packets: Mutex<Vec<(String, Vec<u8>)>>,
        joined: Mutex<Vec<String>>,
        keyframes: Mutex<Vec<(String, String)>>,
        signals: Mutex<Vec<String>>,
        audio: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl Transport for Recorder {
        fn join(&self, transmission_id: &str) -> bool {
            self.joined.lock().unwrap().push(transmission_id.into());
            true
        }

        fn leave(&self, _transmission_id: &str) {}

        fn send(&self, stream: &str, payload: &[u8]) -> bool {
            self.sent
                .lock()
                .unwrap()
                .push((stream.into(), String::from_utf8_lossy(payload).into()));
            self.packets
                .lock()
                .unwrap()
                .push((stream.into(), payload.to_vec()));
            true
        }

        fn request_video_keyframe(&self, device: &str, stream: &str) {
            self.keyframes
                .lock()
                .unwrap()
                .push((device.into(), stream.into()));
        }

        fn signal(&self, message: &[u8]) -> bool {
            self.signals
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(message).into());
            true
        }

        fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
            self.audio
                .lock()
                .unwrap()
                .push((stream.into(), pcm.to_vec()));
            true
        }
    }

    struct Harness {
        session: ControllerSession,
        recorder: Arc<Recorder>,
        callbacks: SessionCallbacks,
    }

    fn harness() -> Harness {
        let session = ControllerSession::new();
        let callbacks = session.callbacks();
        let recorder = Arc::new(Recorder::default());
        Harness {
            session,
            recorder,
            callbacks,
        }
    }

    impl Harness {
        fn connect(&mut self) {
            self.session
                .connect(
                    SessionOptions {
                        log_directory: "/tmp".into(),
                        ..SessionOptions::default()
                    },
                    "123456789".into(),
                    "secret".into(),
                    Box::new(ArcTransport(Arc::clone(&self.recorder))),
                )
                .expect("connect");
            self.callbacks
                .signal(SignalStatus::Connected, "cli-123456789");
            self.session.tick(Instant::now());
            self.callbacks.connection(ConnectionStatus::Connected);
            self.session.tick(Instant::now());
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.recorder.sent.lock().unwrap().clone()
        }

        fn packets(&self) -> Vec<(String, Vec<u8>)> {
            self.recorder.packets.lock().unwrap().clone()
        }

        fn last_control(&self) -> Value {
            let sent = self.sent();
            let (_, payload) = sent
                .iter()
                .rev()
                .find(|(stream, _)| stream == CONTROL_STREAM)
                .expect("control message");
            serde_json::from_str(payload).expect("json")
        }

        fn controls(&self, kind: i64) -> Vec<Value> {
            self.sent()
                .iter()
                .filter(|(stream, _)| stream == CONTROL_STREAM)
                .filter_map(|(_, payload)| serde_json::from_str::<Value>(payload).ok())
                .filter(|value| value["type"].as_i64() == Some(kind))
                .collect()
        }
    }

    const VIDEO_SETTINGS_TYPE: i64 = 11;
    const DISPLAY_RESOLUTION_TYPE: i64 = 15;

    fn resolution(width: i32, height: i32) -> DisplayResolution {
        DisplayResolution { width, height }
    }

    fn host_action(displays: Vec<DisplayResolutionInfo>) -> RemoteAction {
        host_action_for(HostPlatform::MacOS, displays)
    }

    fn host_action_for(
        platform: HostPlatform,
        displays: Vec<DisplayResolutionInfo>,
    ) -> RemoteAction {
        let mut action = make_host_information(
            "Host",
            &[HostDisplay {
                name: "Main".into(),
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }],
            false,
            "1.0",
            platform,
        );
        if let Payload::HostInformation(info) = &mut action.payload {
            info.supports_video_settings = true;
            info.supports_deskhub_preview = true;
        }
        action.display_resolutions = displays;
        action
    }

    fn feed(harness: &mut Harness, action: RemoteAction) {
        harness
            .callbacks
            .data(action.to_json().as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
    }

    fn video_status(
        request_id: u32,
        quality: i32,
        frame_rate: i32,
        preference: i32,
        accepted: bool,
    ) -> RemoteAction {
        RemoteAction {
            payload: Payload::VideoSettingsStatus(VideoSettings {
                quality,
                frame_rate,
                preference,
                request_id,
                accepted,
            }),
            ..RemoteAction::default()
        }
    }

    fn display_info(current: DisplayResolution) -> DisplayResolutionInfo {
        DisplayResolutionInfo {
            display_id: 0,
            display_key: "d0".into(),
            current,
            modes: vec![resolution(1280, 720), resolution(1920, 1080)],
            pixel_size: None,
        }
    }

    fn resolution_status(
        request_id: u32,
        resolution: DisplayResolution,
        accepted: bool,
        displays: Vec<DisplayResolutionInfo>,
    ) -> RemoteAction {
        RemoteAction {
            payload: Payload::DisplayResolutionStatus(DisplayResolutionChange {
                display_id: 0,
                display_key: "d0".into(),
                resolution,
                request_id,
                accepted,
            }),
            display_resolutions: displays,
            ..RemoteAction::default()
        }
    }

    /// `Box<dyn Transport>` needs an owned handle; `Arc` delegates.
    struct ArcTransport(Arc<Recorder>);

    impl Transport for ArcTransport {
        fn join(&self, transmission_id: &str) -> bool {
            self.0.join(transmission_id)
        }
        fn leave(&self, transmission_id: &str) {
            self.0.leave(transmission_id);
        }
        fn send(&self, stream: &str, payload: &[u8]) -> bool {
            self.0.send(stream, payload)
        }
        fn request_video_keyframe(&self, device: &str, stream: &str) {
            self.0.request_video_keyframe(device, stream);
        }
        fn signal(&self, message: &[u8]) -> bool {
            self.0.signal(message)
        }
        fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
            self.0.send_audio(stream, pcm)
        }
    }

    #[test]
    fn the_session_joins_with_the_device_and_credential() {
        let mut harness = harness();
        harness.connect();
        assert_eq!(
            harness.recorder.joined.lock().unwrap().as_slice(),
            ["123456789@secret"]
        );
        assert!(harness.session.connected());
        assert!(harness.session.credential.is_empty());
    }

    #[test]
    fn a_device_trust_challenge_is_answered_with_a_proof() {
        let mut harness = harness();
        harness.connect();
        let seed = DeviceTrustIdentity::generate_private_key();
        let identity = DeviceTrustIdentity::from_seed(&seed).expect("identity");
        harness
            .session
            .set_device_trust(Some(identity), "123456789", "Controller");
        let nonce = "00".repeat(32);
        let challenge =
            format!(r#"{{"type":"device_trust_challenge","version":1,"nonce":"{nonce}"}}"#);
        harness.callbacks.data(challenge.as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        let (stream, payload) = harness
            .packets()
            .into_iter()
            .rev()
            .find(|(stream, _)| stream == CONTROL_STREAM)
            .expect("proof packet");
        assert_eq!(stream, CONTROL_STREAM);
        let proof: Value = serde_json::from_slice(&payload).expect("proof json");
        assert_eq!(proof["type"], "device_trust_proof");
        assert_eq!(proof["nonce"], nonce);
        assert_eq!(proof["device_id"], "123456789");
        assert_eq!(proof["supports_rejection_notice"], true);
        assert_eq!(proof["signature"].as_str().unwrap_or_default().len(), 128);
    }

    #[test]
    fn a_rejection_notice_fails_the_session() {
        let mut harness = harness();
        harness.connect();
        harness.callbacks.data(
            br#"{"type":"device_trust_rejected","reason":"public_key_not_trusted"}"#,
            CONTROL_STREAM,
        );
        harness.session.tick(Instant::now());
        assert!(!harness.session.connected());
        assert_eq!(harness.session.error, "public_key_not_trusted");
    }

    #[test]
    fn connect_validates_identity_and_options() {
        let mut harness = harness();
        let options = SessionOptions {
            log_directory: "/tmp".into(),
            ..SessionOptions::default()
        };
        let recorder = Arc::clone(&harness.recorder);
        let err = harness
            .session
            .connect(
                options.clone(),
                "12345678".into(),
                "secret".into(),
                Box::new(ArcTransport(recorder)),
            )
            .unwrap_err();
        assert_eq!(err, "device ID must contain 9 digits");
        let recorder = Arc::clone(&harness.recorder);
        let err = harness
            .session
            .connect(
                SessionOptions {
                    log_directory: String::new(),
                    ..options.clone()
                },
                "123456789".into(),
                "secret".into(),
                Box::new(ArcTransport(recorder)),
            )
            .unwrap_err();
        assert_eq!(err, "invalid server, log directory or display index");
        let recorder = Arc::clone(&harness.recorder);
        let err = harness
            .session
            .connect(
                SessionOptions {
                    proxy_username: "user".into(),
                    ..options
                },
                "123456789".into(),
                "secret".into(),
                Box::new(ArcTransport(recorder)),
            )
            .unwrap_err();
        assert_eq!(err, "proxy credentials require a network proxy");
    }

    #[test]
    fn a_non_cli_identity_fails_the_session() {
        let mut harness = harness();
        harness
            .session
            .connect(
                SessionOptions {
                    log_directory: "/tmp".into(),
                    ..SessionOptions::default()
                },
                "123456789".into(),
                "secret".into(),
                Box::new(ArcTransport(Arc::clone(&harness.recorder))),
            )
            .unwrap();
        harness
            .callbacks
            .signal(SignalStatus::Connected, "host-123456789");
        harness.session.tick(Instant::now());
        assert_eq!(harness.session.status()["state"], "failed");
        assert_eq!(
            harness.session.status()["error"],
            "cli_identity_not_supported"
        );
    }

    #[test]
    fn connecting_sends_host_information_and_requests_capabilities() {
        let mut harness = harness();
        harness.connect();
        let sent = harness.sent();
        assert!(sent.iter().any(|(stream, _)| stream == CONTROL_STREAM));
        let hello = sent
            .iter()
            .find_map(|(stream, payload)| {
                (stream == CONTROL_STREAM)
                    .then_some(payload)
                    .filter(|payload| {
                        payload.starts_with("{\"type\":3") || payload.contains("\"host_name\"")
                    })
            })
            .expect("host information");
        assert!(hello.contains("CaCrRemote CLI"));
        let capability = sent
            .iter()
            .find(|(_, payload)| payload.contains("\"capabilities\""))
            .expect("capability request");
        assert!(capability.1.contains("\"automation\""));
    }

    #[test]
    fn capabilities_enable_clipboard_and_files() {
        let mut harness = harness();
        harness.connect();
        let request = harness
            .sent()
            .iter()
            .find(|(_, payload)| payload.contains("\"capabilities\""))
            .and_then(|(_, payload)| serde_json::from_str::<Value>(payload).ok())
            .expect("request");
        let id = request["id"].as_u64().expect("id");
        let reply = json!({
            "type": "automation_result",
            "version": 1,
            "id": id,
            "ok": true,
            "result": {"input_ack": true, "clipboard": true, "files": true},
        })
        .to_string();
        harness.callbacks.data(reply.as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        assert!(harness.session.input_acknowledged());
        assert!(harness
            .sent()
            .iter()
            .any(|(stream, _)| stream == web_clipboard::STREAM));
        assert!(harness.session.files.is_some());
    }

    #[test]
    fn host_information_seeds_displays_and_requests_a_preview() {
        let mut harness = harness();
        harness.connect();
        let mut action = make_host_information(
            "Host",
            &[HostDisplay {
                name: "Main".into(),
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }],
            false,
            "1.0",
            HostPlatform::Windows,
        );
        if let Payload::HostInformation(info) = &mut action.payload {
            info.supports_deskhub_preview = true;
            info.supports_deskhub_resolution = true;
            info.supports_text_input = true;
        }
        harness
            .callbacks
            .data(action.to_json().as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        let status = harness.session.status();
        assert_eq!(status["platform"], "windows");
        assert_eq!(status["displays"][0]["name"], "Main");
        assert_eq!(status["preview_supported"], true);
        assert_eq!(status["preview_request"], 1);
        let preview = harness.last_control();
        assert_eq!(preview["type"], "deskhub_preview");
        assert_eq!(preview["fps"], 8);
        assert_eq!(preview["width"], 1920);
    }

    #[test]
    fn host_information_negotiates_video_settings_once() {
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, host_action(Vec::new()));
        let status = harness.session.status();
        assert_eq!(status["video_settings"]["supported"], true);
        assert_eq!(status["video_settings"]["pending"], true);
        assert_eq!(status["video_settings"]["request_id"], 1);
        let settings = harness.controls(VIDEO_SETTINGS_TYPE);
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0]["video_settings"]["quality"], 2);
        assert_eq!(settings[0]["video_settings"]["frame_rate"], 60);
        assert_eq!(settings[0]["video_settings"]["preference"], 1);
        feed(&mut harness, host_action(Vec::new()));
        assert_eq!(harness.controls(VIDEO_SETTINGS_TYPE).len(), 1);
        // The automatic request is applied but never persisted.
        feed(&mut harness, video_status(1, 1, 30, 0, true));
        let status = harness.session.status();
        assert_eq!(status["video_settings"]["pending"], false);
        assert_eq!(status["video_settings"]["frame_rate"], 30);
        assert!(harness.session.take_video_settings_confirmation().is_none());
    }

    #[test]
    fn video_settings_changes_are_gated_and_confirmed() {
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, host_action(Vec::new()));
        // Replies outside the open request window are ignored.
        feed(&mut harness, video_status(0, 0, 30, 0, true));
        feed(&mut harness, video_status(2, 0, 30, 0, true));
        assert_eq!(harness.session.status()["video_settings"]["pending"], true);
        feed(&mut harness, video_status(1, 2, 60, 1, true));
        // Frame rates above 60 require the host's high-frame-rate support.
        assert!(!harness
            .session
            .change_video_settings(0, 120, 0, Instant::now()));
        assert!(harness
            .session
            .change_video_settings(0, 30, 2, Instant::now()));
        assert_eq!(harness.session.status()["video_settings"]["request_id"], 2);
        feed(&mut harness, video_status(2, 1, 30, 2, false));
        let status = harness.session.status();
        assert_eq!(status["video_settings"]["failed"], true);
        assert_eq!(status["video_settings"]["frame_rate"], 60);
        assert_eq!(status["video_settings"]["request_id"], 2);
        assert!(harness
            .session
            .change_video_settings(1, 30, 2, Instant::now()));
        feed(&mut harness, video_status(3, 1, 30, 2, true));
        let confirmed = harness
            .session
            .take_video_settings_confirmation()
            .expect("confirmation");
        assert_eq!(confirmed.quality, 1);
        assert_eq!(confirmed.frame_rate, 30);
        assert_eq!(confirmed.preference, 2);
        assert_eq!(confirmed.request_id, 0);
        assert!(!confirmed.accepted);
        assert!(harness.session.take_video_settings_confirmation().is_none());
        let status = harness.session.status();
        assert_eq!(status["video_settings"]["pending"], false);
        assert_eq!(status["video_settings"]["quality"], 1);
    }

    #[test]
    fn resolution_changes_wait_for_the_matching_status() {
        let mut harness = harness();
        harness.connect();
        feed(
            &mut harness,
            host_action(vec![display_info(resolution(1920, 1080))]),
        );
        let status = harness.session.status();
        assert_eq!(status["display_resolution"]["supported"], true);
        assert_eq!(
            status["display_resolution"]["displays"][0]["current"]["width"],
            1920
        );
        assert!(harness
            .session
            .change_resolution(0, 1280, 720, Instant::now()));
        let sent = harness.controls(DISPLAY_RESOLUTION_TYPE);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["display_resolution"]["request_id"], 1);
        assert_eq!(sent[0]["display_resolution"]["width"], 1280);
        assert_eq!(
            harness.session.status()["display_resolution"]["pending"],
            true
        );
        // One request at a time, and the mode must be advertised by the host.
        assert!(!harness
            .session
            .change_resolution(0, 1920, 1080, Instant::now()));
        // A reply to another request is ignored.
        feed(
            &mut harness,
            resolution_status(
                2,
                resolution(1280, 720),
                true,
                vec![display_info(resolution(1280, 720))],
            ),
        );
        assert_eq!(
            harness.session.status()["display_resolution"]["pending"],
            true
        );
        feed(
            &mut harness,
            resolution_status(
                1,
                resolution(1280, 720),
                true,
                vec![display_info(resolution(1280, 720))],
            ),
        );
        let status = harness.session.status();
        assert_eq!(status["display_resolution"]["pending"], false);
        let preference = harness
            .session
            .take_resolution_preference()
            .expect("preference");
        assert_eq!(preference.display_key, "d0");
        assert_eq!(preference.resolution, resolution(1280, 720));
        assert!(harness.session.take_resolution_preference().is_none());
        // Picking the current mode records the preference without a request.
        assert!(harness
            .session
            .change_resolution(0, 1280, 720, Instant::now()));
        assert_eq!(harness.controls(DISPLAY_RESOLUTION_TYPE).len(), 1);
        assert!(harness.session.take_resolution_preference().is_some());
    }

    #[test]
    fn resolution_requests_expire_and_report_failure() {
        let mut harness = harness();
        harness.connect();
        feed(
            &mut harness,
            host_action(vec![display_info(resolution(1920, 1080))]),
        );
        let now = Instant::now();
        assert!(harness.session.change_resolution(0, 1280, 720, now));
        harness.session.tick(now + Duration::from_secs(9));
        assert_eq!(
            harness.session.status()["display_resolution"]["pending"],
            true
        );
        harness.session.tick(now + Duration::from_secs(11));
        let status = harness.session.status();
        assert_eq!(status["display_resolution"]["pending"], false);
        assert_eq!(status["display_resolution"]["failed"], true);
        // A failed request can be retried with a fresh id.
        assert!(harness
            .session
            .change_resolution(0, 1280, 720, now + Duration::from_secs(12)));
        let sent = harness.controls(DISPLAY_RESOLUTION_TYPE);
        assert_eq!(sent.last().unwrap()["display_resolution"]["request_id"], 2);
        feed(
            &mut harness,
            resolution_status(
                2,
                resolution(1280, 720),
                false,
                vec![display_info(resolution(1920, 1080))],
            ),
        );
        assert_eq!(
            harness.session.status()["display_resolution"]["failed"],
            true
        );
    }

    #[test]
    fn input_is_gated_by_control_and_tracks_held_state() {
        let mut harness = harness();
        harness.connect();
        assert!(!harness.session.key(65, true));
        assert!(!harness.session.pointer(0.5, 0.5, 1, 0));

        harness.session.set_control(true);
        assert!(harness.session.key(65, true));
        assert!(harness.session.key_pressed(65));
        assert!(harness.session.pointer(0.25, 0.75, 1, 0));
        assert!(harness.session.button_pressed(1));

        harness.session.release_input();
        assert!(!harness.session.has_pressed_input());
        // Releasing while control is off still sends the button-up.
        assert!(harness.session.pointer(0.25, 0.75, 2, 0));
    }

    #[test]
    fn key_with_scan_carries_the_physical_key_to_the_host() {
        let mut harness = harness();
        harness.connect();
        harness.session.set_control(true);
        assert!(harness.session.key_with_scan(0x41, true, 0x1e, false));
        let last_key = harness
            .sent()
            .iter()
            .rev()
            .filter(|(stream, _)| stream == cacrremote_wire::constants::KEYBOARD_STREAM)
            .find_map(|(_, payload)| serde_json::from_str::<Value>(payload).ok())
            .expect("keyboard packet");
        assert_eq!(last_key["keyboard"]["key_value"], 0x41);
        assert_eq!(last_key["keyboard"]["scan_code"], 0x1e);
        assert_eq!(last_key["keyboard"]["extended"], false);
        assert_eq!(last_key["keyboard"]["flag"], 0);
    }

    #[test]
    fn macos_modifier_swap_rewrites_sent_keyboard_actions() {
        if !macos_modifier_swap::SUPPORTED {
            return;
        }
        let remote = if cfg!(target_os = "macos") {
            HostPlatform::Windows
        } else {
            HostPlatform::MacOS
        };
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, host_action_for(remote, Vec::new()));
        harness.session.set_control(true);
        harness.session.set_macos_modifier_swap(true);

        let last_key = |harness: &Harness| -> Value {
            harness
                .sent()
                .iter()
                .rev()
                .filter(|(stream, _)| stream == cacrremote_wire::constants::KEYBOARD_STREAM)
                .find_map(|(_, payload)| serde_json::from_str::<Value>(payload).ok())
                .expect("keyboard packet")
        };
        assert!(harness.session.key(0xA2, true));
        assert_eq!(last_key(&harness)["keyboard"]["key_value"], 0x5B);
        assert_eq!(last_key(&harness)["keyboard"]["extended"], true);

        // The release generated by release_input is remapped the same way.
        harness.session.release_input();
        assert_eq!(last_key(&harness)["keyboard"]["key_value"], 0x5B);
        assert_eq!(last_key(&harness)["keyboard"]["flag"], 1);
        assert!(!harness.session.key_pressed(0xA2));
    }

    #[test]
    fn automation_requests_round_trip() {
        let mut harness = harness();
        harness.connect();
        let id = harness.session.request_remote("status", Value::Null);
        assert_ne!(id, 0);
        assert!(harness.session.take_remote_result(id).is_none());
        let reply = json!({
            "type": "automation_result",
            "version": 1,
            "id": id,
            "ok": true,
            "result": {"state": "applied"},
        })
        .to_string();
        harness.callbacks.data(reply.as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        let result = harness.session.take_remote_result(id).expect("result");
        assert_eq!(result["ok"], true);
        assert!(harness.session.take_remote_result(id).is_none());
    }

    #[test]
    fn acknowledged_input_waits_for_the_remote_reply() {
        let mut harness = harness();
        harness.connect();
        let request = harness
            .sent()
            .iter()
            .find(|(_, payload)| payload.contains("\"capabilities\""))
            .and_then(|(_, payload)| serde_json::from_str::<Value>(payload).ok())
            .unwrap();
        let reply = json!({
            "type": "automation_result",
            "version": 1,
            "id": request["id"],
            "ok": true,
            "result": {"input_ack": true},
        })
        .to_string();
        harness.callbacks.data(reply.as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        harness.session.set_control(true);
        harness.session.begin_input(true);
        assert!(harness.session.key(65, true));
        assert_eq!(harness.session.input_result(), "pending");
        let pressed = harness
            .sent()
            .iter()
            .rev()
            .find_map(|(_, payload)| {
                serde_json::from_str::<Value>(payload)
                    .ok()
                    .filter(|value| value["method"] == "input")
            })
            .expect("input request");
        let ack = json!({
            "type": "automation_result",
            "version": 1,
            "id": pressed["id"],
            "ok": true,
            "result": {"state": "applied"},
        })
        .to_string();
        harness.callbacks.data(ack.as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        assert_eq!(harness.session.input_result(), "applied");
    }

    #[test]
    fn clipboard_round_trip_reports_text() {
        let mut harness = harness();
        harness.connect();
        harness.session.set_control(true);
        let ready = web_clipboard::frame(web_clipboard::READY, 0, web_clipboard::VERSION, 0, &[]);
        harness.callbacks.data(&ready, web_clipboard::STREAM);
        harness.session.tick(Instant::now());
        let id = harness.session.clipboard(false, "");
        assert_ne!(id, 0);
        let reply = web_clipboard::frame(web_clipboard::TEXT, id as u32, 5, 0, b"hello");
        harness.callbacks.data(&reply, web_clipboard::STREAM);
        harness.session.tick(Instant::now());
        let result = harness.session.take_remote_result(id).expect("text");
        assert_eq!(result["result"]["text"], "hello");
    }

    #[test]
    fn native_clipboard_packets_are_bounded_and_drain() {
        let mut harness = harness();
        harness.connect();
        harness.callbacks.data(b"hello", CLIPBOARD_STREAM);
        harness.session.tick(Instant::now());
        assert_eq!(
            harness.session.take_native_clipboard(),
            vec![b"hello".to_vec()]
        );

        // Oversized legacy packets are refused at the callback boundary.
        let oversized = vec![b'x'; MAX_CLIPBOARD_BYTES + 1];
        harness.callbacks.data(&oversized, CLIPBOARD_STREAM);
        harness.session.tick(Instant::now());
        assert!(harness.session.take_native_clipboard().is_empty());

        // Web clipboard frames never reach the native queue.
        let ready = web_clipboard::frame(web_clipboard::READY, 0, web_clipboard::VERSION, 0, &[]);
        harness.callbacks.data(&ready, web_clipboard::STREAM);
        harness.session.tick(Instant::now());
        assert!(harness.session.take_native_clipboard().is_empty());

        // The owner queue is bounded; excess chunks are dropped.
        let packet = vec![b'x'; 16 * 1024];
        for _ in 0..(MAX_NATIVE_CLIPBOARD_PACKETS / MAX_EVENTS + 1) {
            for _ in 0..MAX_EVENTS {
                harness.callbacks.data(&packet, CLIPBOARD_STREAM);
            }
            harness.session.tick(Instant::now());
        }
        assert_eq!(
            harness.session.take_native_clipboard().len(),
            MAX_NATIVE_CLIPBOARD_PACKETS
        );
    }

    #[test]
    fn native_clipboard_sends_on_the_legacy_stream() {
        let mut harness = harness();
        harness.connect();
        assert!(harness.session.send_native_clipboard(b"hello"));
        assert!(harness
            .sent()
            .iter()
            .any(|(stream, payload)| stream == CLIPBOARD_STREAM && payload == "hello"));
        assert!(!harness.session.send_native_clipboard(b""));
        assert!(!harness
            .session
            .send_native_clipboard(&vec![b'x'; MAX_CLIPBOARD_BYTES + 1]));
        harness.session.disconnect();
        assert!(!harness.session.send_native_clipboard(b"after"));
    }

    #[test]
    fn signal_messages_are_bounded_and_use_the_transport() {
        let mut harness = harness();
        harness.connect();
        harness
            .callbacks
            .signal_message(br#"{"type":"announcements"}"#);
        harness
            .callbacks
            .signal_message(&vec![b'x'; MAX_SIGNAL_MESSAGE_BYTES + 1]);
        harness.session.tick(Instant::now());
        let messages = harness.session.take_signal_messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0], br#"{"type":"announcements"}"#);
        assert!(harness.session.take_signal_messages().is_empty());

        assert!(harness
            .session
            .send_signal_message(br#"{"type":"client_info"}"#));
        assert!(!harness.session.send_signal_message(b""));
        assert_eq!(
            harness.recorder.signals.lock().unwrap().as_slice(),
            [r#"{"type":"client_info"}"#]
        );
    }

    #[test]
    fn a_callback_overflow_fails_before_any_queued_event_runs() {
        let mut harness = harness();
        harness.connect();
        for _ in 0..MAX_EVENTS {
            harness.callbacks.connection(ConnectionStatus::Gathering);
        }
        // The queue is full, so the next callback only flags the overflow.
        harness.callbacks.connection(ConnectionStatus::Gathering);
        harness.session.tick(Instant::now());
        assert_eq!(harness.session.status()["state"], "failed");
        assert_eq!(harness.session.status()["error"], "control_event_overflow");
    }

    #[test]
    fn host_information_reports_chunked_clipboard_support() {
        let mut harness = harness();
        harness.connect();
        assert!(!harness.session.clipboard_chunked());

        let mut action = make_host_information(
            "Host",
            &[HostDisplay {
                name: "Main".into(),
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }],
            false,
            "1.0",
            HostPlatform::MacOS,
        );
        if let Payload::HostInformation(info) = &mut action.payload {
            info.supports_chunked_clipboard_text = true;
        }
        harness
            .callbacks
            .data(action.to_json().as_bytes(), CONTROL_STREAM);
        harness.session.tick(Instant::now());
        assert!(harness.session.clipboard_chunked());

        // The controller announces the same capability in its own hello.
        let (_, hello) = harness
            .sent()
            .into_iter()
            .find(|(stream, _)| stream == CONTROL_STREAM)
            .expect("hello");
        let action = RemoteAction::from_json(&hello).expect("hello json");
        let Payload::HostInformation(info) = action.payload else {
            panic!("expected host information");
        };
        assert!(info.supports_chunked_clipboard_text);
    }

    #[test]
    fn remembered_display_modes_are_sent_in_the_hello() {
        let mut harness = harness();
        let preference = DisplayResolutionPreference {
            display_key: "d0".into(),
            resolution: DisplayResolution {
                width: 1280,
                height: 720,
            },
            pixel_size: None,
        };
        harness
            .session
            .set_preferred_display_resolutions(vec![preference.clone()]);
        harness.connect();
        let (_, hello) = harness
            .sent()
            .into_iter()
            .find(|(stream, _)| stream == CONTROL_STREAM)
            .expect("hello");
        let action = RemoteAction::from_json(&hello).expect("hello json");
        assert_eq!(action.preferred_display_resolutions, vec![preference]);
    }

    #[test]
    fn audio_frames_are_bounded_and_drain() {
        let mut harness = harness();
        harness.connect();
        harness.callbacks.audio(&[0u8; 8], AUDIO_STREAM);
        assert!(harness.session.take_audio().is_none());

        harness.session.set_audio(true).unwrap();
        let pcm = vec![1u8; 960];
        for _ in 0..(MAX_AUDIO_BYTES / 960 + 2) {
            harness.callbacks.audio(&pcm, AUDIO_STREAM);
        }
        let mut frames = 0;
        while harness.session.take_audio().is_some() {
            frames += 1;
        }
        assert_eq!(frames, MAX_AUDIO_BYTES / 960);
    }

    const MICROPHONE_REQUEST_TYPE: i64 = 18;
    const MICROPHONE_STATUS_TYPE: i64 = 19;

    fn microphone_action(request_id: u32, state: MicrophoneState) -> RemoteAction {
        RemoteAction {
            payload: Payload::MicrophoneStatus(MicrophoneControl { request_id, state }),
            ..RemoteAction::default()
        }
    }

    fn feed_microphone_support(harness: &mut Harness) {
        let mut hello = host_action(Vec::new());
        if let Payload::HostInformation(info) = &mut hello.payload {
            info.supports_microphone = true;
        }
        feed(harness, hello);
    }

    #[test]
    fn microphone_sharing_follows_the_host_status() {
        let mut harness = harness();
        harness.connect();
        assert_eq!(
            harness.session.set_microphone(true),
            Err(String::from("NOT_SUPPORTED"))
        );
        feed_microphone_support(&mut harness);
        assert!(harness.session.microphone().supported);

        harness.session.set_microphone(true).expect("request");
        let view = harness.session.microphone();
        assert!(view.pending && !view.active);
        let requests = harness.controls(MICROPHONE_REQUEST_TYPE);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["microphone"]["state"], 1);
        let request = requests[0]["microphone"]["request_id"].as_u64().unwrap() as u32;
        assert!(request != 0);

        // A late reply for another request is ignored.
        feed(
            &mut harness,
            microphone_action(request.wrapping_add(1), MicrophoneState::Ready),
        );
        assert!(!harness.session.microphone().active);

        feed(
            &mut harness,
            microphone_action(request, MicrophoneState::Ready),
        );
        let view = harness.session.microphone();
        assert!(view.active && !view.pending);
        assert!(harness.session.send_microphone_frame(&[0u8; 960]));
        assert_eq!(harness.recorder.audio.lock().unwrap().len(), 1);

        harness.session.set_microphone(false).expect("stop");
        let off = harness
            .controls(MICROPHONE_REQUEST_TYPE)
            .pop()
            .expect("stop request");
        assert_eq!(off["microphone"]["request_id"], request);
        assert_eq!(off["microphone"]["state"], 0);
        assert!(!harness.session.microphone().active);
        assert!(!harness.session.send_microphone_frame(&[0u8; 960]));
    }

    #[test]
    fn a_busy_or_unavailable_host_stops_microphone_sharing() {
        let mut harness = harness();
        harness.connect();
        feed_microphone_support(&mut harness);
        for state in [MicrophoneState::Busy, MicrophoneState::Unavailable] {
            harness.session.set_microphone(true).expect("request");
            let request = harness.session.microphone().request_id;
            feed(&mut harness, microphone_action(request, state));
            let view = harness.session.microphone();
            assert_eq!(view.state, state);
            assert!(!view.active && !view.pending);
            assert_eq!(view.request_id, 0);
            let off = harness
                .controls(MICROPHONE_REQUEST_TYPE)
                .pop()
                .expect("stop request");
            assert_eq!(off["microphone"]["request_id"], request);
            assert_eq!(off["microphone"]["state"], 0);
        }
    }

    #[test]
    fn an_unanswered_microphone_request_times_out() {
        let mut harness = harness();
        harness.connect();
        feed_microphone_support(&mut harness);
        harness.session.set_microphone(true).expect("request");
        let request = harness.session.microphone().request_id;
        harness
            .session
            .tick(Instant::now() + Duration::from_secs(6));
        let view = harness.session.microphone();
        assert!(!view.pending && !view.active);
        assert_eq!(view.request_id, 0);
        assert_eq!(view.error, "connection_timeout");
        let off = harness
            .controls(MICROPHONE_REQUEST_TYPE)
            .pop()
            .expect("stop request");
        assert_eq!(off["microphone"]["request_id"], request);
    }

    #[test]
    fn a_windows_microphone_request_waits_for_the_driver() {
        let mut harness = harness();
        harness.connect();
        let mut hello = host_action_for(HostPlatform::Windows, Vec::new());
        if let Payload::HostInformation(info) = &mut hello.payload {
            info.supports_microphone = true;
        }
        feed(&mut harness, hello);
        assert_eq!(harness.session.host_platform(), HostPlatform::Windows);
        harness.session.set_microphone(true).expect("request");
        let started = Instant::now();
        // Windows hosts may install the audio driver and ask for elevation.
        harness.session.tick(started + Duration::from_secs(149));
        assert!(harness.session.microphone().pending);
        harness.session.tick(started + Duration::from_secs(151));
        let view = harness.session.microphone();
        assert!(!view.pending);
        assert_eq!(view.error, "connection_timeout");
    }

    #[test]
    fn a_local_capture_failure_stops_microphone_sharing() {
        let mut harness = harness();
        harness.connect();
        feed_microphone_support(&mut harness);
        harness.session.set_microphone(true).expect("request");
        let request = harness.session.microphone().request_id;
        feed(
            &mut harness,
            microphone_action(request, MicrophoneState::Ready),
        );
        assert!(harness.session.microphone().active);
        harness.session.microphone_failed("local_error");
        let view = harness.session.microphone();
        assert!(!view.active);
        assert_eq!(view.error, "local_error");
        assert_eq!(view.request_id, 0);
        let off = harness
            .controls(MICROPHONE_REQUEST_TYPE)
            .pop()
            .expect("stop request");
        assert_eq!(off["microphone"]["request_id"], request);
    }

    #[test]
    fn microphone_status_type_is_the_wire_value() {
        let request = microphone_action(3, MicrophoneState::Busy);
        assert_eq!(request.control_type() as i64, MICROPHONE_STATUS_TYPE);
    }

    #[test]
    fn decoded_frames_reach_the_latest_slot() {
        let mut harness = harness();
        harness.connect();
        let mut nv12 = vec![128u8; 2 * 2 * 3 / 2];
        nv12[4] = 128;
        nv12[5] = 128;
        harness
            .callbacks
            .video(2, 2, &nv12, &make_display_stream_id(0));
        let frame = harness.session.take_frame(None).expect("frame");
        assert_eq!((frame.width, frame.height), (2, 2));
        // A stream for another display is ignored.
        harness
            .callbacks
            .video(2, 2, &nv12, &make_display_stream_id(1));
        assert!(harness.session.take_frame(None).is_none());
    }

    #[test]
    fn signal_failures_move_the_session_to_failed() {
        let mut harness = harness();
        harness.connect();
        harness.callbacks.signal(SignalStatus::TlsCertError, "");
        harness.session.tick(Instant::now());
        assert_eq!(harness.session.status()["error"], "tls_certificate_error");

        let mut harness = super::tests::harness();
        harness.connect();
        harness
            .callbacks
            .connection(ConnectionStatus::IncorrectPassword);
        harness.session.tick(Instant::now());
        assert_eq!(harness.session.status()["error"], "incorrect_credential");
    }

    #[test]
    fn preview_settings_are_validated_and_sent() {
        let mut harness = harness();
        harness.connect();
        // Without host information the session has no preview support.
        assert!(harness.session.set_preview(8, 1920, 1080, -1, -1).is_ok());
        assert_eq!(
            harness
                .session
                .set_preview(144, 1920, 1080, 2, -1)
                .unwrap_err(),
            "VIDEO_SETTINGS_UNSUPPORTED"
        );
        assert_eq!(
            harness
                .session
                .set_preview(8, 1921, 1080, 2, -1)
                .unwrap_err(),
            "preview out of range"
        );
    }

    #[test]
    fn queue_files_requires_a_connection_and_regular_files() {
        let root =
            std::env::temp_dir().join(format!("cacrremote-push-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        let file = root.join("gate.bin");
        std::fs::write(&file, b"x").expect("file");

        let mut harness = harness();
        assert_eq!(harness.session.queue_files(std::slice::from_ref(&file)), 0);
        harness.connect();
        assert_eq!(harness.session.queue_files(std::slice::from_ref(&root)), 0);
        assert_eq!(harness.session.queue_files(&[]), 0);
        assert_eq!(harness.session.queue_files(&[file]), 1);
        // Nothing goes on the wire until the ticker pumps the queue.
        assert!(!harness
            .packets()
            .iter()
            .any(|(stream, _)| stream == FILE_STREAM));
    }

    #[test]
    fn queued_files_reach_the_host_and_report_completion() {
        use cacrremote_wire::file_transfer::{
            decode_file_chunk, encode_file_transfer_ack, FileTransferAck, FILE_ACK_MAGIC,
            FILE_FLAG_LAST,
        };

        let root =
            std::env::temp_dir().join(format!("cacrremote-push-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        let path = root.join("push.bin");
        let data = vec![9u8; 1000];
        std::fs::write(&path, &data).expect("file");

        let mut harness = harness();
        harness.connect();
        assert_eq!(harness.session.queue_files(&[path]), 1);
        let mut now = Instant::now();
        for _ in 0..20 {
            harness.session.tick(now);
            now += Duration::from_millis(10);
            let last = harness
                .packets()
                .into_iter()
                .rev()
                .find(|(stream, _)| stream == FILE_STREAM);
            let Some((_, packet)) = last else {
                continue;
            };
            let view = decode_file_chunk(&packet).expect("chunk");
            if view.header.flags & FILE_FLAG_LAST == 0 {
                continue;
            }
            harness.callbacks.data(
                &encode_file_transfer_ack(&FileTransferAck {
                    magic: FILE_ACK_MAGIC,
                    file_id: view.header.file_id,
                    acked_offset: view.header.total_size,
                    total_size: view.header.total_size,
                    flags: 1,
                }),
                FILE_FEEDBACK_STREAM,
            );
            harness.session.tick(now);
            break;
        }
        let progress = harness.session.file_progress();
        assert_eq!(progress.name, "push.bin");
        assert_eq!(progress.percent, 1.0);
        let chunk = harness
            .packets()
            .into_iter()
            .find(|(stream, _)| stream == FILE_STREAM)
            .expect("file chunk");
        let view = decode_file_chunk(&chunk.1).expect("chunk");
        assert_eq!(view.header.total_size, data.len() as u64);
        assert_eq!(view.payload, data.as_slice());
    }

    fn privacy_status(
        state: PrivacyState,
        revision: u32,
        local_unlock_revision: u32,
    ) -> RemoteAction {
        RemoteAction {
            payload: Payload::PrivacyStatus(PrivacyStatus {
                state,
                supported: true,
                input_block_supported: true,
                overlay_active: state == PrivacyState::On,
                revision,
                local_unlock_revision,
                ..PrivacyStatus::default()
            }),
            ..RemoteAction::default()
        }
    }

    #[test]
    fn older_privacy_revisions_never_roll_the_state_back() {
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, privacy_status(PrivacyState::On, 5, 0));
        let now = Instant::now();
        let view = harness.session.privacy(now);
        assert!(view.received);
        assert!(view.active);
        assert!(view.enabled);

        feed(&mut harness, privacy_status(PrivacyState::Off, 4, 0));
        let view = harness.session.privacy(Instant::now());
        assert_eq!(view.status.revision, 5);
        assert!(view.enabled);
    }

    #[test]
    fn unlock_notice_tracks_the_local_unlock_revision() {
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, privacy_status(PrivacyState::Off, 1, 0));
        feed(&mut harness, privacy_status(PrivacyState::Off, 2, 1));
        assert!(harness.session.privacy(Instant::now()).unlock_notice);

        harness.session.dismiss_privacy_unlock();
        assert!(!harness.session.privacy(Instant::now()).unlock_notice);

        // Re-enabling the screen clears the notice itself.
        feed(&mut harness, privacy_status(PrivacyState::Off, 3, 2));
        assert!(harness.session.privacy(Instant::now()).unlock_notice);
        feed(&mut harness, privacy_status(PrivacyState::On, 4, 2));
        assert!(!harness.session.privacy(Instant::now()).unlock_notice);
    }

    #[test]
    fn privacy_toggle_is_admitted_once_until_the_host_answers() {
        let mut harness = harness();
        harness.connect();
        harness.session.set_control(true);
        feed(&mut harness, privacy_status(PrivacyState::Off, 1, 0));

        let now = Instant::now();
        assert!(harness.session.toggle_privacy(false, now));
        let command = harness.last_control();
        assert_eq!(command["type"].as_i64(), Some(9));
        assert_eq!(command["privacy_command"]["flag"].as_i64(), Some(1));
        assert_eq!(
            command["privacy_command"]["block_local_input"].as_bool(),
            Some(true)
        );
        // A command in flight blocks a second click.
        assert!(!harness.session.toggle_privacy(false, now));

        feed(&mut harness, privacy_status(PrivacyState::On, 2, 0));
        let view = harness.session.privacy(Instant::now());
        assert!(view.enabled);
        assert!(view.can_toggle);
        assert!(harness.session.toggle_privacy(false, Instant::now()));
        assert_eq!(
            harness.last_control()["privacy_command"]["flag"].as_i64(),
            Some(2)
        );
    }

    #[test]
    fn a_direct_session_skips_login_and_reaches_connected() {
        let mut harness = harness();
        harness
            .session
            .connect_direct(
                SessionOptions {
                    log_directory: "/tmp".into(),
                    ..SessionOptions::default()
                },
                "host-peer".into(),
                Box::new(ArcTransport(Arc::clone(&harness.recorder))),
            )
            .expect("connect_direct");
        assert_eq!(harness.session.state, "connecting");
        harness.callbacks.connection(ConnectionStatus::Connected);
        harness.session.tick(Instant::now());
        assert!(harness.session.connected());
        assert!(harness.recorder.joined.lock().unwrap().is_empty());
        assert!(!harness.sent().is_empty());
    }

    #[test]
    fn a_registering_session_times_out_before_signaling_connects() {
        let mut harness = harness();
        harness
            .session
            .connect(
                SessionOptions {
                    log_directory: "/tmp".into(),
                    timeout: Duration::from_secs(10),
                    ..SessionOptions::default()
                },
                "123456789".into(),
                "secret".into(),
                Box::new(ArcTransport(Arc::clone(&harness.recorder))),
            )
            .expect("connect");
        let started = Instant::now();
        harness.session.tick(started + Duration::from_secs(9));
        assert_eq!(harness.session.status()["state"], "registering");
        harness.session.tick(started + Duration::from_secs(10));
        assert_eq!(harness.session.status()["state"], "failed");
        assert_eq!(harness.session.status()["error"], "signaling_timeout");
    }

    #[test]
    fn a_direct_session_times_out_before_the_peer_connects() {
        let mut harness = harness();
        harness
            .session
            .connect_direct(
                SessionOptions {
                    log_directory: "/tmp".into(),
                    timeout: Duration::from_secs(10),
                    ..SessionOptions::default()
                },
                "host-peer".into(),
                Box::new(ArcTransport(Arc::clone(&harness.recorder))),
            )
            .expect("connect_direct");
        let started = Instant::now();
        harness.session.tick(started + Duration::from_secs(10));
        assert_eq!(harness.session.status()["state"], "failed");
        assert_eq!(harness.session.status()["error"], "connection_timeout");
    }

    #[test]
    fn relock_needs_remote_control_and_a_fresh_supported_report() {
        let mut harness = harness();
        harness.connect();
        feed(&mut harness, privacy_status(PrivacyState::Off, 1, 0));
        // View-only sessions cannot send either command.
        assert!(!harness.session.toggle_privacy(false, Instant::now()));
        assert!(!harness.session.toggle_privacy(true, Instant::now()));

        harness.session.set_control(true);
        let now = Instant::now();
        assert!(harness.session.privacy(now).can_lock);
        assert!(harness.session.toggle_privacy(true, now));
        assert_eq!(
            harness.last_control()["privacy_command"]["flag"].as_i64(),
            Some(3)
        );

        // Relocking is independent of the pending toggle gate once settled.
        feed(&mut harness, privacy_status(PrivacyState::On, 2, 0));
        let stale = Instant::now() + Duration::from_secs(6);
        assert!(!harness.session.privacy(stale).can_lock);
        assert!(!harness.session.toggle_privacy(true, stale));
    }
}
