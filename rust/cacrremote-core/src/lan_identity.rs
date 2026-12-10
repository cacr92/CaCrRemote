//! LAN direct-connect identity helpers, from
//! `apps/desktop/src/network/lan/lan_identity.cpp` and `lan_password.cpp`.
//!
//! Endpoint parsing, address normalization, the 6-character password format
//! and the Argon2id verifier are platform-free. Certificate storage and the
//! encrypted password file land with the identity store.

use std::ffi::{c_char, CString};

pub const ALL_INTERFACES: &str = "::";
pub const DEFAULT_PORT: u32 = 52888;
pub const MAX_DIAL_ENDPOINT_SIZE: usize = 260;

const PASSWORD_PREFIX: &str = "password$v=19$m=19456,t=2,p=1$";
const SALT_BYTES: usize = 16;
const DIGEST_BYTES: usize = 32;
const PASSWORD_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const PASSWORD_CHARS: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialKind {
    IpLiteral,
    DnsName,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialEndpoint {
    pub kind: DialKind,
    pub host: String,
    pub port: u32,
}

/// One Argon2id password record; the hash carries its own parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePasswordRecord {
    pub salt: String,
    pub hash: String,
}

fn hex(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len() * 2);
    for byte in data {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn unhex(text: &str, size: usize) -> Option<Vec<u8>> {
    if text.len() != size * 2 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    let bytes = text.as_bytes();
    (0..size)
        .map(|index| {
            let high = digit(bytes[index * 2])?;
            let low = digit(bytes[index * 2 + 1])?;
            Some((high << 4) | low)
        })
        .collect()
}

fn is_hex(text: &str, size: usize) -> bool {
    text.len() == size
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn parse_port(value: &str) -> Result<u32, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Invalid LAN port".into());
    }
    match value.parse::<u32>() {
        Ok(port) if (1..=65535).contains(&port) => Ok(port),
        _ => Err("Invalid LAN port".into()),
    }
}

/// `MiniRtcNormalizeDirectAddress`: canonical numeric address, or `None`.
pub fn normalize_address(value: &str) -> Option<String> {
    let input = CString::new(value).ok()?;
    let mut output = [0 as c_char; 129];
    let result = unsafe {
        cacrremote_minirtc_sys::MiniRtcNormalizeDirectAddress(
            input.as_ptr(),
            value.len(),
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if result != 0 {
        return None;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(output.as_ptr()) };
    text.to_str().ok().map(str::to_owned)
}

pub fn is_ip_address(value: &str) -> bool {
    normalize_address(value).is_some()
}

pub fn format_endpoint(address: &str, port: u32) -> String {
    if address.contains(':') {
        format!("[{address}]:{port}")
    } else {
        format!("{address}:{port}")
    }
}

pub fn is_dns_name(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') || host.ends_with('.') {
        return false;
    }
    let mut numeric_address = true;
    let mut remaining = host;
    loop {
        let (label, rest) = match remaining.split_once('.') {
            Some((label, rest)) => (label, Some(rest)),
            None => (remaining, None),
        };
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return false;
        }
        let hex = label.len() > 2
            && label.starts_with("0x")
            && label[2..].bytes().all(|byte| byte.is_ascii_hexdigit());
        numeric_address &= hex || label.bytes().all(|byte| byte.is_ascii_digit());
        match rest {
            Some(rest) => remaining = rest,
            None => break,
        }
    }
    !numeric_address
}

pub fn valid_fingerprint(value: &str) -> bool {
    is_hex(value, 64)
}

/// Trims, splits an optional port (bracketed IPv6 or one colon), then
/// normalizes the address. DNS names are lowercased.
pub fn parse_dial_endpoint(text: &str, default_port: u32) -> Result<DialEndpoint, String> {
    let value = text.trim_matches(|ch: char| matches!(ch, ' ' | '\t' | '\r' | '\n'));
    if value.is_empty() || value.len() > MAX_DIAL_ENDPOINT_SIZE {
        return Err("Invalid LAN endpoint".into());
    }
    let mut address = value;
    let mut port = default_port;
    if let Some(rest) = value.strip_prefix('[') {
        let close = rest.find(']').ok_or("Invalid LAN endpoint")?;
        address = &rest[..close];
        if !address.contains(':') {
            return Err("Invalid LAN endpoint".into());
        }
        let after = &rest[close + 1..];
        if !after.is_empty() {
            let port_text = after.strip_prefix(':').ok_or("Invalid LAN endpoint")?;
            port = parse_port(port_text)?;
        }
    } else if let Some((host, port_text)) = value.split_once(':') {
        if !port_text.contains(':') {
            port = parse_port(port_text)?;
            address = host;
        }
    }
    if !(1..=65535).contains(&port) {
        return Err("Invalid LAN port".into());
    }
    if let Some(normalized) = normalize_address(address) {
        return Ok(DialEndpoint {
            kind: DialKind::IpLiteral,
            host: normalized,
            port,
        });
    }
    let address = address.strip_suffix('.').unwrap_or(address);
    if !is_dns_name(address) {
        return Err("Invalid LAN endpoint".into());
    }
    Ok(DialEndpoint {
        kind: DialKind::DnsName,
        host: address.to_ascii_lowercase(),
        port,
    })
}

pub fn parse_endpoint(value: &str, default_port: u32) -> Result<(String, u32), String> {
    let target = parse_dial_endpoint(value, default_port)?;
    Ok((target.host, target.port))
}

pub fn random_hex(bytes: usize) -> Result<String, String> {
    let mut data = vec![0u8; bytes];
    getrandom::getrandom(&mut data).map_err(|_| "Random generator failed".to_string())?;
    Ok(hex(&data))
}

pub fn valid_password(password: &str) -> bool {
    password.len() == 6
        && password
            .bytes()
            .all(|byte| PASSWORD_CHARS.contains(byte as char))
}

/// Argon2id (m=19456 KiB, t=2, p=1) with a fresh 16-byte salt.
pub fn hash_device_password(password: &str) -> Result<DevicePasswordRecord, String> {
    let mut salt = [0u8; SALT_BYTES];
    getrandom::getrandom(&mut salt).map_err(|_| "Random generator failed".to_string())?;
    let record = derive_device_password(password, &salt)?;
    Ok(record)
}

fn derive_device_password(
    password: &str,
    salt: &[u8; SALT_BYTES],
) -> Result<DevicePasswordRecord, String> {
    if password.len() > 256 || password.contains('\0') {
        return Err("Invalid LAN password".into());
    }
    let params = argon2::Params::new(19456, 2, 1, Some(DIGEST_BYTES))
        .map_err(|_| "Cannot derive LAN password verifier".to_string())?;
    let argon2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut digest = [0u8; DIGEST_BYTES];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut digest)
        .map_err(|_| "Cannot derive LAN password verifier".to_string())?;
    Ok(DevicePasswordRecord {
        salt: hex(salt),
        hash: format!("{PASSWORD_PREFIX}{}", hex(&digest)),
    })
}

pub fn is_current_verifier(record: &DevicePasswordRecord) -> bool {
    record.hash.starts_with(PASSWORD_PREFIX)
        && unhex(&record.salt, SALT_BYTES).is_some()
        && record
            .hash
            .get(PASSWORD_PREFIX.len()..)
            .is_some_and(|digest| is_hex(digest, DIGEST_BYTES * 2))
}

pub fn verify_device_password(record: &DevicePasswordRecord, password: &str) -> bool {
    if password.len() > 256 || password.contains('\0') || !is_current_verifier(record) {
        return false;
    }
    let Some(salt) = unhex(&record.salt, SALT_BYTES) else {
        return false;
    };
    let Ok(salt) = <[u8; SALT_BYTES]>::try_from(salt) else {
        return false;
    };
    let Ok(computed) = derive_device_password(password, &salt) else {
        return false;
    };
    computed.hash.len() == record.hash.len()
        && computed
            .hash
            .bytes()
            .zip(record.hash.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Six unbiased alphanumeric characters, never all digits.
pub fn generate_password() -> Result<String, String> {
    let limit = 256 - 256 % PASSWORD_ALPHABET.len();
    loop {
        let mut password = String::with_capacity(6);
        while password.len() < 6 {
            let mut byte = [0u8; 1];
            getrandom::getrandom(&mut byte)
                .map_err(|_| "Cannot generate LAN password".to_string())?;
            if (byte[0] as usize) < limit {
                password
                    .push(PASSWORD_ALPHABET[byte[0] as usize % PASSWORD_ALPHABET.len()] as char);
            }
        }
        if !password.bytes().all(|byte| byte.is_ascii_digit()) {
            return Ok(password);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_and_endpoints_parse_like_the_original() {
        assert_eq!(parse_port("52888"), Ok(52888));
        for bad in ["", "0", "65536", "-1", "12x", " 80"] {
            assert!(parse_port(bad).is_err(), "{bad}");
        }
        assert_eq!(format_endpoint("192.0.2.1", 80), "192.0.2.1:80");
        assert_eq!(format_endpoint("::1", 80), "[::1]:80");

        let endpoint = parse_dial_endpoint(" 192.0.2.10:6000 ", 52888).unwrap();
        assert_eq!(endpoint.kind, DialKind::IpLiteral);
        assert_eq!(endpoint.host, "192.0.2.10");
        assert_eq!(endpoint.port, 6000);

        let endpoint = parse_dial_endpoint("[2001:db8::1]:7000", 52888).unwrap();
        assert_eq!(endpoint.host, "2001:db8::1");
        assert_eq!(endpoint.port, 7000);

        let endpoint = parse_dial_endpoint("Host.Example.COM.", 52888).unwrap();
        assert_eq!(endpoint.kind, DialKind::DnsName);
        assert_eq!(endpoint.host, "host.example.com");
        assert_eq!(endpoint.port, 52888);

        for bad in [
            "",
            "[::1]",
            "[::1",
            "[::1]x",
            "host:0",
            "host:70000",
            "a..b",
        ] {
            assert!(parse_dial_endpoint(bad, 52888).is_err(), "{bad}");
        }
        assert_eq!(
            parse_endpoint("example.com:443", 1),
            Ok(("example.com".into(), 443))
        );
    }

    #[test]
    fn dns_names_reject_numeric_and_malformed_labels() {
        assert!(is_dns_name("example.com"));
        assert!(is_dns_name("a-b.example"));
        assert!(!is_dns_name("localhost"));
        assert!(!is_dns_name("example.com."));
        assert!(!is_dns_name("192.168.1.1"));
        assert!(!is_dns_name("0x7f.1"));
        assert!(!is_dns_name("-a.example"));
        assert!(!is_dns_name("a-.example"));
        assert!(!is_dns_name("a_b.example"));
        assert!(!is_dns_name(&format!("{}.com", "a".repeat(64))));
    }

    #[test]
    fn passwords_use_six_ascii_alphanumerics() {
        assert!(valid_password("abc123"));
        assert!(valid_password("123456"));
        for bad in ["abc12", "abc1234", "abc-12", "abc 12", "密码12345"] {
            assert!(!valid_password(bad), "{bad}");
        }
        for _ in 0..8 {
            let password = generate_password().unwrap();
            assert!(valid_password(&password));
            assert!(password.bytes().any(|byte| !byte.is_ascii_digit()));
        }
        assert!(valid_fingerprint(&"a".repeat(64)));
        assert!(!valid_fingerprint(&"A".repeat(64)));
    }

    #[test]
    fn argon2id_verifiers_round_trip_and_reject_wrong_input() {
        let record = hash_device_password("abc123").unwrap();
        assert!(is_current_verifier(&record));
        assert!(record.salt.len() == 32);
        assert!(verify_device_password(&record, "abc123"));
        assert!(!verify_device_password(&record, "abc124"));
        assert!(!verify_device_password(&record, ""));
        let mut corrupt = record.clone();
        corrupt.hash.push('0');
        assert!(!is_current_verifier(&corrupt));
        assert!(!verify_device_password(&corrupt, "abc123"));
        let mut corrupt_salt = record;
        corrupt_salt.salt = "zz".into();
        assert!(!is_current_verifier(&corrupt_salt));
    }
}
