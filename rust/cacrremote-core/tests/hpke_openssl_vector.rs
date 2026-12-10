//! Vector produced by OpenSSL 4.1 `OSSL_HPKE_seal` with the suite the desktop
//! uses (X25519, HKDF-SHA256, AES-128-GCM, base mode).

use cacrremote_core::hpke;

const INFO: &str = r#"["cacrremote.windows-unlock.v2","nonce123","hostkey456","recipient789","S-1-5-21-1","route-a"]"#;

fn secret() -> [u8; 32] {
    let mut secret = [0u8; 32];
    for (index, byte) in secret.iter_mut().enumerate() {
        *byte = index as u8 + 1;
    }
    secret
}

#[test]
fn opens_an_openssl_sealed_payload() {
    // OSSL_HPKE_keygen for the secret above.
    assert_eq!(
        hpke::hex_encode(
            &x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret())).to_bytes()
        ),
        "07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c"
    );
    assert_eq!(
        hpke::open(
            &secret(),
            "6804d80b2e83b0409fc676ce04f940f155c9504b80de5a371e91a0c029b51c50",
            INFO,
            "2fd2d0881ad1d96d1be3709482ba951350815665b6af57",
        )
        .as_deref(),
        Some("hunter2")
    );
}

#[test]
fn rust_seal_uses_the_same_suite() {
    let (enc, ciphertext) = hpke::seal(
        "07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c",
        INFO,
        "hunter2",
    )
    .expect("seal");
    assert_eq!(
        hpke::open(&secret(), &enc, INFO, &ciphertext).as_deref(),
        Some("hunter2")
    );
}
