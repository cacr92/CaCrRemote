//! MiniRTC session owned by the desktop window.
//!
//! The window starts one peer for its signaling login. Callbacks update a
//! snapshot, emit it to the webview and persist the identity the server
//! assigns on first login.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crossdesk_core::config_center::{ConfigCenter, ProxyMode, ProxySettings, VideoEncodeFormat};
use crossdesk_core::identity_cache::IdentityCache;
use crossdesk_minirtc::{
    ConnectionStatus, NetTrafficStats, Peer, PeerConfig, PeerEvents, PeerProxy, SignalStatus,
    TraversalMode, TurnMode, VideoCodec, VideoFrame,
};
use serde::Serialize;
use tauri::Emitter;

/// Last known session state, shown by the window.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    /// `idle`, `connecting`, `connected`, `failed`, `closed`, `reconnecting`, ...
    pub signal: String,
    /// Identity the server reported for this login.
    pub peer_id: String,
    /// Last remote connection status, empty before the first join.
    pub connection: String,
    pub remote_id: String,
    pub local_endpoint: String,
    pub remote_endpoint: String,
    pub inbound_bitrate: u32,
    pub outbound_bitrate: u32,
    pub rtt_ms: f64,
    pub srtp: bool,
}

impl SessionSnapshot {
    fn idle() -> Self {
        Self {
            signal: "idle".to_string(),
            rtt_ms: -1.0,
            ..Self::default()
        }
    }
}

/// The desktop owns at most one peer; `None` before start and after stop.
#[derive(Default)]
pub struct Session {
    peer: Mutex<Option<Peer>>,
    snapshot: Arc<Mutex<SessionSnapshot>>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            peer: Mutex::new(None),
            snapshot: Arc::new(Mutex::new(SessionSnapshot::idle())),
        }
    }

    pub fn start(
        &self,
        app: &tauri::AppHandle,
        config: &PeerConfig,
        identity: Arc<Mutex<IdentityCache>>,
        cache_directory: PathBuf,
        self_hosted: bool,
    ) -> Result<(), String> {
        let events = Arc::new(SessionEvents {
            app: app.clone(),
            snapshot: self.snapshot.clone(),
            identity,
            cache_directory,
            self_hosted,
        });
        let peer = Peer::new(config, events).map_err(|error| error.to_string())?;
        peer.init().map_err(|error| error.to_string())?;
        *self.peer.lock().map_err(|_| "Session unavailable")? = Some(peer);
        Ok(())
    }

    pub fn stop(&self, app: &tauri::AppHandle) {
        if let Ok(mut peer) = self.peer.lock() {
            *peer = None;
        }
        let snapshot = SessionSnapshot::idle();
        if let Ok(mut current) = self.snapshot.lock() {
            *current = snapshot.clone();
        }
        let _ = app.emit("session", &snapshot);
    }

    pub fn join(&self, transmission_id: &str) -> Result<bool, String> {
        let peer = self.peer.lock().map_err(|_| "Session unavailable")?;
        let peer = peer.as_ref().ok_or("Session is not started")?;
        Ok(peer.join(transmission_id))
    }

    pub fn leave(&self, transmission_id: &str) -> bool {
        self.peer
            .lock()
            .ok()
            .and_then(|peer| peer.as_ref().map(|peer| peer.leave(transmission_id)))
            .unwrap_or(false)
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_else(|_| SessionSnapshot::idle())
    }
}

struct SessionEvents {
    app: tauri::AppHandle,
    snapshot: Arc<Mutex<SessionSnapshot>>,
    identity: Arc<Mutex<IdentityCache>>,
    cache_directory: PathBuf,
    self_hosted: bool,
}

impl SessionEvents {
    fn update(&self, change: impl FnOnce(&mut SessionSnapshot)) {
        let snapshot = {
            let Ok(mut snapshot) = self.snapshot.lock() else {
                return;
            };
            change(&mut snapshot);
            snapshot.clone()
        };
        let _ = self.app.emit("session", &snapshot);
    }
}

fn signal_name(status: SignalStatus) -> &'static str {
    match status {
        SignalStatus::Connecting => "connecting",
        SignalStatus::Connected => "connected",
        SignalStatus::Failed => "failed",
        SignalStatus::Closed => "closed",
        SignalStatus::Reconnecting => "reconnecting",
        SignalStatus::ServerClosed => "server-closed",
        SignalStatus::TlsCertError => "tls-cert-error",
        SignalStatus::ServerRestarting => "server-restarting",
    }
}

fn connection_name(status: ConnectionStatus) -> &'static str {
    match status {
        ConnectionStatus::Connecting => "connecting",
        ConnectionStatus::Connected => "connected",
        ConnectionStatus::Gathering => "gathering",
        ConnectionStatus::Disconnected => "disconnected",
        ConnectionStatus::Failed => "failed",
        ConnectionStatus::Closed => "closed",
        ConnectionStatus::IncorrectPassword => "incorrect-credential",
        ConnectionStatus::NoSuchTransmissionId => "no-such-transmission-id",
        ConnectionStatus::RemoteUnavailable => "remote-unavailable",
        ConnectionStatus::ProxyRelayUnavailable => "proxy-relay-unavailable",
    }
}

impl PeerEvents for SessionEvents {
    fn signal_status(&self, status: SignalStatus, peer_id: &str) {
        let name = signal_name(status);
        let peer_id = peer_id.to_string();
        if status == SignalStatus::Connected && !peer_id.is_empty() {
            let mut identity = match self.identity.lock() {
                Ok(identity) => identity,
                Err(_) => return,
            };
            let current = identity.active_identity(self.self_hosted);
            if current.is_empty() {
                identity.apply_host_identity(&peer_id, self.self_hosted);
                let _ = identity.save(&self.cache_directory);
            }
        }
        self.update(|snapshot| {
            snapshot.signal = name.to_string();
            if !peer_id.is_empty() {
                snapshot.peer_id = peer_id;
            }
        });
    }

    fn connection_status(&self, status: ConnectionStatus, remote_id: &str) {
        let name = connection_name(status);
        self.update(|snapshot| {
            snapshot.connection = name.to_string();
            snapshot.remote_id = remote_id.to_string();
        });
    }

    fn net_status(
        &self,
        _peer_id: &str,
        _mode: TraversalMode,
        stats: &NetTrafficStats,
        remote_id: &str,
    ) {
        self.update(|snapshot| {
            snapshot.inbound_bitrate = stats.total_inbound_bitrate;
            snapshot.outbound_bitrate = stats.total_outbound_bitrate;
            snapshot.rtt_ms = stats.rtt_ms;
            snapshot.srtp = stats.srtp_active;
            snapshot.local_endpoint = stats.local_endpoint.clone();
            snapshot.remote_endpoint = stats.remote_endpoint.clone();
            if !remote_id.is_empty() {
                snapshot.remote_id = remote_id.to_string();
            }
        });
    }

    fn video_frame(&self, _frame: &VideoFrame<'_>, _remote_id: &str, _source_id: &str) {}

    fn audio(&self, _data: &[u8], _remote_id: &str, _source_id: &str) {}

    fn data(&self, _data: &[u8], _remote_id: &str, _source_id: &str) {}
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
    use super::{peer_config, Session, SessionSnapshot};
    use crossdesk_core::config_center::{
        ConfigCenter, LoadMode, ProxyMode, ProxySettings, VideoEncodeFormat,
    };

    fn config(directory: &std::path::Path) -> ConfigCenter {
        ConfigCenter::open(directory.join("config.ini"), LoadMode::RepairFile).0
    }

    #[test]
    fn settings_map_onto_peer_parameters() {
        let directory = std::env::temp_dir().join(format!(
            "crossdesk-session-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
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
    fn an_idle_session_reports_idle() {
        let session = Session::new();
        assert_eq!(session.snapshot().signal, "idle");
        assert!(session.join("123456789").is_err());
        assert_eq!(SessionSnapshot::idle().rtt_ms, -1.0);
    }
}
