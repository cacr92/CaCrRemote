//! Controlled-host session owned by the desktop window.
//!
//! The MiniRTC peer logs in with this device's identity and waits for
//! controllers. ScreenCaptureKit frames feed [`HostSession`], which paces them
//! onto the registered display streams; control messages inject input through
//! the platform backend.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cacrremote_controller::file_browser::{Callbacks as BrowserCallbacks, FileBrowser};
use cacrremote_controller::file_transfer_core::{
    Options as TransferOptions, SendFn, Session as TransferSession,
};
use cacrremote_core::announcement_inbox::{AnnouncementInbox, Snapshot as InboxSnapshot};
use cacrremote_core::clipboard_controller::ClipboardController;
use cacrremote_core::config_center::{
    ConfigCenter, PrivacyScreenMode, ProxyMode, ProxySettings, VideoEncodeFormat,
};
use cacrremote_core::controller_trust::{Action, ControllerTrust};
use cacrremote_core::device_presence::build_device_presence_request;
use cacrremote_core::gui_state::{DevicePresenceCache, DisconnectLockPolicy};
use cacrremote_core::host_session::{
    DataOutcome, FrameSource, HostFrame, HostOptions, HostSession, HostTransport,
};
use cacrremote_core::log_warn;
use cacrremote_core::privacy::PrivacySessionPolicy;
use cacrremote_core::recent_connections_store;
use cacrremote_core::remote_input::{InputBackend, InputOutcome};
use cacrremote_core::trusted_devices::TrustedDevices;
use cacrremote_minirtc::{
    ConnectionStatus, Peer, PeerConfig, PeerEvents, SignalStatus, TurnMode, VideoCodec,
};
use cacrremote_platform::privacy_controller::{
    Factory as PrivacyFactory, PrivacyController, PrivacyScreenText,
};
#[cfg(target_os = "macos")]
use cacrremote_platform::{
    macos_capture::CaptureInterruption,
    macos_privacy::{create_mac_privacy_backend, MainThreadDispatcher},
    macos_privacy_capture::MacPrivacyCapture,
};
use cacrremote_wire::constants::{
    CLIPBOARD_FILES_STREAM, CLIPBOARD_STREAM, CONTROL_STREAM, FILE_FEEDBACK_STREAM, FILE_STREAM,
    KEYBOARD_STREAM, MOUSE_STREAM, WEB_CONTROL_STREAM,
};
use cacrremote_wire::cursor::HostPlatform;
use cacrremote_wire::display_stream_id::make_display_stream_id;
use cacrremote_wire::remote_action::{
    HostDisplay, HostInfo, Payload, PrivacyCommand, PrivacyCommandFlag, PrivacyState,
    PrivacyStatus, RemoteAction,
};
use cacrremote_wire::web_clipboard;
use serde::Serialize;
use tauri::{Emitter, Manager};

use crate::clipboard::{ClipboardState, HostClipboard, PlatformClipboard};
use crate::transfers::{FileTransferDto, Transfers};

const AUDIO_STREAM: &str = "control_audio";
const TICK: Duration = Duration::from_millis(10);
const STATUS_INTERVAL: Duration = Duration::from_millis(200);
const PRESENCE_REFRESH: Duration = Duration::from_secs(30);
const PRESENCE_RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSnapshot {
    pub running: bool,
    pub signal: String,
    pub peer_id: String,
    pub controllers: Vec<String>,
    pub displays: usize,
    pub error: String,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnouncementSnapshot {
    pub items: Vec<serde_json::Value>,
    pub total: usize,
    pub unread: usize,
    pub loaded: bool,
    pub loading: bool,
    pub failed: bool,
    pub read_save_failed: bool,
    pub delete_failed: bool,
    pub version: u64,
}

impl From<InboxSnapshot> for AnnouncementSnapshot {
    fn from(snapshot: InboxSnapshot) -> Self {
        Self {
            items: snapshot.items,
            total: snapshot.total,
            unread: snapshot.unread,
            loaded: snapshot.loaded,
            loading: snapshot.loading,
            failed: snapshot.failed,
            read_save_failed: snapshot.read_save_failed,
            delete_failed: snapshot.delete_failed,
            version: snapshot.version,
        }
    }
}

/// Privileged AppKit work queued onto Tauri's main thread.
#[cfg(target_os = "macos")]
struct TauriDispatcher(tauri::AppHandle);

#[cfg(target_os = "macos")]
impl MainThreadDispatcher for TauriDispatcher {
    fn run_on_main(&self, task: Box<dyn FnOnce() + Send>) {
        let _ = self.0.run_on_main_thread(task);
    }
}

/// Host privacy wiring: the controller worker plus the capture state its macOS
/// backend publishes to the ScreenCaptureKit streams.
struct HostPrivacy {
    controller: Arc<PrivacyController>,
    #[cfg(target_os = "macos")]
    capture: Arc<Mutex<MacPrivacyCapture>>,
}

impl HostPrivacy {
    fn new(app: &tauri::AppHandle, text: PrivacyScreenText) -> Self {
        #[cfg(target_os = "macos")]
        {
            let capture = Arc::new(Mutex::new(MacPrivacyCapture::default()));
            let shared = Arc::clone(&capture);
            let dispatcher: Arc<dyn MainThreadDispatcher> = Arc::new(TauriDispatcher(app.clone()));
            let factory: PrivacyFactory = Arc::new(move || {
                create_mac_privacy_backend(Arc::clone(&shared), Arc::clone(&dispatcher))
            });
            let controller = Arc::new(PrivacyController::new(factory));
            controller.set_text(text);
            Self {
                controller,
                capture,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (app, text);
            let factory: PrivacyFactory = Arc::new(|| None);
            let controller = Arc::new(PrivacyController::new(factory));
            Self { controller }
        }
    }

    #[cfg(target_os = "macos")]
    fn capture(&self) -> &Mutex<MacPrivacyCapture> {
        &self.capture
    }

    #[cfg(target_os = "macos")]
    fn display_off_target(&self) -> u32 {
        self.capture
            .lock()
            .map(|capture| capture.snapshot().display_off_target)
            .unwrap_or(0)
    }
}

fn privacy_mode(config: &ConfigCenter) -> PrivacyScreenMode {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        config.privacy_screen_mode()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = config;
        PrivacyScreenMode::Cover
    }
}

/// The text painted on a live cover, localized like the C++ runtime.
fn privacy_screen_text(config: &ConfigCenter) -> PrivacyScreenText {
    let catalog: serde_json::Value =
        serde_json::from_str(crate::LANGUAGES).unwrap_or(serde_json::Value::Null);
    let language = crate::tray_language(config, &catalog);
    let mode = privacy_mode(config);
    PrivacyScreenText {
        unlock_hint: crate::catalog_label(&catalog, "按下快捷键，解除隐私屏", &language),
        locked_hint: crate::catalog_label(&catalog, "隐私屏已开启，本机解锁已禁用", &language),
        allow_local_unlock: config.is_privacy_local_unlock_allowed(),
        black_screen: mode == PrivacyScreenMode::Black,
        display_off: mode == PrivacyScreenMode::DisplayOff,
    }
}

/// Enables or drops privacy after every connected controller's support changed.
fn apply_privacy_admission(
    policy: &PrivacySessionPolicy,
    controller: &PrivacyController,
    automatic: bool,
    automatic_privacy: bool,
) {
    if !policy.can_enable() {
        controller.disable();
    } else if automatic && automatic_privacy {
        controller.enable_on_connection();
    }
}

/// Consumes a controller's announcement: clipboard support and the privacy
/// capability that gates automatic activation.
fn handle_host_information(
    controller: &str,
    info: &HostInfo,
    clipboard_state: &ClipboardState,
    policy: &mut PrivacySessionPolicy,
    privacy: &PrivacyController,
    automatic_privacy: bool,
) {
    clipboard_state.set_support(controller, info.supports_chunked_clipboard_text);
    let automatic = policy.set_supported(controller, info.supports_privacy_screen);
    apply_privacy_admission(policy, privacy, automatic, automatic_privacy);
}

/// Applies one admitted controller command, as `HandlePrivacy` does.
fn handle_privacy_command(
    app: &tauri::AppHandle,
    policy: &PrivacySessionPolicy,
    controller: &PrivacyController,
    command: PrivacyCommand,
) {
    match command.flag {
        PrivacyCommandFlag::Enable => {
            if policy.can_enable() {
                controller.enable(command.block_local_input, false);
            }
        }
        PrivacyCommandFlag::Lock => {
            if policy.can_enable() {
                let state = app.state::<crate::AppState>();
                let saved = state.config.lock().map(|mut config| {
                    // Locking persists the disabled local unlock before the
                    // cover restarts, so the shortcut stays off after a crash.
                    let saved = config.set_privacy_local_unlock(false);
                    (saved, privacy_screen_text(&config))
                });
                match saved {
                    Ok((true, text)) => {
                        controller.set_text(text);
                        controller.enable(true, true);
                        let _ = app.emit("settings-changed", ());
                    }
                    _ => controller.reject_command(
                        "Could not save the local privacy unlock setting; try again",
                    ),
                }
            }
        }
        PrivacyCommandFlag::Disable => controller.disable(),
        PrivacyCommandFlag::Query => {}
    }
}

/// The status sent to controllers: without a supporting connected controller
/// set even a ready backend is reported unsupported.
fn published_privacy_status(status: PrivacyStatus, policy: &PrivacySessionPolicy) -> PrivacyStatus {
    if !policy.can_enable() {
        return PrivacyStatus {
            state: PrivacyState::Unsupported,
            supported: false,
            input_block_supported: false,
            reason: "A connected controller does not support privacy screen".into(),
            ..status
        };
    }
    status
}

/// Reports privacy state to every controller that supports it. A revision
/// change goes out at once; an unchanged state repeats once a second.
fn broadcast_privacy_status(
    slot: &Arc<Mutex<Option<Peer>>>,
    policy: &PrivacySessionPolicy,
    controller: &PrivacyController,
    controllers: &[String],
    last_revision: &mut u32,
    last_tick: &mut Option<Instant>,
    now: Instant,
) {
    let status = published_privacy_status(controller.snapshot(), policy);
    if let Some(tick) = *last_tick {
        if status.revision == *last_revision && now.duration_since(tick) < Duration::from_secs(1) {
            return;
        }
    }
    let message = RemoteAction {
        payload: Payload::PrivacyStatus(status.clone()),
        ..RemoteAction::default()
    }
    .to_json();
    let mut sent = true;
    for id in controllers {
        if !send_reliable(slot, id, CONTROL_STREAM, message.as_bytes()) {
            sent = false;
        }
    }
    if sent {
        *last_revision = status.revision;
        *last_tick = Some(now);
    }
}

/// The desktop hosts at most one controlled session.
#[derive(Default)]
pub struct Host {
    snapshot: Arc<Mutex<HostSnapshot>>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    clipboard: Arc<Mutex<Option<ClipboardController>>>,
    inbox: Arc<Mutex<AnnouncementInbox>>,
    presence: Arc<Mutex<DevicePresenceCache>>,
    transfers: Arc<Transfers>,
    lock_on_disconnect: Arc<AtomicBool>,
    privacy: Arc<Mutex<Option<Arc<PrivacyController>>>>,
    automatic_privacy: Arc<AtomicBool>,
}

impl Host {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> HostSnapshot {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_default()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the window hands the host every path and setting it needs"
    )]
    pub fn start(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        log_directory: &str,
        cache_directory: &Path,
        trusted_directory: &Path,
        recent_directory: &Path,
        identity: &str,
        self_hosted: bool,
        fps: u32,
    ) -> Result<HostSnapshot, String> {
        if self.running.load(Ordering::Relaxed) {
            return Err("Host is already running".into());
        }
        if identity.is_empty() {
            return Err("Register this device before hosting".into());
        }
        let displays = capture_displays()?;
        if displays.is_empty() {
            return Err("No capturable display".into());
        }
        let fps = fps.clamp(1, 120);
        self.lock_on_disconnect
            .store(config.is_lock_on_disconnect(), Ordering::Relaxed);
        let peer_config = host_peer_config(config, log_directory, identity, self_hosted);
        let save_path = config.file_transfer_save_path();
        self.transfers
            .set_directory((!save_path.is_empty()).then(|| PathBuf::from(save_path)));
        let required = config.is_trusted_devices_only();
        let trust = ControllerTrust::new(
            required,
            TrustedDevices::open(trusted_directory, cache_directory, required).ok(),
        );
        let announcement_cache = cache_directory.join("announcement_catalog");
        {
            let mut inbox = self.inbox.lock().map_err(|_| "Announcements unavailable")?;
            inbox.set_storage_directory(cache_directory.join("announcement_reads"));
        }
        let slot = Arc::new(Mutex::new(None));
        let clipboard_state = Arc::new(ClipboardState::new());
        let clipboard = ClipboardController::new(
            Arc::new(HostClipboard::new(
                Arc::clone(&clipboard_state),
                Arc::clone(&slot),
            )),
            Arc::new(PlatformClipboard),
            Arc::new(|| {}),
        );
        clipboard.initialize(config.is_clipboard_sync_enabled());
        if let Ok(mut current) = self.clipboard.lock() {
            *current = Some(clipboard.clone());
        }
        let privacy = HostPrivacy::new(app, privacy_screen_text(config));
        let automatic_privacy = config.is_privacy_screen_enabled();
        self.automatic_privacy
            .store(automatic_privacy, Ordering::Relaxed);
        if let Ok(mut current) = self.privacy.lock() {
            *current = Some(Arc::clone(&privacy.controller));
        }
        let snapshot = Arc::clone(&self.snapshot);
        {
            let mut current = snapshot.lock().map_err(|_| "Host unavailable")?;
            *current = HostSnapshot {
                running: true,
                signal: "connecting".into(),
                displays: displays.len(),
                ..HostSnapshot::default()
            };
        }
        self.running.store(true, Ordering::Relaxed);
        let ticket = self.ticket.fetch_add(1, Ordering::Relaxed) + 1;
        spawn(
            app.clone(),
            snapshot,
            Arc::clone(&self.running),
            Arc::clone(&self.ticket),
            ticket,
            peer_config,
            announcement_cache.to_string_lossy().to_string(),
            displays,
            fps,
            slot,
            clipboard_state,
            clipboard,
            Arc::clone(&self.inbox),
            Arc::clone(&self.presence),
            Arc::clone(&self.transfers),
            Arc::clone(&self.lock_on_disconnect),
            trust,
            recent_directory.to_path_buf(),
            privacy,
            Arc::clone(&self.automatic_privacy),
        );
        Ok(self.snapshot())
    }

    /// Stops the loop; the worker drops the peer and capture streams.
    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
        self.ticket.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut current) = self.clipboard.lock() {
            if let Some(clipboard) = current.take() {
                clipboard.shutdown();
            }
        }
        // The worker thread holds the other controller handle and drops it
        // when it exits, which lets the backend recover.
        if let Ok(mut privacy) = self.privacy.lock() {
            privacy.take();
        }
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.running = false;
            snapshot.signal = "closed".into();
            snapshot.controllers.clear();
        }
    }

    /// Applies the clipboard-sync setting to a running host.
    pub fn set_clipboard_sync(&self, enabled: bool) {
        let clipboard = self
            .clipboard
            .lock()
            .ok()
            .and_then(|current| current.clone());
        if let Some(clipboard) = clipboard {
            clipboard.set_sync_enabled(enabled, Instant::now());
        }
    }

    /// Applies the lock-on-disconnect setting to a running host.
    pub fn set_lock_on_disconnect(&self, enabled: bool) {
        self.lock_on_disconnect.store(enabled, Ordering::Relaxed);
    }

    /// Applies privacy text and mode settings to a running privacy screen.
    pub fn set_privacy_text(&self, text: PrivacyScreenText) {
        let controller = self.privacy.lock().ok().and_then(|current| current.clone());
        if let Some(controller) = controller {
            controller.set_text(text);
        }
    }

    /// Applies the privacy settings to a running host and its next session.
    pub fn set_privacy_settings(&self, config: &ConfigCenter) {
        self.automatic_privacy
            .store(config.is_privacy_screen_enabled(), Ordering::Relaxed);
        self.set_privacy_text(privacy_screen_text(config));
    }

    /// Current announcement inbox state for the window.
    pub fn announcements(&self) -> Result<AnnouncementSnapshot, String> {
        let inbox = self.inbox.lock().map_err(|_| "Announcements unavailable")?;
        Ok(inbox.get().into())
    }

    /// Applies a local inbox action and returns the new state.
    pub fn with_announcements(
        &self,
        update: impl FnOnce(&mut AnnouncementInbox),
    ) -> Result<AnnouncementSnapshot, String> {
        let mut inbox = self.inbox.lock().map_err(|_| "Announcements unavailable")?;
        update(&mut inbox);
        Ok(inbox.get().into())
    }

    /// Whether the signal service last reported `device_id` online.
    pub fn is_online(&self, device_id: &str) -> bool {
        self.presence
            .lock()
            .map(|presence| presence.is_online(device_id, Instant::now()))
            .unwrap_or(false)
    }

    pub fn file_transfers(&self) -> Vec<FileTransferDto> {
        self.transfers.snapshot()
    }
}

fn host_peer_config(
    config: &ConfigCenter,
    log_directory: &str,
    identity: &str,
    self_hosted: bool,
) -> PeerConfig {
    let ProxySettings {
        mode,
        url,
        username,
        credential,
    } = config.proxy_settings();
    let mut peer = PeerConfig {
        signal_server: if config.signal_server_host().is_empty() {
            config.default_server_host().to_string()
        } else {
            config.signal_server_host().to_string()
        },
        signal_server_port: if config.signal_server_port() > 0 {
            config.signal_server_port()
        } else {
            config.default_signal_server_port()
        },
        user_id: identity.to_string(),
        log_path: log_directory.to_string(),
        hardware_acceleration: true,
        native_video_output: false,
        enable_srtp: true,
        turn_mode: TurnMode::AutoUdpTcp,
        // H.264 keeps the decoder in the portable profile; the other modes
        // follow the desktop setting like the C++ host.
        codec: match config.video_encode_format() {
            VideoEncodeFormat::H264 => VideoCodec::H264Only,
            VideoEncodeFormat::H265 => VideoCodec::H265,
            VideoEncodeFormat::Av1 => VideoCodec::Av1,
        },
        low_load_encoding: config.is_desktop_realtime_rate_control_enabled(),
        ..PeerConfig::default()
    };
    if self_hosted {
        peer.turn_mode = TurnMode::Disabled;
    }
    if *mode != ProxyMode::Off && *mode != ProxyMode::Invalid && !url.is_empty() {
        peer.proxy = Some(cacrremote_minirtc::PeerProxy {
            url: url.clone(),
            username: username.clone(),
            credential: credential.clone(),
            signaling_only: *mode == ProxyMode::SignalingOnly,
        });
    }
    peer
}

struct Queues {
    frames: Mutex<Vec<Option<HostFrame>>>,
    enabled: AtomicBool,
}

impl Queues {
    fn new(displays: usize) -> Self {
        Self {
            frames: Mutex::new((0..displays).map(|_| None).collect()),
            enabled: AtomicBool::new(true),
        }
    }

    fn push(&self, display: usize, width: usize, height: usize, nv12: Vec<u8>) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut frames) = self.frames.lock() {
            if let Some(slot) = frames.get_mut(display) {
                // Only the newest frame matters; a slow controller must not
                // build a backlog.
                *slot = Some(HostFrame {
                    display,
                    width: width as u32,
                    height: height as u32,
                    nv12,
                });
            }
        }
    }
}

struct SharedQueues(Arc<Queues>);

impl FrameSource for SharedQueues {
    fn take_frame(&mut self, display: usize) -> Option<HostFrame> {
        self.0
            .frames
            .lock()
            .ok()
            .and_then(|mut frames| frames.get_mut(display).and_then(Option::take))
    }

    fn set_capture_enabled(&mut self, enabled: bool) {
        self.0.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            if let Ok(mut frames) = self.0.frames.lock() {
                frames.iter_mut().for_each(|frame| *frame = None);
            }
        }
    }
}

struct PeerSlot(Arc<Mutex<Option<Peer>>>);

impl HostTransport for PeerSlot {
    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|peer| {
                peer.as_ref()
                    .map(|peer| peer.send_video(stream, &frame.nv12, frame.width, frame.height))
            })
            .unwrap_or(false)
    }

    fn send_control(&self, stream: &str, data: &[u8]) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|peer| peer.as_ref().map(|peer| peer.send_reliable(stream, data)))
            .unwrap_or(false)
    }
}

#[cfg(target_os = "macos")]
struct HostInput {
    injector: cacrremote_platform::macos_input::MacInputInjector,
    display: i32,
}

#[cfg(target_os = "macos")]
impl HostInput {
    fn new(bounds: Vec<cacrremote_platform::macos_input::DisplayBounds>) -> Self {
        Self {
            injector: cacrremote_platform::macos_input::MacInputInjector::new(bounds),
            display: 0,
        }
    }
}

#[cfg(target_os = "macos")]
impl InputBackend for HostInput {
    fn apply(&mut self, _controller: &str, action: &RemoteAction) -> InputOutcome {
        let applied = match &action.payload {
            Payload::Mouse(mouse) => self.injector.send_mouse(mouse, self.display),
            Payload::Keyboard(key) => self.injector.send_key(key),
            Payload::TextInput(text) => self.injector.send_text(text),
            _ => return InputOutcome::Ignored,
        };
        if applied {
            InputOutcome::Applied
        } else {
            InputOutcome::Failed
        }
    }

    fn release(&mut self, _controller: &str) -> InputOutcome {
        if self.injector.release_all() {
            InputOutcome::Applied
        } else {
            InputOutcome::Failed
        }
    }

    fn set_display(&mut self, display: i32) {
        self.display = display;
    }
}

#[cfg(target_os = "windows")]
struct HostInput {
    injector: cacrremote_platform::windows_send_input::WindowsInputInjector,
    display: i32,
}

#[cfg(target_os = "windows")]
impl HostInput {
    fn new(bounds: Vec<cacrremote_platform::windows_send_input::DisplayBounds>) -> Self {
        Self {
            injector: cacrremote_platform::windows_send_input::WindowsInputInjector::new(bounds),
            display: 0,
        }
    }
}

#[cfg(target_os = "windows")]
impl InputBackend for HostInput {
    fn apply(&mut self, _controller: &str, action: &RemoteAction) -> InputOutcome {
        let applied = match &action.payload {
            Payload::Mouse(mouse) => self.injector.send_mouse(mouse, self.display),
            Payload::Keyboard(key) => self.injector.send_key(key),
            Payload::TextInput(text) => self.injector.send_text(text),
            _ => return InputOutcome::Ignored,
        };
        if applied {
            InputOutcome::Applied
        } else {
            InputOutcome::Failed
        }
    }

    fn release(&mut self, _controller: &str) -> InputOutcome {
        if self.injector.release_all() {
            InputOutcome::Applied
        } else {
            InputOutcome::Failed
        }
    }

    fn release_mouse(&mut self, _controller: &str, mask: u8) -> InputOutcome {
        if self.injector.release_mouse(mask) {
            InputOutcome::Applied
        } else {
            InputOutcome::Failed
        }
    }

    fn set_display(&mut self, display: i32) {
        self.display = display;
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
struct HostInput;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl InputBackend for HostInput {
    fn apply(&mut self, _controller: &str, _action: &RemoteAction) -> InputOutcome {
        InputOutcome::Ignored
    }

    fn release(&mut self, _controller: &str) -> InputOutcome {
        InputOutcome::Applied
    }
}

enum Event {
    Signal(SignalStatus, String),
    Connection(ConnectionStatus, String),
    SignalMessage(Vec<u8>),
    Data(Vec<u8>, String, String),
}

struct Events {
    tx: Sender<Event>,
}

impl PeerEvents for Events {
    fn signal_status(&self, status: SignalStatus, peer_id: &str) {
        let _ = self.tx.send(Event::Signal(status, peer_id.to_string()));
    }

    fn signal_message(&self, message: &[u8]) {
        let _ = self.tx.send(Event::SignalMessage(message.to_vec()));
    }

    fn connection_status(&self, status: ConnectionStatus, remote_id: &str) {
        let _ = self
            .tx
            .send(Event::Connection(status, remote_id.to_string()));
    }

    fn data(&self, data: &[u8], remote_id: &str, source_id: &str) {
        let _ = self.tx.send(Event::Data(
            data.to_vec(),
            remote_id.to_string(),
            source_id.to_string(),
        ));
    }
}

/// Dispatches the application-level signaling messages the inbox and the
/// presence cache understand. Returns true when presence changed.
fn receive_signal_message(
    inbox: &mut AnnouncementInbox,
    presence: &mut DevicePresenceCache,
    message: &[u8],
    now: Instant,
) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(message) else {
        return false;
    };
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("announcements") => {
            inbox.receive(&value);
            false
        }
        Some("announcements_changed") => {
            inbox.refresh(
                value
                    .get("reset_pages")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            );
            false
        }
        Some("presence") => {
            let mut changed = false;
            let devices = value
                .get("devices")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten();
            for device in devices {
                let Some(id) = device.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let Some(online) = device.get("online").and_then(serde_json::Value::as_bool) else {
                    continue;
                };
                presence.set_online(id, online, now);
                changed = true;
            }
            changed
        }
        Some("presence_update") => {
            let id = value
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let Some(online) = value.get("online").and_then(serde_json::Value::as_bool) else {
                return false;
            };
            if id.is_empty() {
                return false;
            }
            presence.set_online(id, online, now);
            true
        }
        _ => false,
    }
}

/// Devices the presence subscription covers: cloud recent connections only.
fn recent_connection_ids(directory: &Path) -> Vec<String> {
    recent_connections_store::list(directory)
        .into_iter()
        .filter(|stored| {
            stored.record.controller_id.is_empty() && stored.record.lan.address.is_empty()
        })
        .map(|stored| stored.record.remote_id)
        .collect()
}

/// The inbox scope is `[normalized server, port, device id]`, as the C++
/// `AnnouncementInbox::Configure` builds it from the parsed server address.
fn announcement_scope(server: &str, port: i32, user_id: &str) -> Option<(String, i32, String)> {
    let address = cacrremote_minirtc::parse_signal_server_address(server)?;
    let device_id = user_id.split('@').next().unwrap_or_default();
    if device_id.is_empty() {
        return None;
    }
    let mut host = address.host.to_ascii_lowercase();
    if host.ends_with('.') {
        host.pop();
    }
    Some((
        format!("{host}{}", address.target),
        port,
        device_id.to_string(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn spawn(
    app: tauri::AppHandle,
    snapshot: Arc<Mutex<HostSnapshot>>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    mine: u64,
    peer_config: PeerConfig,
    announcement_cache: String,
    displays: Vec<DisplaySpec>,
    fps: u32,
    slot: Arc<Mutex<Option<Peer>>>,
    clipboard_state: Arc<ClipboardState>,
    clipboard: ClipboardController,
    inbox: Arc<Mutex<AnnouncementInbox>>,
    presence: Arc<Mutex<DevicePresenceCache>>,
    transfers: Arc<Transfers>,
    lock_on_disconnect: Arc<AtomicBool>,
    mut trust: ControllerTrust,
    recent_directory: PathBuf,
    privacy: HostPrivacy,
    automatic_privacy: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let transmission_id = peer_config.user_id.clone();
        let (tx, rx) = mpsc::channel();
        let setup = create_peer(&peer_config, &announcement_cache, &slot, tx, displays.len());
        if let Err(error) = setup {
            finish(&app, &snapshot, &running, error);
            return;
        }
        let queues = Arc::new(Queues::new(displays.len()));
        let mut capturers = start_capture(&queues, &displays, fps);
        if capturers.is_empty() {
            finish(
                &app,
                &snapshot,
                &running,
                "Screen capture could not start".into(),
            );
            return;
        }
        privacy.controller.capture_changed(true);
        let info = host_information(&displays, fps);
        let mut host = HostSession::new(
            input_backend(&displays),
            PeerSlot(Arc::clone(&slot)),
            SharedQueues(Arc::clone(&queues)),
            HostOptions {
                displays: displays.len(),
                fps,
            },
        );
        host.set_host_information(info);
        let sends = Arc::new(BrowserSends::new(Arc::clone(&slot)));
        let browser_slot = Arc::clone(&slot);
        let browser_send = Arc::new(
            move |controller: &str, message: &serde_json::Value| -> bool {
                let text = message.to_string();
                text.len() <= 60_000
                    && send_reliable(&browser_slot, controller, CONTROL_STREAM, text.as_bytes())
            },
        );
        let enqueue_sends = Arc::clone(&sends);
        let enqueue = Arc::new(
            move |controller: &str, path: &str, id: u32, _token: &str, _tracked: bool| -> bool {
                let Some(sender) = enqueue_sends.sender(controller) else {
                    return false;
                };
                let path = PathBuf::from(path);
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !sender
                    .session
                    .start_with_id(&path, name.as_bytes(), Instant::now(), id)
                {
                    return false;
                }
                if let Ok(mut current) = sender.current.lock() {
                    *current = id;
                }
                true
            },
        );
        let reserve_slot = Arc::clone(&slot);
        let reserve_transfers = Arc::clone(&transfers);
        let reserve = Arc::new(move |controller: &str, id: u32, directory: &Path| -> bool {
            reserve_transfers
                .receiver(controller, file_feedback(&reserve_slot, controller))
                .reserve_directory(id, directory.to_path_buf())
        });
        let cancel_sends = Arc::clone(&sends);
        let cancel = Arc::new(move |controller: &str, id: u32| cancel_sends.cancel(controller, id));
        let browser = FileBrowser::new(BrowserCallbacks {
            send: browser_send,
            enqueue,
            reserve,
            cancel: Some(cancel),
            drop_directory: None,
            observe: None,
        });
        let mut announced = inbox
            .lock()
            .map(|inbox| inbox.version())
            .unwrap_or_default();
        let mut signal_connected = false;
        let mut presence_requested = true;
        let mut last_presence_attempt: Option<Instant> = None;
        let mut next_presence_at = Instant::now();
        let mut lock_request = DisconnectLockPolicy::default();

        let mut last_status = Instant::now();
        let mut transfers_version = transfers.version();
        let mut privacy_policy = PrivacySessionPolicy::new();
        let mut last_privacy_revision = 0u32;
        let mut last_privacy_tick: Option<Instant> = None;
        #[cfg(target_os = "macos")]
        let mut capture_target: Option<u32> = None;
        #[cfg(target_os = "macos")]
        let mut capture_down = false;
        #[cfg(target_os = "macos")]
        let mut capture_retry: Option<Instant> = None;
        #[cfg(target_os = "macos")]
        let mut last_privacy_filter: Option<Instant> = None;
        while running.load(Ordering::Relaxed) && ticket.load(Ordering::Relaxed) == mine {
            let now = Instant::now();
            loop {
                match rx.try_recv() {
                    Ok(Event::Signal(status, peer_id)) => {
                        let connected = status == SignalStatus::Connected;
                        if let Ok(mut inbox) = inbox.lock() {
                            if connected {
                                if let Some((host, port, device_id)) = announcement_scope(
                                    &peer_config.signal_server,
                                    peer_config.signal_server_port,
                                    &peer_config.user_id,
                                ) {
                                    inbox.configure(&host, port, &device_id);
                                }
                            }
                            inbox.set_connected(connected);
                        }
                        if let Ok(mut presence) = presence.lock() {
                            presence.set_signal_connected(connected);
                        }
                        signal_connected = connected;
                        if connected {
                            presence_requested = true;
                        }
                        if let Ok(mut current) = snapshot.lock() {
                            current.signal = signal_name(status).to_string();
                            current.peer_id = peer_id;
                        }
                    }
                    Ok(Event::SignalMessage(message)) => {
                        let changed = match (inbox.lock(), presence.lock()) {
                            (Ok(mut inbox), Ok(mut presence)) => {
                                receive_signal_message(&mut inbox, &mut presence, &message, now)
                            }
                            _ => false,
                        };
                        if changed {
                            let _ = app.emit("presence", ());
                        }
                    }
                    Ok(Event::Connection(status, controller)) => match status {
                        ConnectionStatus::Connected => {
                            clipboard_state.connected(&controller);
                            // A trusted-only host admits on the proof, in tick.
                            if trust.begin(&controller, now) {
                                host.controller_connected(&controller);
                                lock_request.connected(&controller);
                            }
                            let automatic = privacy_policy
                                .connected(&controller, automatic_privacy.load(Ordering::Relaxed));
                            apply_privacy_admission(
                                &privacy_policy,
                                &privacy.controller,
                                automatic,
                                automatic_privacy.load(Ordering::Relaxed),
                            );
                        }
                        ConnectionStatus::Disconnected
                        | ConnectionStatus::Failed
                        | ConnectionStatus::Closed => {
                            trust.forget(&controller);
                            clipboard_state.disconnected(&controller);
                            clipboard.forget_web(&controller);
                            transfers.cancel(&controller);
                            sends.forget(&controller);
                            browser.disconnect(&controller);
                            host.controller_disconnected(&controller, now);
                            lock_request.disconnected(
                                &controller,
                                lock_on_disconnect.load(Ordering::Relaxed),
                            );
                            privacy_policy.disconnected(&controller);
                            apply_privacy_admission(
                                &privacy_policy,
                                &privacy.controller,
                                false,
                                automatic_privacy.load(Ordering::Relaxed),
                            );
                        }
                        _ => {}
                    },
                    Ok(Event::Data(data, controller, stream)) => {
                        if !trust.handle(&controller, &stream, &data, now)
                            && trust.allows(&controller)
                        {
                            let token = clipboard_state.token(&controller);
                            if stream == web_clipboard::STREAM {
                                if let Some(token) = token {
                                    clipboard.receive_web(&data, &controller, token);
                                }
                            } else if stream == CLIPBOARD_FILES_STREAM {
                                if let Some(token) = token {
                                    clipboard.receive_files(&data, &controller, token);
                                }
                            } else if stream == CLIPBOARD_STREAM {
                                if let Some(token) = token {
                                    clipboard.receive_native_text(&data, &controller, token, None);
                                }
                            } else if stream == FILE_STREAM {
                                let receiver = transfers
                                    .receiver(&controller, file_feedback(&slot, &controller));
                                receiver.on_data(&data, now);
                            } else if stream == FILE_FEEDBACK_STREAM {
                                // ACKs for files this host sends to the browser.
                                sends.acknowledge(&controller, &data, now);
                            } else if browser_message(&browser, &slot, &controller, &stream, &data)
                            {
                                // Browser requests and capability queries.
                            } else {
                                let outcome = host.data(&controller, &stream, &data, now);
                                match outcome {
                                    DataOutcome::HostInformation(info) => handle_host_information(
                                        &controller,
                                        &info,
                                        &clipboard_state,
                                        &mut privacy_policy,
                                        &privacy.controller,
                                        automatic_privacy.load(Ordering::Relaxed),
                                    ),
                                    DataOutcome::PrivacyCommand(command) => {
                                        // Only a controller that advertised
                                        // privacy support may drive the screen.
                                        if privacy_policy.supports(&controller) {
                                            handle_privacy_command(
                                                &app,
                                                &privacy_policy,
                                                &privacy.controller,
                                                command,
                                            );
                                            last_privacy_tick = None;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        running.store(false, Ordering::Relaxed);
                        break;
                    }
                }
            }
            for action in trust.tick(now) {
                match action {
                    Action::Challenge { controller, nonce } => {
                        let message = ControllerTrust::challenge_message(&nonce);
                        send_reliable(&slot, &controller, CONTROL_STREAM, message.as_bytes());
                    }
                    Action::Admit {
                        controller,
                        early_host_information,
                    } => {
                        host.controller_connected(&controller);
                        lock_request.connected(&controller);
                        // The controller sent host information while the proof
                        // was in flight; process it now that the session exists.
                        if let Some((stream, data)) = early_host_information {
                            if let DataOutcome::HostInformation(info) =
                                host.data(&controller, &stream, &data, now)
                            {
                                handle_host_information(
                                    &controller,
                                    &info,
                                    &clipboard_state,
                                    &mut privacy_policy,
                                    &privacy.controller,
                                    automatic_privacy.load(Ordering::Relaxed),
                                );
                            }
                        }
                    }
                    Action::Reject {
                        controller,
                        reason,
                        notify,
                    } => {
                        log_warn!(
                            "Reject controller: trusted device verification required; reason={reason}"
                        );
                        transfers.cancel(&controller);
                        sends.forget(&controller);
                        browser.disconnect(&controller);
                        host.controller_disconnected(&controller, now);
                        lock_request
                            .disconnected(&controller, lock_on_disconnect.load(Ordering::Relaxed));
                        if notify {
                            let message = ControllerTrust::rejection_message(reason);
                            send_reliable(&slot, &controller, CONTROL_STREAM, message.as_bytes());
                        } else {
                            disconnect_controller(&slot, &transmission_id, &controller);
                        }
                    }
                    Action::Close { controller } => {
                        disconnect_controller(&slot, &transmission_id, &controller);
                    }
                }
            }
            if lock_request.take_request(lock_on_disconnect.load(Ordering::Relaxed)) {
                request_screen_lock();
            }
            let _ = host.take_video_settings();
            host.tick(now);
            clipboard.tick(now);
            transfers.pump(now);
            sends.tick(now);

            // Display-off privacy captures the isolated desktop alone; a mode
            // switch restarts the streams instead of pausing them.
            // shortcut: the announced display list stays the physical one;
            // C++ defers geometry publication until the virtual display is
            // ready, upgrade when display-off geometry must match exactly.
            #[cfg(target_os = "macos")]
            {
                let mut lost = false;
                for capturer in &capturers {
                    match capturer.take_interruption() {
                        None | Some(CaptureInterruption::UserStop) => {}
                        Some(CaptureInterruption::DisplayLoss) => {
                            // The replacement stream must prove its own cover
                            // list before it may stream again.
                            if privacy.controller.engaged() {
                                if let Ok(mut capture) = privacy.capture().lock() {
                                    capture.invalidate(now);
                                }
                            }
                            privacy.controller.capture_display_lost();
                            log_warn!("ScreenCaptureKit lost a display; restarting capture");
                            lost = true;
                        }
                        Some(CaptureInterruption::Failure) => {
                            privacy.controller.fail("Screen capture stopped");
                            privacy.controller.capture_changed(false);
                            log_warn!("ScreenCaptureKit capture failed; restarting capture");
                            lost = true;
                        }
                    }
                }
                if lost {
                    drop(capturers);
                    capturers = Vec::new();
                    capture_down = true;
                    capture_retry = Some(now + Duration::from_secs(2));
                }
                let target = privacy.display_off_target();
                let wanted = (target != 0).then_some(target);
                if (capture_down || wanted != capture_target)
                    && capture_retry.is_none_or(|at| now >= at)
                {
                    capture_retry = None;
                    capture_target = wanted;
                    capturers = match wanted {
                        Some(target) => start_display_capture(
                            &queues,
                            target,
                            fps,
                            Arc::clone(&privacy.controller),
                        ),
                        None => start_capture(&queues, &displays, fps),
                    };
                    // A denied permission or a displayless host retries.
                    capture_down = capturers.is_empty();
                    if capture_down {
                        capture_retry = Some(now + Duration::from_secs(2));
                    } else {
                        privacy.controller.capture_changed(true);
                    }
                }
                // Native cover exclusions must reach every stream; incomplete
                // lists retry without acknowledging the revision.
                if last_privacy_filter
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(100))
                {
                    last_privacy_filter = Some(now);
                    for capturer in &mut capturers {
                        if let Err(error) = capturer.sync_privacy_filter(privacy.capture()) {
                            log_warn!("Privacy capture filter failed: {error}");
                        }
                    }
                }
            }
            if !privacy_policy.can_enable() || !automatic_privacy.load(Ordering::Relaxed) {
                privacy.controller.cancel_automatic_resume();
            }
            let privacy_controllers: Vec<String> = host
                .controllers()
                .filter(|controller| privacy_policy.supports(controller))
                .cloned()
                .collect();
            broadcast_privacy_status(
                &slot,
                &privacy_policy,
                &privacy.controller,
                &privacy_controllers,
                &mut last_privacy_revision,
                &mut last_privacy_tick,
                now,
            );

            let request = inbox
                .lock()
                .ok()
                .and_then(|mut inbox| inbox.take_pending_request(now));
            if let Some(request) = request {
                let payload = request.to_string();
                let sent = slot
                    .lock()
                    .ok()
                    .and_then(|peer| {
                        peer.as_ref()
                            .map(|peer| peer.send_signal_message(payload.as_bytes()))
                    })
                    .unwrap_or(false);
                if !sent {
                    let request_id = request
                        .get("request_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    if let Ok(mut inbox) = inbox.lock() {
                        inbox.failed(request_id);
                    }
                }
            }
            let version = inbox
                .lock()
                .map(|inbox| inbox.version())
                .unwrap_or(announced);
            if version != announced {
                announced = version;
                if let Ok(inbox) = inbox.lock() {
                    let _ = app.emit("announcements", AnnouncementSnapshot::from(inbox.get()));
                }
            }

            // Subscription refreshes keep recent-device online state fresh;
            // a failed send retries after one second rather than every tick.
            if signal_connected
                && (presence_requested || now >= next_presence_at)
                && last_presence_attempt
                    .is_none_or(|last| now.duration_since(last) >= PRESENCE_RETRY)
            {
                last_presence_attempt = Some(now);
                let device_id = peer_config.user_id.split('@').next().unwrap_or_default();
                let ids = recent_connection_ids(&recent_directory);
                let message =
                    build_device_presence_request(device_id, &ids, true, "", &[]).to_string();
                let sent = slot
                    .lock()
                    .ok()
                    .and_then(|peer| {
                        peer.as_ref()
                            .map(|peer| peer.send_signal_message(message.as_bytes()))
                    })
                    .unwrap_or(false);
                if sent {
                    presence_requested = false;
                    next_presence_at = now + PRESENCE_REFRESH;
                } else {
                    presence_requested = true;
                }
            }

            if now.duration_since(last_status) >= STATUS_INTERVAL {
                last_status = now;
                if let Ok(mut current) = snapshot.lock() {
                    current.running = running.load(Ordering::Relaxed);
                    current.controllers = host.controllers().cloned().collect();
                    current.controllers.sort();
                }
                publish(&app, &snapshot);
                let version = transfers.version();
                if version != transfers_version {
                    transfers_version = version;
                    let _ = app.emit("file-transfer", transfers.snapshot());
                }
            }
            thread::sleep(TICK);
        }
        transfers.cancel_all();
        sends.stop();
        browser.stop();
        let _ = app.emit("file-transfer", transfers.snapshot());
        privacy.controller.capture_changed(false);
        drop(capturers);
        finish(&app, &snapshot, &running, String::new());
    });
}

/// ACKs for one controller's received chunks go back on the feedback stream.
fn file_feedback(slot: &Arc<Mutex<Option<Peer>>>, controller: &str) -> SendFn {
    let slot = Arc::clone(slot);
    let controller = controller.to_string();
    Arc::new(move |stream: &str, data: &[u8]| {
        let sent = slot
            .lock()
            .ok()
            .and_then(|peer| {
                peer.as_ref()
                    .map(|peer| peer.send_reliable_to(&controller, stream, data))
            })
            .unwrap_or(false);
        if sent {
            0
        } else {
            -1
        }
    })
}

fn send_reliable(
    slot: &Arc<Mutex<Option<Peer>>>,
    controller: &str,
    stream: &str,
    data: &[u8],
) -> bool {
    slot.lock()
        .ok()
        .and_then(|peer| {
            peer.as_ref()
                .map(|peer| peer.send_reliable_to(controller, stream, data))
        })
        .unwrap_or(false)
}

/// Locks the screen on platforms with a ported screen-lock backend.
#[cfg(target_os = "macos")]
fn request_screen_lock() {
    let _ = cacrremote_platform::macos_screen_lock::lock_screen();
}

#[cfg(target_os = "windows")]
fn request_screen_lock() {
    let _ = cacrremote_platform::windows_screen_lock::lock_screen();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn request_screen_lock() {}

fn disconnect_controller(
    slot: &Arc<Mutex<Option<Peer>>>,
    transmission_id: &str,
    controller: &str,
) -> bool {
    slot.lock()
        .ok()
        .and_then(|peer| {
            peer.as_ref()
                .map(|peer| peer.disconnect_peer(transmission_id, controller))
        })
        .unwrap_or(false)
}

/// One controller's outgoing browser downloads.
struct BrowserSend {
    session: TransferSession,
    current: Mutex<u32>,
}

/// Outgoing file sends a controller asked to download from this host.
struct BrowserSends {
    slot: Arc<Mutex<Option<Peer>>>,
    sessions: Mutex<BTreeMap<String, Arc<BrowserSend>>>,
}

impl BrowserSends {
    fn new(slot: Arc<Mutex<Option<Peer>>>) -> Self {
        Self {
            slot,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    fn sender(&self, controller: &str) -> Option<Arc<BrowserSend>> {
        let mut sessions = self.sessions.lock().ok()?;
        if let Some(sender) = sessions.get(controller) {
            return Some(Arc::clone(sender));
        }
        let slot = Arc::clone(&self.slot);
        let peer = controller.to_string();
        let send: SendFn = Arc::new(move |stream: &str, data: &[u8]| {
            if send_reliable(&slot, &peer, stream, data) {
                0
            } else {
                -1
            }
        });
        let session = TransferSession::new(Some(send), None, None, TransferOptions::default());
        let sender = Arc::new(BrowserSend {
            session,
            current: Mutex::new(0),
        });
        sessions.insert(controller.to_string(), Arc::clone(&sender));
        Some(sender)
    }

    fn cancel(&self, controller: &str, id: u32) -> bool {
        let sender = self
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(controller).cloned());
        let Some(sender) = sender else {
            return false;
        };
        if sender.current.lock().map(|current| *current).unwrap_or(0) != id {
            return false;
        }
        sender.session.cancel_send()
    }

    fn acknowledge(&self, controller: &str, data: &[u8], now: Instant) {
        let sender = self
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(controller).cloned());
        if let Some(sender) = sender {
            sender.session.ack(data, now);
        }
    }

    fn tick(&self, now: Instant) {
        let sessions: Vec<Arc<BrowserSend>> = match self.sessions.lock() {
            Ok(sessions) => sessions.values().map(Arc::clone).collect(),
            Err(_) => Vec::new(),
        };
        for sender in sessions {
            sender.session.pump(now);
        }
    }

    fn forget(&self, controller: &str) {
        let sender = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(controller));
        if let Some(sender) = sender {
            sender.session.cancel();
        }
    }

    fn stop(&self) {
        let sessions = match self.sessions.lock() {
            Ok(mut sessions) => std::mem::take(&mut *sessions),
            Err(_) => BTreeMap::new(),
        };
        for sender in sessions.into_values() {
            sender.session.cancel();
        }
    }
}

/// Answers a controller's browser request or capability query on the control
/// stream. Returns false for messages host input handling should see.
fn browser_message(
    browser: &FileBrowser,
    slot: &Arc<Mutex<Option<Peer>>>,
    controller: &str,
    stream: &str,
    data: &[u8],
) -> bool {
    if (stream != CONTROL_STREAM && stream != WEB_CONTROL_STREAM) || data.len() > 60_000 {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
        return false;
    };
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("file_browser") => {
            browser.handle(controller, value, host_platform());
            true
        }
        Some("automation") => {
            if value.get("version").and_then(serde_json::Value::as_u64) != Some(1)
                || value.get("method").and_then(serde_json::Value::as_str) != Some("capabilities")
            {
                return true;
            }
            let Some(id) = value
                .get("id")
                .and_then(serde_json::Value::as_u64)
                .filter(|id| *id != 0)
            else {
                return true;
            };
            // Only the browser capability is implemented here; input
            // acknowledgements and desktop automation are not advertised.
            let reply = serde_json::json!({
                "type": "automation_result",
                "version": 1,
                "id": id,
                "ok": true,
                "result": { "files": true },
            });
            send_reliable(
                slot,
                controller,
                CONTROL_STREAM,
                reply.to_string().as_bytes(),
            );
            true
        }
        _ => false,
    }
}

fn create_peer(
    config: &PeerConfig,
    announcement_cache: &str,
    slot: &Arc<Mutex<Option<Peer>>>,
    tx: Sender<Event>,
    displays: usize,
) -> Result<(), String> {
    let peer = Peer::new(config, Arc::new(Events { tx })).map_err(|error| error.to_string())?;
    for display in 0..displays {
        peer.add_video_stream(&make_display_stream_id(display));
    }
    peer.add_audio_stream(AUDIO_STREAM);
    for stream in [
        MOUSE_STREAM,
        KEYBOARD_STREAM,
        CONTROL_STREAM,
        CLIPBOARD_STREAM,
        CLIPBOARD_FILES_STREAM,
        web_clipboard::STREAM,
        FILE_STREAM,
        FILE_FEEDBACK_STREAM,
    ] {
        peer.add_data_stream(stream, true);
    }
    if !announcement_cache.is_empty() {
        peer.set_announcement_cache_directory(announcement_cache);
    }
    peer.init().map_err(|error| error.to_string())?;
    *slot.lock().map_err(|_| "Peer unavailable")? = Some(peer);
    Ok(())
}

fn finish(
    app: &tauri::AppHandle,
    snapshot: &Arc<Mutex<HostSnapshot>>,
    running: &AtomicBool,
    error: String,
) {
    running.store(false, Ordering::Relaxed);
    if let Ok(mut current) = snapshot.lock() {
        current.running = false;
        current.signal = if error.is_empty() {
            "closed".into()
        } else {
            "failed".into()
        };
        current.error = error;
        current.controllers.clear();
    }
    publish(app, snapshot);
}

fn publish(app: &tauri::AppHandle, snapshot: &Arc<Mutex<HostSnapshot>>) {
    if let Ok(current) = snapshot.lock() {
        let _ = app.emit("host", &*current);
    }
}

fn signal_name(status: SignalStatus) -> &'static str {
    match status {
        SignalStatus::Connecting => "connecting",
        SignalStatus::Connected => "registered",
        SignalStatus::Failed => "failed",
        SignalStatus::Closed => "closed",
        SignalStatus::Reconnecting => "reconnecting",
        SignalStatus::ServerClosed => "serverClosed",
        SignalStatus::TlsCertError => "tlsCertError",
        SignalStatus::ServerRestarting => "serverRestarting",
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn host_name() -> String {
    cacrremote_platform::macos_system_info::host_name()
}

#[cfg(target_os = "windows")]
pub(crate) fn host_name() -> String {
    cacrremote_platform::windows_system_info::host_name()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn host_name() -> String {
    std::env::var("HOSTNAME").unwrap_or_default()
}

fn host_platform() -> HostPlatform {
    #[cfg(target_os = "macos")]
    {
        HostPlatform::MacOS
    }
    #[cfg(target_os = "windows")]
    {
        HostPlatform::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        HostPlatform::Unknown
    }
}

fn host_information(displays: &[DisplaySpec], _fps: u32) -> HostInfo {
    // The native file clipboard offer exists in the macOS backend for now.
    let file_clipboard = cfg!(target_os = "macos");
    HostInfo {
        host_name: host_name(),
        platform: host_platform(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        displays: displays
            .iter()
            .map(|display| HostDisplay {
                name: format!("Display {}", display.index + 1),
                left: display.bounds.x as i32,
                top: display.bounds.y as i32,
                right: (display.bounds.x + display.bounds.width) as i32,
                bottom: (display.bounds.y + display.bounds.height) as i32,
            })
            .collect(),
        supports_privacy_screen: cfg!(target_os = "macos"),
        supports_video_settings: false,
        supports_high_frame_rate: false,
        supports_text_input: true,
        supports_relative_mouse: cacrremote_wire::remote_action::host_supports_relative_mouse(),
        supports_deskhub_preview: true,
        supports_deskhub_resolution: true,
        // The host implements the chunked native clipboard channel and the v2
        // file clipboard (offer/marker/chunk) protocol.
        supports_chunked_clipboard_text: true,
        supports_file_clipboard: file_clipboard,
        supports_file_browser: true,
        file_clipboard_version: if file_clipboard { 2 } else { 0 },
        ..HostInfo::default()
    }
}

#[derive(Clone, Copy)]
struct DisplaySpec {
    index: usize,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    id: u32,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    handle: usize,
    bounds: Bounds,
}

#[derive(Clone, Copy)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(target_os = "macos")]
type CaptureHandle = cacrremote_platform::macos_sck::SckCapturer;
#[cfg(target_os = "windows")]
type CaptureHandle = cacrremote_platform::windows_gdi_capture::GdiCapturer;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
type CaptureHandle = ();

#[cfg(target_os = "macos")]
fn capture_displays() -> Result<Vec<DisplaySpec>, String> {
    let displays = cacrremote_platform::macos_sck::displays()?;
    Ok(displays
        .into_iter()
        .enumerate()
        .map(|(index, display)| {
            let bounds = cacrremote_platform::macos_input::display_bounds(display.id);
            DisplaySpec {
                index,
                id: display.id,
                handle: 0,
                bounds: Bounds {
                    x: bounds.x,
                    y: bounds.y,
                    width: bounds.width,
                    height: bounds.height,
                },
            }
        })
        .collect())
}

#[cfg(target_os = "windows")]
fn capture_displays() -> Result<Vec<DisplaySpec>, String> {
    let displays = cacrremote_platform::windows_gdi_capture::displays()?;
    Ok(displays
        .into_iter()
        .enumerate()
        .map(|(index, display)| DisplaySpec {
            index,
            id: 0,
            handle: display.handle,
            bounds: Bounds {
                x: display.left as f64,
                y: display.top as f64,
                width: display.width as f64,
                height: display.height as f64,
            },
        })
        .collect())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn capture_displays() -> Result<Vec<DisplaySpec>, String> {
    Err("Host capture is not available on this platform yet".into())
}

#[cfg(target_os = "macos")]
fn start_capture(queues: &Arc<Queues>, displays: &[DisplaySpec], fps: u32) -> Vec<CaptureHandle> {
    let mut capturers = Vec::new();
    for display in displays {
        let queues = Arc::clone(queues);
        let index = display.index;
        let started = cacrremote_platform::macos_sck::SckCapturer::start(
            Some(display.id),
            fps,
            true,
            move |frame| queues.push(index, frame.width, frame.height, frame.nv12),
        );
        if let Ok(capturer) = started {
            capturers.push(capturer);
        }
    }
    capturers
}

#[cfg(target_os = "windows")]
fn start_capture(queues: &Arc<Queues>, displays: &[DisplaySpec], fps: u32) -> Vec<CaptureHandle> {
    use cacrremote_platform::windows_capture::DisplayInfo;
    use cacrremote_platform::windows_gdi_capture::GdiCapturer;

    let mut capturers = Vec::new();
    for display in displays {
        let queues = Arc::clone(queues);
        let index = display.index;
        let info = DisplayInfo::with_primary(
            display.handle,
            format!("Display {}", index + 1),
            index == 0,
            display.bounds.x as i32,
            display.bounds.y as i32,
            (display.bounds.x + display.bounds.width) as i32,
            (display.bounds.y + display.bounds.height) as i32,
        );
        let started = GdiCapturer::start(info, fps, true, move |frame| {
            queues.push(index, frame.width, frame.height, frame.nv12)
        });
        if let Ok(capturer) = started {
            capturers.push(capturer);
        }
    }
    capturers
}

/// Streams the isolated display-off desktop on the first display stream and
/// reports captured frames to the privacy controller.
#[cfg(target_os = "macos")]
fn start_display_capture(
    queues: &Arc<Queues>,
    display_id: u32,
    fps: u32,
    privacy: Arc<PrivacyController>,
) -> Vec<CaptureHandle> {
    let queues = Arc::clone(queues);
    let started = cacrremote_platform::macos_sck::SckCapturer::start(
        Some(display_id),
        fps,
        true,
        move |frame| {
            queues.push(0, frame.width, frame.height, frame.nv12);
            privacy.note_display_off_frame();
        },
    );
    started.into_iter().collect()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn start_capture(
    _queues: &Arc<Queues>,
    _displays: &[DisplaySpec],
    _fps: u32,
) -> Vec<CaptureHandle> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn input_backend(displays: &[DisplaySpec]) -> HostInput {
    HostInput::new(
        displays
            .iter()
            .map(|display| cacrremote_platform::macos_input::DisplayBounds {
                x: display.bounds.x,
                y: display.bounds.y,
                width: display.bounds.width,
                height: display.bounds.height,
            })
            .collect(),
    )
}

#[cfg(target_os = "windows")]
fn input_backend(displays: &[DisplaySpec]) -> HostInput {
    HostInput::new(
        displays
            .iter()
            .map(
                |display| cacrremote_platform::windows_send_input::DisplayBounds {
                    x: display.bounds.x as i32,
                    y: display.bounds.y as i32,
                    width: display.bounds.width as i32,
                    height: display.bounds.height as i32,
                },
            )
            .collect(),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn input_backend(_displays: &[DisplaySpec]) -> HostInput {
    HostInput
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_frames_keep_only_the_latest_and_pause_clears_them() {
        let mut queues = SharedQueues(Arc::new(Queues::new(1)));
        queues.0.push(0, 2, 2, vec![1; 6]);
        assert_eq!(queues.take_frame(0).expect("frame").nv12, vec![1; 6]);
        queues.0.push(0, 2, 2, vec![2; 6]);
        queues.0.push(0, 2, 2, vec![3; 6]);
        assert_eq!(queues.take_frame(0).expect("frame").nv12, vec![3; 6]);
        queues.0.push(0, 2, 2, vec![4; 6]);
        queues.set_capture_enabled(false);
        assert!(queues.take_frame(0).is_none());
        queues.0.push(0, 2, 2, vec![5; 6]);
        assert!(queues.take_frame(0).is_none());
        queues.set_capture_enabled(true);
        queues.0.push(0, 2, 2, vec![6; 6]);
        assert_eq!(queues.take_frame(0).expect("frame").nv12, vec![6; 6]);
    }

    #[test]
    fn announcement_snapshot_carries_every_field() {
        let dto = AnnouncementSnapshot::from(InboxSnapshot {
            items: vec![serde_json::json!({ "id": 1, "title": "hello" })],
            total: 3,
            unread: 2,
            loaded: true,
            loading: false,
            failed: true,
            read_save_failed: true,
            delete_failed: true,
            version: 9,
        });
        assert_eq!(dto.items.len(), 1);
        assert_eq!(dto.total, 3);
        assert_eq!(dto.unread, 2);
        assert!(dto.loaded && dto.failed && dto.read_save_failed && dto.delete_failed);
        assert!(!dto.loading);
        assert_eq!(dto.version, 9);
    }

    #[test]
    fn announcement_scope_uses_the_service_identity() {
        assert_eq!(
            announcement_scope("wss://Signal.Example.COM./ws", 9500, "123456789@secret"),
            Some((
                "signal.example.com/ws".to_string(),
                9500,
                "123456789".to_string()
            ))
        );
        assert_eq!(announcement_scope("", 9500, "123456789"), None);
        assert_eq!(
            announcement_scope("signal.example.com", 9500, "@secret"),
            None
        );
    }

    #[test]
    fn announcement_changes_request_a_catalog_refresh() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-announcements-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut inbox = AnnouncementInbox::new();
        inbox.set_storage_directory(&directory);
        inbox.configure("signal.example", 9500, "123456789");
        inbox.set_connected(true);
        let mut presence = DevicePresenceCache::default();
        presence.set_signal_connected(true);
        let now = Instant::now();
        assert!(inbox.take_pending_request(now).is_some());
        assert!(inbox.take_pending_request(now).is_none());

        receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"announcements_changed","reset_pages":true}"#,
            now,
        );
        assert!(inbox.take_pending_request(now).is_some());

        receive_signal_message(&mut inbox, &mut presence, b"not json", now);
        receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"presence","devices":[]}"#,
            now,
        );
        assert!(inbox.take_pending_request(now).is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn presence_messages_update_the_cache() {
        let mut inbox = AnnouncementInbox::new();
        let mut presence = DevicePresenceCache::default();
        presence.set_signal_connected(true);
        let now = Instant::now();
        assert!(receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"presence","devices":[{"id":"111111111","online":true},{"id":"222222222","online":false},{"id":3}]}"#,
            now,
        ));
        assert!(presence.is_online("111111111", now));
        assert!(!presence.is_online("222222222", now));
        assert_eq!(presence.get_online("333333333", now), None);

        assert!(receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"presence_update","id":"111111111","online":false}"#,
            now,
        ));
        assert!(!presence.is_online("111111111", now));
        assert!(!receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"presence_update","id":"","online":true}"#,
            now,
        ));
        assert!(!receive_signal_message(
            &mut inbox,
            &mut presence,
            br#"{"type":"announcements","request_id":"unknown"}"#,
            now,
        ));
    }

    #[test]
    fn host_information_reports_each_display_in_points() {
        let displays = [
            DisplaySpec {
                index: 0,
                id: 1,
                handle: 0,
                bounds: Bounds {
                    x: 0.0,
                    y: 0.0,
                    width: 1440.0,
                    height: 900.0,
                },
            },
            DisplaySpec {
                index: 1,
                id: 2,
                handle: 0,
                bounds: Bounds {
                    x: 1440.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                },
            },
        ];
        let info = host_information(&displays, 60);
        assert_eq!(info.displays.len(), 2);
        assert_eq!(info.displays[1].left, 1440);
        assert_eq!(info.displays[1].right, 3360);
        assert_eq!(info.displays[1].bottom, 1080);
        assert!(info.supports_text_input);
        assert!(info.supports_chunked_clipboard_text);
        assert!(info.supports_file_browser);
        #[cfg(target_os = "macos")]
        assert!(info.supports_file_clipboard && info.file_clipboard_version == 2);
        #[cfg(not(target_os = "macos"))]
        assert!(!info.supports_file_clipboard && info.file_clipboard_version == 0);
    }

    #[test]
    fn browser_messages_are_consumed_only_on_control_streams() {
        let browser = FileBrowser::new(BrowserCallbacks {
            send: Arc::new(|_: &str, _: &serde_json::Value| true),
            enqueue: Arc::new(|_: &str, _: &str, _: u32, _: &str, _: bool| false),
            reserve: Arc::new(|_: &str, _: u32, _: &Path| false),
            cancel: None,
            drop_directory: None,
            observe: None,
        });
        let slot: Arc<Mutex<Option<Peer>>> = Arc::new(Mutex::new(None));
        let capabilities = br#"{"type":"automation","version":1,"id":3,"method":"capabilities"}"#;
        assert!(browser_message(
            &browser,
            &slot,
            "peer",
            CONTROL_STREAM,
            capabilities
        ));
        let listing = br#"{"type":"file_browser","version":1,"op":"list","id":1,"path":""}"#;
        assert!(browser_message(
            &browser,
            &slot,
            "peer",
            CONTROL_STREAM,
            listing
        ));
        assert!(browser_message(
            &browser,
            &slot,
            "peer",
            WEB_CONTROL_STREAM,
            listing
        ));
        assert!(!browser_message(
            &browser,
            &slot,
            "peer",
            MOUSE_STREAM,
            listing
        ));
        let unrelated = br#"{"type":"input","version":1}"#;
        assert!(!browser_message(
            &browser,
            &slot,
            "peer",
            CONTROL_STREAM,
            unrelated
        ));
    }

    #[test]
    fn privacy_status_hides_a_ready_backend_without_a_supporting_controller() {
        let status = PrivacyStatus {
            state: PrivacyState::Off,
            supported: true,
            revision: 4,
            reason: "available".into(),
            ..PrivacyStatus::default()
        };
        let mut policy = PrivacySessionPolicy::new();
        let hidden = published_privacy_status(status.clone(), &policy);
        assert_eq!(hidden.state, PrivacyState::Unsupported);
        assert!(!hidden.supported);
        assert!(!hidden.input_block_supported);
        assert_eq!(hidden.revision, 4);
        assert_eq!(
            hidden.reason,
            "A connected controller does not support privacy screen"
        );

        // Cached capability grants nothing until the session connects.
        policy.remember_support("peer", true);
        assert_eq!(
            published_privacy_status(status.clone(), &policy).state,
            PrivacyState::Unsupported
        );
        assert!(!policy.connected("peer", false));
        assert_eq!(
            published_privacy_status(status, &policy).state,
            PrivacyState::Off
        );
    }
}
