//! Controlled-host session owned by the desktop window.
//!
//! The MiniRTC peer logs in with this device's identity and waits for
//! controllers. ScreenCaptureKit frames feed [`HostSession`], which paces them
//! onto the registered display streams; control messages inject input through
//! the platform backend.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use cacrremote_controller::file_browser::{
    Callbacks as BrowserCallbacks, DropDirectoryFn, FileBrowser,
};
use cacrremote_controller::file_transfer_core::{
    Options as TransferOptions, SendFn, Session as TransferSession,
};
use cacrremote_core::announcement_inbox::{AnnouncementInbox, Snapshot as InboxSnapshot};
use cacrremote_core::clipboard_controller::{
    ClipboardController, ClipboardHost, EventToken, SessionView,
};
use cacrremote_core::clipboard_text_channels::ClipboardTextChannels;
use cacrremote_core::config_center::{
    ConfigCenter, PrivacyScreenMode, ProxyMode, ProxySettings, VideoEncodeFormat,
};
use cacrremote_core::controller_trust::{Action, ControllerTrust};
use cacrremote_core::device_presence::build_device_presence_request;
use cacrremote_core::gui_state::{DevicePresenceCache, DisconnectLockPolicy};
use cacrremote_core::host_session::{
    DataOutcome, FrameSource, HostFrame, HostOptions, HostSession, HostTransport,
};
use cacrremote_core::lan_identity::ALL_INTERFACES;
use cacrremote_core::lan_manager::{
    DirectCallbacks, DirectError as LanDirectError, DirectPeerOptions, Hooks, LanPeer,
    PeerConnectionStatus, PrepareWork, SessionInfo, SessionManager,
};
use cacrremote_core::lan_transport::local_ip_interfaces;
use cacrremote_core::log_warn;
use cacrremote_core::privacy::PrivacySessionPolicy;
use cacrremote_core::recent_connections_store;
use cacrremote_core::remote_input::{InputBackend, InputOutcome};
use cacrremote_core::trusted_devices::TrustedDevices;
use cacrremote_minirtc::{
    ConnectionStatus, DirectError as RtcDirectError, DirectEvents, DirectOptions, Peer, PeerConfig,
    PeerEvents, SignalStatus, TurnMode, VideoCodec,
};
use cacrremote_platform::privacy_controller::{
    Factory as PrivacyFactory, PrivacyController, PrivacyScreenText,
};
use cacrremote_platform::session_microphone_defaults::PlatformSessionMicrophoneDefaults;
use cacrremote_platform::speaker_capture::{
    platform_speaker, platform_supports_muted_output, SpeakerCaptureController,
};
#[cfg(target_os = "macos")]
use cacrremote_platform::{
    macos_capture::CaptureInterruption,
    macos_headless_display::HeadlessDisplay,
    macos_privacy::{create_mac_privacy_backend, MainThreadDispatcher},
    macos_privacy_capture::MacPrivacyCapture,
};
use cacrremote_wire::constants::{
    CLIPBOARD_FILES_STREAM, CLIPBOARD_STREAM, CONTROL_STREAM, FILE_FEEDBACK_STREAM, FILE_STREAM,
    KEYBOARD_STREAM, MICROPHONE_STREAM, MOUSE_STREAM, WEB_CONTROL_STREAM,
};
use cacrremote_wire::cursor::HostPlatform;
use cacrremote_wire::display_stream_id::make_display_stream_id;
use cacrremote_wire::remote_action::{
    HostDisplay, HostInfo, MicrophoneControl, MicrophoneState, Payload, PrivacyCommand,
    PrivacyCommandFlag, PrivacyState, PrivacyStatus, RemoteAction,
};
use cacrremote_wire::web_clipboard;
use serde::Serialize;
use tauri::{Emitter, Manager};

use crate::clipboard::{ClipboardState, HostClipboard, PlatformClipboard};
use crate::display_modes::{HostResolution, NativeDisplay};
use crate::transfers::{FileTransferDto, Transfers};

const AUDIO_STREAM: &str = "control_audio";
/// Shown once when a muted capture never started.
const MUTE_LOCAL_AUDIO_FAILED: &str = "本机音频输出静音失败。请检查输出设备和系统音频录制权限。";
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
    /// Served by the Windows service's SYSTEM host rather than this window.
    pub managed: bool,
}

/// One LAN listener address.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAddress {
    pub address: String,
    pub port: u32,
}

/// LAN host status exposed to the window.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanStatus {
    pub enabled: bool,
    pub listening: bool,
    pub error: String,
    pub identity: String,
    pub password: String,
    pub password_pending: bool,
    pub port: u32,
    pub listen_all: bool,
    pub accepting: bool,
    pub addresses: Vec<LanAddress>,
    pub controllers: Vec<String>,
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
        #[cfg(target_os = "windows")]
        {
            let _ = app;
            let factory: PrivacyFactory = Arc::new(|| {
                cacrremote_platform::windows_privacy_screen::create_windows_privacy_backend()
            });
            let controller = Arc::new(PrivacyController::new(factory));
            controller.set_text(text);
            Self { controller }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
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
#[expect(
    clippy::too_many_arguments,
    reason = "the host loop forwards each session service it owns"
)]
fn handle_host_information(
    controller: &str,
    info: &HostInfo,
    preferred_display_resolutions: Vec<
        cacrremote_wire::display_resolution::DisplayResolutionPreference,
    >,
    clipboard_state: &ClipboardState,
    policy: &mut PrivacySessionPolicy,
    privacy: &PrivacyController,
    automatic_privacy: bool,
    resolution: &mut HostResolution,
) {
    if !preferred_display_resolutions.is_empty() {
        resolution.receive(controller, preferred_display_resolutions);
    }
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
    peers: &Arc<Mutex<PeerSet>>,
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
        if !send_reliable(peers, id, CONTROL_STREAM, message.as_bytes()) {
            sent = false;
        }
    }
    if sent {
        *last_revision = status.revision;
        *last_tick = Some(now);
    }
}

/// Controllers that asked for system audio; shared capture runs while any do.
#[derive(Default)]
struct AudioRequesters(HashSet<String>);

impl AudioRequesters {
    /// Applies one controller's toggle and reports whether capture should run.
    fn update(&mut self, controller: &str, enabled: bool) -> bool {
        if enabled {
            self.0.insert(controller.to_string());
        } else {
            self.0.remove(controller);
        }
        !self.0.is_empty()
    }

    /// Forgets a departed controller and reports whether capture should run.
    fn remove(&mut self, controller: &str) -> bool {
        self.0.remove(controller);
        !self.0.is_empty()
    }
}

/// Plays one controller's microphone into the host's virtual cable.
struct HostMicrophone {
    output: Option<cacrremote_platform::microphone::VirtualMicrophone>,
    controller: String,
    request: u32,
    defaults: PlatformSessionMicrophoneDefaults,
}

impl HostMicrophone {
    fn new() -> Self {
        let mut defaults = PlatformSessionMicrophoneDefaults::new();
        // Restore a switch a previous interrupted session left behind.
        defaults.recover();
        Self {
            output: None,
            controller: String::new(),
            request: 0,
            defaults,
        }
    }

    /// Applies one controller's request and returns the status to answer it.
    fn request(&mut self, controller: &str, control: MicrophoneControl) -> MicrophoneControl {
        let reply = |state| MicrophoneControl {
            request_id: control.request_id,
            state,
        };
        if control.state == MicrophoneState::Off {
            if self.controller == controller {
                self.close();
            }
            return reply(MicrophoneState::Off);
        }
        // One host plays one controller's microphone at a time.
        if !self.controller.is_empty() && self.controller != controller {
            return reply(MicrophoneState::Busy);
        }
        self.close();
        match cacrremote_platform::microphone::VirtualMicrophone::open() {
            Ok(output) => {
                self.output = Some(output);
                self.controller = controller.to_string();
                self.request = control.request_id;
                self.defaults.set_connected(true);
                reply(MicrophoneState::Ready)
            }
            Err(_) => reply(MicrophoneState::Unavailable),
        }
    }

    /// Queues received audio, reporting a broken cable stream once.
    fn frame(&mut self, controller: &str, pcm: &[u8]) -> Option<MicrophoneControl> {
        if self.controller != controller {
            return None;
        }
        let output = self.output.as_mut()?;
        if output.error().is_none() {
            output.push(pcm);
            return None;
        }
        let request = self.request;
        self.close();
        Some(MicrophoneControl {
            request_id: request,
            state: MicrophoneState::Unavailable,
        })
    }

    fn disconnected(&mut self, controller: &str) {
        if self.controller == controller {
            self.close();
        }
    }

    fn close(&mut self) {
        self.output = None;
        self.controller.clear();
        self.request = 0;
        self.defaults.set_connected(false);
    }
}

impl Drop for HostMicrophone {
    fn drop(&mut self) {
        self.close();
    }
}

/// The host's own display while the Mac has no monitor, shared with the loop.
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
struct HeadlessRuntime {
    display: Arc<Mutex<HeadlessDisplay>>,
    enabled: Arc<AtomicBool>,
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
    mute_local_audio: Arc<AtomicBool>,
    privacy: Arc<Mutex<Option<Arc<PrivacyController>>>>,
    automatic_privacy: Arc<AtomicBool>,
    peers: Arc<Mutex<PeerSet>>,
    lan_status: Arc<Mutex<LanStatus>>,
    lan_commands: Arc<Mutex<Option<Sender<LanCommand>>>>,
    /// A headless Windows session plugged the prepared virtual display.
    #[cfg(target_os = "windows")]
    virtual_display: Arc<AtomicBool>,
    /// A monitorless Mac hosts against a display CaCrRemote creates itself.
    #[cfg(target_os = "macos")]
    headless: HeadlessRuntime,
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

    /// A headless Windows host plugs the usbmmidd display the installer
    /// prepared, so capture starts against a real target instead of failing.
    fn ensure_display(&self, displays: Vec<DisplaySpec>) -> Result<Vec<DisplaySpec>, String> {
        #[cfg(target_os = "windows")]
        let mut displays = displays;
        #[cfg(target_os = "windows")]
        if displays.is_empty() {
            use cacrremote_platform::windows_virtual_display::{provision, resolve_virtual_mode};
            match provision(resolve_virtual_mode(true)) {
                Ok(plugged) => {
                    self.virtual_display.store(plugged > 0, Ordering::Relaxed);
                    displays = capture_displays()?;
                }
                Err(error) => log_warn!("Virtual display unavailable: {error}"),
            }
        }
        if displays.is_empty() {
            return Err("No capturable display".into());
        }
        Ok(displays)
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
        lan_directory: &Path,
        identity: &str,
        self_hosted: bool,
        fps: u32,
    ) -> Result<HostSnapshot, String> {
        if self.running.load(Ordering::Relaxed) {
            return Err("Host is already running".into());
        }
        let ip_only = config.is_ip_direct_only();
        if ip_only && !config.is_ip_direct_enabled() {
            return Err("IP direct mode requires IP connections".into());
        }
        if identity.is_empty() && !ip_only {
            return Err("Register this device before hosting".into());
        }
        let fps = fps.clamp(1, 120);
        // A monitorless Mac reports a synthetic output; create the host's own
        // display before capture looks for one.
        #[cfg(target_os = "macos")]
        {
            let enabled = config.is_auto_virtual_display_enabled();
            self.headless.enabled.store(enabled, Ordering::Relaxed);
            if let Ok(mut headless) = self.headless.display.lock() {
                headless.update(enabled, false, fps, Instant::now());
            }
        }
        let displays = capture_displays()?;
        let displays = self.ensure_display(displays)?;
        self.lock_on_disconnect
            .store(config.is_lock_on_disconnect(), Ordering::Relaxed);
        self.mute_local_audio
            .store(config.is_mute_local_audio(), Ordering::Relaxed);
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
        let peers = Arc::clone(&self.peers);
        {
            let mut set = peers.lock().map_err(|_| "Host unavailable")?;
            *set = PeerSet::default();
        }
        let clipboard_state = Arc::new(ClipboardState::new());
        let clipboard = ClipboardController::new(
            Arc::new(RoutedClipboard::new(
                Arc::clone(&clipboard_state),
                Arc::clone(&peers),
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
        let lan = if config.is_ip_direct_enabled() {
            let (sender, commands) = mpsc::channel();
            *self.lan_commands.lock().map_err(|_| "Host unavailable")? = Some(sender);
            let status = LanStatus {
                enabled: true,
                accepting: true,
                ..LanStatus::default()
            };
            *self.lan_status.lock().map_err(|_| "Host unavailable")? = status;
            Some(LanRuntime {
                directory: lan_directory.to_path_buf(),
                status: Arc::clone(&self.lan_status),
                commands,
                ip_only,
            })
        } else {
            *self.lan_commands.lock().map_err(|_| "Host unavailable")? = None;
            *self.lan_status.lock().map_err(|_| "Host unavailable")? = LanStatus::default();
            None
        };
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
            peers,
            lan,
            clipboard_state,
            clipboard,
            Arc::clone(&self.inbox),
            Arc::clone(&self.presence),
            Arc::clone(&self.transfers),
            Arc::clone(&self.lock_on_disconnect),
            Arc::clone(&self.mute_local_audio),
            trust,
            recent_directory.to_path_buf(),
            privacy,
            Arc::clone(&self.automatic_privacy),
            #[cfg(target_os = "macos")]
            self.headless.clone(),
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
        if let Ok(mut commands) = self.lan_commands.lock() {
            commands.take();
        }
        // Unplug only a display this host plugged; a driver the user set up
        // for other programs keeps its connector.
        #[cfg(target_os = "windows")]
        if self.virtual_display.swap(false, Ordering::Relaxed) {
            if let Err(error) = cacrremote_platform::windows_virtual_display::release() {
                log_warn!("Could not release the virtual display: {error}");
            }
        }
    }

    /// Current LAN listener state; defaults when IP direct is disabled.
    pub fn lan_status(&self) -> LanStatus {
        self.lan_status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    /// Applies one LAN settings update on the host loop thread.
    pub fn lan_update(
        &self,
        port: u32,
        listen_all: bool,
        accepting: bool,
        password: Option<String>,
    ) -> Result<LanStatus, String> {
        self.request_lan(|reply| LanCommand::Update {
            port,
            listen_all,
            accepting,
            password,
            reply,
        })
    }

    /// Starts a fresh LAN password; the value arrives later through [`LanStatus`].
    pub fn lan_new_password(&self) -> Result<LanStatus, String> {
        self.request_lan(|reply| LanCommand::NewPassword { reply })
    }

    fn request_lan(
        &self,
        command: impl FnOnce(Sender<Result<LanStatus, String>>) -> LanCommand,
    ) -> Result<LanStatus, String> {
        if !self.running.load(Ordering::Relaxed) {
            return Err("Host is not running".into());
        }
        let sender = self
            .lan_commands
            .lock()
            .map_err(|_| "Host unavailable")?
            .clone()
            .ok_or("IP direct connections are disabled")?;
        let (reply, result) = mpsc::channel();
        sender
            .send(command(reply))
            .map_err(|_| "Host is not running".to_string())?;
        result
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Host did not respond".to_string())?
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

    /// A running loop picks this up on the next listening change.
    pub fn set_mute_local_audio(&self, enabled: bool) {
        self.mute_local_audio.store(enabled, Ordering::Relaxed);
    }

    /// A running loop picks this up on its next display check.
    #[cfg(target_os = "macos")]
    pub fn set_headless_enabled(&self, enabled: bool) {
        self.headless.enabled.store(enabled, Ordering::Relaxed);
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

    fn resize(&self, displays: usize) {
        if let Ok(mut frames) = self.frames.lock() {
            frames.resize_with(displays, || None);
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

/// Sends issued by the host loop; the peer set routes each one.
trait PeerOps: Send + Sync {
    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool;
    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool;
    fn set_audio_send_paused(&self, remote: &str, paused: bool) -> bool;
    fn send_reliable(&self, stream: &str, data: &[u8]) -> bool;
    fn send_reliable_to(&self, remote: &str, stream: &str, data: &[u8]) -> bool;
    fn send_signal_message(&self, message: &[u8]) -> bool;
    fn disconnect(&self, transmission_id: &str, remote: &str) -> bool;
    fn close_direct(&self);
}

/// One native peer shared by the cloud path and a direct session.
#[derive(Default)]
struct PeerHandle {
    peer: Mutex<Option<Peer>>,
}

impl PeerHandle {
    fn init_direct(&self, options: &DirectOptions) -> bool {
        self.peer
            .lock()
            .ok()
            .is_some_and(|peer| peer.as_ref().is_some_and(|peer| peer.init_direct(options)))
    }

    fn start_direct_session(&self, offerer: bool) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.start_direct_session(offerer))
        })
    }

    fn receive_direct_signal(&self, message: &str) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.receive_direct_signal(message.as_bytes()))
        })
    }

    fn close_direct_session(&self) {
        if let Ok(mut peer) = self.peer.lock() {
            if let Some(current) = peer.as_ref() {
                let _ = current.close_direct_session();
            }
            // Drop the native peer to release the event callbacks it holds.
            *peer = None;
        }
    }
}

impl PeerOps for PeerHandle {
    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.send_audio(stream, pcm))
        })
    }

    fn set_audio_send_paused(&self, remote: &str, paused: bool) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.set_audio_send_paused(remote, paused))
        })
    }

    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.send_video(stream, &frame.nv12, frame.width, frame.height))
        })
    }

    fn send_reliable(&self, stream: &str, data: &[u8]) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.send_reliable(stream, data))
        })
    }

    fn send_reliable_to(&self, remote: &str, stream: &str, data: &[u8]) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.send_reliable_to(remote, stream, data))
        })
    }

    fn send_signal_message(&self, message: &[u8]) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.send_signal_message(message))
        })
    }

    fn disconnect(&self, transmission_id: &str, remote: &str) -> bool {
        self.peer.lock().ok().is_some_and(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.disconnect_peer(transmission_id, remote))
        })
    }

    fn close_direct(&self) {
        self.close_direct_session();
    }
}

/// The cloud peer plus one peer per direct controller, keyed by that
/// controller's MiniRTC peer id.
#[derive(Default)]
struct PeerSet {
    cloud: Option<Arc<dyn PeerOps>>,
    direct: BTreeMap<String, Arc<dyn PeerOps>>,
}

impl PeerSet {
    fn targets(&self) -> Vec<Arc<dyn PeerOps>> {
        let mut peers = Vec::with_capacity(1 + self.direct.len());
        if let Some(peer) = &self.cloud {
            peers.push(Arc::clone(peer));
        }
        peers.extend(self.direct.values().cloned());
        peers
    }

    /// Applies one controller's pause to the peer that owns it; capture and
    /// video keep running for the others.
    fn set_audio_send_paused(&self, remote: &str, paused: bool) -> bool {
        let mut applied = false;
        for peer in self.targets() {
            applied |= peer.set_audio_send_paused(remote, paused);
        }
        applied
    }

    fn send_signal(&self, message: &[u8]) -> bool {
        self.cloud
            .as_ref()
            .is_some_and(|peer| peer.send_signal_message(message))
    }

    fn controllers(&self) -> Vec<String> {
        self.direct.keys().cloned().collect()
    }
}

#[derive(Default)]
struct HostPeers(Arc<Mutex<PeerSet>>);

impl HostTransport for HostPeers {
    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool {
        // Snapshot under the lock and send outside it: a native send may
        // report a connection edge, whose callback re-enters the peer set.
        let peers = self.0.lock().map(|set| set.targets()).unwrap_or_default();
        let mut sent = false;
        for peer in peers {
            sent |= peer.send_video(stream, frame);
        }
        sent
    }

    fn send_control(&self, stream: &str, data: &[u8]) -> bool {
        let peers = self.0.lock().map(|set| set.targets()).unwrap_or_default();
        let mut sent = false;
        for peer in peers {
            sent |= peer.send_reliable(stream, data);
        }
        sent
    }
}

/// One accepted direct session: the native peer plus the callback bridge that
/// feeds MiniRTC events into the host loop.
struct DirectPeer {
    handle: Arc<PeerHandle>,
    controller: String,
    tx: Sender<Event>,
    peers: Arc<Mutex<PeerSet>>,
    callbacks: Mutex<Option<Arc<dyn DirectCallbacks>>>,
    self_ref: Weak<DirectPeer>,
}

impl DirectEvents for DirectPeer {
    fn send_signal(&self, message: &[u8]) -> bool {
        self.callbacks
            .lock()
            .ok()
            .and_then(|callbacks| callbacks.clone())
            .is_some_and(|callbacks| callbacks.send_signal(message))
    }

    fn error(&self, error: RtcDirectError) {
        if let Some(callbacks) = self
            .callbacks
            .lock()
            .ok()
            .and_then(|callbacks| callbacks.clone())
        {
            callbacks.on_error(map_direct_error(error));
        }
    }
}

impl PeerEvents for DirectPeer {
    fn connection_status(&self, status: ConnectionStatus, remote_id: &str) {
        // Direct sessions use the configured remote peer id; MiniRTC echoes it.
        if !remote_id.is_empty() && remote_id != self.controller {
            log_warn!(
                "LAN direct controller id mismatch: expected {}, received {remote_id}",
                self.controller
            );
        }
        if let Some(callbacks) = self
            .callbacks
            .lock()
            .ok()
            .and_then(|callbacks| callbacks.clone())
        {
            callbacks.connection_status(map_peer_status(status));
        }
        if let Ok(mut set) = self.peers.lock() {
            match status {
                ConnectionStatus::Connected => {
                    let handle: Arc<dyn PeerOps> = self.handle.clone();
                    set.direct.insert(self.controller.clone(), handle);
                }
                ConnectionStatus::Disconnected
                | ConnectionStatus::Failed
                | ConnectionStatus::Closed => {
                    set.direct.remove(&self.controller);
                }
                _ => {}
            }
        }
        let _ = self
            .tx
            .send(Event::Connection(status, self.controller.clone()));
    }

    fn data(&self, data: &[u8], _remote_id: &str, source_id: &str) {
        let _ = self.tx.send(Event::Data(
            data.to_vec(),
            self.controller.clone(),
            source_id.to_string(),
        ));
    }
}

impl LanPeer for DirectPeer {
    fn init_direct(
        &self,
        options: &DirectPeerOptions,
        callbacks: Arc<dyn DirectCallbacks>,
    ) -> bool {
        let Some(this) = self.self_ref.upgrade() else {
            return false;
        };
        if let Ok(mut current) = self.callbacks.lock() {
            *current = Some(callbacks);
        }
        let options = DirectOptions {
            local_id: options.local_id.clone(),
            remote_id: options.remote_id.clone(),
            session_id: options.session_id.clone(),
            local_address: options.local_address.clone(),
            remote_address: options.remote_address.clone(),
            offerer: options.offerer,
            events: this,
        };
        self.handle.init_direct(&options)
    }

    fn start_direct_session(&self, offerer: bool) -> bool {
        self.handle.start_direct_session(offerer)
    }

    fn receive_direct_signal(&self, message: &str) -> bool {
        self.handle.receive_direct_signal(message)
    }

    fn close_direct_session(&self) {
        self.handle.close_direct_session();
        if let Ok(mut set) = self.peers.lock() {
            set.direct.remove(&self.controller);
        }
        if let Ok(mut callbacks) = self.callbacks.lock() {
            *callbacks = None;
        }
    }
}

/// Clipboard writes routed through the peer set instead of one cloud peer.
struct RoutedClipboard {
    inner: HostClipboard,
    peers: Arc<Mutex<PeerSet>>,
}

impl RoutedClipboard {
    fn new(state: Arc<ClipboardState>, peers: Arc<Mutex<PeerSet>>) -> Self {
        Self {
            // The inner host only supplies session bookkeeping; sends route below.
            inner: HostClipboard::new(state, Arc::new(Mutex::new(None))),
            peers,
        }
    }
}

impl ClipboardHost for RoutedClipboard {
    fn send_controller_data(&self, remote_id: &str, stream: &str, data: &[u8]) -> bool {
        if !self.inner.is_authorized_controller(remote_id) {
            return false;
        }
        send_reliable(&self.peers, remote_id, stream, data)
    }

    fn send_viewer_data(&self, session: &SessionView, stream: &str, data: &[u8]) -> bool {
        self.inner.send_viewer_data(session, stream, data)
    }

    fn is_authorized_controller(&self, remote_id: &str) -> bool {
        self.inner.is_authorized_controller(remote_id)
    }

    fn controller_events(&self, remote_id: &str) -> Option<EventToken> {
        self.inner.controller_events(remote_id)
    }

    fn data_allowed(&self, events: EventToken) -> bool {
        self.inner.data_allowed(events)
    }

    fn connected_controllers(&self) -> Vec<String> {
        self.inner.connected_controllers()
    }

    fn find_remote_session(&self, remote_id: &str) -> Option<SessionView> {
        self.inner.find_remote_session(remote_id)
    }

    fn remote_sessions(&self) -> Vec<SessionView> {
        self.inner.remote_sessions()
    }

    fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>> {
        self.inner.clipboard_text(events)
    }

    fn set_device_sync_enabled(
        &self,
        device_preference_key: &str,
        enabled: bool,
    ) -> Vec<(String, u64)> {
        self.inner
            .set_device_sync_enabled(device_preference_key, enabled)
    }
}

enum LanCommand {
    Update {
        port: u32,
        listen_all: bool,
        accepting: bool,
        password: Option<String>,
        reply: Sender<Result<LanStatus, String>>,
    },
    NewPassword {
        reply: Sender<Result<LanStatus, String>>,
    },
}

/// LAN state owned by the host loop.
struct LanRuntime {
    directory: PathBuf,
    status: Arc<Mutex<LanStatus>>,
    commands: Receiver<LanCommand>,
    ip_only: bool,
}

fn map_direct_error(error: RtcDirectError) -> LanDirectError {
    match error {
        RtcDirectError::InvalidSignal => LanDirectError::InvalidSignal,
        RtcDirectError::SignalSendFailed => LanDirectError::SignalSendFailed,
        RtcDirectError::DtlsHandshakeFailed => LanDirectError::DtlsHandshakeFailed,
        RtcDirectError::RequiredCryptoUnsupported => LanDirectError::RequiredCryptoUnsupported,
        RtcDirectError::SrtpInstallFailed => LanDirectError::SrtpInstallFailed,
        RtcDirectError::NetworkPolicyFailed => LanDirectError::NetworkPolicyFailed,
        RtcDirectError::FingerprintMissing => LanDirectError::FingerprintMissing,
        RtcDirectError::FingerprintMismatch => LanDirectError::FingerprintMismatch,
        RtcDirectError::SrtpKeyExportFailed => LanDirectError::SrtpKeyExportFailed,
    }
}

fn map_peer_status(status: ConnectionStatus) -> PeerConnectionStatus {
    match status {
        ConnectionStatus::Connecting => PeerConnectionStatus::Connecting,
        ConnectionStatus::Connected => PeerConnectionStatus::Connected,
        ConnectionStatus::Gathering => PeerConnectionStatus::Gathering,
        ConnectionStatus::Disconnected => PeerConnectionStatus::Disconnected,
        ConnectionStatus::Failed => PeerConnectionStatus::Failed,
        ConnectionStatus::Closed => PeerConnectionStatus::Closed,
        ConnectionStatus::IncorrectPassword
        | ConnectionStatus::NoSuchTransmissionId
        | ConnectionStatus::RemoteUnavailable
        | ConnectionStatus::ProxyRelayUnavailable => PeerConnectionStatus::Other,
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

    fn set_displays(&mut self, displays: &[DisplaySpec]) {
        self.injector.set_displays(display_bounds(displays));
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

    fn set_displays(&mut self, displays: &[DisplaySpec]) {
        self.injector.set_displays(display_bounds(displays));
    }
}

#[cfg(target_os = "windows")]
impl InputBackend for HostInput {
    fn apply(&mut self, _controller: &str, action: &RemoteAction) -> InputOutcome {
        let applied = match &action.payload {
            Payload::Mouse(mouse) => self.injector.send_mouse(mouse, self.display),
            Payload::Keyboard(key) => self.injector.send_key(key),
            Payload::TextInput(text) => self.injector.send_text(text),
            Payload::TouchFrame => self
                .injector
                .send_touch(&action.contacts, action.touch_display),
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
impl HostInput {
    fn set_displays(&mut self, _displays: &[DisplaySpec]) {}
}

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
    Audio(Vec<u8>, String, String),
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

    fn audio(&self, data: &[u8], remote_id: &str, source_id: &str) {
        let _ = self.tx.send(Event::Audio(
            data.to_vec(),
            remote_id.to_string(),
            source_id.to_string(),
        ));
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

#[expect(
    clippy::too_many_arguments,
    reason = "the host loop receives every resource it owns"
)]
fn spawn(
    app: tauri::AppHandle,
    snapshot: Arc<Mutex<HostSnapshot>>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    mine: u64,
    peer_config: PeerConfig,
    announcement_cache: String,
    mut displays: Vec<DisplaySpec>,
    fps: u32,
    peers: Arc<Mutex<PeerSet>>,
    lan: Option<LanRuntime>,
    clipboard_state: Arc<ClipboardState>,
    clipboard: ClipboardController,
    inbox: Arc<Mutex<AnnouncementInbox>>,
    presence: Arc<Mutex<DevicePresenceCache>>,
    transfers: Arc<Transfers>,
    lock_on_disconnect: Arc<AtomicBool>,
    mute_local_audio: Arc<AtomicBool>,
    mut trust: ControllerTrust,
    recent_directory: PathBuf,
    privacy: HostPrivacy,
    automatic_privacy: Arc<AtomicBool>,
    #[cfg(target_os = "macos")] headless: HeadlessRuntime,
) {
    thread::spawn(move || {
        let ip_only = lan.as_ref().is_some_and(|lan| lan.ip_only);
        let transmission_id = peer_config.user_id.clone();
        let (tx, rx) = mpsc::channel();
        if !ip_only {
            if let Err(error) = create_peer(
                &peer_config,
                &announcement_cache,
                &peers,
                tx.clone(),
                displays.len(),
            ) {
                finish(&app, &snapshot, &running, error);
                return;
            }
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
        let mut resolution = HostResolution::new(
            displays
                .iter()
                .map(|display| NativeDisplay::new(display.id, display.handle))
                .collect(),
            crate::display_modes::PlatformResolution,
        );
        let mut host = HostSession::new(
            input_backend(&displays),
            HostPeers(Arc::clone(&peers)),
            SharedQueues(Arc::clone(&queues)),
            HostOptions {
                displays: displays.len(),
                fps,
            },
        );
        host.set_host_information(info);
        host.set_display_resolutions(resolution.announced().to_vec());
        let sends = Arc::new(BrowserSends::new(Arc::clone(&peers)));
        let browser_peers = Arc::clone(&peers);
        let browser_send = Arc::new(
            move |controller: &str, message: &serde_json::Value| -> bool {
                let text = message.to_string();
                text.len() <= 60_000
                    && send_reliable(&browser_peers, controller, CONTROL_STREAM, text.as_bytes())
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
        let reserve_peers = Arc::clone(&peers);
        let reserve_transfers = Arc::clone(&transfers);
        let reserve = Arc::new(move |controller: &str, id: u32, directory: &Path| -> bool {
            reserve_transfers
                .receiver(controller, file_feedback(&reserve_peers, controller))
                .reserve_directory(id, directory.to_path_buf())
        });
        let cancel_sends = Arc::clone(&sends);
        let cancel = Arc::new(move |controller: &str, id: u32| cancel_sends.cancel(controller, id));
        #[cfg(target_os = "macos")]
        let drop_directory: Option<DropDirectoryFn> = Some(Arc::new(|x, y| {
            cacrremote_platform::macos_drop_directory::drop_directory_at_point(x, y)
        }));
        #[cfg(not(target_os = "macos"))]
        let drop_directory: Option<DropDirectoryFn> = None;
        let browser = FileBrowser::new(BrowserCallbacks {
            send: browser_send,
            enqueue,
            reserve,
            cancel: Some(cancel),
            drop_directory,
            observe: None,
        });
        let audio_sink = {
            let peers = Arc::clone(&peers);
            Box::new(move |frame: &[i16]| {
                let mut pcm = Vec::with_capacity(frame.len() * 2);
                for sample in frame {
                    pcm.extend_from_slice(&sample.to_le_bytes());
                }
                // Snapshot under the lock; a native send may re-enter the set.
                let targets = peers.lock().map(|set| set.targets()).unwrap_or_default();
                for peer in targets {
                    let _ = peer.send_audio(AUDIO_STREAM, &pcm);
                }
            })
        };
        let mut audio = SpeakerCaptureController::new(Arc::new(platform_speaker), audio_sink);
        let mut audio_requesters = AudioRequesters::default();
        // Mute the host's playback only while a controller listens.
        let update_audio = |audio: &SpeakerCaptureController, listeners: bool| {
            audio.set_enabled(listeners);
            audio.set_mute_local_output(
                mute_local_audio.load(Ordering::Relaxed)
                    && platform_supports_muted_output()
                    && listeners,
            );
        };
        let mut microphone = HostMicrophone::new();
        let mut manager = None;
        let lan_error = Arc::new(Mutex::new(String::new()));
        if let Some(runtime) = lan.as_ref() {
            let hooks = lan_hooks(
                Arc::clone(&peers),
                tx.clone(),
                peer_config.clone(),
                announcement_cache.clone(),
                displays.len(),
                Arc::clone(&lan_error),
                recent_directory.clone(),
            );
            match SessionManager::host(runtime.directory.clone(), hooks) {
                Ok(created) => manager = Some(created),
                Err(error) => {
                    if runtime.ip_only {
                        finish(&app, &snapshot, &running, error);
                        return;
                    }
                    log_warn!("LAN initialization failed: {error}");
                    if let Ok(mut current) = lan_error.lock() {
                        *current = error;
                    }
                }
            }
        }
        let mut stored_password = String::new();
        let mut accepting = true;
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
        let mut last_lan_status = Instant::now();
        let mut transfers_version = transfers.version();
        let mut privacy_policy = PrivacySessionPolicy::new();
        let mut last_privacy_revision = 0u32;
        let mut last_privacy_tick: Option<Instant> = None;
        #[cfg(target_os = "macos")]
        let mut capture_target: Option<u32> = None;
        let mut capture_down = false;
        let mut capture_retry: Option<Instant> = None;
        let mut last_topology = Instant::now();
        #[cfg(target_os = "macos")]
        let mut last_privacy_filter: Option<Instant> = None;
        let started = Instant::now();
        while running.load(Ordering::Relaxed) && ticket.load(Ordering::Relaxed) == mine {
            let now = Instant::now();
            let now_ms = now.duration_since(started).as_millis() as u64;
            if let Some(runtime) = lan.as_ref() {
                let commands: Vec<LanCommand> = runtime.commands.try_iter().collect();
                for command in commands {
                    let (reply, result) = handle_lan_command(
                        &mut manager,
                        &mut accepting,
                        &peers,
                        &stored_password,
                        command,
                    );
                    if let Ok(status) = &result {
                        if let Ok(mut shared) = runtime.status.lock() {
                            *shared = status.clone();
                        }
                    }
                    let _ = reply.send(result);
                }
            }
            if let Some(current) = manager.as_mut() {
                current.finish_password_change();
                current.tick();
                let new = current.take_new_password();
                if !new.is_empty() {
                    stored_password = new;
                }
                if let Some(issue) = current.take_listener_warning() {
                    log_warn!(
                        "LAN listener {}:{} failed: {}",
                        issue.address,
                        issue.port,
                        issue.error
                    );
                }
            }
            if let Some(runtime) = lan.as_ref() {
                if now.duration_since(last_lan_status) >= STATUS_INTERVAL {
                    last_lan_status = now;
                    let controllers = peers
                        .lock()
                        .map(|set| set.controllers())
                        .unwrap_or_default();
                    let mut status = build_lan_status(
                        manager.as_ref(),
                        &stored_password,
                        accepting,
                        controllers,
                    );
                    if status.error.is_empty() {
                        if let Ok(error) = lan_error.lock() {
                            status.error = error.clone();
                        }
                    }
                    if let Ok(mut shared) = runtime.status.lock() {
                        *shared = status.clone();
                    }
                    if let Ok(mut current) = snapshot.lock() {
                        current.error = status.error;
                        if runtime.ip_only {
                            // Without a cloud identity the listener is the signal.
                            current.signal =
                                if manager.as_ref().is_some_and(|manager| manager.listening()) {
                                    "registered".into()
                                } else {
                                    "connecting".into()
                                };
                        }
                    }
                }
            }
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
                                resolution.connected(&controller, now_ms);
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
                            resolution.forget(&controller);
                            lock_request.disconnected(
                                &controller,
                                lock_on_disconnect.load(Ordering::Relaxed),
                            );
                            update_audio(&audio, audio_requesters.remove(&controller));
                            microphone.disconnected(&controller);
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
                    Ok(Event::Audio(data, controller, stream)) => {
                        if stream == MICROPHONE_STREAM {
                            if let Some(status) = microphone.frame(&controller, &data) {
                                send_microphone_status(&peers, &controller, status);
                            }
                        }
                    }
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
                                    .receiver(&controller, file_feedback(&peers, &controller));
                                receiver.on_data(&data, now);
                            } else if stream == FILE_FEEDBACK_STREAM {
                                // ACKs for files this host sends to the browser.
                                sends.acknowledge(&controller, &data, now);
                            } else if browser_message(&browser, &peers, &controller, &stream, &data)
                            {
                                // Browser requests and capability queries.
                            } else {
                                let outcome = host.data(&controller, &stream, &data, now);
                                match outcome {
                                    DataOutcome::HostInformation {
                                        info,
                                        preferred_display_resolutions,
                                    } => handle_host_information(
                                        &controller,
                                        &info,
                                        preferred_display_resolutions,
                                        &clipboard_state,
                                        &mut privacy_policy,
                                        &privacy.controller,
                                        automatic_privacy.load(Ordering::Relaxed),
                                        &mut resolution,
                                    ),
                                    DataOutcome::DisplayResolution(change) => {
                                        resolution.queue(&controller, change);
                                    }
                                    DataOutcome::AudioCapture(enabled) => {
                                        update_audio(
                                            &audio,
                                            audio_requesters.update(&controller, enabled),
                                        );
                                        // Audio is broadcast, so each controller pauses its
                                        // own stream instead of hearing the others' choice.
                                        if let Ok(set) = peers.lock() {
                                            let _ =
                                                set.set_audio_send_paused(&controller, !enabled);
                                        }
                                    }
                                    DataOutcome::MicrophoneRequest(control) => {
                                        let status = microphone.request(&controller, control);
                                        send_microphone_status(&peers, &controller, status);
                                    }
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
                        send_reliable(&peers, &controller, CONTROL_STREAM, message.as_bytes());
                    }
                    Action::Admit {
                        controller,
                        early_host_information,
                    } => {
                        record_incoming(&recent_directory, &controller, false);
                        host.controller_connected(&controller);
                        lock_request.connected(&controller);
                        resolution.connected(&controller, now_ms);
                        // The controller sent host information while the proof
                        // was in flight; process it now that the session exists.
                        if let Some((stream, data)) = early_host_information {
                            if let DataOutcome::HostInformation {
                                info,
                                preferred_display_resolutions,
                            } = host.data(&controller, &stream, &data, now)
                            {
                                handle_host_information(
                                    &controller,
                                    &info,
                                    preferred_display_resolutions,
                                    &clipboard_state,
                                    &mut privacy_policy,
                                    &privacy.controller,
                                    automatic_privacy.load(Ordering::Relaxed),
                                    &mut resolution,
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
                        resolution.forget(&controller);
                        lock_request
                            .disconnected(&controller, lock_on_disconnect.load(Ordering::Relaxed));
                        update_audio(&audio, audio_requesters.remove(&controller));
                        microphone.disconnected(&controller);
                        if notify {
                            let message = ControllerTrust::rejection_message(reason);
                            send_reliable(&peers, &controller, CONTROL_STREAM, message.as_bytes());
                        } else {
                            disconnect_controller(&peers, &transmission_id, &controller);
                        }
                    }
                    Action::Close { controller } => {
                        disconnect_controller(&peers, &transmission_id, &controller);
                    }
                }
            }
            if lock_request.take_request(lock_on_disconnect.load(Ordering::Relaxed)) {
                request_screen_lock();
            }
            let _ = host.take_video_settings();
            host.tick(now);
            let active_controllers: Vec<String> = host.controllers().cloned().collect();
            let resolution_tick = resolution.tick(&active_controllers, now);
            if resolution_tick.announce {
                host.set_display_resolutions(resolution.announced().to_vec());
                host.announce_host_information();
            }
            for (controller, action) in resolution_tick.replies {
                let message = action.to_json();
                if !message.is_empty() {
                    send_reliable(&peers, &controller, CONTROL_STREAM, message.as_bytes());
                }
            }
            clipboard.tick(now);
            transfers.pump(now);
            sends.tick(now);
            if audio.take_mute_failure() {
                log_warn!("Local audio output could not be muted");
                let _ = app.emit("host-warning", MUTE_LOCAL_AUDIO_FAILED);
            }

            // A monitor hot-plug changes the display list; restart capture and
            // announce the new geometry rather than stream stale slots.
            #[cfg(target_os = "macos")]
            let display_off_active = capture_target.is_some();
            #[cfg(not(target_os = "macos"))]
            let display_off_active = false;
            if !display_off_active && now.duration_since(last_topology) >= Duration::from_secs(2) {
                last_topology = now;
                // Keep a display of our own while the Mac has no monitor; a
                // change then reaches capture through the topology check below.
                #[cfg(target_os = "macos")]
                if let Ok(mut display) = headless.display.lock() {
                    display.update(headless.enabled.load(Ordering::Relaxed), true, fps, now);
                }
                if let Ok(current) = capture_displays() {
                    if topology_changed(&displays, &current) {
                        log_warn!("Display topology changed; restarting capture");
                        drop(capturers);
                        displays = current;
                        queues.resize(displays.len());
                        host.set_display_count(displays.len());
                        host.input_mut().backend_mut().set_displays(&displays);
                        capturers = start_capture(&queues, &displays, fps);
                        if capturers.is_empty() {
                            capture_down = true;
                            capture_retry = Some(now + Duration::from_secs(2));
                        } else {
                            capture_down = false;
                            capture_retry = None;
                            privacy.controller.capture_changed(true);
                        }
                        resolution = HostResolution::new(
                            displays
                                .iter()
                                .map(|display| NativeDisplay::new(display.id, display.handle))
                                .collect(),
                            crate::display_modes::PlatformResolution,
                        );
                        host.set_host_information(host_information(&displays, fps));
                        host.set_display_resolutions(resolution.announced().to_vec());
                        host.announce_host_information();
                    }
                }
            }
            #[cfg(target_os = "windows")]
            if capture_down && capture_retry.is_none_or(|at| now >= at) {
                capture_retry = None;
                capturers = start_capture(&queues, &displays, fps);
                capture_down = capturers.is_empty();
                if capture_down {
                    capture_retry = Some(now + Duration::from_secs(2));
                } else {
                    privacy.controller.capture_changed(true);
                }
            }

            // Display-off privacy captures the isolated desktop alone; a mode
            // switch restarts the streams instead of pausing them and
            // republishes geometry once the virtual display is the target.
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
                    let mode_changed = wanted != capture_target;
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
                    // Publish only what is streamed: the isolated desktop's
                    // single display during display-off, the physical list
                    // after it ends.
                    if mode_changed {
                        let shown = match wanted {
                            Some(target) => display_off_displays(target),
                            None => displays.clone(),
                        };
                        queues.resize(shown.len());
                        host.set_display_count(shown.len());
                        host.input_mut().backend_mut().set_displays(&shown);
                        resolution = HostResolution::new(
                            shown
                                .iter()
                                .map(|display| NativeDisplay::new(display.id, display.handle))
                                .collect(),
                            crate::display_modes::PlatformResolution,
                        );
                        host.set_host_information(host_information(&shown, fps));
                        host.set_display_resolutions(resolution.announced().to_vec());
                        host.announce_host_information();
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
                &peers,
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
                let sent = peers
                    .lock()
                    .map(|set| set.send_signal(payload.as_bytes()))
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
                let sent = peers
                    .lock()
                    .map(|set| set.send_signal(message.as_bytes()))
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
        resolution.restore_all();
        audio.shutdown();
        transfers.cancel_all();
        sends.stop();
        browser.stop();
        let _ = app.emit("file-transfer", transfers.snapshot());
        privacy.controller.capture_changed(false);
        drop(capturers);
        #[cfg(target_os = "macos")]
        if let Ok(mut display) = headless.display.lock() {
            display.release(Instant::now());
        }
        if let Some(mut manager) = manager.take() {
            manager.stop();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !manager.quiescent() && Instant::now() < deadline {
                manager.tick();
                thread::sleep(Duration::from_millis(2));
            }
            if !manager.quiescent() {
                log_warn!("LAN shutdown pending: {}", manager.pending_work());
            }
        }
        if let Some(runtime) = lan.as_ref() {
            if let Ok(mut status) = runtime.status.lock() {
                status.enabled = false;
                status.listening = false;
                status.accepting = false;
                status.controllers.clear();
            }
        }
        if let Ok(mut set) = peers.lock() {
            *set = PeerSet::default();
        }
        finish(&app, &snapshot, &running, String::new());
    });
}

/// ACKs for one controller's received chunks go back on the feedback stream.
fn file_feedback(peers: &Arc<Mutex<PeerSet>>, controller: &str) -> SendFn {
    let peers = Arc::clone(peers);
    let controller = controller.to_string();
    Arc::new(move |stream: &str, data: &[u8]| {
        if send_reliable(&peers, &controller, stream, data) {
            0
        } else {
            -1
        }
    })
}

fn send_reliable(peers: &Arc<Mutex<PeerSet>>, controller: &str, stream: &str, data: &[u8]) -> bool {
    // Resolve under the lock, send outside it: a native send may report a
    // connection edge, whose callback re-enters the peer set.
    let peer = peers.lock().ok().and_then(|set| {
        set.direct
            .get(controller)
            .cloned()
            .or_else(|| set.cloud.clone())
    });
    peer.is_some_and(|peer| peer.send_reliable_to(controller, stream, data))
}

/// Answers a controller's microphone request or failure with a status.
fn send_microphone_status(
    peers: &Arc<Mutex<PeerSet>>,
    controller: &str,
    status: MicrophoneControl,
) {
    let message = RemoteAction {
        payload: Payload::MicrophoneStatus(status),
        ..RemoteAction::default()
    }
    .to_json();
    if !message.is_empty() {
        send_reliable(peers, controller, CONTROL_STREAM, message.as_bytes());
    }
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
    peers: &Arc<Mutex<PeerSet>>,
    transmission_id: &str,
    controller: &str,
) -> bool {
    // Close outside the peer-set lock: native close may fire callbacks that
    // re-enter the set. A direct controller is closed locally; anything else
    // is the cloud peer's transmission.
    let direct = peers
        .lock()
        .ok()
        .and_then(|mut set| set.direct.remove(controller));
    if let Some(peer) = direct {
        peer.close_direct();
        return true;
    }
    let cloud = peers.lock().ok().and_then(|set| set.cloud.clone());
    cloud.is_some_and(|peer| peer.disconnect(transmission_id, controller))
}

/// One controller's outgoing browser downloads.
struct BrowserSend {
    session: TransferSession,
    current: Mutex<u32>,
}

/// Outgoing file sends a controller asked to download from this host.
struct BrowserSends {
    peers: Arc<Mutex<PeerSet>>,
    sessions: Mutex<BTreeMap<String, Arc<BrowserSend>>>,
}

impl BrowserSends {
    fn new(peers: Arc<Mutex<PeerSet>>) -> Self {
        Self {
            peers,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    fn sender(&self, controller: &str) -> Option<Arc<BrowserSend>> {
        let mut sessions = self.sessions.lock().ok()?;
        if let Some(sender) = sessions.get(controller) {
            return Some(Arc::clone(sender));
        }
        let peers = Arc::clone(&self.peers);
        let peer = controller.to_string();
        let send: SendFn = Arc::new(move |stream: &str, data: &[u8]| {
            if send_reliable(&peers, &peer, stream, data) {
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
    peers: &Arc<Mutex<PeerSet>>,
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
                peers,
                controller,
                CONTROL_STREAM,
                reply.to_string().as_bytes(),
            );
            true
        }
        _ => false,
    }
}

/// Creates a host peer with the host's streams but without connecting it.
fn build_peer(
    config: &PeerConfig,
    announcement_cache: &str,
    events: Arc<dyn PeerEvents>,
    displays: usize,
) -> Result<Peer, String> {
    let peer = Peer::new(config, events).map_err(|error| error.to_string())?;
    for display in 0..displays {
        peer.add_video_stream(&make_display_stream_id(display));
    }
    peer.add_audio_stream(AUDIO_STREAM);
    peer.add_audio_stream(MICROPHONE_STREAM);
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
    Ok(peer)
}

fn create_peer(
    config: &PeerConfig,
    announcement_cache: &str,
    peers: &Arc<Mutex<PeerSet>>,
    tx: Sender<Event>,
    displays: usize,
) -> Result<(), String> {
    let peer = build_peer(
        config,
        announcement_cache,
        Arc::new(Events { tx }),
        displays,
    )?;
    peer.init().map_err(|error| error.to_string())?;
    let handle = Arc::new(PeerHandle {
        peer: Mutex::new(Some(peer)),
    });
    peers.lock().map_err(|_| "Peer unavailable")?.cloud = Some(handle);
    Ok(())
}

/// Builds the native peer for one accepted direct session. Runs on the
/// manager's worker thread; the manager installs the callbacks afterwards.
fn create_direct_peer(
    info: &SessionInfo,
    config: &PeerConfig,
    announcement_cache: &str,
    displays: usize,
    peers: Arc<Mutex<PeerSet>>,
    tx: Sender<Event>,
) -> Option<Arc<dyn LanPeer>> {
    let mut config = config.clone();
    // Direct sessions carry the LAN identity the manager assigned, not this
    // device's cloud identity.
    config.user_id = info.local_id.clone();
    config.turn_mode = TurnMode::Disabled;
    let handle = Arc::new(PeerHandle::default());
    let direct = Arc::new_cyclic(|weak| DirectPeer {
        handle: Arc::clone(&handle),
        controller: info.remote_id.clone(),
        tx,
        peers,
        callbacks: Mutex::new(None),
        self_ref: weak.clone(),
    });
    let peer = match build_peer(&config, announcement_cache, direct.clone(), displays) {
        Ok(peer) => peer,
        Err(error) => {
            log_warn!("LAN direct peer creation failed: {error}");
            return None;
        }
    };
    let mut slot = handle.peer.lock().ok()?;
    *slot = Some(peer);
    drop(slot);
    Some(direct)
}

/// Manager hooks that turn each accepted direct session into a host peer set
/// member. The manager drives sessions and the host loop handles their events.
fn lan_hooks(
    peers: Arc<Mutex<PeerSet>>,
    tx: Sender<Event>,
    config: PeerConfig,
    announcement_cache: String,
    displays: usize,
    error: Arc<Mutex<String>>,
    history_directory: PathBuf,
) -> Hooks {
    let prepare_peers = Arc::clone(&peers);
    let prepare_tx = tx;
    let prepare = Box::new(move |info: &SessionInfo| {
        let info = info.clone();
        let config = config.clone();
        let announcement_cache = announcement_cache.clone();
        let peers = Arc::clone(&prepare_peers);
        let tx = prepare_tx.clone();
        let work: PrepareWork = Box::new(move || {
            create_direct_peer(&info, &config, &announcement_cache, displays, peers, tx)
        });
        Some(work)
    });
    let closed_peers = Arc::clone(&peers);
    Hooks {
        prepare: Some(prepare),
        connected: Some(Box::new(move |info: &SessionInfo| {
            // Incoming sessions are accepted by this listener; record the
            // controller address for the 被控 history.
            if info.incoming {
                record_incoming(&history_directory, &info.channel.remote_address(), true);
            }
        })),
        closed: Some(Box::new(move |info| {
            if let Ok(mut set) = closed_peers.lock() {
                set.direct.remove(&info.remote_id);
            }
        })),
        error: Some(Box::new(move |message| {
            if let Ok(mut current) = error.lock() {
                *current = message.to_string();
            }
        })),
        ..Hooks::default()
    }
}

/// Non-empty listener bind failure, wildcard first, for the status surface.
fn lan_status_error(manager: &SessionManager) -> String {
    let wildcard = manager
        .identity()
        .is_some_and(|identity| identity.listen_all());
    if wildcard {
        let error = manager.listener_error(ALL_INTERFACES);
        if !error.is_empty() {
            return error;
        }
    }
    manager
        .interfaces()
        .iter()
        .map(|interface| manager.listener_error(&interface.address))
        .find(|error| !error.is_empty())
        .unwrap_or_default()
}

fn build_lan_status(
    manager: Option<&SessionManager>,
    password: &str,
    accepting: bool,
    controllers: Vec<String>,
) -> LanStatus {
    let Some(manager) = manager else {
        return LanStatus {
            enabled: true,
            accepting,
            password: password.to_string(),
            controllers,
            ..LanStatus::default()
        };
    };
    let identity = manager.identity();
    let listen_all = identity.is_some_and(|identity| identity.listen_all());
    let address = manager
        .interfaces()
        .first()
        .map(|interface| interface.address.clone())
        .or_else(|| {
            identity
                .and_then(|identity| identity.settings().get("address"))
                .and_then(serde_json::Value::as_str)
                .filter(|address| !address.is_empty())
                .map(str::to_string)
        });
    let port = address
        .as_deref()
        .map(|address| manager.port_for(address))
        .unwrap_or(0);
    LanStatus {
        enabled: true,
        listening: manager.listening(),
        error: lan_status_error(manager),
        identity: identity
            .map(|identity| identity.id().to_string())
            .unwrap_or_default(),
        password: password.to_string(),
        password_pending: manager.password_pending(),
        port,
        listen_all,
        accepting,
        addresses: manager
            .interfaces()
            .iter()
            .map(|interface| LanAddress {
                address: interface.address.clone(),
                port: manager.port_for(&interface.address),
            })
            .collect(),
        controllers,
    }
}

/// Listener addresses a port change must be applied to.
fn lan_configure_addresses(manager: &SessionManager) -> Vec<String> {
    if manager
        .identity()
        .is_some_and(|identity| identity.listen_all())
    {
        return vec![ALL_INTERFACES.to_string()];
    }
    let mut addresses = Vec::new();
    if let Some(address) = manager
        .identity()
        .and_then(|identity| identity.settings().get("address"))
        .and_then(serde_json::Value::as_str)
        .filter(|address| !address.is_empty())
    {
        addresses.push(address.to_string());
    }
    for interface in manager.interfaces() {
        if !addresses.contains(&interface.address) {
            addresses.push(interface.address.clone());
        }
    }
    if addresses.is_empty() {
        // The command can arrive before the manager's first interface refresh.
        addresses.extend(
            local_ip_interfaces(true)
                .into_iter()
                .map(|interface| interface.address),
        );
    }
    addresses
}

/// Applies one settings update on the manager thread. Persisting a port or
/// listen mode needs a bound listener, so a stopped listener is restarted for
/// the change and stopped again afterwards.
fn apply_lan_update(
    manager: &mut SessionManager,
    accepting: &mut bool,
    port: u32,
    listen_all: bool,
    next_accepting: bool,
    password: Option<String>,
) -> Result<(), String> {
    let was_accepting = *accepting;
    let mode_changed = manager
        .identity()
        .is_some_and(|identity| identity.listen_all() != listen_all);
    let needs_bind = port > 0 || mode_changed;
    if needs_bind && !was_accepting {
        manager.set_accepting(true)?;
    }
    let result = (|| {
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            manager.set_password(password)?;
        }
        if mode_changed {
            manager.set_listen_all(listen_all)?;
        }
        if port > 0 {
            for address in lan_configure_addresses(manager) {
                manager.configure(&address, port)?;
            }
        }
        manager.set_accepting(next_accepting)
    })();
    if result.is_err() && needs_bind && !was_accepting {
        let _ = manager.set_accepting(false);
    }
    result?;
    *accepting = next_accepting;
    Ok(())
}

fn handle_lan_command(
    manager: &mut Option<SessionManager>,
    accepting: &mut bool,
    peers: &Arc<Mutex<PeerSet>>,
    stored_password: &str,
    command: LanCommand,
) -> (Sender<Result<LanStatus, String>>, Result<LanStatus, String>) {
    let (reply, update) = match command {
        LanCommand::Update {
            port,
            listen_all,
            accepting,
            password,
            reply,
        } => (reply, Some((port, listen_all, accepting, password))),
        LanCommand::NewPassword { reply } => (reply, None),
    };
    let Some(manager) = manager.as_mut() else {
        return (reply, Err("IP direct connections are unavailable".into()));
    };
    let result = match update {
        Some((port, listen_all, next, password)) => {
            apply_lan_update(manager, accepting, port, listen_all, next, password)
        }
        None => {
            manager.reset_password();
            Ok(())
        }
    };
    let controllers = peers
        .lock()
        .map(|set| set.controllers())
        .unwrap_or_default();
    (
        reply,
        result.map(|()| build_lan_status(Some(manager), stored_password, *accepting, controllers)),
    )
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

#[tauri::command]
pub fn lan_status(state: tauri::State<'_, crate::AppState>) -> Result<LanStatus, String> {
    Ok(state.host.lan_status())
}

#[tauri::command]
pub fn lan_update(
    state: tauri::State<'_, crate::AppState>,
    port: u32,
    listen_all: bool,
    accepting: bool,
    password: Option<String>,
) -> Result<LanStatus, String> {
    state.host.lan_update(port, listen_all, accepting, password)
}

#[tauri::command]
pub fn lan_new_password(state: tauri::State<'_, crate::AppState>) -> Result<LanStatus, String> {
    state.host.lan_new_password()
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

/// Records a controller connection for the incoming (被控) history.
fn record_incoming(directory: &Path, controller_id: &str, lan: bool) {
    use cacrremote_core::history_record::{HistoryRecord, LanTarget, RecordKind, RECORD_VERSION};
    let remote_id = cacrremote_core::recent_connection_ids::incoming_record_id(controller_id, lan);
    if remote_id.is_empty() {
        return;
    }
    let connected_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let record = HistoryRecord {
        version: RECORD_VERSION,
        remote_id,
        kind: if lan {
            RecordKind::IncomingLan
        } else {
            RecordKind::IncomingCloud
        },
        host_name: host_name(),
        platform: host_platform(),
        controller_id: controller_id.to_string(),
        connected_at,
        lan: LanTarget::default(),
        credential_store: String::new(),
        legacy_password_hex: String::new(),
    };
    let _ = recent_connections_store::save(directory, &record);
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

/// Native touch exists only where the Windows synthetic-pointer backend does;
/// macOS keeps the documented mouse modes.
fn native_touch_supported() -> bool {
    #[cfg(target_os = "windows")]
    {
        cacrremote_platform::windows_send_input::native_touch_available()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

fn host_information(displays: &[DisplaySpec], _fps: u32) -> HostInfo {
    // The native file clipboard offer exists in the macOS and Windows backends.
    let file_clipboard = cfg!(any(target_os = "macos", target_os = "windows"));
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
        supports_privacy_screen: cfg!(any(target_os = "macos", target_os = "windows")),
        supports_native_touch: native_touch_supported(),
        supports_video_settings: false,
        supports_high_frame_rate: false,
        supports_text_input: true,
        // The installer provides the virtual cable both backends play into.
        supports_microphone: cfg!(any(target_os = "macos", target_os = "windows")),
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
enum CaptureHandle {
    Dxgi(cacrremote_platform::windows_dxgi_capture::DxgiCapturer),
    Wgc(cacrremote_platform::windows_wgc_capture::WgcCapturer),
    Gdi(cacrremote_platform::windows_gdi_capture::GdiCapturer),
}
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

/// The isolated desktop is one display at the virtual target's bounds.
#[cfg(target_os = "macos")]
fn display_off_displays(target: u32) -> Vec<DisplaySpec> {
    let bounds = cacrremote_platform::macos_input::display_bounds(target);
    vec![DisplaySpec {
        index: 0,
        id: target,
        handle: 0,
        bounds: Bounds {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
        },
    }]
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
    use cacrremote_platform::windows_capture::{
        windows_capture_backend_order, DisplayInfo, ScreenCaptureMethod,
    };
    use cacrremote_platform::windows_dxgi_capture::DxgiCapturer;
    use cacrremote_platform::windows_gdi_capture::GdiCapturer;
    use cacrremote_platform::windows_wgc_capture::WgcCapturer;

    let mut capturers = Vec::new();
    for display in displays {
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
        // Auto order from the native build: DXGI first, then WGC, then GDI.
        // A backend that cannot start this display falls through to the next.
        for method in windows_capture_backend_order(false) {
            let started = match method {
                ScreenCaptureMethod::Dxgi => {
                    let display_queues = Arc::clone(queues);
                    DxgiCapturer::start(info.clone(), fps, true, move |frame| {
                        display_queues.push(index, frame.width, frame.height, frame.nv12)
                    })
                    .map(CaptureHandle::Dxgi)
                }
                ScreenCaptureMethod::Wgc => {
                    let display_queues = Arc::clone(queues);
                    WgcCapturer::start(info.clone(), fps, true, move |frame| {
                        display_queues.push(index, frame.width, frame.height, frame.nv12)
                    })
                    .map(CaptureHandle::Wgc)
                }
                ScreenCaptureMethod::Gdi => {
                    let display_queues = Arc::clone(queues);
                    GdiCapturer::start(info.clone(), fps, true, move |frame| {
                        display_queues.push(index, frame.width, frame.height, frame.nv12)
                    })
                    .map(CaptureHandle::Gdi)
                }
                ScreenCaptureMethod::Auto => continue,
            };
            if let Ok(capturer) = started {
                capturers.push(capturer);
                break;
            }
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
fn display_bounds(
    displays: &[DisplaySpec],
) -> Vec<cacrremote_platform::macos_input::DisplayBounds> {
    displays
        .iter()
        .map(|display| cacrremote_platform::macos_input::DisplayBounds {
            x: display.bounds.x,
            y: display.bounds.y,
            width: display.bounds.width,
            height: display.bounds.height,
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn input_backend(displays: &[DisplaySpec]) -> HostInput {
    HostInput::new(display_bounds(displays))
}

#[cfg(target_os = "windows")]
fn display_bounds(
    displays: &[DisplaySpec],
) -> Vec<cacrremote_platform::windows_send_input::DisplayBounds> {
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
        .collect()
}

#[cfg(target_os = "windows")]
fn input_backend(displays: &[DisplaySpec]) -> HostInput {
    HostInput::new(display_bounds(displays))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn input_backend(_displays: &[DisplaySpec]) -> HostInput {
    HostInput
}

/// Whether capture must restart to follow the current monitors.
fn topology_changed(current: &[DisplaySpec], next: &[DisplaySpec]) -> bool {
    current.len() != next.len()
        || current.iter().zip(next).any(|(a, b)| {
            a.index != b.index
                || a.id != b.id
                || a.handle != b.handle
                || a.bounds.x != b.bounds.x
                || a.bounds.y != b.bounds.y
                || a.bounds.width != b.bounds.width
                || a.bounds.height != b.bounds.height
        })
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
        // A topology change keeps existing slots and adds empty ones.
        queues.0.resize(2);
        queues.0.push(1, 2, 2, vec![7; 6]);
        assert_eq!(queues.take_frame(1).expect("frame").nv12, vec![7; 6]);
        queues.0.resize(1);
        assert!(queues.take_frame(1).is_none());
    }

    #[test]
    fn topology_changes_follow_monitor_add_remove_and_move() {
        fn display(index: usize, id: u32, handle: usize, x: f64) -> DisplaySpec {
            DisplaySpec {
                index,
                id,
                handle,
                bounds: Bounds {
                    x,
                    y: 0.0,
                    width: 100.0,
                    height: 80.0,
                },
            }
        }
        let one = [display(0, 1, 10, 0.0)];
        assert!(!topology_changed(&one, &one.clone()));
        assert!(topology_changed(&one, &[display(0, 1, 10, 5.0)]));
        assert!(topology_changed(
            &one,
            &[display(0, 1, 10, 0.0), display(1, 2, 11, 100.0)]
        ));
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
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert!(info.supports_file_clipboard && info.file_clipboard_version == 2);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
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
        let peers: Arc<Mutex<PeerSet>> = Arc::new(Mutex::new(PeerSet::default()));
        let capabilities = br#"{"type":"automation","version":1,"id":3,"method":"capabilities"}"#;
        assert!(browser_message(
            &browser,
            &peers,
            "peer",
            CONTROL_STREAM,
            capabilities
        ));
        let listing = br#"{"type":"file_browser","version":1,"op":"list","id":1,"path":""}"#;
        assert!(browser_message(
            &browser,
            &peers,
            "peer",
            CONTROL_STREAM,
            listing
        ));
        assert!(browser_message(
            &browser,
            &peers,
            "peer",
            WEB_CONTROL_STREAM,
            listing
        ));
        assert!(!browser_message(
            &browser,
            &peers,
            "peer",
            MOUSE_STREAM,
            listing
        ));
        let unrelated = br#"{"type":"input","version":1}"#;
        assert!(!browser_message(
            &browser,
            &peers,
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

    struct FakePeer {
        name: &'static str,
        log: Arc<Mutex<Vec<(String, String, String)>>>,
    }

    impl FakePeer {
        fn record(&self, kind: &str, detail: &str) {
            if let Ok(mut log) = self.log.lock() {
                log.push((kind.to_string(), self.name.to_string(), detail.to_string()));
            }
        }
    }

    impl PeerOps for FakePeer {
        fn send_video(&self, stream: &str, _frame: &HostFrame) -> bool {
            self.record("video", stream);
            true
        }

        fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
            self.record("audio", &format!("{stream}:{}", pcm.len()));
            true
        }

        fn set_audio_send_paused(&self, remote: &str, paused: bool) -> bool {
            self.record("pause", &format!("{remote}:{paused}"));
            true
        }

        fn send_reliable(&self, stream: &str, _data: &[u8]) -> bool {
            self.record("reliable", stream);
            true
        }

        fn send_reliable_to(&self, remote: &str, stream: &str, _data: &[u8]) -> bool {
            self.record("targeted", &format!("{remote}:{stream}"));
            true
        }

        fn send_signal_message(&self, _message: &[u8]) -> bool {
            self.record("signal", "");
            true
        }

        fn disconnect(&self, transmission_id: &str, remote: &str) -> bool {
            self.record("disconnect", &format!("{transmission_id}:{remote}"));
            true
        }

        fn close_direct(&self) {
            self.record("close", "");
        }
    }

    #[test]
    fn peer_set_targets_direct_first_and_fans_out_media() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let cloud: Arc<dyn PeerOps> = Arc::new(FakePeer {
            name: "cloud",
            log: Arc::clone(&log),
        });
        let direct: Arc<dyn PeerOps> = Arc::new(FakePeer {
            name: "direct",
            log: Arc::clone(&log),
        });
        let peers = Arc::new(Mutex::new(PeerSet {
            cloud: Some(cloud),
            direct: BTreeMap::from([("controller".to_string(), direct)]),
        }));

        assert!(send_reliable(&peers, "controller", "control", b"x"));
        assert!(send_reliable(&peers, "other", "control", b"x"));
        let set = peers.lock().expect("peers");
        assert_eq!(set.controllers(), vec!["controller".to_string()]);
        assert_eq!(set.targets().len(), 2);
        assert!(set.set_audio_send_paused("controller", true));
        drop(set);

        let frame = HostFrame {
            display: 0,
            width: 2,
            height: 2,
            nv12: vec![0; 6],
        };
        assert!(HostPeers(Arc::clone(&peers)).send_video("Display1", &frame));
        let entries = log.lock().expect("log");
        assert!(entries.contains(&(
            "pause".to_string(),
            "cloud".to_string(),
            "controller:true".to_string()
        )));
        assert!(entries.contains(&(
            "pause".to_string(),
            "direct".to_string(),
            "controller:true".to_string()
        )));
        assert!(entries.contains(&(
            "targeted".to_string(),
            "direct".to_string(),
            "controller:control".to_string()
        )));
        assert!(entries.contains(&(
            "targeted".to_string(),
            "cloud".to_string(),
            "other:control".to_string()
        )));
        assert_eq!(
            entries
                .iter()
                .filter(|(kind, _, _)| kind == "video")
                .count(),
            2
        );
        drop(entries);
        let targets = peers.lock().expect("peers").targets();
        for peer in &targets {
            assert!(peer.send_audio(AUDIO_STREAM, &[0u8; 960]));
        }
        let entries = log.lock().expect("log");
        assert_eq!(
            entries
                .iter()
                .filter(|(kind, _, _)| kind == "audio")
                .count(),
            2
        );
        assert!(entries.contains(&(
            "audio".to_string(),
            "cloud".to_string(),
            format!("{AUDIO_STREAM}:960")
        )));
    }

    #[test]
    fn shared_audio_runs_until_the_last_requester_leaves() {
        let mut requesters = AudioRequesters::default();
        assert!(!requesters.update("browser", false));
        assert!(requesters.update("browser", true));
        assert!(requesters.update("desktop", true));
        assert!(requesters.update("browser", false));
        assert!(!requesters.remove("desktop"));
        assert!(requesters.update("desktop", true));
        assert!(requesters.remove("unknown"));
        assert!(!requesters.remove("desktop"));
    }

    #[test]
    fn lan_status_maps_the_manager_and_pending_password() {
        let status = build_lan_status(None, "ABC123", false, vec!["peer".to_string()]);
        assert!(status.enabled);
        assert!(!status.listening);
        assert!(!status.accepting);
        assert_eq!(status.password, "ABC123");
        assert_eq!(status.controllers, vec!["peer".to_string()]);
        assert!(status.addresses.is_empty());

        let directory = std::env::temp_dir().join(format!(
            "cacrremote-host-lan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let manager = SessionManager::host(directory.clone(), Hooks::default()).expect("manager");
        let status = build_lan_status(Some(&manager), "ABC123", true, Vec::new());
        assert!(status.enabled);
        assert!(!status.identity.is_empty());
        assert!(status.listen_all);
        assert_eq!(status.password, "ABC123");
        assert!(status.error.is_empty());
        assert!(status.addresses.is_empty());
        drop(manager);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn incoming_records_store_the_controller_and_skip_unknown_ids() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-host-incoming-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        record_incoming(&directory, "123456789", false);
        record_incoming(&directory, "192.168.1.5", true);
        record_incoming(&directory, "not-a-controller", false);
        let records = recent_connections_store::list(&directory);
        assert_eq!(records.len(), 2);
        let ids: Vec<_> = records
            .iter()
            .map(|stored| stored.record.remote_id.as_str())
            .collect();
        assert!(ids.iter().any(|id| id.starts_with("incoming-")));
        let _ = std::fs::remove_dir_all(directory);
    }

    fn host_peer_config_for(config: &ConfigCenter, self_hosted: bool) -> PeerConfig {
        host_peer_config(
            config,
            "/tmp/cacrremote-test",
            "123456789@secret",
            self_hosted,
        )
    }

    #[test]
    fn host_snapshot_serializes_the_camel_case_ui_contract() {
        let value = serde_json::to_value(HostSnapshot::default()).expect("host snapshot json");
        let object = value.as_object().expect("object");
        for key in [
            "running",
            "signal",
            "peerId",
            "controllers",
            "displays",
            "error",
            "managed",
        ] {
            assert!(object.contains_key(key), "missing host field {key}");
        }
        assert_eq!(object.len(), 7);
        assert!(!object.contains_key("peer_id"));
    }

    #[test]
    fn host_peer_config_maps_the_host_settings() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-host-peer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).expect("config directory");
        let path = directory.join("config.ini");
        std::fs::write(
            &path,
            "[Settings]\nsignal_server_host = signal.example.org\nsignal_server_port = 9443\n",
        )
        .expect("config file");
        let config =
            ConfigCenter::open(&path, cacrremote_core::config_center::LoadMode::RepairFile).0;

        let peer = host_peer_config_for(&config, false);
        assert_eq!(peer.signal_server, "signal.example.org");
        assert_eq!(peer.signal_server_port, 9443);
        assert_eq!(peer.user_id, "123456789@secret");
        assert_eq!(peer.log_path, "/tmp/cacrremote-test");
        assert!(peer.hardware_acceleration);
        assert!(!peer.native_video_output);
        assert!(peer.enable_srtp);
        assert_eq!(peer.turn_mode, TurnMode::AutoUdpTcp);
        assert!(peer.low_load_encoding);
        assert!(peer.proxy.is_none());
        // The desktop default encoding is H.265.
        assert_eq!(peer.codec, VideoCodec::H265);

        let self_hosted = host_peer_config_for(&config, true);
        assert_eq!(self_hosted.turn_mode, TurnMode::Disabled);

        let fallback = ConfigCenter::open(
            directory.join("missing.ini"),
            cacrremote_core::config_center::LoadMode::RepairFile,
        )
        .0;
        let peer = host_peer_config_for(&fallback, false);
        assert_eq!(peer.signal_server, fallback.default_server_host());
        assert_eq!(
            peer.signal_server_port,
            fallback.default_signal_server_port()
        );

        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn host_peer_config_follows_codec_proxy_and_rate_control_switches() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-host-peer-switches-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).expect("config directory");
        let mut config = ConfigCenter::open(
            directory.join("config.ini"),
            cacrremote_core::config_center::LoadMode::RepairFile,
        )
        .0;

        assert!(config.set_video_encode_format(VideoEncodeFormat::H264));
        assert!(config.set_desktop_realtime_rate_control(false));
        let peer = host_peer_config_for(&config, false);
        assert_eq!(peer.codec, VideoCodec::H264Only);
        assert!(!peer.low_load_encoding);

        assert!(config.set_video_encode_format(VideoEncodeFormat::Av1));
        assert_eq!(host_peer_config_for(&config, false).codec, VideoCodec::Av1);

        assert!(config.set_proxy_settings(ProxySettings {
            mode: ProxyMode::SignalingOnly,
            url: "http://127.0.0.1:3128".into(),
            username: "user".into(),
            credential: "secret".into(),
        }));
        let proxy = host_peer_config_for(&config, false)
            .proxy
            .expect("signaling proxy");
        assert_eq!(proxy.url, "http://127.0.0.1:3128");
        assert_eq!(proxy.username, "user");
        assert_eq!(proxy.credential, "secret");
        assert!(proxy.signaling_only);

        assert!(config.set_proxy_settings(ProxySettings {
            mode: ProxyMode::Off,
            url: "http://127.0.0.1:3128".into(),
            username: "user".into(),
            credential: "secret".into(),
        }));
        assert!(host_peer_config_for(&config, false).proxy.is_none());

        let _ = std::fs::remove_dir_all(directory);
    }
}
