//! macOS machine identity, from `platform/macos/system_info.cpp`.
//!
//! The MAC comes from interface `en0` only, exactly as the original: it is a
//! machine hint, not a trustworthy device identifier.

use std::ffi::{CStr, OsString};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::ffi::OsStringExt;

const AF_LINK: u8 = 18;
const IFT_ETHER: u8 = 6;

#[repr(C)]
struct SockAddr {
    sa_len: u8,
    sa_family: u8,
    sa_data: [c_char; 14],
}

#[repr(C)]
struct SockAddrDl {
    sdl_len: u8,
    sdl_family: u8,
    sdl_index: u16,
    sdl_type: u8,
    sdl_nlen: u8,
    sdl_alen: u8,
    sdl_slen: u8,
    sdl_data: [c_char; 12],
}

#[repr(C)]
struct IfAddrs {
    ifa_next: *mut IfAddrs,
    ifa_name: *mut c_char,
    ifa_flags: u32,
    ifa_addr: *mut SockAddr,
    ifa_netmask: *mut SockAddr,
    ifa_dstaddr: *mut SockAddr,
    ifa_data: *mut c_void,
}

extern "C" {
    fn getifaddrs(addresses: *mut *mut IfAddrs) -> c_int;
    fn freeifaddrs(addresses: *mut IfAddrs);
    fn gethostname(name: *mut c_char, length: usize) -> c_int;
}

pub fn mac_address() -> String {
    let mut addresses = std::ptr::null_mut();
    // SAFETY: getifaddrs fills the list we then own; every walk below is
    // bounds-checked against sdl_alen before reading bytes.
    unsafe {
        if getifaddrs(&mut addresses) != 0 {
            return String::new();
        }
        let mut result = String::new();
        let mut cursor = addresses;
        while !cursor.is_null() {
            let entry = &*cursor;
            cursor = entry.ifa_next;
            if entry.ifa_addr.is_null() || (*entry.ifa_addr).sa_family != AF_LINK {
                continue;
            }
            if entry.ifa_name.is_null() || CStr::from_ptr(entry.ifa_name).to_bytes() != b"en0" {
                continue;
            }
            let link = &*(entry.ifa_addr as *const SockAddrDl);
            if link.sdl_type != IFT_ETHER {
                continue;
            }
            let skip = (link.sdl_nlen as usize).min(link.sdl_data.len());
            let available = link.sdl_data.len() - skip;
            let length = (link.sdl_alen as usize).min(available);
            let bytes = &link.sdl_data[skip..skip + length];
            result = bytes
                .iter()
                .map(|byte| format!("{:02X}", *byte as u8))
                .collect();
            break;
        }
        freeifaddrs(addresses);
        result
    }
}

pub fn host_name() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is writable for its full length and gethostname
    // NUL-terminates on success.
    unsafe {
        if gethostname(buffer.as_mut_ptr() as *mut c_char, buffer.len()) == -1 {
            return String::new();
        }
    }
    let length = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    OsString::from_vec(buffer[..length].to_vec())
        .to_string_lossy()
        .into_owned()
}

pub fn is_wayland_session() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_name_is_readable() {
        let name = host_name();
        assert!(!name.is_empty());
        assert!(!name.contains('\0'));
    }

    #[test]
    fn mac_address_is_twelve_uppercase_hex_or_empty() {
        let mac = mac_address();
        if !mac.is_empty() {
            assert_eq!(mac.len(), 12);
            assert!(mac
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte)));
        }
    }

    #[test]
    fn wayland_is_never_reported() {
        assert!(!is_wayland_session());
    }
}
