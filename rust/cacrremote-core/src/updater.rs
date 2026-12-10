//! `updater/update_core.*`: signed update envelopes and package verification.
//!
//! The envelope carries the exact signed UTF-8 payload, so it is verified
//! before it is parsed. Error strings are the desktop's, because they reach
//! the update UI.
//!
//! shortcut: `DownloadPackage` needs the HTTP client and proxy route (network
//! unit); `update_controller` drives the job through an `UpdateRuntime` seam
//! whose platform half (helper launch, elevation, install) is unit 8.

use std::io::{Read as _, Write as _};
use std::path::Path;

use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256 as Sha256Digest};

const MAX_ENVELOPE_BYTES: usize = 65_536;
const MAX_PACKAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DOWNLOAD_ORIGIN: &str = "https://github.com/cacr92/CaCrRemote/releases/download";
const RELEASES_PAGE: &str = "https://github.com/cacr92/CaCrRemote/releases/latest";
const READ_BUFFER: usize = 65_536;

pub type UpdateResult<T> = Result<T, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub platform: String,
    pub version: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Public key compiled into the build (empty in development builds).
pub fn public_key() -> &'static str {
    option_env!("CACRREMOTE_UPDATE_PUBLIC_KEY").unwrap_or("")
}

/// Version compiled into the build.
pub fn build_version() -> &'static str {
    option_env!("CACRREMOTE_VERSION").unwrap_or("0.0.0")
}

/// Verify the signed envelope and return the artifact it describes.
pub fn verify_envelope(
    envelope: &str,
    public_key: &str,
    platform: &str,
    current_version: &str,
) -> UpdateResult<Artifact> {
    if envelope.len() > MAX_ENVELOPE_BYTES {
        return Err("Update envelope is too large".to_string());
    }
    let wrapper: Value =
        serde_json::from_str(envelope).map_err(|_| "Invalid update envelope".to_string())?;
    let payload = wrapper
        .get("payload")
        .and_then(Value::as_str)
        .ok_or_else(|| "Invalid update envelope".to_string())?;
    let signature_text = wrapper
        .get("signature")
        .and_then(Value::as_str)
        .ok_or_else(|| "Invalid update envelope".to_string())?;
    let signature = unhex(signature_text, 64)?;
    let key_bytes = unhex(public_key, 32)?;

    let mut key = [0u8; 32];
    key.copy_from_slice(&key_bytes);
    let verifying_key = VerifyingKey::from_bytes(&key)
        .map_err(|_| "Update signature verification failed".to_string())?;
    verifying_key
        .verify(
            payload.as_bytes(),
            &Signature::from_slice(&signature)
                .map_err(|_| "Update signature verification failed".to_string())?,
        )
        .map_err(|_| "Update signature verification failed".to_string())?;

    let value: Value =
        serde_json::from_str(payload).map_err(|_| "Invalid update payload".to_string())?;
    if value.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err("Unsupported update schema".to_string());
    }
    let text = |name: &str| -> UpdateResult<String> {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "Invalid update payload".to_string())
    };
    let size = value
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Invalid package size".to_string())?;
    let artifact = Artifact {
        platform: text("platform")?,
        version: text("version")?,
        filename: text("filename")?,
        url: text("url")?,
        sha256: text("sha256")?,
        size,
    };

    if artifact.platform != platform
        || platform.contains("portable")
        || !cacrremote_wire::app_version::is_valid_app_version(current_version)
        || !cacrremote_wire::app_version::is_valid_app_version(&artifact.version)
        || !cacrremote_wire::app_version::is_newer_version(current_version, &artifact.version)
    {
        return Err("Update platform/version does not match this installation".to_string());
    }
    if artifact.size == 0
        || artifact.size > MAX_PACKAGE_BYTES
        || artifact.filename != expected_filename(platform, &artifact.version)?
        || artifact.url != download_url_for(&artifact.filename, &artifact.version)
    {
        return Err("Invalid update package metadata".to_string());
    }
    unhex(&artifact.sha256, 32)?;
    Ok(artifact)
}

/// Release asset name for a platform.
pub fn expected_filename(platform: &str, version: &str) -> UpdateResult<String> {
    if version.is_empty()
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.' || byte == b'-')
    {
        return Err("Invalid release filename version".to_string());
    }
    let name = match platform {
        "windows-x64" => format!("cacrremote-win-x64-v{version}.exe"),
        "windows-x86" => format!("cacrremote-win-x86-v{version}.exe"),
        "windows-x64-portable" => format!("cacrremote-win-x64-portable-v{version}.zip"),
        "windows-x86-portable" => format!("cacrremote-win-x86-portable-v{version}.zip"),
        "macos-x64" | "macos-arm64" => format!("cacrremote-{platform}-v{version}.pkg"),
        "linux-amd64" | "linux-arm64" => {
            format!("cacrremote-{platform}-v{version}.deb")
        }
        "linux-amd64-virtual-desktop-xfce" => {
            format!("cacrremote-virtual-desktop-xfce-linux-amd64-v{version}.deb")
        }
        "linux-arm64-virtual-desktop-xfce" => {
            format!("cacrremote-virtual-desktop-xfce-linux-arm64-v{version}.deb")
        }
        _ => return Err("Unsupported update platform".to_string()),
    };
    Ok(name)
}

/// Platform key reported in the signed manifest.
pub fn platform_key(executable: &Path, portable: bool) -> String {
    #[cfg(target_os = "windows")]
    {
        let _ = executable;
        if cfg!(target_arch = "x86") {
            if portable {
                "windows-x86-portable".to_string()
            } else {
                "windows-x86".to_string()
            }
        } else if portable {
            "windows-x64-portable".to_string()
        } else {
            "windows-x64".to_string()
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (executable, portable);
        if cfg!(target_arch = "aarch64") {
            "macos-arm64".to_string()
        } else {
            "macos-x64".to_string()
        }
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    {
        let _ = portable;
        let key = if cfg!(target_arch = "aarch64") {
            "linux-arm64"
        } else {
            "linux-amd64"
        };
        match package_name(executable).as_deref() {
            Some("cacrremote") => key.to_string(),
            Some("cacrremote-virtual-desktop-xfce") => format!("{key}-virtual-desktop-xfce"),
            _ => String::new(),
        }
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    {
        let _ = (executable, portable);
        String::new()
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
fn package_name(executable: &Path) -> Option<String> {
    let parent = executable.parent()?;
    let text = std::fs::read_to_string(parent.join("package-name")).ok()?;
    Some(text.lines().next()?.trim().to_string())
}

/// Release asset URL; GitHub attaches assets to the `v{version}` tag.
pub fn download_url_for(filename: &str, version: &str) -> String {
    format!("{DOWNLOAD_ORIGIN}/v{version}/{filename}")
}

/// Direct download link from a release manifest, or the release page.
pub fn download_url(manifest: &str, platform: &str, version: &str) -> String {
    let fallback = || RELEASES_PAGE.to_string();
    let Ok(value) = serde_json::from_str::<Value>(manifest) else {
        return fallback();
    };
    let Some(download) = value.get("downloads").and_then(|value| value.get(platform)) else {
        return fallback();
    };
    let Ok(filename) = expected_filename(platform, version) else {
        return fallback();
    };
    let url = download_url_for(&filename, version);
    if download.get("version") == Some(&json!(version))
        && download.get("filename") == Some(&json!(filename))
        && download.get("url") == Some(&json!(url))
    {
        url
    } else {
        fallback()
    }
}

/// The signed envelope stored in the manifest for this platform.
pub fn signed_download(manifest: &str, platform: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(manifest) else {
        return String::new();
    };
    value
        .get("downloads")
        .and_then(|value| value.get(platform))
        .and_then(|value| value.get("update"))
        .and_then(|value| serde_json::to_string(value).ok())
        .unwrap_or_default()
}

/// Lowercase SHA-256 of a byte string.
pub fn sha256(value: &[u8]) -> String {
    hex(Sha256Digest::digest(value).as_slice())
}

/// Verify that a file matches the artifact's size and digest.
pub fn verify_package(file: &Path, artifact: &Artifact) -> UpdateResult<()> {
    let mut input =
        std::fs::File::open(file).map_err(|_| "Cannot read update package".to_string())?;
    let mut digest = Sha256Digest::new();
    let mut buffer = [0u8; READ_BUFFER];
    let mut total: u64 = 0;
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|_| "Cannot read update package".to_string())?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > artifact.size {
            return Err("Update package size/hash failed".to_string());
        }
        digest.update(&buffer[..read]);
    }
    if total != artifact.size || hex(digest.finalize().as_slice()) != artifact.sha256 {
        return Err("Update package verification failed".to_string());
    }
    Ok(())
}

/// Copy a verified download into the staging directory.
pub fn copy_package(source: &Path, destination: &Path, artifact: &Artifact) -> UpdateResult<()> {
    let mut input =
        std::fs::File::open(source).map_err(|_| "Cannot stage installation package".to_string())?;
    let mut output = std::fs::File::create(destination)
        .map_err(|_| "Cannot stage installation package".to_string())?;
    let mut buffer = [0u8; READ_BUFFER];
    let mut copied: u64 = 0;
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|_| "Cannot stage installation package".to_string())?;
        if read == 0 {
            break;
        }
        let length = read as u64;
        if length > artifact.size - copied {
            return Err("Installation package is too large".to_string());
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| "Cannot write installation package".to_string())?;
        copied += length;
    }
    output
        .flush()
        .map_err(|_| "Cannot write installation package".to_string())?;
    if copied != artifact.size {
        return Err("Installation package is incomplete".to_string());
    }
    verify_package(destination, artifact)
}

/// Read a small text file (update metadata) with a hard size limit.
pub fn read_text(file: &Path, maximum: usize) -> UpdateResult<String> {
    let input = std::fs::File::open(file).map_err(|_| "Cannot read update metadata".to_string())?;
    let mut value = Vec::new();
    input
        .take(maximum as u64 + 1)
        .read_to_end(&mut value)
        .map_err(|_| "Cannot read update metadata".to_string())?;
    if value.len() > maximum {
        return Err("Invalid update metadata size".to_string());
    }
    String::from_utf8(value).map_err(|_| "Invalid update metadata".to_string())
}

pub fn read_text_default(file: &Path) -> UpdateResult<String> {
    read_text(file, MAX_ENVELOPE_BYTES)
}

/// Write update state, replacing the previous contents.
pub fn write_text(file: &Path, text: &str) -> UpdateResult<()> {
    std::fs::write(file, text).map_err(|_| "Cannot write update state".to_string())
}

/// 16 random bytes as lowercase hex.
pub fn random_id() -> UpdateResult<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| "Cannot generate update ID".to_string())?;
    Ok(hex(&bytes))
}

pub fn path_utf8(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Run the three installation steps in the desktop's order; files and the
/// installer are injectable so failure ordering stays testable.
pub fn execute_install(
    verify: impl FnOnce(),
    wait_for_exit: impl FnOnce(),
    install: impl FnOnce(),
) {
    verify();
    wait_for_exit();
    install();
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    text
}

fn unhex(value: &str, size: usize) -> UpdateResult<Vec<u8>> {
    if value.len() != size * 2 {
        return Err("Invalid signature/key size".to_string());
    }
    let mut result = Vec::with_capacity(size);
    for pair in value.as_bytes().chunks(2) {
        let high = digit(pair[0])?;
        let low = digit(pair[1])?;
        result.push(high * 16 + low);
    }
    Ok(result)
}

fn digit(byte: u8) -> UpdateResult<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err("Expected lowercase hexadecimal".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        copy_package, download_url, execute_install, expected_filename, path_utf8, platform_key,
        random_id, read_text, sha256, signed_download, verify_envelope, verify_package, write_text,
        Artifact,
    };
    use ed25519_dalek::{Signer as _, SigningKey};
    use serde_json::json;
    use std::path::PathBuf;

    const PLATFORM: &str = "macos-arm64";

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-update-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn artifact() -> Artifact {
        Artifact {
            platform: PLATFORM.to_string(),
            version: "1.4.0".to_string(),
            filename: "cacrremote-macos-arm64-v1.4.0.pkg".to_string(),
            url: "https://github.com/cacr92/CaCrRemote/releases/download/v1.4.0/cacrremote-macos-arm64-v1.4.0.pkg".to_string(),
            sha256: sha256(b"package"),
            size: 7,
        }
    }

    fn signed(value: serde_json::Value) -> (SigningKey, String) {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let payload = serde_json::to_string(&value).unwrap();
        let signature = key.sign(payload.as_bytes());
        let envelope = json!({
            "payload": payload,
            "signature": hex(&signature.to_bytes()),
        })
        .to_string();
        (key, envelope)
    }

    #[test]
    fn verifies_a_signed_envelope() {
        let artifact = artifact();
        let (key, envelope) = signed(json!({
            "schema": 1,
            "platform": artifact.platform,
            "version": artifact.version,
            "filename": artifact.filename,
            "url": artifact.url,
            "sha256": artifact.sha256,
            "size": artifact.size,
        }));
        let public = hex(&key.verifying_key().to_bytes());
        assert_eq!(
            verify_envelope(&envelope, &public, PLATFORM, "1.3.0").unwrap(),
            artifact
        );
        // Same version and older versions are not updates.
        assert!(verify_envelope(&envelope, &public, PLATFORM, "1.4.0").is_err());
        assert!(verify_envelope(&envelope, &public, PLATFORM, "1.5.0").is_err());
    }

    #[test]
    fn rejects_unsigned_tampered_and_mismatched_envelopes() {
        let artifact = artifact();
        let (key, envelope) = signed(json!({
            "schema": 1,
            "platform": artifact.platform,
            "version": artifact.version,
            "filename": artifact.filename,
            "url": artifact.url,
            "sha256": artifact.sha256,
            "size": artifact.size,
        }));
        let public = hex(&key.verifying_key().to_bytes());
        assert_eq!(
            verify_envelope(&envelope, &"00".repeat(32), PLATFORM, "1.3.0").unwrap_err(),
            "Update signature verification failed"
        );
        let tampered = envelope.replace("1.4.0", "1.4.1");
        assert_eq!(
            verify_envelope(&tampered, &public, PLATFORM, "1.3.0").unwrap_err(),
            "Update signature verification failed"
        );
        assert_eq!(
            verify_envelope(&envelope, &public, "windows-x64", "1.3.0").unwrap_err(),
            "Update platform/version does not match this installation"
        );
        assert_eq!(
            expected_filename(PLATFORM, "1.4/").unwrap_err(),
            "Invalid release filename version"
        );
        assert_eq!(
            expected_filename("plan9-x64", "1.4.0").unwrap_err(),
            "Unsupported update platform"
        );
        assert_eq!(
            verify_envelope(&"x".repeat(65_537), &public, PLATFORM, "1.3.0").unwrap_err(),
            "Update envelope is too large"
        );
    }

    #[test]
    fn rejects_bad_package_metadata() {
        let (key, _) = signed(json!({}));
        let public = hex(&key.verifying_key().to_bytes());
        let base = |patch: serde_json::Value| {
            let mut value = json!({
                "schema": 1,
                "platform": PLATFORM,
                "version": "1.4.0",
                "filename": "cacrremote-macos-arm64-v1.4.0.pkg",
                "url": "https://github.com/cacr92/CaCrRemote/releases/download/v1.4.0/cacrremote-macos-arm64-v1.4.0.pkg",
                "sha256": sha256(b"package"),
                "size": 7,
            });
            if let serde_json::Value::Object(patch) = patch {
                for (key, replacement) in patch {
                    value[key] = replacement;
                }
            }
            value
        };
        for value in [
            base(json!({"schema": 2})),
            base(json!({"size": 0})),
            base(json!({"filename": "other.pkg"})),
            base(json!({"url": "https://example.com/x.pkg"})),
            base(json!({"sha256": "zz"})),
        ] {
            let (_, envelope) = signed(value);
            assert!(verify_envelope(&envelope, &public, PLATFORM, "1.3.0").is_err());
        }
    }

    #[test]
    fn manifests_resolve_to_the_signed_download() {
        let manifest = json!({
            "downloads": {
                PLATFORM: {
                    "version": "1.4.0",
                    "filename": "cacrremote-macos-arm64-v1.4.0.pkg",
                    "url": "https://github.com/cacr92/CaCrRemote/releases/download/v1.4.0/cacrremote-macos-arm64-v1.4.0.pkg",
                    "update": {"payload": "p", "signature": "s"}
                }
            }
        })
        .to_string();
        assert_eq!(
            download_url(&manifest, PLATFORM, "1.4.0"),
            "https://github.com/cacr92/CaCrRemote/releases/download/v1.4.0/cacrremote-macos-arm64-v1.4.0.pkg"
        );
        assert_eq!(
            download_url(&manifest, PLATFORM, "1.5.0"),
            "https://github.com/cacr92/CaCrRemote/releases/latest"
        );
        assert_eq!(
            download_url("not json", PLATFORM, "1.4.0"),
            "https://github.com/cacr92/CaCrRemote/releases/latest"
        );
        assert_eq!(
            signed_download(&manifest, PLATFORM),
            "{\"payload\":\"p\",\"signature\":\"s\"}"
        );
        assert_eq!(signed_download(&manifest, "windows-x64"), "");
    }

    #[test]
    fn package_verification_and_staging_check_size_and_digest() {
        let directory = directory("package");
        let source = directory.join("download.pkg");
        std::fs::write(&source, b"package").unwrap();
        let artifact = artifact();
        verify_package(&source, &artifact).unwrap();

        std::fs::write(&source, b"package!").unwrap();
        assert_eq!(
            verify_package(&source, &artifact).unwrap_err(),
            "Update package size/hash failed"
        );
        std::fs::write(&source, b"pack").unwrap();
        assert_eq!(
            verify_package(&source, &artifact).unwrap_err(),
            "Update package verification failed"
        );
        assert_eq!(
            verify_package(&directory.join("missing"), &artifact).unwrap_err(),
            "Cannot read update package"
        );

        std::fs::write(&source, b"package").unwrap();
        let staged = directory.join("staged.pkg");
        copy_package(&source, &staged, &artifact).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"package");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn text_helpers_round_trip_and_enforce_the_limit() {
        let directory = directory("text");
        let file = directory.join("request.json");
        write_text(&file, "hello").unwrap();
        assert_eq!(read_text(&file, 5).unwrap(), "hello");
        assert_eq!(
            read_text(&file, 4).unwrap_err(),
            "Invalid update metadata size"
        );
        assert_eq!(
            read_text(&directory.join("missing"), 5).unwrap_err(),
            "Cannot read update metadata"
        );
        let id = random_id().unwrap();
        assert_eq!(id.len(), 32);
        assert!(id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_eq!(path_utf8(&file), file.to_string_lossy());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn hashes_and_platform_keys_match_the_release_naming() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            expected_filename("windows-x64", "2.0.0").unwrap(),
            "cacrremote-win-x64-v2.0.0.exe"
        );
        assert_eq!(
            expected_filename("linux-amd64-virtual-desktop-xfce", "2.0.0").unwrap(),
            "cacrremote-virtual-desktop-xfce-linux-amd64-v2.0.0.deb"
        );
        let key = platform_key(&PathBuf::from("/app/cacrremote"), false);
        assert!(key == "macos-arm64" || key == "macos-x64");
    }

    #[test]
    fn install_actions_run_in_order_and_stop_on_failure() {
        let order = std::cell::RefCell::new(Vec::new());
        execute_install(
            || order.borrow_mut().push("verify"),
            || order.borrow_mut().push("wait"),
            || order.borrow_mut().push("install"),
        );
        assert_eq!(*order.borrow(), ["verify", "wait", "install"]);

        let outcome = std::panic::catch_unwind(|| {
            execute_install(
                || panic!("verify failed"),
                || panic!("must not wait"),
                || panic!("must not install"),
            );
        });
        assert!(outcome.is_err());
    }
}
