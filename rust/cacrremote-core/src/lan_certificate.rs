//! LAN self-signed certificate, from `network/lan/lan_identity.cpp`.
//!
//! EC P-256 self-signed server certificate, SHA-256 public-key fingerprint and
//! the validation the identity store applies before trusting a stored file.

use std::cmp::Ordering;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use openssl::asn1::Asn1Time;
use openssl::bn::BigNum;
use openssl::ec::{EcGroup, EcKey};
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::PKey;
use openssl::x509::extension::{BasicConstraints, ExtendedKeyUsage, KeyUsage};
use openssl::x509::{X509NameBuilder, X509Ref, X509};
use sha2::{Digest, Sha256};

use crate::lan_identity_store::IdentityFiles;
use crate::private_file;

const CN: &str = "CaCrRemote LAN";
const LIFETIME_SECONDS: i64 = 10 * 365 * 86_400;
const BACKDATE_SECONDS: i64 = 300;

/// Self-signed certificate; both files are owner-only.
pub fn create_certificate(private_key_path: &Path, certificate_path: &Path) -> Result<(), String> {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).map_err(message)?;
    let key = PKey::from_ec_key(EcKey::generate(&group).map_err(message)?).map_err(message)?;
    let mut builder = X509::builder().map_err(message)?;
    builder.set_version(2).map_err(message)?;
    let serial = BigNum::from_u32(1)
        .and_then(|serial| serial.to_asn1_integer())
        .map_err(message)?;
    builder.set_serial_number(&serial).map_err(message)?;
    let now = unix_now();
    let not_before = Asn1Time::from_unix(now - BACKDATE_SECONDS).map_err(message)?;
    builder.set_not_before(&not_before).map_err(message)?;
    let not_after = Asn1Time::from_unix(now + LIFETIME_SECONDS).map_err(message)?;
    builder.set_not_after(&not_after).map_err(message)?;
    builder.set_pubkey(&key).map_err(message)?;
    let mut name = X509NameBuilder::new().map_err(message)?;
    name.append_entry_by_text("CN", CN).map_err(message)?;
    let name = name.build();
    builder.set_subject_name(&name).map_err(message)?;
    builder.set_issuer_name(&name).map_err(message)?;
    builder
        .append_extension(
            BasicConstraints::new()
                .critical()
                .build()
                .map_err(message)?,
        )
        .map_err(message)?;
    builder
        .append_extension(
            KeyUsage::new()
                .critical()
                .digital_signature()
                .build()
                .map_err(message)?,
        )
        .map_err(message)?;
    builder
        .append_extension(
            ExtendedKeyUsage::new()
                .server_auth()
                .build()
                .map_err(message)?,
        )
        .map_err(message)?;
    builder
        .sign(&key, MessageDigest::sha256())
        .map_err(message)?;
    let certificate = builder.build();
    let secret = key.private_key_to_pem_pkcs8().map_err(message)?;
    private_file::write(private_key_path, &String::from_utf8_lossy(&secret))
        .map_err(|_| "Cannot encode private key".to_string())?;
    let pem = certificate.to_pem().map_err(message)?;
    private_file::write(certificate_path, &String::from_utf8_lossy(&pem))
        .map_err(|_| "Cannot encode certificate".to_string())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

fn message(error: openssl::error::ErrorStack) -> String {
    format!("Cannot generate LAN identity: {error}")
}

/// SHA-256 of the DER SubjectPublicKeyInfo, lowercase hex.
pub fn certificate_fingerprint(certificate: &X509Ref) -> String {
    let Ok(public_key) = certificate.public_key() else {
        return String::new();
    };
    let Ok(der) = public_key.public_key_to_der() else {
        return String::new();
    };
    let digest = Sha256::digest(der);
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Still valid, self-signed by its own key, and usable for server auth.
pub fn verify_lan_certificate(certificate: &X509Ref) -> bool {
    let Ok(now) = Asn1Time::from_unix(unix_now()) else {
        return false;
    };
    let Ok(before) = certificate.not_before().compare(&now) else {
        return false;
    };
    let Ok(after) = certificate.not_after().compare(&now) else {
        return false;
    };
    let Ok(public_key) = certificate.public_key() else {
        return false;
    };
    before == Ordering::Less
        && after == Ordering::Greater
        && certificate.verify(&public_key).unwrap_or(false)
        && certificate
            .extended_key_usage()
            .is_some_and(|usage| usage.contains(openssl::x509::X509ExtendedKeyUsage::SSL_SERVER))
        && certificate
            .key_usage()
            .is_some_and(|usage| usage.contains(openssl::x509::X509KeyUsage::DIGITAL_SIGNATURE))
}

/// Loads both PEM files and checks the certificate against its private key.
pub fn load_identity(private_key_path: &Path, certificate_path: &Path) -> Result<X509, String> {
    let pem = private_file::read(certificate_path)
        .map_err(|_| "LAN certificate invalid or expired".to_string())?;
    let certificate = X509::from_pem(pem.as_bytes())
        .map_err(|_| "LAN certificate invalid or expired".to_string())?;
    if !verify_lan_certificate(&certificate) {
        return Err("LAN certificate invalid or expired".into());
    }
    let secret = private_file::read(private_key_path)
        .map_err(|_| "LAN private key does not match certificate".to_string())?;
    let key = PKey::private_key_from_pem(secret.as_bytes())
        .map_err(|_| "LAN private key does not match certificate".to_string())?;
    let public = certificate
        .public_key()
        .map_err(|_| "LAN private key does not match certificate".to_string())?;
    if !public.public_eq(&key) {
        return Err("LAN private key does not match certificate".into());
    }
    Ok(certificate)
}

/// The default [`IdentityFiles`] implementation.
#[derive(Default)]
pub struct OpenSslIdentityFiles;

impl IdentityFiles for OpenSslIdentityFiles {
    fn create(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String> {
        create_certificate(private_key, certificate)
    }

    fn verify(&mut self, private_key: &Path, certificate: &Path) -> Result<(), String> {
        load_identity(private_key, certificate).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn directory(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-lan-cert-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn creates_a_valid_self_signed_server_certificate() {
        let path = directory("create");
        let key = path.join("private-key.pem");
        let cert_path = path.join("certificate.pem");
        create_certificate(&key, &cert_path).expect("create");
        let certificate = load_identity(&key, &cert_path).expect("load");
        assert!(verify_lan_certificate(&certificate));
        let fingerprint = certificate_fingerprint(&certificate);
        assert_eq!(fingerprint.len(), 64);
        assert!(fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(certificate_fingerprint(&certificate), fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for file in [&key, &cert_path] {
                let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn a_foreign_key_is_rejected() {
        let first = directory("first");
        let second = directory("second");
        create_certificate(
            &first.join("private-key.pem"),
            &first.join("certificate.pem"),
        )
        .expect("first");
        create_certificate(
            &second.join("private-key.pem"),
            &second.join("certificate.pem"),
        )
        .expect("second");
        assert_eq!(
            load_identity(
                &second.join("private-key.pem"),
                &first.join("certificate.pem")
            ),
            Err("LAN private key does not match certificate".into())
        );
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn garbage_and_tampered_pem_are_rejected() {
        let path = directory("garbage");
        let key = path.join("private-key.pem");
        let cert_path = path.join("certificate.pem");
        private_file::write(&cert_path, "not a certificate").unwrap();
        private_file::write(&key, "not a key").unwrap();
        assert!(load_identity(&key, &cert_path).is_err());

        create_certificate(&key, &cert_path).expect("create");
        let pem = private_file::read(&cert_path).unwrap();
        let mut lines: Vec<&str> = pem.lines().collect();
        let index = lines.len() / 2;
        lines[index] = "AAAA";
        let tampered = lines.join("\n");
        private_file::write(&cert_path, &tampered).unwrap();
        assert!(load_identity(&key, &cert_path).is_err());
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn identity_store_uses_the_real_certificate() {
        let path = directory("store");
        let identity = crate::lan_identity_store::LanIdentity::open(&path).expect("open");
        assert_eq!(identity.id().len(), 32);
        assert!(identity.certificate().exists());
        let reloaded = crate::lan_identity_store::LanIdentity::open(&path).expect("reload");
        assert_eq!(reloaded.id(), identity.id());
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn identity_files_hook_round_trips() {
        let path = directory("hook");
        let mut files = OpenSslIdentityFiles;
        files
            .create(&path.join("private-key.pem"), &path.join("certificate.pem"))
            .expect("create");
        files
            .verify(&path.join("private-key.pem"), &path.join("certificate.pem"))
            .expect("verify");
        let _ = std::fs::remove_dir_all(&path);
    }
}
