//! Owned MiniRTC peer: `MiniRtcParams` setup, callback trampolines and
//! lifecycle calls.
//!
//! The native API borrows the params array and `user_id` until `MiniRtcInit`
//! returns, and `user_data` until `MiniRtcDestroyPeer` completes. Both are kept
//! in one boxed context owned by [`Peer`], so their addresses stay fixed.
//!
//! Callbacks run on MiniRTC worker threads and may overlap; each one catches
//! panics so a handler cannot unwind into C++. Do not drop a [`Peer`] from
//! inside its own callback: the API forbids destroying a peer synchronously
//! from a callback.

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};

use cacrremote_minirtc_sys::{
    MiniRtcAddAudioStream, MiniRtcAddDataStream, MiniRtcAddVideoStream, MiniRtcAudioFrame,
    MiniRtcCloseDirectSession, MiniRtcConnectionStatus, MiniRtcCreatePeerWithNetworkProxy,
    MiniRtcCreatePeerWithSignalingProxy, MiniRtcCreatePeerWithVideoCodec,
    MiniRtcDesktopEncodingMode_EncoderDefault, MiniRtcDesktopEncodingMode_LowLoad,
    MiniRtcDestroyPeer, MiniRtcDirectError, MiniRtcDirectOptions, MiniRtcDisconnectPeerConnection,
    MiniRtcInit, MiniRtcInitDirectPeer, MiniRtcJoinConnection, MiniRtcLeaveConnection,
    MiniRtcNetTrafficStats, MiniRtcNetworkProxy, MiniRtcParams, MiniRtcPeerPtr,
    MiniRtcReceiveDirectSignal, MiniRtcRequestRemoteVideoKeyFrame, MiniRtcSendAudioFrame,
    MiniRtcSendDataFrame, MiniRtcSendReliableDataFrame, MiniRtcSendReliableDataFrameToPeer,
    MiniRtcSendSignalMessage, MiniRtcSendVideoFrame, MiniRtcSetAnnouncementCacheDirectory,
    MiniRtcSetAudioSendPaused,
    MiniRtcSetDiagnosticDirectory, MiniRtcSignalExchangeStage, MiniRtcSignalStatus,
    MiniRtcStartDirectSession, MiniRtcTraversalMode, MiniRtcVideoContentType_ScreenContent,
    MiniRtcVideoDegradationPreference_MaintainResolution, MiniRtcVideoFrame,
    MiniRtcVideoQuality_MiniRtcVideoQualityHigh,
};

/// One 10 ms frame of 48 kHz mono signed 16-bit PCM.
pub const AUDIO_FRAME_BYTES: usize = 960;

/// Error reported by an authenticated IP direct session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectError {
    InvalidSignal,
    SignalSendFailed,
    DtlsHandshakeFailed,
    RequiredCryptoUnsupported,
    SrtpInstallFailed,
    NetworkPolicyFailed,
    FingerprintMissing,
    FingerprintMismatch,
    SrtpKeyExportFailed,
}

impl DirectError {
    fn from_raw(raw: MiniRtcDirectError) -> Option<Self> {
        use cacrremote_minirtc_sys::*;
        Some(match raw {
            MiniRtcDirectError_MiniRtcDirectInvalidSignal => Self::InvalidSignal,
            MiniRtcDirectError_MiniRtcDirectSignalSendFailed => Self::SignalSendFailed,
            MiniRtcDirectError_MiniRtcDirectDtlsHandshakeFailed => Self::DtlsHandshakeFailed,
            MiniRtcDirectError_MiniRtcDirectRequiredCryptoUnsupported => {
                Self::RequiredCryptoUnsupported
            }
            MiniRtcDirectError_MiniRtcDirectSrtpInstallFailed => Self::SrtpInstallFailed,
            MiniRtcDirectError_MiniRtcDirectNetworkPolicyFailed => Self::NetworkPolicyFailed,
            MiniRtcDirectError_MiniRtcDirectFingerprintMissing => Self::FingerprintMissing,
            MiniRtcDirectError_MiniRtcDirectFingerprintMismatch => Self::FingerprintMismatch,
            MiniRtcDirectError_MiniRtcDirectSrtpKeyExportFailed => Self::SrtpKeyExportFailed,
            _ => return None,
        })
    }
}

/// Direct-session callbacks. `send_signal` runs on MiniRTC worker threads and
/// must copy or enqueue the borrowed JSON before returning; `false` reports a
/// signaling send failure to MiniRTC. Connection status keeps arriving through
/// [`PeerEvents::connection_status`].
pub trait DirectEvents: Send + Sync + 'static {
    fn send_signal(&self, _message: &[u8]) -> bool {
        false
    }
    fn error(&self, _error: DirectError) {}
}

/// Configuration for one authenticated direct session. The strings are copied
/// by MiniRTC during [`Peer::init_direct`]; the events are kept until
/// `close_direct_session`/peer destruction returns.
#[derive(Clone)]
pub struct DirectOptions {
    pub local_id: String,
    pub remote_id: String,
    pub session_id: String,
    pub local_address: String,
    pub remote_address: String,
    pub offerer: bool,
    pub events: Arc<dyn DirectEvents>,
}

/// Signaling/login event.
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

impl SignalStatus {
    fn from_raw(raw: MiniRtcSignalStatus) -> Option<Self> {
        use cacrremote_minirtc_sys::*;
        Some(match raw {
            MiniRtcSignalStatus_MiniRtcSignalConnecting => Self::Connecting,
            MiniRtcSignalStatus_MiniRtcSignalConnected => Self::Connected,
            MiniRtcSignalStatus_MiniRtcSignalFailed => Self::Failed,
            MiniRtcSignalStatus_MiniRtcSignalClosed => Self::Closed,
            MiniRtcSignalStatus_MiniRtcSignalReconnecting => Self::Reconnecting,
            MiniRtcSignalStatus_MiniRtcSignalServerClosed => Self::ServerClosed,
            MiniRtcSignalStatus_MiniRtcSignalTlsCertError => Self::TlsCertError,
            MiniRtcSignalStatus_MiniRtcSignalServerRestarting => Self::ServerRestarting,
            _ => return None,
        })
    }
}

/// Remote session state, independent of the signaling connection.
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

impl ConnectionStatus {
    fn from_raw(raw: MiniRtcConnectionStatus) -> Option<Self> {
        use cacrremote_minirtc_sys::*;
        Some(match raw {
            MiniRtcConnectionStatus_MiniRtcConnectionConnecting => Self::Connecting,
            MiniRtcConnectionStatus_MiniRtcConnectionConnected => Self::Connected,
            MiniRtcConnectionStatus_MiniRtcConnectionGathering => Self::Gathering,
            MiniRtcConnectionStatus_MiniRtcConnectionDisconnected => Self::Disconnected,
            MiniRtcConnectionStatus_MiniRtcConnectionFailed => Self::Failed,
            MiniRtcConnectionStatus_MiniRtcConnectionClosed => Self::Closed,
            MiniRtcConnectionStatus_MiniRtcConnectionIncorrectPassword => Self::IncorrectPassword,
            MiniRtcConnectionStatus_MiniRtcConnectionNoSuchTransmissionId => {
                Self::NoSuchTransmissionId
            }
            MiniRtcConnectionStatus_MiniRtcConnectionRemoteUnavailable => Self::RemoteUnavailable,
            MiniRtcConnectionStatus_MiniRtcConnectionProxyRelayUnavailable => {
                Self::ProxyRelayUnavailable
            }
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalMode {
    P2p,
    Relay,
    Unknown,
}

impl TraversalMode {
    fn from_raw(raw: MiniRtcTraversalMode) -> Self {
        use cacrremote_minirtc_sys::*;
        match raw {
            MiniRtcTraversalMode_MiniRtcTraversalP2P => Self::P2p,
            MiniRtcTraversalMode_MiniRtcTraversalRelay => Self::Relay,
            _ => Self::Unknown,
        }
    }
}

/// Owned copy of the borrowed statistics reported for one connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetTrafficStats {
    pub video_inbound_bitrate: u32,
    pub video_inbound_loss_rate: f32,
    pub audio_inbound_bitrate: u32,
    pub audio_inbound_loss_rate: f32,
    pub total_inbound_bitrate: u32,
    pub total_outbound_bitrate: u32,
    pub video_outbound_bitrate: u32,
    pub audio_outbound_bitrate: u32,
    pub srtp_active: bool,
    pub rtt_ms: f64,
    pub video_encoder: String,
    pub video_decoder: String,
    pub local_endpoint: String,
    pub remote_endpoint: String,
    pub hevc_timeout_stream: String,
    pub relay_protocol: String,
}

/// Borrowed decoded CPU frame; NV12 packed, valid for the callback only.
pub struct VideoFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub captured_timestamp: u64,
    pub received_timestamp: u64,
    pub decoded_timestamp: u64,
    /// A platform descriptor was supplied instead of packed pixels.
    pub has_native_frame: bool,
}

/// Stage of the application signaling adapter exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExchangeStage {
    PrepareLogin,
    IncomingMessage,
}

/// Application callbacks. Every method is optional; the default drops the
/// event. Implementations must be `Send + Sync` because MiniRTC may call them
/// from several worker threads at once.
pub trait PeerEvents: Send + Sync + 'static {
    fn signal_status(&self, _status: SignalStatus, _peer_id: &str) {}
    fn signal_message(&self, _message: &[u8]) {}
    fn connection_status(&self, _status: ConnectionStatus, _remote_id: &str) {}
    fn net_status(
        &self,
        _peer_id: &str,
        _mode: TraversalMode,
        _stats: &NetTrafficStats,
        _remote_id: &str,
    ) {
    }
    fn video_frame(&self, _frame: &VideoFrame<'_>, _remote_id: &str, _source_id: &str) {}
    fn audio(&self, _data: &[u8], _remote_id: &str, _source_id: &str) {}
    fn data(&self, _data: &[u8], _remote_id: &str, _source_id: &str) {}
    /// Borrowed Annex B access unit before decoding; true asks MiniRTC for a
    /// keyframe (callers must rate-limit requests).
    fn encoded_video(&self, _data: &[u8], _source_id: &str) -> bool {
        false
    }
    /// Return the JSON reply for this exchange; `None` keeps MiniRTC's default
    /// handling.
    fn signal_exchange(&self, _stage: ExchangeStage, _message: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

/// ICE candidate policy; relay modes still need server-issued TURN access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TurnMode {
    #[default]
    Disabled,
    AutoUdpTcp,
    ForceUdp,
    ForceTcp,
    ForceUdpTcp,
}

impl TurnMode {
    fn raw(self) -> cacrremote_minirtc_sys::MiniRtcTurnMode {
        use cacrremote_minirtc_sys::*;
        match self {
            Self::Disabled => MiniRtcTurnMode_MiniRtcTurnDisabled,
            Self::AutoUdpTcp => MiniRtcTurnMode_MiniRtcTurnAutoUdpTcp,
            Self::ForceUdp => MiniRtcTurnMode_MiniRtcTurnForceUdp,
            Self::ForceTcp => MiniRtcTurnMode_MiniRtcTurnForceTcp,
            Self::ForceUdpTcp => MiniRtcTurnMode_MiniRtcTurnForceUdpTcp,
        }
    }
}

/// Preferred native video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    H264,
    Av1,
    H265,
    H264Only,
}

impl VideoCodec {
    fn raw(self) -> cacrremote_minirtc_sys::MiniRtcVideoCodec {
        use cacrremote_minirtc_sys::*;
        match self {
            Self::H264 => MiniRtcVideoCodec_H264,
            Self::Av1 => MiniRtcVideoCodec_AV1,
            Self::H265 => MiniRtcVideoCodec_H265,
            Self::H264Only => MiniRtcVideoCodec_H264Only,
        }
    }
}

/// Proxy applied to every signaling retry and to media when `signaling_only`
/// is false. The URL must already be normalized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerProxy {
    pub url: String,
    pub username: String,
    pub credential: String,
    pub signaling_only: bool,
}

/// Connection settings for [`Peer::new`]. Defaults match the desktop host:
/// screen content, high quality, 60 fps, maintain resolution, low-load encoding.
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// Signaling host with optional path, or a wss/https URL.
    pub signal_server: String,
    /// WSS port; ignored when the URL carries one.
    pub signal_server_port: i32,
    /// Local login identity; may be `id@secret`.
    pub user_id: String,
    pub log_path: String,
    pub hardware_acceleration: bool,
    /// Return platform descriptors instead of packed CPU pixels. Keep false
    /// unless the decoder also exposes `native_frame`.
    pub native_video_output: bool,
    pub enable_srtp: bool,
    pub direct_start_bitrate_bps: i32,
    pub relay_start_bitrate_bps: i32,
    pub disable_receiver_padding_probing: bool,
    pub codec: VideoCodec,
    /// Prefer the encoder's low-load settings (the desktop default). Turning
    /// this off uses the encoder defaults for new desktop peers.
    pub low_load_encoding: bool,
    pub turn_mode: TurnMode,
    /// `None` connects directly; an invalid proxy fails creation.
    pub proxy: Option<PeerProxy>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            signal_server: String::new(),
            signal_server_port: 0,
            user_id: String::new(),
            log_path: String::new(),
            hardware_acceleration: true,
            native_video_output: false,
            enable_srtp: false,
            direct_start_bitrate_bps: 0,
            relay_start_bitrate_bps: 0,
            disable_receiver_padding_probing: false,
            codec: VideoCodec::H264,
            low_load_encoding: true,
            turn_mode: TurnMode::Disabled,
            proxy: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerError {
    /// A field does not fit its fixed-size C buffer or holds an interior NUL.
    InvalidConfig,
    /// `MiniRtcCreatePeer` returned null.
    CreateFailed,
    /// `MiniRtcInit` returned nonzero.
    InitFailed,
}

impl std::fmt::Display for PeerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidConfig => "invalid MiniRTC configuration",
            Self::CreateFailed => "MiniRTC peer creation failed",
            Self::InitFailed => "MiniRTC initialization failed",
        })
    }
}

impl std::error::Error for PeerError {}

/// Shared by the trampolines; kept in the peer context so `user_data` stays
/// valid for the peer's whole life.
struct Callbacks {
    events: Arc<dyn PeerEvents>,
}

struct DirectContext {
    events: Arc<dyn DirectEvents>,
}

struct PeerContext {
    params: MiniRtcParams,
    _user_id: CString,
    callbacks: Callbacks,
    /// Stable heap address for the direct callback context; released only
    /// after `MiniRtcCloseDirectSession` returns.
    direct: Mutex<Option<Box<DirectContext>>>,
}

/// An owned native peer. Calls are brief FFI calls; wrap it in a `Mutex` when
/// sharing it between threads.
pub struct Peer {
    handle: *mut MiniRtcPeerPtr,
    _context: Box<PeerContext>,
}

// SAFETY: the handle is only used through `&self` FFI calls, and the boxed
// context owns every pointer MiniRTC borrows. Sharing still needs external
// synchronization because the native API is not reentrant per peer.
unsafe impl Send for Peer {}

impl Peer {
    pub fn new(config: &PeerConfig, events: Arc<dyn PeerEvents>) -> Result<Self, PeerError> {
        let user_id =
            CString::new(config.user_id.as_str()).map_err(|_| PeerError::InvalidConfig)?;
        let mut params: MiniRtcParams = unsafe { std::mem::zeroed() };
        copy_string(&mut params.signal_server_ip, &config.signal_server)?;
        copy_string(&mut params.log_path, &config.log_path)?;
        params.signal_server_port = config.signal_server_port;
        params.hardware_acceleration = config.hardware_acceleration;
        params.native_video_output = config.native_video_output;
        params.enable_srtp = config.enable_srtp;
        params.turn_mode = config.turn_mode.raw();
        params.av1_encoding = config.codec == VideoCodec::Av1;
        params.direct_start_bitrate_bps = config.direct_start_bitrate_bps;
        params.relay_start_bitrate_bps = config.relay_start_bitrate_bps;
        params.disable_receiver_padding_probing = config.disable_receiver_padding_probing;
        params.video_content_type = MiniRtcVideoContentType_ScreenContent;
        params.video_quality = MiniRtcVideoQuality_MiniRtcVideoQualityHigh;
        params.video_frame_rate = 60;
        params.video_degradation_preference = MiniRtcVideoDegradationPreference_MaintainResolution;
        params.desktop_encoding_mode = if config.low_load_encoding {
            MiniRtcDesktopEncodingMode_LowLoad
        } else {
            MiniRtcDesktopEncodingMode_EncoderDefault
        };
        params.on_receive_audio_buffer = Some(on_receive_audio);
        params.on_receive_data_buffer = Some(on_receive_data);
        params.on_receive_video_frame = Some(on_receive_video_frame);
        params.on_receive_encoded_video = Some(on_receive_encoded_video);
        params.on_signal_status = Some(on_signal_status);
        params.on_signal_message = Some(on_signal_message);
        params.on_signal_exchange = Some(on_signal_exchange);
        params.on_connection_status = Some(on_connection_status);
        params.on_net_status_report = Some(on_net_status);

        let mut context = Box::new(PeerContext {
            params,
            _user_id: user_id,
            callbacks: Callbacks { events },
            direct: Mutex::new(None),
        });
        context.params.user_id = context._user_id.as_ptr();
        context.params.user_data = (&context.callbacks as *const Callbacks).cast_mut().cast();

        let handle = unsafe { create_peer(&context, config) };
        if handle.is_null() {
            return Err(PeerError::CreateFailed);
        }
        Ok(Self {
            handle,
            _context: context,
        })
    }

    pub fn init(&self) -> Result<(), PeerError> {
        (unsafe { MiniRtcInit(self.handle) } == 0)
            .then_some(())
            .ok_or(PeerError::InitFailed)
    }

    /// Initialize an authenticated direct session. The caller authenticates
    /// its signaling channel first; MiniRTC then produces native offer/answer
    /// and candidate JSON through [`DirectEvents::send_signal`].
    pub fn init_direct(&self, options: &DirectOptions) -> bool {
        let (Ok(local_id), Ok(remote_id), Ok(session_id), Ok(local_address), Ok(remote_address)) = (
            CString::new(options.local_id.as_str()),
            CString::new(options.remote_id.as_str()),
            CString::new(options.session_id.as_str()),
            CString::new(options.local_address.as_str()),
            CString::new(options.remote_address.as_str()),
        ) else {
            return false;
        };
        let mut slot = lock(&self._context.direct);
        if slot.is_some() {
            return false;
        }
        let mut context = Box::new(DirectContext {
            events: options.events.clone(),
        });
        let context_ptr = (&mut *context as *mut DirectContext).cast::<c_void>();
        *slot = Some(context);
        // The box lives in the peer context, so the pointer stays valid until
        // close/destroy even without the lock.
        drop(slot);
        let raw = MiniRtcDirectOptions {
            struct_size: std::mem::size_of::<MiniRtcDirectOptions>() as u32,
            version: 1,
            local_id: local_id.as_ptr(),
            remote_id: remote_id.as_ptr(),
            session_id: session_id.as_ptr(),
            local_address: local_address.as_ptr(),
            remote_address: remote_address.as_ptr(),
            offerer: options.offerer,
            send_signal: Some(on_direct_signal),
            on_error: Some(on_direct_error),
            context: context_ptr,
        };
        // SAFETY: the handle comes from MiniRtcCreatePeer; the borrowed
        // strings and `raw` live for the call.
        unsafe { MiniRtcInitDirectPeer(self.handle, &raw) == 0 }
    }

    /// Begin direct offer/answer negotiation; `offerer` must match the value
    /// passed to [`Peer::init_direct`].
    pub fn start_direct_session(&self, offerer: bool) -> bool {
        // SAFETY: the handle came from MiniRtcCreatePeer and is not destroyed.
        unsafe { MiniRtcStartDirectSession(self.handle, offerer) == 0 }
    }

    /// Deliver one JSON payload from the authenticated direct signaling
    /// channel.
    pub fn receive_direct_signal(&self, message: &[u8]) -> bool {
        !message.is_empty()
            && unsafe {
                // SAFETY: the slice is readable for `message.len()` bytes.
                MiniRtcReceiveDirectSignal(self.handle, message.as_ptr().cast(), message.len()) == 0
            }
    }

    /// Close the direct session. Callbacks may run until this returns; the
    /// callback context is released afterwards.
    pub fn close_direct_session(&self) -> bool {
        // SAFETY: the handle came from MiniRtcCreatePeer and is not destroyed.
        let closed = unsafe { MiniRtcCloseDirectSession(self.handle) == 0 };
        let context = lock(&self._context.direct).take();
        drop(context);
        closed
    }

    /// Join a remote transmission; the callback reports acceptance or failure.
    pub fn join(&self, transmission_id: &str) -> bool {
        let Ok(id) = CString::new(transmission_id) else {
            return false;
        };
        unsafe { MiniRtcJoinConnection(self.handle, id.as_ptr()) == 0 }
    }

    pub fn leave(&self, transmission_id: &str) -> bool {
        let Ok(id) = CString::new(transmission_id) else {
            return false;
        };
        unsafe { MiniRtcLeaveConnection(self.handle, id.as_ptr()) == 0 }
    }

    pub fn set_diagnostic_directory(&self, directory: &str) -> bool {
        let Ok(path) = CString::new(directory) else {
            return false;
        };
        unsafe { MiniRtcSetDiagnosticDirectory(self.handle, path.as_ptr()) == 0 }
    }

    /// Register an outgoing audio stream before `init`.
    pub fn add_audio_stream(&self, stream: &str) -> bool {
        let Ok(stream) = CString::new(stream) else {
            return false;
        };
        unsafe { MiniRtcAddAudioStream(self.handle, stream.as_ptr()) == 0 }
    }

    /// Register an outgoing video stream before `init`.
    pub fn add_video_stream(&self, stream: &str) -> bool {
        let Ok(stream) = CString::new(stream) else {
            return false;
        };
        unsafe { MiniRtcAddVideoStream(self.handle, stream.as_ptr()) == 0 }
    }

    /// Register a data stream before `init`; `reliable` is fixed on first use.
    pub fn add_data_stream(&self, stream: &str, reliable: bool) -> bool {
        let Ok(stream) = CString::new(stream) else {
            return false;
        };
        unsafe { MiniRtcAddDataStream(self.handle, stream.as_ptr(), reliable) == 0 }
    }

    /// Send bytes on a stream registered with `reliable = true`.
    pub fn send_reliable(&self, stream: &str, data: &[u8]) -> bool {
        let (Ok(stream), false) = (CString::new(stream), data.is_empty()) else {
            return false;
        };
        unsafe {
            MiniRtcSendReliableDataFrame(
                self.handle,
                data.as_ptr().cast(),
                data.len(),
                stream.as_ptr(),
            ) == 0
        }
    }

    /// Ask the signaling service to close one controller's connection. The
    /// transmission id is this peer's own user id.
    pub fn disconnect_peer(&self, transmission_id: &str, remote_id: &str) -> bool {
        let (Ok(transmission_id), Ok(remote_id), false) = (
            CString::new(transmission_id),
            CString::new(remote_id),
            transmission_id.is_empty() || remote_id.is_empty(),
        ) else {
            return false;
        };
        unsafe {
            MiniRtcDisconnectPeerConnection(
                self.handle,
                transmission_id.as_ptr(),
                remote_id.as_ptr(),
            ) == 0
        }
    }

    /// Send bytes on a stream registered with `reliable = true` to one peer.
    pub fn send_reliable_to(&self, remote_id: &str, stream: &str, data: &[u8]) -> bool {
        let (Ok(remote_id), Ok(stream), false) = (
            CString::new(remote_id),
            CString::new(stream),
            data.is_empty() || remote_id.is_empty(),
        ) else {
            return false;
        };
        unsafe {
            MiniRtcSendReliableDataFrameToPeer(
                self.handle,
                data.as_ptr().cast(),
                data.len(),
                stream.as_ptr(),
                remote_id.as_ptr(),
                remote_id.to_bytes().len(),
            ) == 0
        }
    }

    /// Send bytes on a stream registered with `reliable = false`.
    pub fn send_unreliable(&self, stream: &str, data: &[u8]) -> bool {
        let (Ok(stream), false) = (CString::new(stream), data.is_empty()) else {
            return false;
        };
        unsafe {
            MiniRtcSendDataFrame(
                self.handle,
                data.as_ptr().cast(),
                data.len(),
                stream.as_ptr(),
            ) == 0
        }
    }

    /// Send one packed NV12 frame; even dimensions and at least
    /// `width * height * 3 / 2` bytes are required.
    pub fn send_video(&self, stream: &str, data: &[u8], width: u32, height: u32) -> bool {
        let (Ok(stream), true) = (CString::new(stream), valid_nv12(data, width, height)) else {
            return false;
        };
        let mut frame: MiniRtcVideoFrame = unsafe { std::mem::zeroed() };
        frame.data = data.as_ptr().cast();
        frame.size = data.len();
        frame.width = width;
        frame.height = height;
        unsafe { MiniRtcSendVideoFrame(self.handle, &frame, stream.as_ptr()) == 0 }
    }

    /// Send one 10 ms PCM frame (`AUDIO_FRAME_BYTES`); other sizes are rejected
    /// before the call because the C++ wrapper only checks for non-empty input.
    pub fn send_audio(&self, stream: &str, pcm: &[u8]) -> bool {
        let (Ok(stream), true) = (CString::new(stream), pcm.len() == AUDIO_FRAME_BYTES) else {
            return false;
        };
        let frame = MiniRtcAudioFrame {
            data: pcm.as_ptr().cast(),
            size: pcm.len(),
            captured_timestamp: 0,
        };
        unsafe { MiniRtcSendAudioFrame(self.handle, &frame, stream.as_ptr()) == 0 }
    }

    /// Pauses or resumes outgoing audio for one controller; capture, video and
    /// data keep running. Packets already handed to the network are not recalled.
    pub fn set_audio_send_paused(&self, remote_id: &str, paused: bool) -> bool {
        let Ok(remote_id) = CString::new(remote_id) else {
            return false;
        };
        unsafe {
            MiniRtcSetAudioSendPaused(
                self.handle,
                remote_id.as_ptr(),
                remote_id.to_bytes().len(),
                paused,
            ) == 0
        }
    }

    /// Ask one remote sender for a keyframe on a negotiated display stream.
    pub fn request_remote_video_key_frame(&self, remote_id: &str, stream: &str) -> bool {
        let (Ok(remote_id), Ok(stream)) = (CString::new(remote_id), CString::new(stream)) else {
            return false;
        };
        unsafe {
            MiniRtcRequestRemoteVideoKeyFrame(
                self.handle,
                remote_id.as_ptr(),
                remote_id.to_bytes().len(),
                stream.as_ptr(),
            ) == 0
        }
    }

    pub fn set_announcement_cache_directory(&self, directory: &str) -> bool {
        let Ok(path) = CString::new(directory) else {
            return false;
        };
        unsafe { MiniRtcSetAnnouncementCacheDirectory(self.handle, path.as_ptr()) == 0 }
    }

    /// Sends one application signaling message (callbacks reply through
    /// [`PeerEvents::signal_message`]); false when the socket is unavailable.
    pub fn send_signal_message(&self, message: &[u8]) -> bool {
        !message.is_empty()
            && unsafe {
                MiniRtcSendSignalMessage(self.handle, message.as_ptr().cast(), message.len()) == 0
            }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // The context outlives the handle: destroy first, then release it.
        unsafe { MiniRtcDestroyPeer(&mut self.handle) };
    }
}

/// The proxy strings are copied during creation, so they only need to outlive
/// this call; `params`, `user_id` and the callback context must outlive the peer.
unsafe fn create_peer(context: &PeerContext, config: &PeerConfig) -> *mut MiniRtcPeerPtr {
    let params = &context.params;
    // A null directory selects `params.log_path`, filled from the config.
    let log_path: *const c_char = std::ptr::null();
    let codec = config.codec.raw();
    match &config.proxy {
        None => unsafe { MiniRtcCreatePeerWithVideoCodec(params, log_path, codec) },
        Some(proxy) if proxy.signaling_only => {
            let Ok(url) = CString::new(proxy.url.as_str()) else {
                return std::ptr::null_mut();
            };
            unsafe { MiniRtcCreatePeerWithSignalingProxy(params, log_path, codec, url.as_ptr()) }
        }
        Some(proxy) => {
            let (Ok(url), Ok(username), Ok(credential)) = (
                CString::new(proxy.url.as_str()),
                CString::new(proxy.username.as_str()),
                CString::new(proxy.credential.as_str()),
            ) else {
                return std::ptr::null_mut();
            };
            let settings = MiniRtcNetworkProxy {
                struct_size: std::mem::size_of::<MiniRtcNetworkProxy>(),
                version: 1,
                url: url.as_ptr(),
                username: username.as_ptr(),
                password: credential.as_ptr(),
            };
            unsafe { MiniRtcCreatePeerWithNetworkProxy(params, log_path, codec, &settings) }
        }
    }
}

fn copy_string<const N: usize>(buffer: &mut [c_char; N], value: &str) -> Result<(), PeerError> {
    if value.len() >= N || value.as_bytes().contains(&0) {
        return Err(PeerError::InvalidConfig);
    }
    for (slot, byte) in buffer.iter_mut().zip(value.bytes()) {
        *slot = byte as c_char;
    }
    Ok(())
}

/// MiniRTC requires positive even dimensions and at least the packed NV12 size.
fn valid_nv12(data: &[u8], width: u32, height: u32) -> bool {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return false;
    }
    width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .is_some_and(|bytes| data.len() >= (bytes / 2) as usize)
}

/// Runs `body` against the callback context, swallowing panics: unwinding into
/// C++ would abort the process.
fn with_callbacks(user_data: *mut c_void, body: impl FnOnce(&Callbacks)) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: user_data is the `Callbacks` pointer installed by `Peer::new`
        // and stays valid until peer destruction.
        if let Some(callbacks) = unsafe { (user_data as *const Callbacks).as_ref() } {
            body(callbacks);
        }
    }));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Direct-session trampolines share the same panic containment.
fn with_direct(user_data: *mut c_void, body: impl FnOnce(&DirectContext)) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: user_data is the `DirectContext` pointer installed by
        // `Peer::init_direct`; it stays valid until close/destroy returns.
        if let Some(context) = unsafe { (user_data as *const DirectContext).as_ref() } {
            body(context);
        }
    }));
}

unsafe extern "C" fn on_direct_signal(
    message: *const c_char,
    size: usize,
    context: *mut c_void,
) -> std::os::raw::c_int {
    let mut result = -1;
    with_direct(context, |direct| {
        // SAFETY: MiniRTC borrows the payload for this call only.
        if direct.events.send_signal(unsafe { bytes(message, size) }) {
            result = 0;
        }
    });
    result
}

unsafe extern "C" fn on_direct_error(error: MiniRtcDirectError, context: *mut c_void) {
    let Some(error) = DirectError::from_raw(error) else {
        return;
    };
    with_direct(context, |direct| direct.events.error(error));
}

unsafe fn bytes<'a>(data: *const c_char, size: usize) -> &'a [u8] {
    if data.is_null() || size == 0 {
        &[]
    } else {
        // SAFETY: the caller guarantees `data` holds `size` readable bytes.
        unsafe { std::slice::from_raw_parts(data.cast(), size) }
    }
}

unsafe fn text(data: *const c_char, size: usize) -> std::borrow::Cow<'static, str> {
    let raw = unsafe { bytes(data, size) };
    String::from_utf8_lossy(raw)
}

unsafe extern "C" fn on_signal_status(
    status: MiniRtcSignalStatus,
    peer_id: *const c_char,
    peer_id_size: usize,
    user_data: *mut c_void,
) {
    let Some(status) = SignalStatus::from_raw(status) else {
        return;
    };
    with_callbacks(user_data, |callbacks| {
        callbacks
            .events
            .signal_status(status, &text(peer_id, peer_id_size));
    });
}

unsafe extern "C" fn on_signal_message(
    message: *const c_char,
    size: usize,
    user_data: *mut c_void,
) {
    with_callbacks(user_data, |callbacks| {
        callbacks.events.signal_message(bytes(message, size));
    });
}

unsafe extern "C" fn on_signal_exchange(
    stage: MiniRtcSignalExchangeStage,
    message: *const c_char,
    size: usize,
    response: *mut c_char,
    response_capacity: usize,
    user_data: *mut c_void,
) -> std::os::raw::c_int {
    use cacrremote_minirtc_sys::MiniRtcSignalExchangeStage_PrepareLogin;
    let stage = if stage == MiniRtcSignalExchangeStage_PrepareLogin {
        ExchangeStage::PrepareLogin
    } else {
        ExchangeStage::IncomingMessage
    };
    let mut result = 0;
    with_callbacks(user_data, |callbacks| {
        let Some(reply) = callbacks
            .events
            .signal_exchange(stage, bytes(message, size))
        else {
            return;
        };
        if reply.len() > response_capacity || response.is_null() {
            result = -1;
            return;
        }
        // SAFETY: response holds response_capacity writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(reply.as_ptr().cast(), response, reply.len()) };
        result = reply.len() as std::os::raw::c_int;
    });
    result
}

unsafe extern "C" fn on_connection_status(
    status: MiniRtcConnectionStatus,
    remote_id: *const c_char,
    remote_id_size: usize,
    user_data: *mut c_void,
) {
    let Some(status) = ConnectionStatus::from_raw(status) else {
        return;
    };
    with_callbacks(user_data, |callbacks| {
        callbacks
            .events
            .connection_status(status, &text(remote_id, remote_id_size));
    });
}

unsafe extern "C" fn on_net_status(
    peer_id: *const c_char,
    peer_id_size: usize,
    mode: MiniRtcTraversalMode,
    stats: *const MiniRtcNetTrafficStats,
    remote_id: *const c_char,
    remote_id_size: usize,
    user_data: *mut c_void,
) {
    if stats.is_null() {
        return;
    }
    // SAFETY: `stats` is borrowed for this callback.
    let stats = unsafe { &*stats };
    let owned = NetTrafficStats {
        video_inbound_bitrate: stats.video_inbound_stats.bitrate,
        video_inbound_loss_rate: stats.video_inbound_stats.loss_rate,
        audio_inbound_bitrate: stats.audio_inbound_stats.bitrate,
        audio_inbound_loss_rate: stats.audio_inbound_stats.loss_rate,
        total_inbound_bitrate: stats.total_inbound_stats.bitrate,
        total_outbound_bitrate: stats.total_outbound_stats.bitrate,
        video_outbound_bitrate: stats.video_outbound_stats.bitrate,
        audio_outbound_bitrate: stats.audio_outbound_stats.bitrate,
        srtp_active: stats.srtp_active,
        rtt_ms: stats.rtt_ms,
        video_encoder: cstr_array(&stats.video_encoder),
        video_decoder: cstr_array(&stats.video_decoder),
        local_endpoint: cstr_array(&stats.local_endpoint),
        remote_endpoint: cstr_array(&stats.remote_endpoint),
        hevc_timeout_stream: cstr_array(&stats.hevc_timeout_stream),
        relay_protocol: cstr_array(&stats.relay_protocol),
    };
    with_callbacks(user_data, |callbacks| {
        callbacks.events.net_status(
            &text(peer_id, peer_id_size),
            TraversalMode::from_raw(mode),
            &owned,
            &text(remote_id, remote_id_size),
        );
    });
}

unsafe extern "C" fn on_receive_video_frame(
    frame: *const MiniRtcVideoFrame,
    remote_id: *const c_char,
    remote_id_size: usize,
    source_id: *const c_char,
    source_id_size: usize,
    user_data: *mut c_void,
) {
    if frame.is_null() {
        return;
    }
    // SAFETY: the frame is borrowed for this callback.
    let frame = unsafe { &*frame };
    let video = VideoFrame {
        data: unsafe { bytes(frame.data, frame.size) },
        width: frame.width,
        height: frame.height,
        captured_timestamp: frame.captured_timestamp,
        received_timestamp: frame.received_timestamp,
        decoded_timestamp: frame.decoded_timestamp,
        has_native_frame: !frame.native_frame.is_null(),
    };
    with_callbacks(user_data, |callbacks| {
        callbacks.events.video_frame(
            &video,
            &text(remote_id, remote_id_size),
            &text(source_id, source_id_size),
        );
    });
}

unsafe extern "C" fn on_receive_audio(
    data: *const c_char,
    size: usize,
    remote_id: *const c_char,
    remote_id_size: usize,
    source_id: *const c_char,
    source_id_size: usize,
    user_data: *mut c_void,
) {
    with_callbacks(user_data, |callbacks| {
        callbacks.events.audio(
            bytes(data, size),
            &text(remote_id, remote_id_size),
            &text(source_id, source_id_size),
        );
    });
}

unsafe extern "C" fn on_receive_encoded_video(
    data: *const u8,
    size: usize,
    _timestamp_us: i64,
    _remote_id: *const c_char,
    _remote_id_size: usize,
    source_id: *const c_char,
    source_id_size: usize,
    user_data: *mut c_void,
) -> std::os::raw::c_int {
    let mut request = false;
    with_callbacks(user_data, |callbacks| {
        request = callbacks
            .events
            .encoded_video(bytes(data.cast(), size), &text(source_id, source_id_size));
    });
    if request {
        1
    } else {
        0
    }
}

unsafe extern "C" fn on_receive_data(
    data: *const c_char,
    size: usize,
    remote_id: *const c_char,
    remote_id_size: usize,
    source_id: *const c_char,
    source_id_size: usize,
    user_data: *mut c_void,
) {
    with_callbacks(user_data, |callbacks| {
        callbacks.events.data(
            bytes(data, size),
            &text(remote_id, remote_id_size),
            &text(source_id, source_id_size),
        );
    });
}

fn cstr_array<const N: usize>(buffer: &[c_char; N]) -> String {
    unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}
#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_minirtc_sys::{
        MiniRtcSignalStatus_MiniRtcSignalConnected, MiniRtcTraversalMode_MiniRtcTraversalRelay,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        signal: Mutex<Vec<(SignalStatus, String)>>,
        audio: Mutex<Vec<(Vec<u8>, String, String)>>,
        data: Mutex<Vec<(Vec<u8>, String, String)>>,
        net: Mutex<Vec<(String, TraversalMode, u32, String)>>,
        exchange: Mutex<Option<Vec<u8>>>,
    }

    impl PeerEvents for Recorder {
        fn signal_status(&self, status: SignalStatus, peer_id: &str) {
            self.signal
                .lock()
                .unwrap()
                .push((status, peer_id.to_string()));
        }
        fn audio(&self, data: &[u8], remote_id: &str, source_id: &str) {
            self.audio.lock().unwrap().push((
                data.to_vec(),
                remote_id.to_string(),
                source_id.to_string(),
            ));
        }
        fn data(&self, data: &[u8], remote_id: &str, source_id: &str) {
            self.data.lock().unwrap().push((
                data.to_vec(),
                remote_id.to_string(),
                source_id.to_string(),
            ));
        }
        fn net_status(
            &self,
            peer_id: &str,
            mode: TraversalMode,
            stats: &NetTrafficStats,
            remote_id: &str,
        ) {
            self.net.lock().unwrap().push((
                peer_id.to_string(),
                mode,
                stats.total_inbound_bitrate,
                remote_id.to_string(),
            ));
        }
        fn signal_exchange(&self, _stage: ExchangeStage, _message: &[u8]) -> Option<Vec<u8>> {
            self.exchange.lock().unwrap().clone()
        }
    }

    struct Panicking;

    impl PeerEvents for Panicking {
        fn signal_status(&self, _status: SignalStatus, _peer_id: &str) {
            panic!("handler panic must not cross the FFI boundary");
        }
    }

    fn callbacks(events: Arc<dyn PeerEvents>) -> (Box<Callbacks>, *mut c_void) {
        let boxed = Box::new(Callbacks { events });
        let user_data = (&*boxed as *const Callbacks).cast_mut().cast();
        (boxed, user_data)
    }

    #[test]
    fn callbacks_forward_borrowed_buffers() {
        let recorder = Arc::new(Recorder::default());
        let (_callbacks, user_data) = callbacks(recorder.clone());
        let peer_id = b"peer-1";
        let remote = b"remote-1";
        let source = b"screen";
        let payload = [0u8, 1, 2, 255];

        unsafe {
            on_signal_status(
                MiniRtcSignalStatus_MiniRtcSignalConnected,
                peer_id.as_ptr().cast(),
                peer_id.len(),
                user_data,
            );
            on_receive_audio(
                payload.as_ptr().cast(),
                payload.len(),
                remote.as_ptr().cast(),
                remote.len(),
                source.as_ptr().cast(),
                source.len(),
                user_data,
            );
            on_receive_data(
                payload.as_ptr().cast(),
                payload.len(),
                remote.as_ptr().cast(),
                remote.len(),
                source.as_ptr().cast(),
                source.len(),
                user_data,
            );
            let mut stats: MiniRtcNetTrafficStats = std::mem::zeroed();
            stats.total_inbound_stats.bitrate = 4096;
            on_net_status(
                peer_id.as_ptr().cast(),
                peer_id.len(),
                MiniRtcTraversalMode_MiniRtcTraversalRelay,
                &stats,
                remote.as_ptr().cast(),
                remote.len(),
                user_data,
            );
        }

        let signal = recorder.signal.lock().unwrap();
        assert_eq!(signal[0], (SignalStatus::Connected, "peer-1".to_string()));
        assert_eq!(recorder.audio.lock().unwrap()[0].0, payload);
        assert_eq!(recorder.data.lock().unwrap()[0].2, "screen");
        assert_eq!(
            recorder.net.lock().unwrap()[0],
            (
                "peer-1".to_string(),
                TraversalMode::Relay,
                4096,
                "remote-1".to_string()
            )
        );
    }

    #[test]
    fn exchange_replies_respect_the_capacity() {
        let recorder = Arc::new(Recorder::default());
        *recorder.exchange.lock().unwrap() = Some(b"ok".to_vec());
        let (_callbacks, user_data) = callbacks(recorder);
        let mut response = [0i8; 4];

        let written = unsafe {
            on_signal_exchange(
                0,
                std::ptr::null(),
                0,
                response.as_mut_ptr(),
                response.len(),
                user_data,
            )
        };
        assert_eq!(written, 2);
        assert_eq!(&response[..2], [b'o' as i8, b'k' as i8]);

        let recorder = Arc::new(Recorder::default());
        *recorder.exchange.lock().unwrap() = Some(b"too long".to_vec());
        let (_callbacks, user_data) = callbacks(recorder);
        let refused = unsafe {
            on_signal_exchange(
                0,
                std::ptr::null(),
                0,
                response.as_mut_ptr(),
                response.len(),
                user_data,
            )
        };
        assert_eq!(refused, -1);
    }

    #[test]
    fn outbound_frames_are_validated_before_the_call() {
        assert!(valid_nv12(&vec![0u8; 640 * 360 * 3 / 2], 640, 360));
        assert!(!valid_nv12(&vec![0u8; 640 * 360 * 3 / 2], 639, 360));
        assert!(!valid_nv12(&[0u8; 8], 640, 360));
        assert!(!valid_nv12(&[], 0, 0));
        // The PCM frame must be exactly the encoder's 10 ms size.
        assert_eq!(AUDIO_FRAME_BYTES, 960);
    }

    #[test]
    fn a_panicking_handler_does_not_unwind() {
        let (_callbacks, user_data) = callbacks(Arc::new(Panicking));
        unsafe {
            on_signal_status(
                MiniRtcSignalStatus_MiniRtcSignalConnected,
                std::ptr::null(),
                0,
                user_data,
            );
        }
    }

    #[test]
    fn configuration_is_validated_before_creation() {
        let events = Arc::new(Recorder::default());
        let mut config = PeerConfig {
            signal_server: "x".repeat(256),
            ..PeerConfig::default()
        };
        assert_eq!(
            Peer::new(&config, events.clone()).err(),
            Some(PeerError::InvalidConfig)
        );
        config.signal_server = "signal.example.com".to_string();
        config.user_id = "id\0secret".to_string();
        assert_eq!(
            Peer::new(&config, events.clone()).err(),
            Some(PeerError::InvalidConfig)
        );
    }

    #[test]
    fn proxies_reach_peer_creation() {
        let events = Arc::new(Recorder::default());
        let base = PeerConfig {
            signal_server: "127.0.0.1".to_string(),
            user_id: "123456789".to_string(),
            ..PeerConfig::default()
        };

        let mut signaling = base.clone();
        signaling.proxy = Some(PeerProxy {
            url: "http://127.0.0.1:3128".to_string(),
            signaling_only: true,
            ..PeerProxy::default()
        });
        let _peer = Peer::new(&signaling, events.clone()).expect("signaling proxy");

        let mut full = base.clone();
        full.proxy = Some(PeerProxy {
            url: "http://proxy.example:8080".to_string(),
            username: "user".to_string(),
            credential: "c0ffee".to_string(),
            signaling_only: false,
        });
        let _peer = Peer::new(&full, events.clone()).expect("network proxy");

        let mut invalid = base;
        invalid.proxy = Some(PeerProxy {
            url: "not a proxy".to_string(),
            signaling_only: true,
            ..PeerProxy::default()
        });
        assert_eq!(
            Peer::new(&invalid, events).err(),
            Some(PeerError::CreateFailed)
        );
    }

    #[test]
    fn a_peer_is_created_and_dropped() {
        let config = PeerConfig {
            signal_server: "127.0.0.1".to_string(),
            signal_server_port: 443,
            user_id: "123456789".to_string(),
            ..PeerConfig::default()
        };
        let _peer = Peer::new(&config, Arc::new(Recorder::default())).expect("peer");
    }

    #[derive(Default)]
    struct DirectRecorder {
        signals: Mutex<Vec<Vec<u8>>>,
        errors: Mutex<Vec<DirectError>>,
    }

    impl DirectEvents for DirectRecorder {
        fn send_signal(&self, message: &[u8]) -> bool {
            self.signals.lock().unwrap().push(message.to_vec());
            true
        }

        fn error(&self, error: DirectError) {
            self.errors.lock().unwrap().push(error);
        }
    }

    fn direct_options(events: Arc<dyn DirectEvents>) -> DirectOptions {
        DirectOptions {
            local_id: "a".repeat(16),
            remote_id: "b".repeat(16),
            session_id: "c".repeat(16),
            local_address: "192.0.2.10".to_string(),
            remote_address: "198.51.100.7".to_string(),
            offerer: true,
            events,
        }
    }

    #[test]
    fn direct_trampolines_forward_and_map_errors() {
        let recorder = Arc::new(DirectRecorder::default());
        let context = Box::new(DirectContext {
            events: recorder.clone(),
        });
        let pointer = (&*context as *const DirectContext)
            .cast_mut()
            .cast::<c_void>();
        let payload = b"{\"type\":\"offer\"}";
        let accepted = unsafe { on_direct_signal(payload.as_ptr().cast(), payload.len(), pointer) };
        assert_eq!(accepted, 0);
        assert_eq!(
            recorder.signals.lock().unwrap().as_slice(),
            [payload.to_vec()]
        );
        unsafe {
            on_direct_error(
                cacrremote_minirtc_sys::MiniRtcDirectError_MiniRtcDirectFingerprintMismatch,
                pointer,
            );
        }
        assert_eq!(
            recorder.errors.lock().unwrap().as_slice(),
            [DirectError::FingerprintMismatch]
        );
        drop(context);
    }

    #[test]
    fn direct_sessions_initialize_and_reject_a_second_init() {
        let config = PeerConfig {
            signal_server: "127.0.0.1".to_string(),
            signal_server_port: 443,
            user_id: "123456789".to_string(),
            ..PeerConfig::default()
        };
        let peer = Peer::new(&config, Arc::new(Recorder::default())).expect("peer");
        let recorder = Arc::new(DirectRecorder::default());
        assert!(peer.init_direct(&direct_options(recorder)));
        assert!(!peer.init_direct(&direct_options(Arc::new(DirectRecorder::default()))));
        assert!(peer.close_direct_session());
        assert!(!peer.receive_direct_signal(b""));
    }
}
