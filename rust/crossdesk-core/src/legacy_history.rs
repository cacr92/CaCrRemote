//! Legacy thumbnail filenames, from `apps/desktop/src/thumbnail/thumbnail.cpp`.
//!
//! Pre-JSON history used the file name itself: nine digits, a `Y`/`N`
//! remembered-password flag, the host name, and for remembered entries an `@` plus one
//! AES-128-CBC block of the connection password.

use openssl::symm::{decrypt, Cipher};

use crate::recent_connection_ids::is_legacy_filename;

pub const BLOCK_BYTES: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyHistoryRecord {
    pub remote_id: String,
    pub host_name: String,
    pub remembered: bool,
    pub password: String,
}

/// Decrypts one AES-128-CBC block. Older JSON writers kept the hex encoder's
/// terminating NUL; legacy filenames omit it. Every supported connection
/// password fits one block, so anything else is empty.
pub fn decrypt_legacy_password(hex: &str, key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let text = hex.strip_suffix('\0').unwrap_or(hex);
    if text.len() != 2 * BLOCK_BYTES {
        return Vec::new();
    }
    let mut cipher = Vec::with_capacity(BLOCK_BYTES);
    let bytes = text.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let (Some(high), Some(low)) = (hex_value(pair[0]), hex_value(pair[1])) else {
            return Vec::new();
        };
        cipher.push((high << 4) | low);
    }
    decrypt(Cipher::aes_128_cbc(), key, Some(iv), &cipher).unwrap_or_default()
}

/// `ReadLegacyFilename`. A remembered password must decrypt and then look like
/// a cloud password: non-empty, at most six bytes, no NUL.
pub fn parse_legacy_filename(
    name: &str,
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Option<LegacyHistoryRecord> {
    if !is_legacy_filename(name) {
        return None;
    }
    let remembered = name.as_bytes()[9] == b'Y';
    let separator = if remembered {
        name[10..].find('@').map(|at| at + 10)
    } else {
        None
    };
    let host_name = match separator {
        Some(at) => &name[10..at],
        None => &name[10..],
    };
    let mut record = LegacyHistoryRecord {
        remote_id: name[..9].to_string(),
        host_name: host_name.to_string(),
        remembered,
        password: String::new(),
    };
    if !remembered {
        return Some(record);
    }
    let at = separator?;
    let decrypted = decrypt_legacy_password(&name[at + 1..], key, iv);
    if decrypted.is_empty() || decrypted.len() > 6 || decrypted.contains(&0) {
        return None;
    }
    record.password = String::from_utf8(decrypted).ok()?;
    Some(record)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openssl::symm::{encrypt, Cipher};

    const KEY: [u8; 16] = *b"0123456789abcdef";
    const IV: [u8; 16] = *b"fedcba9876543210";

    fn encrypt_hex(text: &[u8]) -> String {
        let mut encrypted = encrypt(Cipher::aes_128_cbc(), &KEY, Some(&IV), text).expect("encrypt");
        let mut hex = String::with_capacity(encrypted.len() * 2);
        for byte in &encrypted {
            hex.push_str(&format!("{byte:02x}"));
        }
        encrypted.clear();
        hex
    }

    #[test]
    fn decrypts_one_padded_block_and_accepts_a_trailing_nul() {
        let hex = encrypt_hex(b"1234");
        assert_eq!(decrypt_legacy_password(&hex, &KEY, &IV), b"1234");
        assert_eq!(
            decrypt_legacy_password(&format!("{hex}\0"), &KEY, &IV),
            b"1234"
        );
        assert_eq!(
            decrypt_legacy_password(&hex.to_uppercase(), &KEY, &IV),
            b"1234"
        );
    }

    #[test]
    fn rejects_bad_length_hex_and_corrupt_ciphertext() {
        assert!(decrypt_legacy_password("00", &KEY, &IV).is_empty());
        assert!(decrypt_legacy_password(&"0".repeat(31), &KEY, &IV).is_empty());
        assert!(decrypt_legacy_password(&"z".repeat(32), &KEY, &IV).is_empty());
        // Wrong key yields an invalid padding block.
        let hex = encrypt_hex(b"1234");
        let wrong = *b"abcdef0123456789";
        assert!(decrypt_legacy_password(&hex, &wrong, &IV).is_empty());
    }

    #[test]
    fn parses_remembered_and_plain_legacy_names() {
        let plain = parse_legacy_filename("123456789NMy Mac", &KEY, &IV).expect("plain");
        assert_eq!(plain.remote_id, "123456789");
        assert_eq!(plain.host_name, "My Mac");
        assert!(!plain.remembered);
        assert!(plain.password.is_empty());

        let hex = encrypt_hex(b"pass12");
        let name = format!("123456789YHost@{hex}");
        let remembered = parse_legacy_filename(&name, &KEY, &IV).expect("remembered");
        assert_eq!(remembered.host_name, "Host");
        assert!(remembered.remembered);
        assert_eq!(remembered.password, "pass12");

        // Host names may contain spaces, but the flag decides whether `@` and
        // the password tail are expected.
        let plain = parse_legacy_filename("123456789NOffice@home", &KEY, &IV).expect("plain");
        assert_eq!(plain.host_name, "Office@home");
    }

    #[test]
    fn rejects_malformed_remembered_names_and_passwords() {
        assert!(parse_legacy_filename("12345678XHost", &KEY, &IV).is_none());
        assert!(parse_legacy_filename("123456789YHost", &KEY, &IV).is_none());
        // Empty, too long, or NUL-containing plaintext is not a password.
        for invalid in [
            b"".as_slice(),
            b"1234567".as_slice(),
            b"12\x0034".as_slice(),
        ] {
            let name = format!("123456789YHost@{}", encrypt_hex(invalid));
            assert!(parse_legacy_filename(&name, &KEY, &IV).is_none());
        }
        // A wrong key corrupts the block, so the name is not imported.
        let name = format!("123456789YHost@{}", encrypt_hex(b"pw"));
        let wrong = *b"abcdef0123456789";
        assert!(parse_legacy_filename(&name, &wrong, &IV).is_none());
    }
}
