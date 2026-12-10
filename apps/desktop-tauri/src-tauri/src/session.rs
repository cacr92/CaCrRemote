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
    ControllerSession, FilePushProgress, SessionOptions,
};
use cacrremote_controller::device_trust::DeviceTrustIdentity;
use cacrremote_controller::frame_image::nv12_to_rgba;
use cacrremote_controller::macos_modifier_swap;
use cacrremote_core::clipboard_controller::ClipboardController;
use cacrremote_core::config_center::{ConfigCenter, ProxyMode, ProxySettings};
use cacrremote_core::history_record::{HistoryRecord, LanTarget, RecordKind, RECORD_VERSION};
use cacrremote_core::recent_connection_ids::is_remote_id;
use cacrremote_core::recent_connections_store;
use cacrremote_core::remote_display_settings_store::RemoteDisplaySettingsStore;
use cacrremote_core::scroll_accumulator::ScrollAccumulator;
use cacrremote_core::thumbnail_image;
use cacrremote_wire::cursor::HostPlatform;
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::{Channel, Response};
use tauri::Emitter;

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

/// The desktop owns at most one controller session.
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
    scroll: Mutex<ScrollAccumulator>,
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
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// The pairing key a controller proves to a trusted-only host.
pub struct DeviceTrust {
    pub device_id: String,
    pub name: String,
    pub seed: String,
}

impl Session {
    pub fn new() -> Self {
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
            scroll: Mutex::new(ScrollAccumulator::default()),
        }
    }

    /// Logs in as a controller and joins `remote` (`device` or `device@credential`).
    pub fn start(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        log_directory: &str,
        history_directory: &Path,
        remote: &str,
        trust: Option<DeviceTrust>,
    ) -> Result<SessionSnapshot, String> {
        let (device, credential) = match remote.split_once('@') {
            Some((device, credential)) => (device.trim(), credential),
            None => (remote.trim(), ""),
        };
        if device.is_empty() {
            return Err("Enter a remote device ID".into());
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
        let saved_video = self.display_settings.lock().ok().and_then(|mut target| {
            target.store.load(&settings_path);
            target.key = settings_key;
            target.store.video_settings(&target.key)
        });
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
        session.set_macos_modifier_swap(config.is_swap_macos_ctrl_cmd());
        let peer_config = cacrremote_client::controller_peer_config(&options);
        cacrremote_client::connect(&mut session, options, device, credential, &peer_config)?;
        let snapshot = snapshot_of(&session);
        drop(session);

        let ticket = self.ticket.fetch_add(1, Ordering::Relaxed) + 1;
        let sync = config.is_clipboard_sync_enabled();
        self.viewer.started(device, ticket);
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
            *slot = Some(HistoryTarget {
                directory: history_directory.to_path_buf(),
                save_previews: config.is_save_remote_previews(),
            });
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
            ticket,
        );
        Ok(snapshot)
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
                snapshot_of(&session)
            }
            Err(_) => SessionSnapshot::default(),
        };
        if let Ok(mut frames) = self.frames.lock() {
            *frames = None;
        }
        self.save_history();
        let _ = app.emit("session", &snapshot);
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
        let Some(record) = make_record(&remote_id, &host_name, platform) else {
            return;
        };
        if recent_connections_store::save(&target.directory, &record).is_err() {
            return;
        }
        let path = recent_connections_store::preview_path(&target.directory, &remote_id);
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
            .map(|session| snapshot_of(&session))
            .unwrap_or_default()
    }

    pub fn status(&self) -> Value {
        self.inner
            .lock()
            .map(|session| session.status())
            .unwrap_or(Value::Null)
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
    mine: u64,
) {
    thread::spawn(move || {
        let mut last_status = Instant::now() - STATUS_INTERVAL;
        let mut last_push = FilePushSnapshot::default();
        loop {
            if ticket.load(Ordering::Relaxed) != mine || !running.load(Ordering::Relaxed) {
                break;
            }
            let now = Instant::now();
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
                first_connection,
            ) = {
                let Ok(mut session) = inner.lock() else {
                    break;
                };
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
                let snapshot = snapshot_of(&session);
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
                    first_connection,
                )
            };
            viewer.update(connected, control, chunked);
            if let Some(controller) = clipboard.lock().ok().and_then(|slot| slot.clone()) {
                viewer.pump(&controller, &packets, chunked, now);
            }
            if let Some((remote_id, host_name, platform)) = first_connection {
                if let Some(record) = make_record(&remote_id, &host_name, platform) {
                    let target = history.lock().ok().and_then(|slot| slot.as_ref().cloned());
                    if let Some(target) = target {
                        let _ = recent_connections_store::save(&target.directory, &record);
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
                let _ = app.emit("session", &snapshot);
                if file_progress != last_push {
                    last_push = file_progress.clone();
                    let _ = app.emit("file-send", &file_progress);
                }
            }
            if snapshot.signal == "failed" || snapshot.signal == "closed" {
                if snapshot.signal == "closed" {
                    let _ = app.emit("session", &snapshot);
                }
                running.store(false, Ordering::Relaxed);
                break;
            }
            thread::sleep(TICK);
        }
    });
}

fn make_record(remote_id: &str, host_name: &str, platform: HostPlatform) -> Option<HistoryRecord> {
    if !is_remote_id(remote_id) {
        return None;
    }
    let connected_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    Some(HistoryRecord {
        version: RECORD_VERSION,
        remote_id: remote_id.to_string(),
        kind: RecordKind::CloudId,
        host_name: host_name.to_string(),
        platform,
        controller_id: String::new(),
        connected_at,
        lan: LanTarget::default(),
        credential_store: String::new(),
        legacy_password_hex: String::new(),
    })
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
        ..SessionOptions::default()
    }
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
}
