//! Controller session owned by the desktop window.
//!
//! The window logs in as a controller with the CLI identity, joins the remote
//! device and keeps one [`ControllerSession`] stepping on a timer. Decoded
//! frames are converted to RGBA and streamed to the webview through a Tauri
//! channel; snapshots are emitted as `session` events.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossdesk_controller::controller_session::{ControllerSession, SessionOptions};
use crossdesk_controller::frame_image::nv12_to_rgba;
use crossdesk_core::clipboard_controller::ClipboardController;
use crossdesk_core::config_center::{ConfigCenter, ProxyMode, ProxySettings};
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
}

/// The desktop owns at most one controller session.
pub struct Session {
    inner: Arc<Mutex<ControllerSession>>,
    frames: Arc<Mutex<Option<Channel<Response>>>>,
    audio: Arc<Mutex<Option<Channel<Response>>>>,
    audio_enabled: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    viewer: Arc<ViewerState>,
    clipboard: Arc<Mutex<Option<ClipboardController>>>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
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
            running: Arc::new(AtomicBool::new(false)),
            ticket: Arc::new(AtomicU64::new(0)),
            clipboard: Arc::new(Mutex::new(None)),
        }
    }

    /// Logs in as a controller and joins `remote` (`device` or `device@credential`).
    pub fn start(
        &self,
        app: &tauri::AppHandle,
        config: &ConfigCenter,
        log_directory: &str,
        remote: &str,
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

        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        let peer_config = crossdesk_client::controller_peer_config(&options);
        crossdesk_client::connect(&mut session, options, device, credential, &peer_config)?;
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
        spawn_ticker(
            app.clone(),
            Arc::clone(&self.inner),
            Arc::clone(&self.frames),
            Arc::clone(&self.audio),
            Arc::clone(&self.audio_enabled),
            Arc::clone(&self.running),
            Arc::clone(&self.ticket),
            Arc::clone(&self.viewer),
            Arc::clone(&self.clipboard),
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
        let _ = app.emit("session", &snapshot);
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
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    viewer: Arc<ViewerState>,
    clipboard: Arc<Mutex<Option<ClipboardController>>>,
    mine: u64,
) {
    thread::spawn(move || {
        let mut last_status = Instant::now() - STATUS_INTERVAL;
        loop {
            if ticket.load(Ordering::Relaxed) != mine || !running.load(Ordering::Relaxed) {
                break;
            }
            let now = Instant::now();
            let want_audio = audio_enabled.load(Ordering::Relaxed);
            let (frame, snapshot, changed, packets, connected, control, chunked, audio_frames) = {
                let Ok(mut session) = inner.lock() else {
                    break;
                };
                session.tick(now);
                let packets = session.take_native_clipboard();
                let connected = session.connected();
                let control = session.control_enabled();
                let chunked = session.clipboard_chunked();
                if connected && session.audio_enabled() != want_audio {
                    let _ = session.set_audio(want_audio);
                }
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
                    Some(payload)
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
                    audio_frames,
                )
            };
            viewer.update(connected, control, chunked);
            if let Some(controller) = clipboard.lock().ok().and_then(|slot| slot.clone()) {
                viewer.pump(&controller, &packets, chunked, now);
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
            if let Some(payload) = frame {
                if let Ok(frames) = frames.lock() {
                    if let Some(channel) = frames.as_ref() {
                        let _ = channel.send(Response::new(payload));
                    }
                }
            }
            if changed {
                last_status = now;
                let _ = app.emit("session", &snapshot);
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

fn snapshot_of(session: &ControllerSession) -> SessionSnapshot {
    let status = session.status();
    let network = &status["network"];
    let state = status["state"].as_str().unwrap_or("idle");
    let connected = session.connected();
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
