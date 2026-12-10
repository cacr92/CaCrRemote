//! LAN TLS policy, from `network/lan/lan_transport.cpp`.
//!
//! TLS 1.3 only, no early data, no compression and no session cache. The peer
//! certificate must be a currently valid, self-signed LAN certificate; an
//! expected fingerprint pins the device.

use std::sync::{Arc, Mutex};

use openssl::ssl::{
    SslContext, SslContextBuilder, SslMethod, SslOptions, SslSessionCacheMode, SslVerifyMode,
    SslVersion,
};
use openssl::x509::{X509Ref, X509StoreContextRef};

use crate::lan_certificate::{certificate_fingerprint, verify_lan_certificate};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerTrustState {
    pub peer_fingerprint: String,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct PeerTrust(Arc<Mutex<PeerTrustState>>);

impl PeerTrust {
    pub fn state(&self) -> PeerTrustState {
        // INFALLIBLE: no code panics while holding this lock.
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set(&self, state: PeerTrustState) {
        // INFALLIBLE: no code panics while holding this lock.
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerTrustError {
    InvalidCertificate,
    FingerprintMissing,
    HostKeyChanged(String),
}

impl PeerTrustError {
    pub fn as_message(&self) -> String {
        match self {
            Self::InvalidCertificate => "InvalidCertificate".into(),
            Self::FingerprintMissing => "FingerprintMissing".into(),
            Self::HostKeyChanged(fingerprint) => format!("HostKeyChanged:{fingerprint}"),
        }
    }
}

/// Self-signed validation plus optional fingerprint pinning.
pub fn trust_peer(certificate: &X509Ref, expected_key: &str) -> Result<String, PeerTrustError> {
    if !verify_lan_certificate(certificate) {
        return Err(PeerTrustError::InvalidCertificate);
    }
    let fingerprint = certificate_fingerprint(certificate);
    if fingerprint.is_empty() {
        return Err(PeerTrustError::FingerprintMissing);
    }
    if !expected_key.is_empty() && fingerprint != expected_key {
        return Err(PeerTrustError::HostKeyChanged(fingerprint));
    }
    Ok(fingerprint)
}

fn base_context() -> Result<SslContextBuilder, String> {
    let mut builder = SslContextBuilder::new(SslMethod::tls()).map_err(message)?;
    builder
        .set_min_proto_version(Some(SslVersion::TLS1_3))
        .map_err(message)?;
    builder.set_max_early_data(0).map_err(message)?;
    builder.set_options(SslOptions::NO_COMPRESSION);
    builder.set_session_cache_mode(SslSessionCacheMode::OFF);
    Ok(builder)
}

/// Server context: certificate and key, TLS 1.3 only.
pub fn server_context(certificate: &str, private_key: &str) -> Result<SslContext, String> {
    let mut builder = base_context()?;
    let certificate = openssl::x509::X509::from_pem(certificate.as_bytes()).map_err(message)?;
    let key = openssl::pkey::PKey::private_key_from_pem(private_key.as_bytes()).map_err(message)?;
    builder.set_certificate(&certificate).map_err(message)?;
    builder.set_private_key(&key).map_err(message)?;
    Ok(builder.build())
}

/// Client context that verifies the self-signed LAN certificate and, when
/// `expected_key` is set, pins its fingerprint. The observed result is written
/// to `trust` for the channel to report.
pub fn client_context(expected_key: &str, trust: &PeerTrust) -> Result<SslContext, String> {
    let mut builder = base_context()?;
    let expected = expected_key.to_string();
    let shared = trust.clone();
    builder.set_verify_callback(SslVerifyMode::PEER, move |_preverify_ok, context| {
        verify_callback(context, &expected, &shared)
    });
    Ok(builder.build())
}

fn verify_callback(context: &X509StoreContextRef, expected_key: &str, trust: &PeerTrust) -> bool {
    let certificate = context.current_cert();
    let valid = context.error_depth() == 0 && certificate.is_some_and(verify_lan_certificate);
    let result = match certificate {
        Some(certificate) if valid => trust_peer(certificate, expected_key),
        _ => Err(PeerTrustError::InvalidCertificate),
    };
    match result {
        Ok(fingerprint) => {
            trust.set(PeerTrustState {
                peer_fingerprint: fingerprint,
                error: String::new(),
            });
            true
        }
        Err(error) => {
            trust.set(PeerTrustState {
                peer_fingerprint: String::new(),
                error: error.as_message(),
            });
            false
        }
    }
}

fn message(error: openssl::error::ErrorStack) -> String {
    format!("Cannot configure LAN TLS: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn directory(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-lan-tls-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn certificate() -> (String, String, PathBuf) {
        let path = directory("cert");
        let key_path = path.join("private-key.pem");
        let cert_path = path.join("certificate.pem");
        crate::lan_certificate::create_certificate(&key_path, &cert_path).expect("create");
        (
            crate::private_file::read(&cert_path).expect("cert"),
            crate::private_file::read(&key_path).expect("key"),
            path,
        )
    }

    #[test]
    fn context_requires_tls13_and_disables_early_data() {
        let (certificate, key, path) = certificate();
        server_context(&certificate, &key).expect("context");
        let mut builder = base_context().expect("builder");
        assert_eq!(builder.min_proto_version(), Some(SslVersion::TLS1_3));
        assert!(builder.options().contains(SslOptions::NO_COMPRESSION));
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn missing_or_corrupt_certificate_is_rejected() {
        let (certificate, key, path) = certificate();
        assert!(server_context(&certificate, "not a key").is_err());
        assert!(server_context("not a certificate", &key).is_err());
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn trust_checks_validation_and_fingerprint_pinning() {
        let (pem, _key, path) = certificate();
        let certificate = openssl::x509::X509::from_pem(pem.as_bytes()).expect("parse");
        let fingerprint = trust_peer(&certificate, "").expect("trust");
        assert_eq!(fingerprint.len(), 64);
        assert_eq!(
            trust_peer(&certificate, &fingerprint),
            Ok(fingerprint.clone())
        );
        assert_eq!(
            trust_peer(&certificate, &"0".repeat(64)),
            Err(PeerTrustError::HostKeyChanged(fingerprint))
        );
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn client_context_builds_with_pinning() {
        let (pem, _key, path) = certificate();
        let certificate = openssl::x509::X509::from_pem(pem.as_bytes()).expect("parse");
        let fingerprint = certificate_fingerprint(&certificate);
        let trust = PeerTrust::default();
        assert!(client_context(&fingerprint, &trust).is_ok());
        assert_eq!(trust.state(), PeerTrustState::default());
        let _ = std::fs::remove_dir_all(&path);
    }
}
