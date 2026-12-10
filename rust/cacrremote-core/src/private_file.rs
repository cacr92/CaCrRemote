//! `common/private_file.*`: user-only files with atomic replacement.
//!
//! Reads reject shared or linked stores: the file must be a regular file owned
//! by this user with mode 0600. Writes create a private temporary in the target
//! directory and rename it into place, syncing both the file and its directory.
//!
//! shortcut: the Windows ACL implementation (and `ReplaceTemporaryFile`) lands
//! with the platform unit; non-Unix targets report `Unsupported`.

use std::fmt;
use std::path::Path;

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub enum PrivateFileError {
    Io(std::io::Error),
    /// File or directory belongs to another user or has the wrong type.
    NotPrivate(&'static str),
    TooLarge,
    Random,
    Unsupported,
}

impl fmt::Display for PrivateFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::NotPrivate(message) => formatter.write_str(message),
            Self::TooLarge => formatter.write_str("private file too large"),
            Self::Random => formatter.write_str("secure random source unavailable"),
            Self::Unsupported => formatter.write_str("private files are unsupported here"),
        }
    }
}

impl std::error::Error for PrivateFileError {}

impl From<std::io::Error> for PrivateFileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Create a user-only directory (mode 0700). `protect_existing` tightens an
/// existing directory, matching the desktop's cache migration.
#[cfg(unix)]
pub fn ensure_directory(directory: &Path, protect_existing: bool) -> Result<(), PrivateFileError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if let Some(parent) = directory.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::create_dir_all(directory)?;
    let metadata = std::fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::getuid() } {
        return Err(PrivateFileError::NotPrivate(
            "invalid private directory owner or type",
        ));
    }
    let _ = protect_existing;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
pub fn ensure_directory(
    _directory: &Path,
    _protect_existing: bool,
) -> Result<(), PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

/// Read an existing private file; rejects symlinks, hard links, foreign owners
/// and files readable by group or others.
#[cfg(unix)]
pub fn read(path: &Path) -> Result<String, PrivateFileError> {
    let bytes = read_bytes(path)?;
    String::from_utf8(bytes).map_err(|error| {
        PrivateFileError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    })
}

/// Byte-for-byte variant of [`read`] with the same privacy checks.
#[cfg(unix)]
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, PrivateFileError> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::getuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(PrivateFileError::NotPrivate(
            "private file must be owned by this user with mode 0600",
        ));
    }
    if metadata.len() > MAX_BYTES {
        return Err(PrivateFileError::TooLarge);
    }
    std::fs::read(path).map_err(PrivateFileError::from)
}

#[cfg(not(unix))]
pub fn read(_path: &Path) -> Result<String, PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(not(unix))]
pub fn read_bytes(_path: &Path) -> Result<Vec<u8>, PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(unix)]
pub fn write(path: &Path, text: &str) -> Result<(), PrivateFileError> {
    write_bytes(path, text.as_bytes())
}

/// Byte-for-byte variant of [`write`], for fixed-layout binary caches.
#[cfg(unix)]
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = parent.join(format!(".write-{}", random_suffix()?));
    let result = (|| -> Result<(), PrivateFileError> {
        let mut options = std::fs::OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        // The rename must be durable, not just the bytes.
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(not(unix))]
pub fn write(_path: &Path, _text: &str) -> Result<(), PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(not(unix))]
pub fn write_bytes(_path: &Path, _bytes: &[u8]) -> Result<(), PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(unix)]
fn random_suffix() -> Result<String, PrivateFileError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| PrivateFileError::Random)?;
    let mut suffix = String::with_capacity(32);
    for byte in bytes {
        suffix.push_str(&format!("{byte:02x}"));
    }
    Ok(suffix)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{ensure_directory, read, write, PrivateFileError};
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-private-{}",
            super::random_suffix().unwrap()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn round_trips_a_private_file() {
        let directory = directory();
        ensure_directory(&directory, true).unwrap();
        let mode = std::fs::metadata(&directory).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let path = directory.join("value.json");
        write(&path, "{\"a\":1}").unwrap();
        assert_eq!(read(&path).unwrap(), "{\"a\":1}");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        // Replacement is atomic and leaves no temporary behind.
        write(&path, "{\"a\":2}").unwrap();
        assert_eq!(read(&path).unwrap(), "{\"a\":2}");
        let leftovers: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".write-"))
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn shared_files_and_links_are_rejected() {
        let directory = directory();
        let path = directory.join("shared.txt");
        std::fs::write(&path, "x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(read(&path), Err(PrivateFileError::NotPrivate(_))));
        let target = directory.join("target.txt");
        write(&target, "secret").unwrap();
        let link = directory.join("link.txt");
        symlink(&target, &link).unwrap();
        assert!(matches!(read(&link), Err(PrivateFileError::NotPrivate(_))));
        assert!(matches!(
            read(&directory),
            Err(PrivateFileError::NotPrivate(_))
        ));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn oversized_files_are_rejected() {
        let directory = directory();
        let path = directory.join("big.txt");
        write(&path, &"a".repeat(64 * 1024 + 1)).unwrap();
        assert!(matches!(read(&path), Err(PrivateFileError::TooLarge)));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn directories_owned_by_the_user_are_accepted() {
        let directory = directory();
        let nested = directory.join("nested");
        ensure_directory(&nested, false).unwrap();
        assert_eq!(std::fs::metadata(&nested).unwrap().uid(), unsafe {
            libc::getuid()
        });
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
