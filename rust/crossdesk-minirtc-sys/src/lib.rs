//! Raw FFI bindings to MiniRTC.
//!
//! The static library is built by the MiniRTC submodule (`xmake build minirtc`).
//! Wrappers keep the `unsafe` surface in the transport crates.

#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(test)]
mod tests {
    use super::{MiniRtcIsDirectAddressPair, MiniRtcNormalizeSignalingProxy};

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
}
