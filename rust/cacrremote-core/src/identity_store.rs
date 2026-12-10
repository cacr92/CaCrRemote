//! `gui/runtime/device_identity_store.*`: trusted-device signing keys.
//!
//! The document lives in the user's trusted-device directory as a private
//! 0600 file. Reads lock the stable `identity.json.lock` inode (0600, no
//! symlinks) and validate the document; updates re-read, mutate, then replace
//! atomically only when the content changed.
//!
//! shortcut: the Windows `LockFileEx`/reparse-point path lands with the
//! platform unit; non-Unix targets report the store as unavailable.

use std::path::Path;

use serde_json::Value;

use crate::private_file::{self, PrivateFileError};

const IDENTITY_FILE: &str = "identity.json";
const LOCK_FILE: &str = "identity.json.lock";
const MAX_BYTES: usize = 64 * 1024;

/// Read the current document; `Ok(None)` means no identity file yet (a legacy
/// installation that has not migrated).
pub fn read(directory: &Path) -> Result<Option<Value>, String> {
    #[cfg(unix)]
    {
        private_file::ensure_directory(directory, true).map_err(unavailable_or_invalid)?;
        let _lock = StoreLock::acquire(&directory.join(LOCK_FILE))?;
        read_locked(directory)
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Err(unavailable().to_string())
    }
}

/// Apply `update` under the store lock and persist the result.
pub fn update(directory: &Path, apply: impl FnOnce(&mut Value, bool)) -> Result<(), String> {
    #[cfg(unix)]
    {
        private_file::ensure_directory(directory, true).map_err(unavailable_or_invalid)?;
        let _lock = StoreLock::acquire(&directory.join(LOCK_FILE))?;
        let previous = read_locked(directory)?;
        let mut saved = previous
            .clone()
            .unwrap_or_else(|| serde_json::json!({"version": 1}));
        let before = serde_json::to_string(&saved).unwrap_or_default();
        apply(&mut saved, previous.is_some());
        validate(&saved)?;
        let after = serde_json::to_string(&saved).map_err(|_| unavailable_or_invalid_str())?;
        if after.len() > MAX_BYTES {
            return Err(unavailable_or_invalid_str());
        }
        if previous.is_none() || before != after {
            private_file::write(&directory.join(IDENTITY_FILE), &after)
                .map_err(unavailable_or_invalid)?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (directory, apply);
        Err(unavailable().to_string())
    }
}

#[cfg(unix)]
fn read_locked(directory: &Path) -> Result<Option<Value>, String> {
    let path = directory.join(IDENTITY_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable_or_invalid_str()),
    }
    let text = private_file::read(&path).map_err(unavailable_or_invalid)?;
    let saved: Value = serde_json::from_str(&text).map_err(|_| unavailable_or_invalid_str())?;
    validate(&saved)?;
    Ok(Some(saved))
}

fn validate(document: &Value) -> Result<(), String> {
    let valid = document.is_object()
        && document
            .get("version")
            .and_then(Value::as_f64)
            .is_some_and(|version| version == 1.0);
    if valid {
        Ok(())
    } else {
        Err(unavailable_or_invalid_str())
    }
}

fn unavailable() -> &'static str {
    "Device identity store unavailable"
}

fn unavailable_or_invalid_str() -> String {
    "Device identity store unavailable or invalid".to_string()
}

fn unavailable_or_invalid(_: PrivateFileError) -> String {
    unavailable_or_invalid_str()
}

#[cfg(unix)]
struct StoreLock {
    // The descriptor is never read; it holds the flock until this value drops.
    #[expect(dead_code, reason = "holds the flock until drop")]
    file: std::fs::File,
}

#[cfg(unix)]
impl StoreLock {
    /// Open (or create) the lock inode and take an exclusive non-blocking
    /// lock; contention is an error, not a wait.
    fn acquire(path: &Path) -> Result<Self, String> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| unavailable().to_string())?;
        let metadata = file.metadata().map_err(|_| unavailable().to_string())?;
        // SAFETY: getuid takes no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        if !metadata.is_file() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err(unavailable().to_string());
        }
        use std::os::unix::io::AsRawFd;
        // SAFETY: flock only reads the valid file descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(unavailable().to_string());
        }
        Ok(Self { file })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{read, update};
    use serde_json::json;
    use std::path::PathBuf;

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-identity-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn missing_identity_is_a_legacy_installation() {
        let directory = directory("missing");
        assert_eq!(read(&directory).unwrap(), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn updates_create_then_read_the_private_document() {
        let directory = directory("update");
        update(&directory, |document, exists| {
            assert!(!exists);
            document["device_id"] = json!("abc123");
        })
        .unwrap();
        {
            use std::os::unix::fs::MetadataExt;
            let mode = std::fs::metadata(directory.join("identity.json"))
                .unwrap()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let directory_mode = std::fs::metadata(&directory).unwrap().mode() & 0o777;
            assert_eq!(directory_mode, 0o700);
        }
        assert_eq!(
            read(&directory).unwrap(),
            Some(json!({"version": 1, "device_id": "abc123"}))
        );

        update(&directory, |document, exists| {
            assert!(exists);
            document["device_id"] = json!("def456");
        })
        .unwrap();
        assert_eq!(
            read(&directory).unwrap(),
            Some(json!({"version": 1, "device_id": "def456"}))
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn unchanged_updates_do_not_rewrite_the_document() {
        let directory = directory("unchanged");
        update(&directory, |document, _| {
            document["device_id"] = json!("abc123");
        })
        .unwrap();
        let path = directory.join("identity.json");
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        update(&directory, |_, _| {}).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn invalid_documents_are_rejected() {
        let directory = directory("invalid");
        for text in ["not json", "{\"version\":2}", "{\"other\":1}", "[]"] {
            std::fs::write(directory.join("identity.json"), text).unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    directory.join("identity.json"),
                    std::fs::Permissions::from_mode(0o600),
                )
                .unwrap();
            }
            assert_eq!(
                read(&directory).unwrap_err(),
                "Device identity store unavailable or invalid"
            );
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn an_update_that_invalidates_the_document_is_not_persisted() {
        let directory = directory("validate");
        let error = update(&directory, |document, _| {
            document["version"] = json!(2);
        })
        .unwrap_err();
        assert_eq!(error, "Device identity store unavailable or invalid");
        assert_eq!(read(&directory).unwrap(), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_held_lock_blocks_concurrent_access() {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let directory = directory("lock");
        let lock_path = directory.join("identity.json.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .unwrap();
        // SAFETY: flock only reads the valid file descriptor.
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(
            read(&directory).unwrap_err(),
            "Device identity store unavailable"
        );
        // SAFETY: unlocking a held lock cannot fail in practice; ignore the code.
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        drop(file);
        assert_eq!(read(&directory).unwrap(), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn an_oversized_document_is_rejected() {
        let directory = directory("oversized");
        let large = "x".repeat(64 * 1024);
        let error = update(&directory, |document, _| {
            document["blob"] = json!(large.clone());
        })
        .unwrap_err();
        assert_eq!(error, "Device identity store unavailable or invalid");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
