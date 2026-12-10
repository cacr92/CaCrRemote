//! RFC 9180 base-mode HPKE for the unlock handshake
//! (`OSSL_HPKE_KEM_ID_X25519`, `HKDF-SHA256`, `AES-GCM-128`).
//!
//! One seal per exchange, so the sequence number is always zero.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use hkdf::{Hkdf, HkdfExtract};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

const KEM_ID: u16 = 0x0020;
const KDF_ID: u16 = 0x0001;
const AEAD_ID: u16 = 0x0001;
const NSECRET: usize = 32;
const NKEY: usize = 16;
const NNONCE: usize = 12;

fn kem_suite_id() -> Vec<u8> {
    let mut suite = b"KEM".to_vec();
    suite.extend_from_slice(&KEM_ID.to_be_bytes());
    suite
}

fn hpke_suite_id() -> Vec<u8> {
    let mut suite = b"HPKE".to_vec();
    suite.extend_from_slice(&KEM_ID.to_be_bytes());
    suite.extend_from_slice(&KDF_ID.to_be_bytes());
    suite.extend_from_slice(&AEAD_ID.to_be_bytes());
    suite
}

fn labeled_extract(salt: &[u8], suite_id: &[u8], label: &str, ikm: &[u8]) -> [u8; 32] {
    let mut input = b"HPKE-v1".to_vec();
    input.extend_from_slice(suite_id);
    input.extend_from_slice(label.as_bytes());
    input.extend_from_slice(ikm);
    let mut extract = HkdfExtract::<Sha256>::new(Some(salt));
    extract.input_ikm(&input);
    let (prk, _) = extract.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&prk);
    out
}

fn labeled_expand(
    prk: &[u8; 32],
    suite_id: &[u8],
    label: &str,
    info: &[u8],
    length: usize,
) -> Vec<u8> {
    let mut labeled_info = (length as u16).to_be_bytes().to_vec();
    labeled_info.extend_from_slice(b"HPKE-v1");
    labeled_info.extend_from_slice(suite_id);
    labeled_info.extend_from_slice(label.as_bytes());
    labeled_info.extend_from_slice(info);
    let hkdf = Hkdf::<Sha256>::from_prk(prk).expect("prk is 32 bytes");
    let mut out = vec![0u8; length];
    hkdf.expand(&labeled_info, &mut out)
        .expect("HPKE output lengths fit HKDF");
    out
}

/// DHKEM(X25519): `ExtractAndExpand` over the raw DH and `enc || pkR`.
fn extract_and_expand(dh: &[u8], kem_context: &[u8]) -> [u8; NSECRET] {
    let suite = kem_suite_id();
    let eae_prk = labeled_extract(b"", &suite, "eae_prk", dh);
    let mut secret = [0u8; NSECRET];
    secret.copy_from_slice(&labeled_expand(
        &eae_prk,
        &suite,
        "shared_secret",
        kem_context,
        NSECRET,
    ));
    secret
}

fn key_schedule(shared_secret: &[u8; NSECRET], info: &[u8]) -> ([u8; NKEY], [u8; NNONCE]) {
    let suite = hpke_suite_id();
    let psk_id_hash = labeled_extract(b"", &suite, "psk_id_hash", b"");
    let info_hash = labeled_extract(b"", &suite, "info_hash", info);
    let mut context = Vec::with_capacity(1 + 32 + 32);
    context.push(0x00); // Base mode.
    context.extend_from_slice(&psk_id_hash);
    context.extend_from_slice(&info_hash);

    let secret = labeled_extract(shared_secret, &suite, "secret", b"");
    let mut key = [0u8; NKEY];
    key.copy_from_slice(&labeled_expand(&secret, &suite, "key", &context, NKEY));
    let mut nonce = [0u8; NNONCE];
    nonce.copy_from_slice(&labeled_expand(
        &secret,
        &suite,
        "base_nonce",
        &context,
        NNONCE,
    ));
    (key, nonce)
}

pub struct KeyPair {
    pub secret: [u8; 32],
    pub public: [u8; 32],
}

/// `Generate`: a fresh recipient key pair.
pub fn generate() -> Result<KeyPair, getrandom::Error> {
    let mut secret = [0u8; 32];
    getrandom::getrandom(&mut secret)?;
    let public = PublicKey::from(&StaticSecret::from(secret)).to_bytes();
    Ok(KeyPair { secret, public })
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Matches the source's decoder: lowercase hex only, exact even length.
pub fn hex_decode(text: &str, min: usize, max: usize) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let size = text.len() / 2;
    if size < min || size > max {
        return None;
    }
    let mut out = Vec::with_capacity(size);
    for pair in text.as_bytes().chunks_exact(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        out.push(high * 16 + low);
    }
    Some(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// `Seal`: returns `(enc, ciphertext)` in the wire's lowercase hex.
pub fn seal(recipient_public_hex: &str, info: &str, plaintext: &str) -> Option<(String, String)> {
    let plaintext = plaintext.as_bytes();
    if plaintext.is_empty() || plaintext.len() > 1024 || plaintext.contains(&0) {
        return None;
    }
    let recipient = hex_decode(recipient_public_hex, 32, 32)?;
    let recipient = PublicKey::from(<[u8; 32]>::try_from(recipient).ok()?);

    let mut ephemeral = [0u8; 32];
    getrandom::getrandom(&mut ephemeral).ok()?;
    let ephemeral = StaticSecret::from(ephemeral);
    let enc = PublicKey::from(&ephemeral).to_bytes();
    let dh = ephemeral.diffie_hellman(&recipient);

    let mut kem_context = enc.to_vec();
    kem_context.extend_from_slice(recipient.as_bytes());
    let shared_secret = extract_and_expand(dh.as_bytes(), &kem_context);
    let (key, nonce) = key_schedule(&shared_secret, info.as_bytes());

    let cipher = Aes128Gcm::new_from_slice(&key).ok()?;
    let ciphertext = cipher.encrypt(Nonce::from_slice(&nonce), plaintext).ok()?;
    Some((hex_encode(&enc), hex_encode(&ciphertext)))
}

/// `Open`: the source accepts 17..=1040 ciphertext bytes and rejects an empty
/// or NUL-bearing secret.
pub fn open(secret: &[u8; 32], enc_hex: &str, info: &str, ciphertext_hex: &str) -> Option<String> {
    let enc = hex_decode(enc_hex, 32, 32)?;
    let ciphertext = hex_decode(ciphertext_hex, 17, 1040)?;
    let enc: [u8; 32] = enc.try_into().ok()?;

    let recipient = StaticSecret::from(*secret);
    let dh = recipient.diffie_hellman(&PublicKey::from(enc));

    let mut kem_context = enc.to_vec();
    kem_context.extend_from_slice(PublicKey::from(&recipient).as_bytes());
    let shared_secret = extract_and_expand(dh.as_bytes(), &kem_context);
    let (key, nonce) = key_schedule(&shared_secret, info.as_bytes());

    let cipher = Aes128Gcm::new_from_slice(&key).ok()?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_slice())
        .ok()?;
    if plaintext.is_empty() || plaintext.contains(&0) {
        return None;
    }
    String::from_utf8(plaintext).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_matches_the_peer_info() {
        let recipient = generate().expect("keygen");
        let info = r#"["cacrremote.windows-unlock.v2","n","h","pub","S-1-5","route"]"#;
        let (enc, ciphertext) =
            seal(&hex_encode(&recipient.public), info, "hunter2").expect("seal");
        assert_eq!(enc.len(), 64);
        assert_eq!(ciphertext.len(), 2 * (7 + 16));
        assert_eq!(
            open(&recipient.secret, &enc, info, &ciphertext).as_deref(),
            Some("hunter2")
        );
        // A different info (route/nonce) fails authentication.
        assert_eq!(open(&recipient.secret, &enc, "[]", &ciphertext), None);
        // A different recipient key fails too.
        let other = generate().expect("keygen");
        assert_eq!(open(&other.secret, &enc, info, &ciphertext), None);
    }

    #[test]
    fn sealing_rejects_invalid_inputs() {
        let recipient = generate().expect("keygen");
        let public = hex_encode(&recipient.public);
        assert!(seal(&public, "[]", "").is_none());
        assert!(seal(&public, "[]", "a\0b").is_none());
        assert!(seal(&public, "[]", &"a".repeat(1025)).is_none());
        assert!(seal(&public.to_uppercase(), "[]", "x").is_none());
        assert!(seal("00", "[]", "x").is_none());
        assert!(seal(&public, "[]", &"a".repeat(1024)).is_some());
    }

    #[test]
    fn opening_rejects_malformed_payloads() {
        let recipient = generate().expect("keygen");
        let info = "[]";
        let (enc, ciphertext) = seal(&hex_encode(&recipient.public), info, "secret").expect("seal");
        assert_eq!(open(&recipient.secret, &enc, info, &ciphertext[..32]), None);
        assert_eq!(open(&recipient.secret, &enc[..62], info, &ciphertext), None);
        assert_eq!(
            open(&recipient.secret, &enc, info, &ciphertext.to_uppercase()),
            None
        );
    }

    #[test]
    fn hex_helpers_are_strict() {
        assert_eq!(hex_decode("00ff", 2, 2), Some(vec![0, 255]));
        assert_eq!(hex_decode("0", 0, 1), None);
        assert_eq!(hex_decode("0g", 1, 1), None);
        assert_eq!(hex_encode(&[0, 0xab]), "00ab");
    }
}
