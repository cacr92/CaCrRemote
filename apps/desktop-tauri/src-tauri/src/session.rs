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

use crossdesk_controller::controller_session::{
    ConnectionStatus as SessionConnection, ControllerSession, NetStatus, SessionCallbacks,
    SessionOptions, SignalStatus as SessionSignal, Transport, TraversalMode as SessionTraversal,
};
use crossdesk_controller::frame_image::nv12_to_rgba;
use crossdesk_core::config_center::{ConfigCenter, ProxyMode, ProxySettings, VideoEncodeFormat};
use crossdesk_minirtc::{
    ConnectionStatus, NetTrafficStats, Peer, PeerConfig, PeerEvents, PeerProxy, SignalStatus,
    TraversalMode, TurnMode, VideoCodec, VideoFrame,
};
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::{Channel, Response};
use tauri::Emitter;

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
#[derive(Default)]
pub struct Session {
    inner: Arc<Mutex<ControllerSession>>,
    frames: Arc<Mutex<Option<Channel<Response>>>>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ControllerSession::new())),
            frames: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(false)),
            ticket: Arc::new(AtomicU64::new(0)),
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
        let peer_config = controller_peer_config(config, log_directory);
        let mut options = controller_options(config, log_directory);
        let ProxySettings { mode, .. } = config.proxy_settings();
        if *mode == ProxyMode::Off || *mode == ProxyMode::Invalid {
            options.network_proxy.clear();
            options.proxy_username.clear();
            options.proxy_credential.clear();
        }

        let mut session = self.inner.lock().map_err(|_| "Session unavailable")?;
        session.disconnect();
        let callbacks = session.callbacks();
        let bridge = Arc::new(PeerBridge { callbacks });
        let peer = Peer::new(&peer_config, bridge).map_err(|error| error.to_string())?;
        peer.add_audio_stream("control_audio");
        peer.add_data_stream("data", false);
        for stream in [
            "mouse",
            "keyboard",
            "control_data",
            "clipboard",
            "file",
            "file_feedback",
        ] {
            peer.add_data_stream(stream, true);
        }
        peer.init().map_err(|error| error.to_string())?;
        session.connect(
            options,
            device.to_string(),
            credential.to_string(),
            Box::new(PeerTransport {
                peer: Arc::new(Mutex::new(peer)),
            }),
        )?;
        let snapshot = snapshot_of(&session);
        drop(session);

        let ticket = self.ticket.fetch_add(1, Ordering::Relaxed) + 1;
        self.running.store(true, Ordering::Relaxed);
        spawn_ticker(
            app.clone(),
            Arc::clone(&self.inner),
            Arc::clone(&self.frames),
            Arc::clone(&self.running),
            Arc::clone(&self.ticket),
            ticket,
        );
        Ok(snapshot)
    }

    pub fn stop(&self, app: &tauri::AppHandle) {
        self.running.store(false, Ordering::Relaxed);
        self.ticket.fetch_add(1, Ordering::Relaxed);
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

    pub fn subscribe(&self, channel: Channel<Response>) {
        if let Ok(mut frames) = self.frames.lock() {
            *frames = Some(channel);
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

fn spawn_ticker(
    app: tauri::AppHandle,
    inner: Arc<Mutex<ControllerSession>>,
    frames: Arc<Mutex<Option<Channel<Response>>>>,
    running: Arc<AtomicBool>,
    ticket: Arc<AtomicU64>,
    mine: u64,
) {
    thread::spawn(move || {
        let mut last_status = Instant::now() - STATUS_INTERVAL;
        loop {
            if ticket.load(Ordering::Relaxed) != mine || !running.load(Ordering::Relaxed) {
                break;
            }
            let now = Instant::now();
            let (frame, snapshot, changed) = {
                let Ok(mut session) = inner.lock() else {
                    break;
                };
                session.tick(now);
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
                (frame, snapshot, changed)
            };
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

struct PeerBridge {
    callbacks: SessionCallbacks,
}

impl PeerEvents for PeerBridge {
    fn signal_status(&self, status: SignalStatus, peer_id: &str) {
        let status = match status {
            SignalStatus::Connecting => SessionSignal::Connecting,
            SignalStatus::Connected => SessionSignal::Connected,
            SignalStatus::Failed => SessionSignal::Failed,
            SignalStatus::Closed => SessionSignal::Closed,
            SignalStatus::Reconnecting => SessionSignal::Reconnecting,
            SignalStatus::ServerClosed => SessionSignal::ServerClosed,
            SignalStatus::TlsCertError => SessionSignal::TlsCertError,
            SignalStatus::ServerRestarting => SessionSignal::ServerRestarting,
        };
        self.callbacks.signal(status, peer_id);
    }

    fn connection_status(&self, status: ConnectionStatus, _remote_id: &str) {
        let status = match status {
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
        };
        self.callbacks.connection(status);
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
            match mode {
                TraversalMode::Unknown => SessionTraversal::Unknown,
                TraversalMode::P2p => SessionTraversal::Direct,
                TraversalMode::Relay => SessionTraversal::Relay,
            },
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

struct PeerTransport {
    peer: Arc<Mutex<Peer>>,
}

impl Transport for PeerTransport {
    fn join(&self, transmission_id: &str) -> bool {
        self.peer
            .lock()
            .map(|peer| peer.join(transmission_id))
            .unwrap_or(false)
    }

    fn leave(&self, transmission_id: &str) {
        if let Ok(peer) = self.peer.lock() {
            peer.leave(transmission_id);
        }
    }

    fn send(&self, stream: &str, payload: &[u8]) -> bool {
        self.peer
            .lock()
            .map(|peer| peer.send_reliable(stream, payload))
            .unwrap_or(false)
    }

    fn request_video_keyframe(&self, device: &str, stream: &str) {
        if let Ok(peer) = self.peer.lock() {
            peer.request_remote_video_key_frame(device, stream);
        }
    }
}

/// Controller login uses the CLI identity and always negotiates H.264.
pub fn controller_peer_config(config: &ConfigCenter, log_directory: &str) -> PeerConfig {
    let mut peer = peer_config(config, "cli", log_directory);
    peer.hardware_acceleration = false;
    peer.native_video_output = false;
    peer.enable_srtp = true;
    peer.codec = VideoCodec::H264;
    peer.turn_mode = TurnMode::AutoUdpTcp;
    peer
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

/// Desktop settings translated into MiniRTC peer parameters.
pub fn peer_config(config: &ConfigCenter, login_identity: &str, log_directory: &str) -> PeerConfig {
    let host = if config.signal_server_host().is_empty() {
        config.default_server_host().to_string()
    } else {
        config.signal_server_host().to_string()
    };
    let port = if config.signal_server_port() > 0 {
        config.signal_server_port()
    } else {
        config.default_signal_server_port()
    };
    PeerConfig {
        signal_server: host,
        signal_server_port: port,
        user_id: login_identity.to_string(),
        log_path: log_directory.to_string(),
        hardware_acceleration: true,
        native_video_output: false,
        enable_srtp: config.is_srtp_enabled(),
        direct_start_bitrate_bps: config.direct_start_bitrate_bps(),
        relay_start_bitrate_bps: config.relay_start_bitrate_bps(),
        disable_receiver_padding_probing: config.is_receiver_padding_probing_disabled(),
        codec: match config.video_encode_format() {
            VideoEncodeFormat::H264 => VideoCodec::H264,
            VideoEncodeFormat::H265 => VideoCodec::H265,
            VideoEncodeFormat::Av1 => VideoCodec::Av1,
        },
        turn_mode: match config.turn_mode() {
            crossdesk_core::config_center::TurnMode::Disabled => TurnMode::Disabled,
            crossdesk_core::config_center::TurnMode::AutoUdpTcp => TurnMode::AutoUdpTcp,
            crossdesk_core::config_center::TurnMode::ForceUdp => TurnMode::ForceUdp,
            crossdesk_core::config_center::TurnMode::ForceTcp => TurnMode::ForceTcp,
        },
        proxy: peer_proxy(config.proxy_settings()),
    }
}

fn peer_proxy(settings: &ProxySettings) -> Option<PeerProxy> {
    if settings.url.is_empty() {
        return None;
    }
    match settings.mode {
        ProxyMode::Manual | ProxyMode::System | ProxyMode::SignalingOnly => Some(PeerProxy {
            url: settings.url.clone(),
            username: settings.username.clone(),
            credential: settings.credential.clone(),
            signaling_only: settings.mode == ProxyMode::SignalingOnly,
        }),
        ProxyMode::Off | ProxyMode::Invalid => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{controller_options, controller_peer_config, peer_config};
    use crossdesk_core::config_center::{
        ConfigCenter, LoadMode, ProxyMode, ProxySettings, VideoEncodeFormat,
    };

    fn config(directory: &std::path::Path) -> ConfigCenter {
        ConfigCenter::open(directory.join("config.ini"), LoadMode::RepairFile).0
    }

    fn temporary_directory() -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "crossdesk-session-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn settings_map_onto_peer_parameters() {
        let directory = temporary_directory();
        let mut config = config(&directory);
        config.set_video_encode_format(VideoEncodeFormat::Av1);
        config.set_server_port(9500);
        assert!(config.set_proxy_settings(ProxySettings {
            mode: ProxyMode::SignalingOnly,
            url: "http://127.0.0.1:3128".into(),
            username: String::new(),
            credential: String::new(),
        }));

        let peer = peer_config(&config, "test-login-identity", "/tmp/logs");
        assert_eq!(peer.signal_server_port, 9500);
        assert_eq!(peer.user_id, "test-login-identity");
        assert_eq!(peer.codec, crossdesk_minirtc::VideoCodec::Av1);
        assert!(peer.enable_srtp);
        let proxy = peer.proxy.expect("proxy");
        assert!(proxy.signaling_only);
        assert_eq!(proxy.url, "http://127.0.0.1:3128");

        config.set_proxy_settings(ProxySettings::default());
        assert!(peer_config(&config, "", "/tmp/logs").proxy.is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_controller_logs_in_as_cli_with_h264() {
        let directory = temporary_directory();
        let config = config(&directory);
        let peer = controller_peer_config(&config, "/tmp/logs");
        assert_eq!(peer.user_id, "cli");
        assert_eq!(peer.codec, crossdesk_minirtc::VideoCodec::H264);
        assert!(!peer.native_video_output);
        let options = controller_options(&config, "/tmp/logs");
        assert_eq!(options.log_directory, "/tmp/logs");
        assert_eq!(options.fps, 8);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
