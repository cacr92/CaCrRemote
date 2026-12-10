//! Raw FFI bindings to MiniRTC.
//!
//! The static library is built from the vendored MiniRTC sources (`xmake build minirtc`).
//! Wrappers keep the `unsafe` surface in the transport crates.

#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(test)]
mod tests {
    use super::{
        MiniRtcCreatePeer, MiniRtcDestroyPeer, MiniRtcIsDirectAddressPair, MiniRtcNetTrafficStats,
        MiniRtcNormalizeSignalingProxy, MiniRtcParams, MiniRtcPeerPtr, MiniRtcTraversalMode,
    };
    use std::ffi::{c_char, c_void, CString};

    unsafe extern "C" fn ignore_signal(
        _status: u32,
        _peer_id: *const c_char,
        _peer_id_size: usize,
        _user_data: *mut c_void,
    ) {
    }

    unsafe extern "C" fn ignore_connection(
        _status: u32,
        _remote_id: *const c_char,
        _remote_id_size: usize,
        _user_data: *mut c_void,
    ) {
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn ignore_net_status(
        _peer_id: *const c_char,
        _peer_id_size: usize,
        _mode: MiniRtcTraversalMode,
        _stats: *const MiniRtcNetTrafficStats,
        _remote_id: *const c_char,
        _remote_id_size: usize,
        _user_data: *mut c_void,
    ) {
    }

    #[test]
    fn proxy_and_address_helpers_run_through_the_ffi() {
        let mut output = [0i8; 272];
        let input = "127.0.0.1:8080";
        let written = unsafe {
            MiniRtcNormalizeSignalingProxy(
                input.as_ptr().cast(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        assert_eq!(written, 0, "normalization failed");
        let text = unsafe { std::ffi::CStr::from_ptr(output.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        assert_eq!(text, "http://127.0.0.1:8080");

        let local = "10.0.0.2";
        let remote = "10.0.0.3";
        let compatible = unsafe {
            MiniRtcIsDirectAddressPair(
                local.as_ptr().cast(),
                local.len(),
                remote.as_ptr().cast(),
                remote.len(),
            )
        };
        assert_eq!(compatible, 1);
    }

    #[test]
    fn peers_are_created_and_destroyed_through_the_c_api() {
        let user_id = CString::new("123456789").unwrap();
        let mut params: MiniRtcParams = unsafe { std::mem::zeroed() };
        params.on_signal_status = Some(ignore_signal);
        params.on_connection_status = Some(ignore_connection);
        params.on_net_status_report = Some(ignore_net_status);
        params.user_id = user_id.as_ptr();
        params.signal_server_port = 443;
        let address = b"signal.example.com";
        params.signal_server_ip[..address.len()].copy_from_slice(
            &address
                .iter()
                .map(|byte| *byte as c_char)
                .collect::<Vec<_>>(),
        );

        let mut peer: *mut MiniRtcPeerPtr = unsafe { MiniRtcCreatePeer(&params) };
        assert!(
            !peer.is_null(),
            "peer creation must succeed with required callbacks"
        );
        // SAFETY: peer came from MiniRtcCreatePeer and is destroyed once here.
        unsafe { MiniRtcDestroyPeer(&mut peer) };
        assert!(peer.is_null(), "destroy must clear the handle");
    }
}
