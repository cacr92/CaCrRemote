//! Safe wrappers for MiniRTC helpers and the owned peer handle.
//!
//! Parsing helpers stay free functions; session transport lives in [`peer`].

#![allow(non_upper_case_globals)]

mod peer;

pub use cacrremote_platform::sdr_color::SdrColor;
pub use cacrremote_platform::video_resolution::{
    fit_video_resolution, EncoderResolutionSelector, EncoderSizeSupport, VideoResolutionLimits,
    MAX_VIDEO_PIXELS,
};
pub use peer::{
    ConnectionStatus, DirectError, DirectEvents, DirectOptions, ExchangeStage, NetTrafficStats,
    Peer, PeerConfig, PeerError, PeerEvents, PeerProxy, SignalStatus, TraversalMode, TurnMode,
    VideoCodec, VideoFrame,
};

use std::ffi::CStr;

use cacrremote_minirtc_sys::{
    MiniRtcIsDirectAddressPair, MiniRtcJoinFailure, MiniRtcJoinFailureKind,
    MiniRtcNormalizeNetworkProxy, MiniRtcNormalizeSignalingProxy, MiniRtcParseJoinFailure,
    MiniRtcParseSignalServerAddress, MiniRtcSignalServerAddress,
};

const PROXY_CAPACITY: usize = 272;

/// `http://` proxy used for media and signaling; `None` when invalid.
pub fn normalize_network_proxy(input: &str) -> Option<String> {
    normalize(MiniRtcNormalizeNetworkProxy, input)
}

/// Proxy used only for signaling; `None` when invalid.
pub fn normalize_signaling_proxy(input: &str) -> Option<String> {
    normalize(MiniRtcNormalizeSignalingProxy, input)
}

fn normalize(
    call: unsafe extern "C" fn(
        *const std::os::raw::c_char,
        usize,
        *mut std::os::raw::c_char,
        usize,
    ) -> i32,
    input: &str,
) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    let mut output = [0i8; PROXY_CAPACITY];
    let status = unsafe {
        call(
            input.as_ptr().cast(),
            input.len(),
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if status != 0 {
        return None;
    }
    unsafe { CStr::from_ptr(output.as_ptr()) }
        .to_str()
        .ok()
        .map(str::to_string)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Full,
    SignalingOnly,
}

/// Mirrors `ValidProxySettings` in the desktop client: the stored URL must be
/// already normalized, and credentials only accompany manual HTTP proxies.
pub fn valid_proxy_settings(
    kind: Option<ProxyKind>,
    url: &str,
    username: &str,
    credential: &str,
) -> bool {
    let Some(kind) = kind else {
        return url.is_empty() && username.is_empty() && credential.is_empty();
    };
    let normalized = match kind {
        ProxyKind::Full => normalize_network_proxy(url),
        ProxyKind::SignalingOnly => normalize_signaling_proxy(url),
    };
    if url.is_empty() || normalized.as_deref() != Some(url) {
        return false;
    }
    if username.len() > 255
        || username.contains(['\r', '\n', '\0'])
        || (url.starts_with("http://") && username.contains(':'))
    {
        return false;
    }
    if username.is_empty() {
        // A signing-only proxy never persists a credential reference.
        credential.is_empty()
    } else {
        kind == ProxyKind::Full && is_credential_ref(credential)
    }
}

fn is_credential_ref(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Host and optional path of a signal server URL.
pub struct SignalServerAddress {
    pub host: String,
    pub target: String,
    pub port: Option<u16>,
}

pub fn parse_signal_server_address(input: &str) -> Option<SignalServerAddress> {
    let mut output = std::mem::MaybeUninit::<MiniRtcSignalServerAddress>::zeroed();
    let status = unsafe {
        MiniRtcParseSignalServerAddress(input.as_ptr().cast(), input.len(), output.as_mut_ptr())
    };
    if status != 0 {
        return None;
    }
    let output = unsafe { output.assume_init() };
    let host = c_array(&output.host)?;
    let target = c_array(&output.target)?;
    Some(SignalServerAddress {
        host,
        target,
        port: (output.port > 0).then_some(output.port as u16),
    })
}

fn c_array(buffer: &[std::os::raw::c_char]) -> Option<String> {
    let text = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    text.to_str().ok().map(str::to_string)
}

/// Parsed join rejection; unknown input keeps MiniRTC's Unknown classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinFailure {
    /// `MiniRtcJoinFailureKind_*` from the sys crate.
    pub kind: MiniRtcJoinFailureKind,
    pub retry_after: i32,
}

pub fn parse_join_failure(message: &str) -> JoinFailure {
    let raw: MiniRtcJoinFailure =
        unsafe { MiniRtcParseJoinFailure(message.as_ptr().cast(), message.len()) };
    JoinFailure {
        kind: raw.kind,
        retry_after: raw.retry_after.max(0),
    }
}

/// True when both addresses are valid numeric endpoints of the same family.
pub fn is_direct_address_pair(local: &str, remote: &str) -> bool {
    unsafe {
        MiniRtcIsDirectAddressPair(
            local.as_ptr().cast(),
            local.len(),
            remote.as_ptr().cast(),
            remote.len(),
        ) == 1
    }
}

/// `HistoryServerEndpoint`: history directories are keyed by a canonical
/// signaling endpoint, so an embedded port and the WebSocket route both count.
/// Unparseable input keeps `invalid/<port>/<address>`.
pub fn history_server_endpoint(address: &str, port: i32) -> String {
    let Some(parsed) = parse_signal_server_address(address) else {
        return format!("invalid/{port}/{address}");
    };
    let mut host = parsed.host.to_ascii_lowercase();
    if host.ends_with('.') {
        host.pop();
    }
    if host.len() > 2 && host.starts_with('[') && host.ends_with(']') {
        if let Ok(literal) = host[1..host.len() - 1].parse::<std::net::Ipv6Addr>() {
            host = format!("[{literal}]");
        }
    }
    let port = parsed.port.map_or(port, i32::from);
    format!("{host}:{port}{}", parsed.target)
}

/// Current installation details, or the most recent local failure, read from
/// the private diagnostic directory even after a server change.
pub fn read_diagnostic_report(
    directory: &str,
    host: &str,
    port: i32,
    last_failure: bool,
) -> Result<String, String> {
    let directory = std::ffi::CString::new(directory)
        .map_err(|_| "diagnostic directory contains NUL".to_string())?;
    let host = std::ffi::CString::new(host).map_err(|_| "server contains NUL".to_string())?;
    let mut output = [0i8; 2048];
    let status = unsafe {
        cacrremote_minirtc_sys::MiniRtcReadDiagnosticReport(
            directory.as_ptr(),
            host.as_ptr(),
            port,
            last_failure,
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if status != 0 {
        return Err(if last_failure {
            "no readable failure report".to_string()
        } else {
            "diagnostic ID unavailable".to_string()
        });
    }
    unsafe { CStr::from_ptr(output.as_ptr()) }
        .to_str()
        .map(str::to_string)
        .map_err(|_| "diagnostic report is not UTF-8".to_string())
}

/// One borrowed MiniRTC log record, copied before it reaches the sink.
pub struct LogRecord<'a> {
    pub level: i32,
    pub timestamp_us: i64,
    pub source: Option<&'a str>,
    pub source_line: i32,
    pub message: &'a [u8],
}

type Sink = Box<dyn Fn(&LogRecord<'_>) + Send + Sync>;
static SINK: std::sync::OnceLock<Sink> = std::sync::OnceLock::new();

unsafe extern "C" fn receive_log(
    record: *const cacrremote_minirtc_sys::MiniRtcLogRecord,
    _user_data: *mut std::os::raw::c_void,
) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let Some(record) = record.as_ref() else {
        return;
    };
    let source = if record.source_file.is_null() {
        None
    } else {
        CStr::from_ptr(record.source_file).to_str().ok()
    };
    let message = if record.message.is_null() {
        &[][..]
    } else {
        std::slice::from_raw_parts(record.message.cast::<u8>(), record.message_size)
    };
    let event = LogRecord {
        level: record.level,
        timestamp_us: record.timestamp_us,
        source,
        source_line: record.source_line,
        message,
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink(&event)));
}

/// Routes MiniRTC records at `INFO` and above to `sink`. The first
/// installation wins; later calls replace the destination, not the sink.
pub fn install_log_sink<F>(sink: F) -> Result<(), String>
where
    F: Fn(&LogRecord<'_>) + Send + Sync + 'static,
{
    SINK.get_or_init(|| Box::new(sink));
    let status = unsafe {
        cacrremote_minirtc_sys::MiniRtcConfigureLogging(
            cacrremote_minirtc_sys::MiniRtcLogLevel_MiniRtcLogInfo,
            Some(receive_log),
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err("Unable to configure MiniRTC diagnostics".into());
    }
    Ok(())
}

/// Stops MiniRTC logging through the installed sink.
pub fn disable_logging() -> Result<(), String> {
    let status = unsafe {
        cacrremote_minirtc_sys::MiniRtcConfigureLogging(
            cacrremote_minirtc_sys::MiniRtcLogLevel_MiniRtcLogOff,
            None,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err("Unable to disable MiniRTC logging".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        is_direct_address_pair, normalize_network_proxy, normalize_signaling_proxy,
        parse_join_failure, parse_signal_server_address, valid_proxy_settings, ProxyKind,
    };

    #[test]
    fn proxies_are_normalized_and_stored_verbatim() {
        assert_eq!(
            normalize_network_proxy("127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            normalize_signaling_proxy("proxy.example:3128").as_deref(),
            Some("http://proxy.example:3128")
        );
        assert!(normalize_network_proxy("").is_none());
        assert!(normalize_network_proxy("not a proxy").is_none());

        assert!(valid_proxy_settings(
            Some(ProxyKind::Full),
            "http://127.0.0.1:8080",
            "",
            ""
        ));
        assert!(valid_proxy_settings(None, "", "", ""));
        assert!(!valid_proxy_settings(None, "", "user", ""));
        // A user without a stored reference cannot pass.
        assert!(!valid_proxy_settings(
            Some(ProxyKind::Full),
            "http://127.0.0.1:8080",
            "user",
            ""
        ));
        assert!(valid_proxy_settings(
            Some(ProxyKind::Full),
            "http://127.0.0.1:8080",
            "user",
            "0123456789abcdef0123456789abcdef"
        ));
    }

    #[test]
    fn signal_addresses_and_direct_pairs_parse() {
        let address = parse_signal_server_address("wss://signal.example.com/ws").expect("parsed");
        assert_eq!(address.host, "signal.example.com");
        assert_eq!(address.target, "/ws");
        assert_eq!(address.port, None);

        let with_port = parse_signal_server_address("  signal.example.com:8443  ").expect("parsed");
        assert_eq!(with_port.port, Some(8443));

        assert!(is_direct_address_pair("10.0.0.2", "10.0.0.3"));
        assert!(!is_direct_address_pair("10.0.0.2", "::1"));
        assert!(!is_direct_address_pair("not-an-ip", "10.0.0.3"));
    }

    #[test]
    fn history_endpoints_are_canonical() {
        use super::history_server_endpoint;
        assert_eq!(
            history_server_endpoint("Signal.Example.COM.", 443),
            "signal.example.com:443"
        );
        assert_eq!(
            history_server_endpoint("signal.example.com:8443/ws", 443),
            "signal.example.com:8443/ws"
        );
        assert_eq!(
            history_server_endpoint("[2001:0DB8:0:0:0:0:0:1]", 443),
            "[2001:db8::1]:443"
        );
        assert_eq!(history_server_endpoint("", 443), "invalid/443/");
    }

    #[test]
    fn join_rejections_use_the_shared_classification() {
        use cacrremote_minirtc_sys::{
            MiniRtcJoinFailureKind_AuthenticationFailed, MiniRtcJoinFailureKind_Unknown,
        };

        let failure = parse_join_failure(
            r#"{"type":"login","status":"fail","error_code":"AUTHENTICATION_FAILED"}"#,
        );
        assert_eq!(failure.kind, MiniRtcJoinFailureKind_AuthenticationFailed);
        let unknown = parse_join_failure("not json");
        assert_eq!(unknown.kind, MiniRtcJoinFailureKind_Unknown);
        assert_eq!(unknown.retry_after, 0);
    }

    #[test]
    fn logging_can_be_installed_and_disabled() {
        super::install_log_sink(|_| {}).expect("install");
        super::disable_logging().expect("disable");
    }
}
