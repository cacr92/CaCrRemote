//! One controller session backed by a real MiniRTC peer.
//!
//! `ControllerSession` is transport-agnostic; this crate installs the MiniRTC
//! callbacks and the outgoing stream set that `libs/controller` creates in
//! `Connect`. Both the desktop and the CLI use it, so the two cannot drift.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use cacrremote_controller::controller_session::{
    ConnectionStatus as SessionConnection, ControllerSession, NetStatus, RelayMode, SessionOptions,
    SignalStatus as SessionSignal, Transport, TraversalMode as SessionTraversal,
};
use cacrremote_minirtc::{
    ConnectionStatus, NetTrafficStats, Peer, PeerConfig, PeerEvents, SignalStatus, TraversalMode,
    TurnMode, VideoCodec, VideoFrame,
};

const AUDIO_STREAM: &str = "control_audio";
const MICROPHONE_STREAM: &str = "microphone";
const DATA_STREAM: &str = "data";
const MOUSE_STREAM: &str = "mouse";
const KEYBOARD_STREAM: &str = "keyboard";
const CONTROL_STREAM: &str = "control_data";
const CLIPBOARD_STREAM: &str = "clipboard";
const FILE_STREAM: &str = "file";
const FILE_FEEDBACK_STREAM: &str = "file_feedback";

/// Controller login identity and codec, as the C++ `ControllerSession::Parameters`.
pub fn controller_peer_config(options: &SessionOptions) -> PeerConfig {
    let mut config = PeerConfig {
        signal_server: options.host.clone(),
        signal_server_port: options.port,
        user_id: "cli".to_string(),
        log_path: options.log_directory.clone(),
        hardware_acceleration: options.hardware_acceleration,
        native_video_output: false,
        enable_srtp: true,
        turn_mode: match options.relay_mode {
            RelayMode::AutoUdpTcp => TurnMode::AutoUdpTcp,
            RelayMode::Disabled => TurnMode::Disabled,
            RelayMode::ForceUdp => TurnMode::ForceUdp,
            RelayMode::ForceTcp => TurnMode::ForceTcp,
            RelayMode::ForceUdpTcp => TurnMode::ForceUdpTcp,
        },
        codec: VideoCodec::H264,
        ..PeerConfig::default()
    };
    config.proxy = if options.network_proxy.is_empty() {
        None
    } else {
        Some(cacrremote_minirtc::PeerProxy {
            url: options.network_proxy.clone(),
            username: options.proxy_username.clone(),
            credential: options.proxy_credential.clone(),
            signaling_only: false,
        })
    };
    config
}

/// Creates the peer, registers the controller streams and joins `device`.
pub fn connect(
    session: &mut ControllerSession,
    options: SessionOptions,
    device: &str,
    credential: &str,
    peer_config: &PeerConfig,
) -> Result<(), String> {
    session.disconnect();
    let callbacks = session.callbacks();
    let peer = Peer::new(
        peer_config,
        Arc::new(PeerBridge {
            callbacks: callbacks.clone(),
        }),
    )
    .map_err(|error| error.to_string())?;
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
    peer.init().map_err(|error| error.to_string())?;
    session.connect(
        options,
        device.to_string(),
        credential.to_string(),
        Box::new(PeerTransport {
            peer: Arc::new(Mutex::new(peer)),
        }),
    )
}

struct PeerBridge {
    callbacks: cacrremote_controller::controller_session::SessionCallbacks,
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

    fn signal_message(&self, message: &[u8]) {
        self.callbacks.signal_message(message);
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

    fn signal(&self, message: &[u8]) -> bool {
        self.peer
            .lock()
            .map(|peer| peer.send_signal_message(message))
            .unwrap_or(false)
    }

    fn request_video_keyframe(&self, device: &str, stream: &str) {
        if let Ok(peer) = self.peer.lock() {
            peer.request_remote_video_key_frame(device, stream);
        }
    }

    fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        self.peer
            .lock()
            .map(|peer| peer.send_audio(stream, pcm))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::{controller_peer_config, PeerBridge};
    use cacrremote_controller::controller_session::{
        ControllerSession, RelayMode, SessionOptions, Transport,
    };
    use cacrremote_minirtc::{ConnectionStatus, PeerEvents, SignalStatus, TurnMode, VideoCodec};
    use std::time::Instant;

    /// Accepts every transport call so the session reaches the registering state.
    struct NullTransport;

    impl Transport for NullTransport {
        fn join(&self, _transmission_id: &str) -> bool {
            true
        }
        fn leave(&self, _transmission_id: &str) {}
        fn send(&self, _stream: &str, _payload: &[u8]) -> bool {
            true
        }
        fn request_video_keyframe(&self, _device: &str, _stream: &str) {}
        fn signal(&self, _message: &[u8]) -> bool {
            true
        }
    }

    #[test]
    fn the_controller_logs_in_as_cli_with_h264() {
        let options = SessionOptions {
            host: "signal.example".into(),
            port: 9500,
            log_directory: "/tmp/logs".into(),
            ..SessionOptions::default()
        };
        let peer = controller_peer_config(&options);
        assert_eq!(peer.signal_server, "signal.example");
        assert_eq!(peer.signal_server_port, 9500);
        assert_eq!(peer.user_id, "cli");
        assert_eq!(peer.codec, VideoCodec::H264);
        assert_eq!(peer.turn_mode, TurnMode::AutoUdpTcp);
        assert!(peer.enable_srtp);
        assert!(!peer.native_video_output);
        assert!(peer.proxy.is_none());
    }

    #[test]
    fn the_saved_proxy_reaches_the_peer() {
        let options = SessionOptions {
            network_proxy: "socks5://127.0.0.1:1080".into(),
            proxy_username: "user".into(),
            proxy_credential: "secret".into(),
            ..SessionOptions::default()
        };
        let proxy = controller_peer_config(&options).proxy.expect("proxy");
        assert_eq!(proxy.url, "socks5://127.0.0.1:1080");
        assert_eq!(proxy.username, "user");
        assert_eq!(proxy.credential, "secret");
        // The peer proxies media too, not only signaling.
        assert!(!proxy.signaling_only);
    }

    #[test]
    fn the_saved_relay_mode_reaches_the_peer() {
        let modes = [
            (RelayMode::AutoUdpTcp, TurnMode::AutoUdpTcp),
            (RelayMode::Disabled, TurnMode::Disabled),
            (RelayMode::ForceUdp, TurnMode::ForceUdp),
            (RelayMode::ForceTcp, TurnMode::ForceTcp),
            (RelayMode::ForceUdpTcp, TurnMode::ForceUdpTcp),
        ];
        for (relay_mode, turn_mode) in modes {
            let options = SessionOptions {
                relay_mode,
                ..SessionOptions::default()
            };
            assert_eq!(controller_peer_config(&options).turn_mode, turn_mode);
        }
    }

    /// A registering session plus the bridge MiniRTC callbacks would reach.
    fn bridge() -> (ControllerSession, PeerBridge) {
        let mut session = ControllerSession::new();
        let callbacks = session.callbacks();
        session
            .connect(
                SessionOptions {
                    log_directory: "/tmp".into(),
                    ..SessionOptions::default()
                },
                "123456789".into(),
                "secret".into(),
                Box::new(NullTransport),
            )
            .expect("connect");
        (session, PeerBridge { callbacks })
    }

    #[test]
    fn every_connection_status_reaches_the_session_as_its_own_reason() {
        let cases = [
            (ConnectionStatus::IncorrectPassword, "incorrect_credential"),
            (ConnectionStatus::NoSuchTransmissionId, "device_not_found"),
            (
                ConnectionStatus::RemoteUnavailable,
                "device_offline_or_unavailable",
            ),
            (
                ConnectionStatus::ProxyRelayUnavailable,
                "proxy_relay_unavailable",
            ),
            (ConnectionStatus::Disconnected, "remote_disconnected"),
            (ConnectionStatus::Closed, "remote_disconnected"),
        ];
        for (peer_status, error) in cases {
            let (mut session, events) = bridge();
            events.connection_status(peer_status, "");
            session.tick(Instant::now());
            let status = session.status();
            assert_eq!(status["state"], "failed", "{peer_status:?}");
            assert_eq!(status["error"], error, "{peer_status:?}");
        }
    }

    #[test]
    fn signaling_failures_reach_the_session_as_their_own_reason() {
        let cases = [
            (SignalStatus::TlsCertError, "tls_certificate_error"),
            (SignalStatus::Failed, "signaling_login_failed"),
            (SignalStatus::Closed, "signaling_disconnected"),
            (SignalStatus::ServerClosed, "signaling_disconnected"),
        ];
        for (signal_status, error) in cases {
            let (mut session, events) = bridge();
            events.signal_status(signal_status, "");
            session.tick(Instant::now());
            let status = session.status();
            assert_eq!(status["state"], "failed", "{signal_status:?}");
            assert_eq!(status["error"], error, "{signal_status:?}");
        }
    }

    #[test]
    fn a_reconnecting_signaling_transport_does_not_fail_registration() {
        // The signaling link may drop before the join is sent; the pending
        // event is dropped instead of turning into a failed session.
        for status in [SignalStatus::Reconnecting, SignalStatus::ServerRestarting] {
            let (mut session, events) = bridge();
            events.signal_status(status, "");
            session.tick(Instant::now());
            assert_eq!(session.status()["state"], "registering", "{status:?}");
        }
    }

    #[test]
    fn the_cli_identity_is_validated_before_joining() {
        let (mut session, events) = bridge();
        events.signal_status(SignalStatus::Connected, "cli-123456789");
        session.tick(Instant::now());
        // A valid CLI identity moves the session on to the join.
        assert_eq!(session.status()["state"], "connecting");

        let (mut session, events) = bridge();
        events.signal_status(SignalStatus::Connected, "cli-1234");
        session.tick(Instant::now());
        assert_eq!(session.status()["state"], "failed");
        assert_eq!(session.status()["error"], "cli_identity_not_supported");
    }
}
