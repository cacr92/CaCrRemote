//! Controller session owned by the desktop window.
//!
//! The window logs in as a controller with the CLI identity, joins the remote
//! device and keeps one [`ControllerSession`] stepping on a timer. Decoded
//! frames are converted to RGBA and streamed to the webview through a Tauri
//! channel; snapshots are emitted as `session` events.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cacrremote_controller::controller_session::{
    microphone_state_name, ConnectionStatus as SessionConnection, ControllerSession,
    FilePushProgress, NetStatus, RelayMode, SessionCallbacks, SessionOptions,
    SignalStatus as SessionSignal, Transport, TraversalMode as SessionTraversal,
};
use cacrremote_controller::device_trust::DeviceTrustIdentity;
use cacrremote_controller::frame_image::{
    encode_frame_image, image_base64, nv12_to_rgba, ImageRegion,
};
use cacrremote_controller::latest_frame::DecodedFrame;
use cacrremote_controller::macos_modifier_swap;
use cacrremote_core::clipboard_controller::ClipboardController;
use cacrremote_core::config_center::TurnMode as ConfigTurnMode;
use cacrremote_core::config_center::{ConfigCenter, ProxyMode, ProxySettings};
use cacrremote_core::credential_store::{self, Secret};
use cacrremote_core::history_record::{HistoryRecord, LanTarget, RecordKind, RECORD_VERSION};
use cacrremote_core::lan_identity::{is_dns_name, valid_password};
use cacrremote_core::lan_manager::{
    DirectCallbacks, DirectError as LanDirectError, DirectPeerOptions, Hooks, LanPeer,
    PeerConnectionStatus, SessionId, SessionManager,
};
use cacrremote_core::recent_connection_ids::{is_remote_id, lan_record_id};
use cacrremote_core::recent_connections_store;
use cacrremote_core::remote_display_settings_store::RemoteDisplaySettingsStore;
use cacrremote_core::scroll_accumulator::ScrollAccumulator;
use cacrremote_core::thumbnail_image;
use cacrremote_minirtc::{
    ConnectionStatus, DirectError as MiniDirectError, DirectEvents, DirectOptions, NetTrafficStats,
    Peer, PeerEvents, SignalStatus, TraversalMode, VideoFrame,
};
use cacrremote_wire::constants::{
    AUDIO_STREAM, CLIPBOARD_STREAM, CONTROL_STREAM, DATA_STREAM, FILE_FEEDBACK_STREAM, FILE_STREAM,
    KEYBOARD_STREAM, MICROPHONE_STREAM, MOUSE_STREAM,
};
use cacrremote_wire::cursor::HostPlatform;
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::{Channel, Response};
use tauri::Emitter;

/// Long edge of a DeskHub wall preview, in pixels.
const WALL_PREVIEW_EDGE: i32 = 640;

use crate::viewer_clipboard::{ViewerClipboard, ViewerState};

const TICK: Duration = Duration::from_millis(15);
const STATUS_INTERVAL: Duration = Duration::from_millis(200);

/// Last known session state, shown by the window.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    /// `idle`, `registering`, `connecting`, `connected`, `failed`, `closed`.
    pub signal: String,
    pub peer_id: String,
    pub connection: String,
    pub remote_id: String,
    pub local_endpoint: String,
    pub remote_endpoint: String,
    pub inbound_bitrate: u32,
    pub outbound_bitrate: u32,
    pub rtt_ms: f64,
    pub srtp: bool,
    pub displays: Vec<DisplaySnapshot>,
    pub display: i32,
    pub display_resolution: DisplayResolutionSnapshot,
    pub video_settings: VideoSettingsSnapshot,
    pub privacy: PrivacySnapshot,
    /// The remote OS is the opposite family, so Ctrl/Command can be swapped.
    pub swap_modifier: bool,
    /// Canonical remote platform name; picks between physical keys and text.
    pub host_platform: String,
    /// The host injects layout-resolved text, so text chords can use it.
    pub text_input: bool,
    /// Microphone sharing state for the session toolbar.
    pub microphone: MicrophoneSnapshot,
}

/// Microphone sharing state shown by the window.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicrophoneSnapshot {
    pub supported: bool,
    /// `off`, `ready`, `busy` or `unavailable`.
    pub state: String,
    /// A request is waiting for the host's status.
    pub pending: bool,
    /// The host accepted; this controller's input is being forwarded.
    pub active: bool,
    /// `local_error` or `connection_error` after a failed share.
    pub error: String,
}

/// One remote display the controller may switch to.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySnapshot {
    pub index: i32,
    pub name: String,
    pub width: i32,
    pub height: i32,
}

/// A display mode in physical pixels.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionModeSnapshot {
    pub width: i32,
    pub height: i32,
}

/// The selected display's resolution choices and request state.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayResolutionSnapshot {
    pub supported: bool,
    pub pending: bool,
    pub failed: bool,
    pub modes: Vec<ResolutionModeSnapshot>,
    pub current: ResolutionModeSnapshot,
    /// Index of the current mode in `modes`, or -1.
    pub selected: i32,
}

/// Live encoder settings the host accepts.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSettingsSnapshot {
    pub supported: bool,
    pub pending: bool,
    pub failed: bool,
    pub save_failed: bool,
    /// 0 low, 1 medium, 2 high.
    pub quality: i32,
    pub frame_rate: i32,
    /// 0 frame rate, 1 quality, 2 balanced.
    pub preference: i32,
    pub frame_rates: Vec<i32>,
}

/// The host's privacy screen, as the viewer may show and drive it.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacySnapshot {
    pub received: bool,
    pub active: bool,
    pub enabled: bool,
    pub off: bool,
    pub unsupported: bool,
    pub can_toggle: bool,
    pub can_lock: bool,
    pub unlock_notice: bool,
}

/// Progress of the file the viewer is sending to the controlled host.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePushSnapshot {
    pub name: String,
    pub percent: f64,
    pub sending: bool,
    /// `idle`, `sending`, `completed` or `failed`.
    pub status: String,
}

impl From<FilePushProgress> for FilePushSnapshot {
    fn from(progress: FilePushProgress) -> Self {
        let status = if progress.percent >= 1.0 {
            "completed"
        } else if progress.percent < 0.0 {
            "failed"
        } else if progress.sending {
            "sending"
        } else {
            "idle"
        };
        Self {
            name: progress.name,
            percent: progress.percent,
            sending: progress.sending,
            status: status.into(),
        }
    }
}

/// One controller session, owned by the window whose label it emits to.
pub struct Session {
    inner: Arc<Mutex<ControllerSession>>,
    frames: Arc<Mutex<Option<Channel<Response>>>>,
    audio: Arc<Mutex<Option<Channel<Response>>>>,
    audio_enabled: Arc<AtomicBool>,
    preview: Arc<Mutex<Option<PreviewFrame>>>,
    history: Arc<Mutex<Option<HistoryTarget>>>,
    connected_once: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    viewer: Arc<ViewerState>,
    clipboard: Arc<Mutex<Option<ClipboardController>>>,
    display_settings: Arc<Mutex<DisplaySettingsTarget>>,
    /// Snapshot remote id override; the endpoint record id for direct sessions.
    remote_id: Arc<Mutex<String>>,
    scroll: Mutex<ScrollAccumulator>,
    /// Window that receives this session's events.
    emit_label: String,
    /// Whether pointer and keyboard input is mirrored to every session.
    group_control: AtomicBool,
    /// Opened from DeskHub, so wall preview settings apply.
    wall: AtomicBool,
}

/// Per-remote-device resolution preferences and live video settings.
struct DisplaySettingsTarget {
    store: RemoteDisplaySettingsStore,
    key: String,
}

struct PreviewFrame {
    width: u32,
    height: u32,
    nv12: Vec<u8>,
}

#[derive(Clone)]
struct HistoryTarget {
    directory: PathBuf,
    save_previews: bool,
    /// Set for LAN direct sessions, whose records are keyed by endpoint.
    lan: Option<LanTarget>,
    /// Host certificate fingerprint learned from the LAN manager, if any.
    fingerprint: Arc<Mutex<String>>,
    /// The password to store with this record; `None` forgets a saved one.
    credential: Option<String>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new("main")
    }
}

/// The pairing key a controller proves to a trusted-only host.
pub struct DeviceTrust {
    pub device_id: String,
    pub name: String,
    pub seed: String,
}

impl Session {
    pub fn new(label: &str) -> Self {
        let inner = Arc::new(Mutex::new(ControllerSession::new()));
        Self {
            viewer: Arc::new(ViewerState::new(Arc::clone(&inner))),
            inner,
            frames: Arc::new(Mutex::new(None)),
            audio: Arc::new(Mutex::new(None)),
            audio_enabled: Arc::new(AtomicBool::new(false)),
            preview: Arc::new(Mutex::new(None)),
            history: Arc::new(Mutex::new(None)),
            connected_once: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            ticket: Arc::new(AtomicU64::new(0)),
            clipboard: Arc::new(Mutex::new(None)),
            display_settings: Arc::new(Mutex::new(DisplaySettingsTarget {
                store: RemoteDisplaySettingsStore::default(),
                key: String::new(),
            })),
            remote_id: Arc::new(Mutex::new(String::new())),
            scroll: Mutex::new(ScrollAccumulator::default()),
            emit_label: label.to_string(),
            group_control: AtomicBool::new(false),
            wall: AtomicBool::new(false),
        }
    }

    /// Logs in as a controller and joins `remote` (`device` or `device@credential`).
    #[expect(
        clippy::too_many_arguments,
        reason = "the command surface mirrors the window's connect form"
    )]
    pub fn start(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        log_directory: &str,
        history_directory: &Path,
        remote: &str,
        remember: bool,
        trust: Option<DeviceTrust>,
    ) -> Result<SessionSnapshot, String> {
        let (device, typed) = match remote.split_once('@') {
            Some((device, credential)) => (device.trim(), credential),
            None => (remote.trim(), ""),
        };
        let mut remember = remember;
        // A connection without a typed password reuses the one saved for
        // this device, and keeps saving it.
        let credential = if typed.is_empty() {
            let saved = saved_credential(history_directory, device);
            remember |= saved.is_some();
            saved.unwrap_or_default()
        } else {
            typed.to_string()
        };
        if device.is_empty() {
            return Err("Enter a remote device ID".into());
        }
        if let Ok(mut slot) = self.remote_id.lock() {
            slot.clear();
        }
        let mut options = controller_options(config, log_directory);
        let ProxySettings { mode, .. } = config.proxy_settings();
        if *mode == ProxyMode::Off || *mode == ProxyMode::Invalid {
            options.network_proxy.clear();
            options.proxy_username.clear();
            options.proxy_credential.clear();
        }
        let settings_path = history_directory
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("remote_display_resolutions.json");
        let settings_key =
            serde_json::json!(["signal", options.host, options.port, device]).to_string();
        let (saved_video, saved_resolutions) = self
            .display_settings
            .lock()
            .map(|mut target| {
                target.store.load(&settings_path);
                target.key = settings_key;
                (
                    target.store.video_settings(&target.key),
                    target.store.resolutions(&target.key),
                )
            })
            .unwrap_or((None, Vec::new()));
        // One fractional wheel remainder per axis, fresh for every connection.
        if let Ok(mut scroll) = self.scroll.lock() {
            *scroll = ScrollAccumulator::default();
        }

        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        let (device_id, device_name) = trust
            .as_ref()
            .map(|trust| (trust.device_id.as_str(), trust.name.as_str()))
            .unwrap_or_default();
        session.set_device_trust(
            trust
                .as_ref()
                .and_then(|trust| DeviceTrustIdentity::from_seed(&trust.seed)),
            device_id,
            device_name,
        );
        session.set_saved_video_settings(saved_video);
        session.set_preferred_display_resolutions(saved_resolutions);
        session.set_macos_modifier_swap(config.is_swap_macos_ctrl_cmd());
        let peer_config = cacrremote_client::controller_peer_config(&options);
        cacrremote_client::connect(&mut session, options, device, &credential, &peer_config)?;
        let snapshot = snapshot_with_remote_id(&session, &self.remote_id);
        drop(session);

        self.start_runtime(
            app,
            config,
            device,
            HistoryTarget {
                directory: history_directory.to_path_buf(),
                save_previews: config.is_save_remote_previews(),
                lan: None,
                fingerprint: Arc::new(Mutex::new(String::new())),
                credential: remember.then(|| credential.clone()),
            },
            None,
        );
        Ok(snapshot)
    }

    /// Connects to a LAN host by endpoint and six-character password.
    ///
    /// The LAN manager owns signaling and authentication; this side only
    /// attaches a direct MiniRTC peer and hands the same controller session the
    /// usual media and input streams.
    #[expect(
        clippy::too_many_arguments,
        reason = "the command surface mirrors the window's connect form"
    )]
    pub fn start_direct(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        log_directory: &str,
        history_directory: &Path,
        address: &str,
        port: u32,
        password: String,
        remember: bool,
    ) -> Result<SessionSnapshot, String> {
        let address = address.trim();
        if address.is_empty() {
            return Err("Enter a LAN address".into());
        }
        let mut options = controller_options(config, log_directory);
        options.host = address.to_string();
        options.port = port as i32;
        let ProxySettings { mode, .. } = config.proxy_settings();
        if *mode == ProxyMode::Off || *mode == ProxyMode::Invalid {
            options.network_proxy.clear();
            options.proxy_username.clear();
            options.proxy_credential.clear();
        }
        let settings_path = history_directory
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("remote_display_resolutions.json");
        let settings_key = serde_json::json!(["lan", address, port]).to_string();
        let (saved_video, saved_resolutions) = self
            .display_settings
            .lock()
            .map(|mut target| {
                target.store.load(&settings_path);
                target.key = settings_key;
                (
                    target.store.video_settings(&target.key),
                    target.store.resolutions(&target.key),
                )
            })
            .unwrap_or((None, Vec::new()));
        if let Ok(mut scroll) = self.scroll.lock() {
            *scroll = ScrollAccumulator::default();
        }

        let record_id = lan_record_id(address, port);
        // DNS endpoints are pinned to the host key learned on the first
        // connection; IP endpoints have no stored pin.
        let saved_fingerprint = saved_lan_fingerprint(history_directory, &record_id);
        let mut remember = remember;
        let mut password = password.trim().to_string();
        // An empty field reuses the password saved for this endpoint, and
        // keeps saving it.
        if password.is_empty() {
            if let Some(saved) =
                saved_lan_credential(history_directory, &record_id, address, &saved_fingerprint)
            {
                password = saved;
                remember = true;
            }
        }
        if !valid_password(&password) {
            return Err("密码必须为 6 位英文字母或数字。".into());
        }
        let stored_password = remember.then(|| password.clone());
        let fingerprint = Arc::new(Mutex::new(String::new()));
        let last_error = Arc::new(Mutex::new(String::new()));
        let hooks = direct_hooks(Arc::clone(&fingerprint), Arc::clone(&last_error));

        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        let direct_callbacks = Arc::new(Mutex::new(None));
        let peer_remote_id = Arc::new(Mutex::new(String::new()));
        let adapter = Arc::new(DirectPeer::new(
            Arc::clone(&direct_callbacks),
            Arc::clone(&peer_remote_id),
        ));
        // The manager validates the endpoint and password before the peer exists.
        let lan_peer: Arc<dyn LanPeer> = adapter.clone();
        let mut manager = SessionManager::controller(lan_peer, hooks)?;
        // A first DNS visit has no pin yet; remember only marks it for saving.
        let saved_password = remember && !saved_fingerprint.is_empty();
        let manager_session =
            manager.connect(address, port, password, &saved_fingerprint, saved_password)?;

        let peer_config = cacrremote_client::controller_peer_config(&options);
        let events: Arc<dyn PeerEvents> = Arc::new(DirectEventsBridge {
            callbacks: session.callbacks(),
            direct: Arc::clone(&direct_callbacks),
            remote_id: Arc::clone(&peer_remote_id),
        });
        let peer = Peer::new(&peer_config, events).map_err(|error| error.to_string())?;
        peer.add_audio_stream(AUDIO_STREAM);
        peer.add_audio_stream(MICROPHONE_STREAM);
        peer.add_data_stream(DATA_STREAM, false);
        for stream in [
            MOUSE_STREAM,
            KEYBOARD_STREAM,
            CONTROL_STREAM,
            CLIPBOARD_STREAM,
            FILE_STREAM,
            FILE_FEEDBACK_STREAM,
        ] {
            peer.add_data_stream(stream, true);
        }
        adapter.attach(peer);
        session.set_saved_video_settings(saved_video);
        session.set_preferred_display_resolutions(saved_resolutions);
        session.set_macos_modifier_swap(config.is_swap_macos_ctrl_cmd());
        session.set_device_trust(None, "", "");
        session.connect_direct(
            options,
            "lan-host".into(),
            Box::new(DirectTransport {
                peer: Arc::clone(&adapter),
            }),
        )?;
        if let Ok(mut slot) = self.remote_id.lock() {
            *slot = record_id.clone();
        }
        let snapshot = snapshot_with_remote_id(&session, &self.remote_id);
        drop(session);

        self.start_runtime(
            app,
            config,
            &record_id,
            HistoryTarget {
                directory: history_directory.to_path_buf(),
                save_previews: config.is_save_remote_previews(),
                lan: Some(LanTarget {
                    address: address.to_string(),
                    port,
                    fingerprint: String::new(),
                }),
                fingerprint: Arc::clone(&fingerprint),
                credential: stored_password,
            },
            Some(DirectRuntime {
                manager,
                session: manager_session,
                peer: adapter,
                last_error: Arc::clone(&last_error),
            }),
        );
        Ok(snapshot)
    }

    /// Installs the viewer, clipboard and ticker after a session connected.
    fn start_runtime(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        viewer_remote: &str,
        history: HistoryTarget,
        direct: Option<DirectRuntime>,
    ) {
        let ticket = self.ticket.fetch_add(1, Ordering::Relaxed) + 1;
        // The global switch and this device's saved opt-out both gate sync.
        let key = self.preference_key();
        let sync = config.is_clipboard_sync_enabled()
            && (key.is_empty() || config.is_device_clipboard_sync_enabled(&key));
        self.viewer.started(viewer_remote, ticket);
        self.viewer.set_sync_enabled(sync);
        let controller = ClipboardController::new(
            Arc::new(ViewerClipboard::new(Arc::clone(&self.viewer))),
            Arc::new(crate::clipboard::PlatformClipboard),
            Arc::new(|| {}),
        );
        controller.initialize(sync);
        if let Ok(mut slot) = self.clipboard.lock() {
            if let Some(previous) = slot.replace(controller.clone()) {
                previous.shutdown();
            }
        }
        self.running.store(true, Ordering::Relaxed);
        self.connected_once.store(false, Ordering::Relaxed);
        if let Ok(mut slot) = self.preview.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.history.lock() {
            *slot = Some(history);
        }
        spawn_ticker(
            app.clone(),
            Arc::clone(&self.inner),
            Arc::clone(&self.frames),
            Arc::clone(&self.audio),
            Arc::clone(&self.audio_enabled),
            Arc::clone(&self.preview),
            Arc::clone(&self.history),
            Arc::clone(&self.connected_once),
            Arc::clone(&self.running),
            Arc::clone(&self.ticket),
            Arc::clone(&self.viewer),
            Arc::clone(&self.clipboard),
            Arc::clone(&self.display_settings),
            direct,
            Arc::clone(&self.remote_id),
            self.emit_label.clone(),
            ticket,
        );
    }

    pub fn stop(&self, app: &tauri::AppHandle) {
        self.running.store(false, Ordering::Relaxed);
        self.ticket.fetch_add(1, Ordering::Relaxed);
        self.viewer.stopped();
        if let Ok(mut slot) = self.clipboard.lock() {
            if let Some(controller) = slot.take() {
                controller.shutdown();
            }
        }
        let snapshot = match self.inner.lock() {
            Ok(mut session) => {
                session.disconnect();
                snapshot_with_remote_id(&session, &self.remote_id)
            }
            Err(_) => SessionSnapshot::default(),
        };
        if let Ok(mut frames) = self.frames.lock() {
            *frames = None;
        }
        self.save_history();
        let _ = app.emit_to(&self.emit_label, "session", &snapshot);
    }

    /// Records this connection and, when enabled, its preview for the devices
    /// list. Only sessions that reached the connected state are recorded.
    fn save_history(&self) {
        let target = self
            .history
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        let Some(target) = target else {
            return;
        };
        if !self.connected_once.load(Ordering::Relaxed) {
            return;
        }
        let (remote_id, host_name, platform) = match self.inner.lock() {
            Ok(session) => (
                session.status()["device"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                session.host_name(),
                session.host_platform(),
            ),
            Err(_) => return,
        };
        let Some(record) = history_record(&target, &remote_id, &host_name, platform) else {
            return;
        };
        save_connection_record(&target, record.clone());
        let path = recent_connections_store::preview_path(&target.directory, &record.remote_id);
        if target.save_previews {
            let preview = self.preview.lock().ok().and_then(|mut slot| slot.take());
            if let Some(preview) = preview {
                let _ = thumbnail_image::save_preview(
                    &path,
                    &preview.nv12,
                    preview.width,
                    preview.height,
                );
            }
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Window focus gates clipboard sync, as the native viewport did.
    pub fn set_focused(&self, focused: bool) {
        self.viewer.set_focused(focused);
    }

    /// Applies the clipboard-sync setting to the running viewer session.
    pub fn set_clipboard_sync(&self, enabled: bool) {
        self.viewer.set_sync_enabled(enabled);
        if let Ok(slot) = self.clipboard.lock() {
            if let Some(controller) = slot.as_ref() {
                controller.set_sync_enabled(enabled, Instant::now());
            }
        }
    }

    /// Applies the Ctrl/Command swap preference to the running session.
    pub fn set_macos_modifier_swap(&self, enabled: bool) {
        if let Ok(mut session) = self.inner.lock() {
            session.set_macos_modifier_swap(enabled);
        }
    }

    /// Remote audio is streamed only while the window asks for it.
    pub fn set_audio(&self, enabled: bool) {
        self.audio_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Starts or stops forwarding this controller's microphone to the host.
    pub fn set_microphone(&self, enabled: bool) -> Result<SessionSnapshot, String> {
        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        session.set_microphone(enabled)?;
        Ok(snapshot_with_remote_id(&session, &self.remote_id))
    }

    pub fn subscribe(&self, channel: Channel<Response>) {
        if let Ok(mut frames) = self.frames.lock() {
            *frames = Some(channel);
        }
    }

    pub fn subscribe_audio(&self, channel: Channel<Response>) {
        if let Ok(mut audio) = self.audio.lock() {
            *audio = Some(channel);
        }
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.inner
            .lock()
            .map(|session| snapshot_with_remote_id(&session, &self.remote_id))
            .unwrap_or_default()
    }

    pub fn status(&self) -> Value {
        self.inner
            .lock()
            .map(|session| session.status())
            .unwrap_or(Value::Null)
    }

    pub fn label(&self) -> &str {
        &self.emit_label
    }

    /// The device this session targets; empty before connecting.
    pub fn remote_id(&self) -> String {
        self.snapshot().remote_id
    }

    pub fn connected(&self) -> bool {
        self.inner
            .lock()
            .map(|session| session.connected())
            .unwrap_or(false)
    }

    pub fn group_control(&self) -> bool {
        self.group_control.load(Ordering::Relaxed)
    }

    pub fn set_group_control(&self, enabled: bool) {
        self.group_control.store(enabled, Ordering::Relaxed);
    }

    pub fn wall(&self) -> bool {
        self.wall.load(Ordering::Relaxed)
    }

    pub fn set_wall(&self, wall: bool) {
        self.wall.store(wall, Ordering::Relaxed);
    }

    /// Encodes the latest video frame as a wall preview.
    pub fn preview_base64(&self) -> Option<String> {
        let (width, height, nv12) = {
            let slot = self.preview.lock().ok()?;
            let preview = slot.as_ref()?;
            (preview.width, preview.height, preview.nv12.clone())
        };
        let frame = DecodedFrame {
            width,
            height,
            generation: 0,
            frame_id: 0,
            queued: Instant::now(),
            nv12,
        };
        let image =
            encode_frame_image(&frame, ImageRegion::default(), WALL_PREVIEW_EDGE, 400_000).ok()?;
        Some(image_base64(&image.png))
    }

    /// Queues local files for the controlled host's receive directory.
    pub fn queue_files(&self, paths: &[PathBuf]) -> Result<u32, String> {
        self.with(|session| session.queue_files(paths) as u32)
    }

    /// Stops the outgoing file and drops the queue.
    pub fn cancel_files(&self) {
        let _ = self.with(|session| session.cancel_files());
    }

    pub fn file_progress(&self) -> FilePushSnapshot {
        self.inner
            .lock()
            .map(|session| session.file_progress().into())
            .unwrap_or_default()
    }

    /// Runs one remote file-browser command for the viewer.
    pub fn files(&self, request: &Value) -> Result<Value, String> {
        self.with(|session| session.files(request))?
    }

    /// Switches the viewer to another display the host advertised.
    pub fn select_display(&self, index: i32) -> Result<(), String> {
        self.with(|session| {
            if session.select_display(index, false) {
                Ok(())
            } else {
                Err("Display unavailable".into())
            }
        })?
    }

    /// Switches the remote display to an advertised mode.
    pub fn change_resolution(&self, display: i32, width: i32, height: i32) -> Result<(), String> {
        let sent =
            self.with(|session| session.change_resolution(display, width, height, Instant::now()))?;
        if sent {
            Ok(())
        } else {
            Err("Resolution unavailable".into())
        }
    }

    /// Applies live quality, frame rate and adaptation policy.
    pub fn change_video_settings(
        &self,
        quality: i32,
        frame_rate: i32,
        preference: i32,
    ) -> Result<(), String> {
        let sent = self.with(|session| {
            session.change_video_settings(quality, frame_rate, preference, Instant::now())
        })?;
        if sent {
            Ok(())
        } else {
            Err("Video settings unavailable".into())
        }
    }

    /// Sends enable/disable to the host, or relocks a locally unlocked screen.
    pub fn toggle_privacy(&self, relock: bool) -> Result<(), String> {
        let sent = self.with(|session| session.toggle_privacy(relock, Instant::now()))?;
        if sent {
            Ok(())
        } else {
            Err("Privacy screen unavailable".into())
        }
    }

    pub fn dismiss_privacy_unlock(&self) {
        let _ = self.with(|session| session.dismiss_privacy_unlock());
    }

    /// The per-device preference key used for resolution and wheel settings.
    pub fn preference_key(&self) -> String {
        self.display_settings
            .lock()
            .map(|target| target.key.clone())
            .unwrap_or_default()
    }

    /// Converts wheel pixels into host wheel steps at the device's gain.
    pub fn wheel(
        &self,
        x: f32,
        y: f32,
        vertical: bool,
        delta: f32,
        percent: i32,
    ) -> Result<bool, String> {
        let steps = {
            let mut scroll = self.scroll.lock().map_err(|_| "Scroll unavailable")?;
            scroll.consume(vertical, delta, percent, Instant::now(), false)
        };
        if steps == 0 {
            return Ok(false);
        }
        let flag = if vertical { 7 } else { 8 };
        self.with(|session| session.pointer(x, y, flag, steps))
    }

    pub fn with<T>(&self, action: impl FnOnce(&mut ControllerSession) -> T) -> Result<T, String> {
        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        Ok(action(&mut session))
    }

    #[cfg(target_os = "windows")]
    pub fn control_enabled(&self) -> bool {
        self.inner
            .lock()
            .map(|session| session.connected() && session.control_enabled())
            .unwrap_or(false)
    }

    #[cfg(target_os = "windows")]
    pub fn forward_keyboard_edge(
        &self,
        key: i32,
        down: bool,
        scan_code: u32,
        extended: bool,
    ) -> bool {
        self.inner
            .lock()
            .map(|mut session| {
                let active = session.connected() && session.control_enabled();
                let _ = session.key_with_scan(key, down, scan_code, extended);
                active
            })
            .unwrap_or(false)
    }
}

/// The LAN manager, its dialed session and the peer it drives, owned by the
/// ticker thread.
struct DirectRuntime {
    manager: SessionManager,
    session: SessionId,
    peer: Arc<DirectPeer>,
    /// Filled by the manager hooks; the ticker reports it to the session.
    last_error: Arc<Mutex<String>>,
}

impl DirectRuntime {
    /// Returns a pending manager error once, so it is reported one time.
    fn take_error(&self) -> Option<String> {
        let mut slot = self.last_error.lock().ok()?;
        if slot.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut *slot))
        }
    }
}

/// MiniRTC callbacks for a direct peer.
///
/// Kept separate from [`DirectPeer`] so the peer's callback context does not
/// own the peer itself; that would be an `Arc` cycle and leak the native peer.
struct DirectEventsBridge {
    callbacks: SessionCallbacks,
    direct: Arc<Mutex<Option<Arc<dyn DirectCallbacks>>>>,
    remote_id: Arc<Mutex<String>>,
}

impl PeerEvents for DirectEventsBridge {
    fn signal_status(&self, status: SignalStatus, peer_id: &str) {
        self.callbacks.signal(session_signal(status), peer_id);
    }

    fn signal_message(&self, message: &[u8]) {
        self.callbacks.signal_message(message);
    }

    fn connection_status(&self, status: ConnectionStatus, remote_id: &str) {
        self.callbacks.connection(session_connection(status));
        if !remote_id.is_empty() {
            if let Ok(mut slot) = self.remote_id.lock() {
                *slot = remote_id.to_string();
            }
        }
        let callbacks = self
            .direct
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        if let Some(callbacks) = callbacks {
            callbacks.connection_status(manager_connection(status));
        }
    }

    fn net_status(
        &self,
        _peer_id: &str,
        mode: TraversalMode,
        stats: &NetTrafficStats,
        _remote_id: &str,
    ) {
        self.callbacks.network(
            NetStatus {
                video_inbound_bitrate: stats.video_inbound_bitrate,
                total_inbound_bitrate: stats.total_inbound_bitrate,
                total_outbound_bitrate: stats.total_outbound_bitrate,
                rtt_ms: stats.rtt_ms,
                srtp: stats.srtp_active,
                video_decoder: stats.video_decoder.clone(),
                local_endpoint: stats.local_endpoint.clone(),
                remote_endpoint: stats.remote_endpoint.clone(),
            },
            session_traversal(mode),
        );
    }

    fn video_frame(&self, frame: &VideoFrame<'_>, _remote_id: &str, source_id: &str) {
        self.callbacks
            .video(frame.width, frame.height, frame.data, source_id);
    }

    fn audio(&self, data: &[u8], _remote_id: &str, source_id: &str) {
        self.callbacks.audio(data, source_id);
    }

    fn data(&self, data: &[u8], _remote_id: &str, source_id: &str) {
        self.callbacks.data(data, source_id);
    }

    fn encoded_video(&self, data: &[u8], source_id: &str) -> bool {
        self.callbacks
            .encoded_video(data, source_id, Instant::now())
    }
}

/// [`LanPeer`] over the controller's direct MiniRTC peer.
struct DirectPeer {
    peer: Mutex<Option<Arc<Mutex<Peer>>>>,
    direct: Arc<Mutex<Option<Arc<dyn DirectCallbacks>>>>,
    remote_id: Arc<Mutex<String>>,
}

impl DirectPeer {
    fn new(
        direct: Arc<Mutex<Option<Arc<dyn DirectCallbacks>>>>,
        remote_id: Arc<Mutex<String>>,
    ) -> Self {
        Self {
            peer: Mutex::new(None),
            direct,
            remote_id,
        }
    }

    fn attach(&self, peer: Peer) {
        if let Ok(mut slot) = self.peer.lock() {
            *slot = Some(Arc::new(Mutex::new(peer)));
        }
    }

    fn peer(&self) -> Option<Arc<Mutex<Peer>>> {
        self.peer
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned())
    }

    fn current_remote_id(&self) -> String {
        self.remote_id
            .lock()
            .map(|remote_id| remote_id.to_string())
            .unwrap_or_default()
    }

    fn send_reliable(&self, stream: &str, payload: &[u8]) -> bool {
        self.peer().is_some_and(|peer| {
            peer.lock()
                .map(|peer| peer.send_reliable(stream, payload))
                .unwrap_or(false)
        })
    }

    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        self.peer().is_some_and(|peer| {
            peer.lock()
                .map(|peer| peer.send_audio(stream, pcm))
                .unwrap_or(false)
        })
    }
}

impl LanPeer for DirectPeer {
    fn init_direct(
        &self,
        options: &DirectPeerOptions,
        callbacks: Arc<dyn DirectCallbacks>,
    ) -> bool {
        if let Ok(mut slot) = self.direct.lock() {
            *slot = Some(callbacks);
        }
        if let Ok(mut slot) = self.remote_id.lock() {
            *slot = options.remote_id.clone();
        }
        let direct = DirectOptions {
            local_id: options.local_id.clone(),
            remote_id: options.remote_id.clone(),
            session_id: options.session_id.clone(),
            local_address: options.local_address.clone(),
            remote_address: options.remote_address.clone(),
            offerer: options.offerer,
            events: Arc::new(DirectSignalBridge {
                callbacks: Arc::clone(&self.direct),
            }),
        };
        self.peer().is_some_and(|peer| {
            peer.lock()
                .map(|peer| peer.init_direct(&direct))
                .unwrap_or(false)
        })
    }

    fn start_direct_session(&self, offerer: bool) -> bool {
        self.peer().is_some_and(|peer| {
            peer.lock()
                .map(|peer| peer.start_direct_session(offerer))
                .unwrap_or(false)
        })
    }

    fn receive_direct_signal(&self, message: &str) -> bool {
        self.peer().is_some_and(|peer| {
            peer.lock()
                .map(|peer| peer.receive_direct_signal(message.as_bytes()))
                .unwrap_or(false)
        })
    }

    fn close_direct_session(&self) {
        if let Some(peer) = self.peer() {
            if let Ok(peer) = peer.lock() {
                peer.close_direct_session();
            }
        }
        if let Ok(mut slot) = self.direct.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.remote_id.lock() {
            slot.clear();
        }
    }
}

/// Bridges MiniRTC's direct-session signals into the LAN manager callbacks.
struct DirectSignalBridge {
    callbacks: Arc<Mutex<Option<Arc<dyn DirectCallbacks>>>>,
}

impl DirectEvents for DirectSignalBridge {
    fn send_signal(&self, message: &[u8]) -> bool {
        let callbacks = self
            .callbacks
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        callbacks.is_some_and(|callbacks| callbacks.send_signal(message))
    }

    fn error(&self, error: MiniDirectError) {
        let callbacks = self
            .callbacks
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        if let Some(callbacks) = callbacks {
            callbacks.on_error(manager_error(error));
        }
    }
}

/// [`Transport`] over the direct peer: no signaling login and no cloud join.
struct DirectTransport {
    peer: Arc<DirectPeer>,
}

impl Transport for DirectTransport {
    fn join(&self, _transmission_id: &str) -> bool {
        true
    }

    fn leave(&self, _transmission_id: &str) {}

    fn send(&self, stream: &str, payload: &[u8]) -> bool {
        self.peer.send_reliable(stream, payload)
    }

    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        self.peer.send_audio(stream, pcm)
    }

    fn request_video_keyframe(&self, _device: &str, stream: &str) {
        let remote_id = self.peer.current_remote_id();
        if remote_id.is_empty() {
            return;
        }
        if let Some(peer) = self.peer.peer() {
            if let Ok(peer) = peer.lock() {
                peer.request_remote_video_key_frame(&remote_id, stream);
            }
        }
    }

    fn signal(&self, _message: &[u8]) -> bool {
        false
    }
}

/// The host key pinned by an earlier connection to the same endpoint.
fn saved_lan_fingerprint(directory: &Path, record_id: &str) -> String {
    recent_connections_store::list(directory)
        .into_iter()
        .find(|stored| stored.record.remote_id == record_id)
        .map(|stored| stored.record.lan.fingerprint)
        .unwrap_or_default()
}

/// The credential-store account for one history record.
fn credential_name(directory: &Path, record_id: &str) -> String {
    let scope = directory.parent().unwrap_or_else(|| Path::new("."));
    credential_store::target(scope, record_id)
}

/// Cloud device passwords are the six-character signaling credential; the
/// whole stored value is the password.
fn saved_credential(directory: &Path, device: &str) -> Option<String> {
    if !is_remote_id(device) {
        return None;
    }
    let stored = credential_store::load(&credential_name(directory, device))?;
    let password = stored.expose().to_string();
    (!password.is_empty() && password.len() <= 6).then_some(password)
}

/// A LAN credential records the endpoint (and DNS pin) it was saved for, so a
/// moved hostname or a new certificate never authorizes sending it.
fn credential_binding(record_id: &str, address: &str, fingerprint: &str) -> String {
    if address.is_empty() {
        return String::new();
    }
    let pin = if is_dns_name(address) {
        fingerprint
    } else {
        ""
    };
    format!("{record_id}/{pin}\n")
}

fn saved_lan_credential(
    directory: &Path,
    record_id: &str,
    address: &str,
    fingerprint: &str,
) -> Option<String> {
    if is_dns_name(address) && fingerprint.is_empty() {
        return None;
    }
    let stored = credential_store::load(&credential_name(directory, record_id))?;
    let binding = credential_binding(record_id, address, fingerprint);
    let password = stored.expose().strip_prefix(&binding)?;
    valid_password(password).then(|| password.to_string())
}

/// Saves the credential the connect form asked to keep (or forgets it), marks
/// the record, then writes the history file.
fn save_connection_record(target: &HistoryTarget, mut record: HistoryRecord) {
    let name = credential_name(&target.directory, &record.remote_id);
    match target.credential.as_deref() {
        Some(password) if !password.is_empty() => {
            let value = format!(
                "{}{}",
                credential_binding(
                    &record.remote_id,
                    &record.lan.address,
                    &record.lan.fingerprint
                ),
                password
            );
            if credential_store::save(&name, &Secret::new(value)) {
                record.credential_store = "system".into();
            } else {
                // The visit is still recorded; the user retypes the password.
                record.credential_store = "forget".into();
                record.lan.fingerprint.clear();
            }
        }
        _ => {
            record.credential_store = if credential_store::remove(&name) {
                String::new()
            } else {
                // A locked store keeps the removal pending for the next visit.
                "forget".into()
            };
        }
    }
    let _ = recent_connections_store::save(&target.directory, &record);
}

/// Records the manager's error and the host fingerprint for the history.
fn direct_hooks(fingerprint: Arc<Mutex<String>>, last_error: Arc<Mutex<String>>) -> Hooks {
    let closed_error = Arc::clone(&last_error);
    Hooks {
        connected: Some(Box::new(move |info| {
            if let Ok(mut slot) = fingerprint.lock() {
                *slot = info.channel.peer_fingerprint().to_string();
            }
        })),
        closed: Some(Box::new(move |info| {
            if !info.error.is_empty() {
                if let Ok(mut slot) = closed_error.lock() {
                    *slot = info.error.clone();
                }
            }
        })),
        error: Some(Box::new(move |message| {
            if let Ok(mut slot) = last_error.lock() {
                *slot = message.to_string();
            }
        })),
        ..Hooks::default()
    }
}

fn session_signal(status: SignalStatus) -> SessionSignal {
    match status {
        SignalStatus::Connecting => SessionSignal::Connecting,
        SignalStatus::Connected => SessionSignal::Connected,
        SignalStatus::Failed => SessionSignal::Failed,
        SignalStatus::Closed => SessionSignal::Closed,
        SignalStatus::Reconnecting => SessionSignal::Reconnecting,
        SignalStatus::ServerClosed => SessionSignal::ServerClosed,
        SignalStatus::TlsCertError => SessionSignal::TlsCertError,
        SignalStatus::ServerRestarting => SessionSignal::ServerRestarting,
    }
}

fn session_connection(status: ConnectionStatus) -> SessionConnection {
    match status {
        ConnectionStatus::Connecting => SessionConnection::Connecting,
        ConnectionStatus::Connected => SessionConnection::Connected,
        ConnectionStatus::Gathering => SessionConnection::Gathering,
        ConnectionStatus::Disconnected => SessionConnection::Disconnected,
        ConnectionStatus::Failed => SessionConnection::Failed,
        ConnectionStatus::Closed => SessionConnection::Closed,
        ConnectionStatus::IncorrectPassword => SessionConnection::IncorrectPassword,
        ConnectionStatus::NoSuchTransmissionId => SessionConnection::NoSuchTransmissionId,
        ConnectionStatus::RemoteUnavailable => SessionConnection::RemoteUnavailable,
        ConnectionStatus::ProxyRelayUnavailable => SessionConnection::ProxyRelayUnavailable,
    }
}

fn manager_connection(status: ConnectionStatus) -> PeerConnectionStatus {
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

fn session_traversal(mode: TraversalMode) -> SessionTraversal {
    match mode {
        TraversalMode::Unknown => SessionTraversal::Unknown,
        TraversalMode::P2p => SessionTraversal::Direct,
        TraversalMode::Relay => SessionTraversal::Relay,
    }
}

fn manager_error(error: MiniDirectError) -> LanDirectError {
    match error {
        MiniDirectError::InvalidSignal => LanDirectError::InvalidSignal,
        MiniDirectError::SignalSendFailed => LanDirectError::SignalSendFailed,
        MiniDirectError::DtlsHandshakeFailed => LanDirectError::DtlsHandshakeFailed,
        MiniDirectError::RequiredCryptoUnsupported => LanDirectError::RequiredCryptoUnsupported,
        MiniDirectError::SrtpInstallFailed => LanDirectError::SrtpInstallFailed,
        MiniDirectError::NetworkPolicyFailed => LanDirectError::NetworkPolicyFailed,
        MiniDirectError::FingerprintMissing => LanDirectError::FingerprintMissing,
        MiniDirectError::FingerprintMismatch => LanDirectError::FingerprintMismatch,
        MiniDirectError::SrtpKeyExportFailed => LanDirectError::SrtpKeyExportFailed,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the ticker owns every session handle it must outlive"
)]
fn spawn_ticker(
    app: tauri::AppHandle,
    inner: Arc<Mutex<ControllerSession>>,
    frames: Arc<Mutex<Option<Channel<Response>>>>,
    audio: Arc<Mutex<Option<Channel<Response>>>>,
    audio_enabled: Arc<AtomicBool>,
    preview: Arc<Mutex<Option<PreviewFrame>>>,
    history: Arc<Mutex<Option<HistoryTarget>>>,
    connected_once: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    viewer: Arc<ViewerState>,
    clipboard: Arc<Mutex<Option<ClipboardController>>>,
    display_settings: Arc<Mutex<DisplaySettingsTarget>>,
    direct: Option<DirectRuntime>,
    remote_id: Arc<Mutex<String>>,
    emit_label: String,
    mine: u64,
) {
    thread::spawn(move || {
        let mut direct = direct;
        let mut microphone_capture = None;
        let mut last_status = Instant::now() - STATUS_INTERVAL;
        let mut last_push = FilePushSnapshot::default();
        loop {
            if ticket.load(Ordering::Relaxed) != mine || !running.load(Ordering::Relaxed) {
                break;
            }
            let now = Instant::now();
            if let Some(runtime) = direct.as_mut() {
                // The manager drives the dial; tick it before the session
                // consumes the callback events it produced.
                runtime.manager.tick();
            }
            let want_audio = audio_enabled.load(Ordering::Relaxed);
            let (
                frame,
                snapshot,
                changed,
                packets,
                connected,
                control,
                chunked,
                file_progress,
                audio_frames,
                microphone,
                first_connection,
            ) = {
                let Ok(mut session) = inner.lock() else {
                    break;
                };
                // An authentication or listener failure surfaces only through
                // the manager; report it instead of waiting for the timeout.
                if let Some(error) = direct.as_ref().and_then(DirectRuntime::take_error) {
                    if !session.connected() {
                        session.abort(&error);
                    }
                }
                session.tick(now);
                if let Some(preference) = session.take_resolution_preference() {
                    if let Ok(mut target) = display_settings.lock() {
                        let key = target.key.clone();
                        let _ = target.store.remember_resolution(&key, &preference);
                    }
                }
                if let Some(settings) = session.take_video_settings_confirmation() {
                    let saved = display_settings
                        .lock()
                        .map(|mut target| {
                            let key = target.key.clone();
                            target.store.remember_video_settings(&key, &settings)
                        })
                        .unwrap_or(false);
                    session.mark_video_settings_saved(saved);
                }
                let packets = session.take_native_clipboard();
                let connected = session.connected();
                let control = session.control_enabled();
                let chunked = session.clipboard_chunked();
                let file_progress: FilePushSnapshot = session.file_progress().into();
                if connected && session.audio_enabled() != want_audio {
                    let _ = session.set_audio(want_audio);
                }
                let first_connection = if connected && !connected_once.load(Ordering::Relaxed) {
                    connected_once.store(true, Ordering::Relaxed);
                    Some((
                        session.status()["device"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        session.host_name(),
                        session.host_platform(),
                    ))
                } else {
                    None
                };
                let mut audio_frames = Vec::new();
                while let Some(frame) = session.take_audio() {
                    audio_frames.push(frame.pcm);
                }
                let microphone = session.microphone();
                let frame = session.take_frame(None).and_then(|frame| {
                    let rgba = nv12_to_rgba(&frame.nv12, frame.width, frame.height)?;
                    let mut payload = Vec::with_capacity(8 + rgba.len());
                    payload.extend_from_slice(&frame.width.to_le_bytes());
                    payload.extend_from_slice(&frame.height.to_le_bytes());
                    payload.extend_from_slice(&rgba);
                    Some((
                        payload,
                        PreviewFrame {
                            width: frame.width,
                            height: frame.height,
                            nv12: frame.nv12,
                        },
                    ))
                });
                let snapshot = snapshot_with_remote_id(&session, &remote_id);
                let changed = now.duration_since(last_status) >= STATUS_INTERVAL;
                (
                    frame,
                    snapshot,
                    changed,
                    packets,
                    connected,
                    control,
                    chunked,
                    file_progress,
                    audio_frames,
                    microphone,
                    first_connection,
                )
            };
            if microphone.active {
                if microphone_capture.is_none() {
                    match cacrremote_platform::microphone::MicrophoneCapture::start() {
                        Ok(capture) => microphone_capture = Some(capture),
                        Err(_) => {
                            if let Ok(mut session) = inner.lock() {
                                session.microphone_failed("local_error");
                            }
                        }
                    }
                }
                if let Some(capture) = microphone_capture.as_mut() {
                    if capture.error().is_some() {
                        microphone_capture = None;
                        if let Ok(mut session) = inner.lock() {
                            session.microphone_failed("local_error");
                        }
                    } else {
                        let frames = capture.drain();
                        let sent = frames.is_empty()
                            || inner
                                .lock()
                                .map(|session| {
                                    frames
                                        .iter()
                                        .all(|frame| session.send_microphone_frame(frame))
                                })
                                .unwrap_or(false);
                        if !sent {
                            microphone_capture = None;
                            if let Ok(mut session) = inner.lock() {
                                session.microphone_failed("connection_error");
                            }
                        }
                    }
                }
            } else {
                microphone_capture = None;
            }
            viewer.update(connected, control, chunked);
            if let Some(controller) = clipboard.lock().ok().and_then(|slot| slot.clone()) {
                viewer.pump(&controller, &packets, chunked, now);
            }
            if let Some((remote_id, host_name, platform)) = first_connection {
                let target = history.lock().ok().and_then(|slot| slot.as_ref().cloned());
                if let Some(target) = target {
                    if let Some(record) = history_record(&target, &remote_id, &host_name, platform)
                    {
                        save_connection_record(&target, record);
                    }
                }
            }
            if !audio_frames.is_empty() {
                if let Ok(audio) = audio.lock() {
                    if let Some(channel) = audio.as_ref() {
                        for pcm in audio_frames {
                            let _ = channel.send(Response::new(pcm));
                        }
                    }
                }
            }
            if let Some((payload, preview_frame)) = frame {
                if let Ok(mut slot) = preview.lock() {
                    *slot = Some(preview_frame);
                }
                if let Ok(frames) = frames.lock() {
                    if let Some(channel) = frames.as_ref() {
                        let _ = channel.send(Response::new(payload));
                    }
                }
            }
            if changed {
                last_status = now;
                let _ = app.emit_to(&emit_label, "session", &snapshot);
                if file_progress != last_push {
                    last_push = file_progress.clone();
                    let _ = app.emit_to(&emit_label, "file-send", &file_progress);
                }
            }
            if snapshot.signal == "failed" || snapshot.signal == "closed" {
                if snapshot.signal == "closed" {
                    let _ = app.emit_to(&emit_label, "session", &snapshot);
                }
                running.store(false, Ordering::Relaxed);
                break;
            }
            thread::sleep(TICK);
        }
        if let Some(mut runtime) = direct {
            runtime.manager.close(runtime.session, "");
            runtime.manager.stop();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !runtime.manager.quiescent() && Instant::now() < deadline {
                runtime.manager.tick();
                thread::sleep(Duration::from_millis(2));
            }
            // A controller owns its peer; the manager never closes it.
            runtime.peer.close_direct_session();
        }
    });
}

fn make_record(remote_id: &str, host_name: &str, platform: HostPlatform) -> Option<HistoryRecord> {
    if !is_remote_id(remote_id) {
        return None;
    }
    Some(HistoryRecord {
        version: RECORD_VERSION,
        remote_id: remote_id.to_string(),
        kind: RecordKind::CloudId,
        host_name: host_name.to_string(),
        platform,
        controller_id: String::new(),
        connected_at: now_seconds(),
        lan: LanTarget::default(),
        credential_store: String::new(),
        legacy_password_hex: String::new(),
    })
}

/// Builds the record shape for this session: a LAN endpoint record or a cloud
/// device record.
fn history_record(
    target: &HistoryTarget,
    remote_id: &str,
    host_name: &str,
    platform: HostPlatform,
) -> Option<HistoryRecord> {
    let Some(lan) = &target.lan else {
        return make_record(remote_id, host_name, platform);
    };
    let mut lan = lan.clone();
    if lan.fingerprint.is_empty() {
        if let Ok(fingerprint) = target.fingerprint.lock() {
            lan.fingerprint = fingerprint.clone();
        }
    }
    Some(make_lan_record(&lan, host_name, platform))
}

/// A direct-LAN record; the id is derived from the endpoint, never the cloud id.
fn make_lan_record(lan: &LanTarget, host_name: &str, platform: HostPlatform) -> HistoryRecord {
    HistoryRecord {
        version: RECORD_VERSION,
        remote_id: lan_record_id(&lan.address, lan.port),
        kind: RecordKind::LanDirect,
        host_name: host_name.to_string(),
        platform,
        controller_id: String::new(),
        connected_at: now_seconds(),
        lan: lan.clone(),
        credential_store: String::new(),
        legacy_password_hex: String::new(),
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Applies the direct session's endpoint record id to the controller snapshot.
fn snapshot_with_remote_id(
    session: &ControllerSession,
    remote_id: &Mutex<String>,
) -> SessionSnapshot {
    let mut snapshot = snapshot_of(session);
    if let Ok(remote_id) = remote_id.lock() {
        if !remote_id.is_empty() {
            snapshot.remote_id.clone_from(&remote_id);
        }
    }
    snapshot
}

fn snapshot_of(session: &ControllerSession) -> SessionSnapshot {
    let status = session.status();
    let network = &status["network"];
    let state = status["state"].as_str().unwrap_or("idle");
    let connected = session.connected();
    let display = status["display"].as_i64().unwrap_or(0) as i32;
    let mode = |value: &Value| ResolutionModeSnapshot {
        width: value["width"].as_i64().unwrap_or(0) as i32,
        height: value["height"].as_i64().unwrap_or(0) as i32,
    };
    let resolution = &status["display_resolution"];
    let selected_display = resolution["displays"].as_array().and_then(|displays| {
        displays
            .iter()
            .find(|entry| entry["display_id"].as_i64() == Some(i64::from(display)))
    });
    let current = selected_display
        .map(|entry| mode(&entry["current"]))
        .unwrap_or_default();
    let modes: Vec<ResolutionModeSnapshot> = selected_display
        .and_then(|entry| entry["modes"].as_array())
        .map(|modes| modes.iter().map(mode).collect())
        .unwrap_or_default();
    let selected = modes
        .iter()
        .position(|entry| *entry == current)
        .map(|index| index as i32)
        .unwrap_or(-1);
    let video = &status["video_settings"];
    let high_frame_rate = status["high_frame_rate_supported"]
        .as_bool()
        .unwrap_or(false);
    let mut frame_rates: Vec<i32> = video["frame_rates"]
        .as_array()
        .map(|rates| {
            rates
                .iter()
                .filter_map(Value::as_i64)
                .map(|rate| rate as i32)
                .collect()
        })
        .unwrap_or_default();
    frame_rates.retain(|rate| *rate <= 60 || high_frame_rate);
    SessionSnapshot {
        signal: state.to_string(),
        peer_id: status["client_id"].as_str().unwrap_or_default().to_string(),
        connection: if connected {
            "connected".to_string()
        } else {
            state.to_string()
        },
        remote_id: status["device"].as_str().unwrap_or_default().to_string(),
        local_endpoint: network["local_endpoint"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        remote_endpoint: network["remote_endpoint"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        inbound_bitrate: network["inbound_bps"].as_u64().unwrap_or(0) as u32,
        outbound_bitrate: network["outbound_bps"].as_u64().unwrap_or(0) as u32,
        rtt_ms: if connected {
            network["rtt_ms"].as_f64().unwrap_or(-1.0)
        } else {
            -1.0
        },
        srtp: network["srtp"].as_bool().unwrap_or(false),
        displays: status["displays"]
            .as_array()
            .map(|displays| {
                displays
                    .iter()
                    .map(|display| DisplaySnapshot {
                        index: display["index"].as_i64().unwrap_or(0) as i32,
                        name: display["name"].as_str().unwrap_or_default().to_string(),
                        width: display["right"].as_i64().unwrap_or(0) as i32
                            - display["left"].as_i64().unwrap_or(0) as i32,
                        height: display["bottom"].as_i64().unwrap_or(0) as i32
                            - display["top"].as_i64().unwrap_or(0) as i32,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        display,
        display_resolution: DisplayResolutionSnapshot {
            supported: resolution["supported"].as_bool().unwrap_or(false) && !modes.is_empty(),
            pending: resolution["pending"].as_bool().unwrap_or(false),
            failed: resolution["failed"].as_bool().unwrap_or(false),
            modes,
            current,
            selected,
        },
        video_settings: VideoSettingsSnapshot {
            supported: video["supported"].as_bool().unwrap_or(false),
            pending: video["pending"].as_bool().unwrap_or(false),
            failed: video["failed"].as_bool().unwrap_or(false),
            save_failed: video["save_failed"].as_bool().unwrap_or(false),
            quality: video["quality"].as_i64().unwrap_or(2) as i32,
            frame_rate: video["frame_rate"].as_i64().unwrap_or(60) as i32,
            preference: video["preference"].as_i64().unwrap_or(1) as i32,
            frame_rates,
        },
        privacy: {
            let privacy = session.privacy(Instant::now());
            PrivacySnapshot {
                received: privacy.received,
                active: privacy.active,
                enabled: privacy.enabled,
                off: privacy.off,
                unsupported: privacy.unsupported,
                can_toggle: privacy.can_toggle,
                can_lock: privacy.can_lock,
                unlock_notice: privacy.unlock_notice,
            }
        },
        swap_modifier: connected && macos_modifier_swap::applies_to(session.host_platform()),
        host_platform: status["platform"].as_str().unwrap_or("unknown").to_string(),
        text_input: status["text_input"].as_bool().unwrap_or(false),
        microphone: {
            let microphone = session.microphone();
            MicrophoneSnapshot {
                supported: microphone.supported,
                state: microphone_state_name(microphone.state).to_string(),
                pending: microphone.pending,
                active: microphone.active,
                error: microphone.error,
            }
        },
    }
}

pub fn controller_options(config: &ConfigCenter, log_directory: &str) -> SessionOptions {
    let settings = config.proxy_settings();
    SessionOptions {
        host: if config.signal_server_host().is_empty() {
            config.default_server_host().to_string()
        } else {
            config.signal_server_host().to_string()
        },
        port: if config.signal_server_port() > 0 {
            config.signal_server_port()
        } else {
            config.default_signal_server_port()
        },
        log_directory: log_directory.to_string(),
        network_proxy: settings.url.clone(),
        proxy_username: settings.username.clone(),
        proxy_credential: settings.credential.clone(),
        relay_mode: match config.turn_mode() {
            ConfigTurnMode::Disabled => RelayMode::Disabled,
            ConfigTurnMode::AutoUdpTcp => RelayMode::AutoUdpTcp,
            ConfigTurnMode::ForceUdp => RelayMode::ForceUdp,
            ConfigTurnMode::ForceTcp => RelayMode::ForceTcp,
        },
        ..SessionOptions::default()
    }
}

/// Connects to a LAN host by address and six-character passcode.
#[tauri::command]
pub fn connect_lan(
    window: tauri::Window,
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    address: String,
    port: u16,
    passcode: String,
    remember: bool,
) -> Result<SessionSnapshot, String> {
    let session = state.session_for(window.label());
    crate::connect_lan_session(&app, &state, &session, &address, port, &passcode, remember)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_records_need_a_cloud_device_id() {
        let record = make_record("123456789", "Desk", HostPlatform::MacOS).expect("record");
        assert_eq!(record.remote_id, "123456789");
        assert_eq!(record.host_name, "Desk");
        assert_eq!(record.kind, RecordKind::CloudId);
        assert_eq!(record.version, RECORD_VERSION);
        assert!(record.connected_at > 0);
        assert!(make_record("lan/192.168.1.2:21118", "Desk", HostPlatform::MacOS).is_none());
        assert!(make_record("", "Desk", HostPlatform::Unknown).is_none());
    }

    #[test]
    fn direct_statuses_map_to_the_session_and_manager() {
        use cacrremote_minirtc::ConnectionStatus as Mini;
        assert_eq!(
            manager_connection(Mini::Connecting),
            PeerConnectionStatus::Connecting
        );
        assert_eq!(
            manager_connection(Mini::Connected),
            PeerConnectionStatus::Connected
        );
        assert_eq!(
            manager_connection(Mini::Gathering),
            PeerConnectionStatus::Gathering
        );
        assert_eq!(
            manager_connection(Mini::Disconnected),
            PeerConnectionStatus::Disconnected
        );
        assert_eq!(
            manager_connection(Mini::Failed),
            PeerConnectionStatus::Failed
        );
        assert_eq!(
            manager_connection(Mini::Closed),
            PeerConnectionStatus::Closed
        );
        for other in [
            Mini::IncorrectPassword,
            Mini::NoSuchTransmissionId,
            Mini::RemoteUnavailable,
            Mini::ProxyRelayUnavailable,
        ] {
            assert_eq!(manager_connection(other), PeerConnectionStatus::Other);
        }
        assert_eq!(
            session_connection(Mini::Connected),
            SessionConnection::Connected
        );
        assert_eq!(
            session_connection(Mini::IncorrectPassword),
            SessionConnection::IncorrectPassword
        );
        assert_eq!(
            manager_error(MiniDirectError::FingerprintMismatch),
            LanDirectError::FingerprintMismatch
        );
    }

    #[test]
    fn direct_history_records_use_the_endpoint_key() {
        let lan = LanTarget {
            address: "192.168.1.5".into(),
            port: 52888,
            fingerprint: String::new(),
        };
        let record = make_lan_record(&lan, "Desk", HostPlatform::MacOS);
        assert_eq!(record.kind, RecordKind::LanDirect);
        assert_eq!(record.remote_id, lan_record_id("192.168.1.5", 52888));
        assert_eq!(record.lan, lan);
        assert_eq!(record.host_name, "Desk");
        assert!(record.connected_at > 0);

        let fingerprint = "a".repeat(64);
        let target = HistoryTarget {
            directory: PathBuf::new(),
            save_previews: false,
            lan: Some(lan.clone()),
            fingerprint: Arc::new(Mutex::new(fingerprint.clone())),
            credential: None,
        };
        let resolved =
            history_record(&target, "lan-host", "Desk", HostPlatform::MacOS).expect("LAN record");
        assert_eq!(resolved.kind, RecordKind::LanDirect);
        assert_eq!(resolved.lan.fingerprint, fingerprint);
        assert_eq!(resolved.remote_id, lan_record_id("192.168.1.5", 52888));

        let cloud = HistoryTarget {
            directory: PathBuf::new(),
            save_previews: false,
            lan: None,
            fingerprint: Arc::new(Mutex::new(String::new())),
            credential: None,
        };
        assert_eq!(
            history_record(&cloud, "123456789", "Desk", HostPlatform::MacOS)
                .expect("cloud record")
                .kind,
            RecordKind::CloudId
        );
        assert!(history_record(&cloud, "lan-host", "Desk", HostPlatform::MacOS).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn saved_passwords_round_trip_the_credential_store() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-session-vault-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let cloud = make_record("123456789", "Desk", HostPlatform::MacOS).expect("record");
        let target = HistoryTarget {
            directory: directory.clone(),
            save_previews: false,
            lan: None,
            fingerprint: Arc::new(Mutex::new(String::new())),
            credential: Some("Abc123".into()),
        };
        save_connection_record(&target, cloud.clone());
        if credential_store::load(&credential_name(&directory, "123456789")).is_none() {
            eprintln!("keychain unavailable; skipping round trip");
            let _ = std::fs::remove_dir_all(directory);
            return;
        }
        assert_eq!(
            saved_credential(&directory, "123456789"),
            Some("Abc123".into())
        );
        assert_eq!(
            recent_connections_store::list(&directory)[0]
                .record
                .credential_store,
            "system"
        );

        let lan = LanTarget {
            address: "192.168.1.5".into(),
            port: 52888,
            fingerprint: String::new(),
        };
        let id = lan_record_id(&lan.address, lan.port);
        let lan_target = HistoryTarget {
            lan: Some(lan.clone()),
            credential: Some("ab12CD".into()),
            ..target.clone()
        };
        save_connection_record(
            &lan_target,
            make_lan_record(&lan, "Desk", HostPlatform::MacOS),
        );
        assert_eq!(
            saved_lan_credential(&directory, &id, &lan.address, ""),
            Some("ab12CD".into())
        );
        // A credential saved for one host name never unlocks another.
        assert_eq!(
            saved_lan_credential(&directory, &id, "host.example", &"a".repeat(64)),
            None
        );

        // Opting out removes both entries on the next save.
        save_connection_record(
            &HistoryTarget {
                credential: None,
                ..target.clone()
            },
            cloud,
        );
        save_connection_record(
            &HistoryTarget {
                credential: None,
                ..target
            },
            make_lan_record(&lan, "Desk", HostPlatform::MacOS),
        );
        assert_eq!(saved_credential(&directory, "123456789"), None);
        assert_eq!(
            saved_lan_credential(&directory, &id, &lan.address, ""),
            None
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn credential_bindings_name_the_endpoint_and_dns_pin() {
        assert_eq!(credential_binding("123456789", "", ""), "");
        assert_eq!(
            credential_binding("lan-192.168.1.5-52888", "192.168.1.5", ""),
            "lan-192.168.1.5-52888/\n"
        );
        let pin = "a".repeat(64);
        assert_eq!(
            credential_binding("lan-host-52888", "host.example", &pin),
            format!("lan-host-52888/{pin}\n")
        );
    }

    #[test]
    fn a_saved_dns_record_pins_the_host_key_for_the_next_connection() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-session-pin-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let fingerprint = "b".repeat(64);
        let lan = LanTarget {
            address: "host.example".into(),
            port: 52888,
            fingerprint: fingerprint.clone(),
        };
        recent_connections_store::save(
            &directory,
            &make_lan_record(&lan, "Desk", HostPlatform::MacOS),
        )
        .expect("save");
        let id = lan_record_id("host.example", 52888);
        assert_eq!(saved_lan_fingerprint(&directory, &id), fingerprint);
        assert_eq!(
            saved_lan_fingerprint(&directory, "lan-192.168.1.5-52888"),
            ""
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn wall_previews_encode_the_latest_frame() {
        let session = Session::new("session-1");
        assert!(session.preview_base64().is_none());
        *session.preview.lock().unwrap() = Some(PreviewFrame {
            width: 16,
            height: 16,
            nv12: vec![128; 16 * 16 * 3 / 2],
        });
        let encoded = session.preview_base64().expect("preview");
        assert!(encoded.len() > 32);
        assert!(!encoded.contains(' '));
    }

    #[test]
    fn session_snapshot_serializes_the_camel_case_ui_contract() {
        let mut snapshot = SessionSnapshot::default();
        snapshot.displays.push(DisplaySnapshot {
            index: 1,
            name: "Built-in".into(),
            width: 1920,
            height: 1080,
        });
        snapshot
            .display_resolution
            .modes
            .push(ResolutionModeSnapshot {
                width: 1920,
                height: 1080,
            });
        snapshot.display_resolution.current = ResolutionModeSnapshot {
            width: 1920,
            height: 1080,
        };
        snapshot.video_settings.frame_rates.push(60);

        let value = serde_json::to_value(snapshot).expect("session snapshot json");
        let object = value.as_object().expect("object");
        for key in [
            "signal",
            "peerId",
            "connection",
            "remoteId",
            "localEndpoint",
            "remoteEndpoint",
            "inboundBitrate",
            "outboundBitrate",
            "rttMs",
            "srtp",
            "displays",
            "display",
            "displayResolution",
            "videoSettings",
            "privacy",
            "swapModifier",
            "hostPlatform",
            "textInput",
            "microphone",
        ] {
            assert!(object.contains_key(key), "missing session field {key}");
        }
        assert_eq!(object.len(), 19);
        assert!(!object.contains_key("peer_id"));

        let display = object["displays"][0].as_object().expect("display");
        for key in ["index", "name", "width", "height"] {
            assert!(display.contains_key(key), "missing display field {key}");
        }

        let resolution = object["displayResolution"].as_object().expect("resolution");
        for key in [
            "supported",
            "pending",
            "failed",
            "modes",
            "current",
            "selected",
        ] {
            assert!(
                resolution.contains_key(key),
                "missing resolution field {key}"
            );
        }
        assert!(resolution["current"].get("width").is_some());
        assert!(resolution["modes"][0].get("height").is_some());

        let video = object["videoSettings"].as_object().expect("video");
        for key in [
            "supported",
            "pending",
            "failed",
            "saveFailed",
            "quality",
            "frameRate",
            "preference",
            "frameRates",
        ] {
            assert!(video.contains_key(key), "missing video field {key}");
        }

        let privacy = object["privacy"].as_object().expect("privacy");
        for key in [
            "received",
            "active",
            "enabled",
            "off",
            "unsupported",
            "canToggle",
            "canLock",
            "unlockNotice",
        ] {
            assert!(privacy.contains_key(key), "missing privacy field {key}");
        }

        let microphone = object["microphone"].as_object().expect("microphone");
        for key in ["supported", "state", "pending", "active", "error"] {
            assert!(
                microphone.contains_key(key),
                "missing microphone field {key}"
            );
        }
    }
}
