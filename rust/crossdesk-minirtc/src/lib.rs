//! Safe wrappers for MiniRTC helpers that do not create a peer.
//!
//! Session transport lives in its own unit; these calls only parse and
//! normalize configuration.

use std::ffi::CStr;

use crossdesk_minirtc_sys::{
    MiniRtcIsDirectAddressPair, MiniRtcNormalizeNetworkProxy, MiniRtcNormalizeSignalingProxy,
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

#[cfg(test)]
mod tests {
    use super::{
        is_direct_address_pair, normalize_network_proxy, normalize_signaling_proxy,
        parse_signal_server_address, valid_proxy_settings, ProxyKind,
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
}
