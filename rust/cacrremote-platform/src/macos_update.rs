//! macOS update helper work, from `platform/macos/updater/update_platform.cpp`
//! and `platform/common/updater_posix.cpp`.
//!
//! The coordinator and the privileged installer are the same binary; these are
//! the process, file and installer calls they share.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

pub const UPDATE_APPLICATION: &str = "/Applications/CaCrRemote.app/Contents/MacOS/CaCrRemote";
pub const UPDATE_BUNDLE: &str = "/Applications/CaCrRemote.app";

/// The application executable also acts as the update helper.
pub fn helper_path(application: &Path) -> PathBuf {
    application.to_path_buf()
}

/// Only the installed bundle is a valid destination for an elevated update.
pub fn supported_installation(application: &Path) -> bool {
    application == Path::new(UPDATE_APPLICATION) && helper_path(application).is_file()
}

pub fn is_privileged() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// The job directory must be the caller's own, private and not a symlink.
pub fn owned_job_directory(job: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(job) else {
        return false;
    };
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0
}

/// A fresh 0700 directory under `/tmp`, never the caller's `TMPDIR`.
pub fn private_directory() -> Result<PathBuf, String> {
    let mut template = b"/tmp/cacrremote-update-XXXXXX\0".to_vec();
    // SAFETY: the template is a writable NUL-terminated buffer whose last six
    // bytes are the mkdtemp placeholders.
    let created = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
    if created.is_null() {
        return Err("Cannot create private update directory".to_string());
    }
    // SAFETY: mkdtemp returned a pointer to the NUL-terminated template.
    let text = unsafe { std::ffi::CStr::from_ptr(created) };
    Ok(PathBuf::from(text.to_string_lossy().into_owned()))
}

pub fn run(executable: &Path, arguments: &[String]) -> Result<i32, String> {
    let status = Command::new(executable)
        .args(arguments)
        .status()
        .map_err(|_| "Cannot start installer".to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// Detach the helper: the caller exits or waits for installation while it runs.
pub fn launch(executable: &Path, arguments: &[String]) -> Result<(), String> {
    Command::new(executable)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "Cannot execute update helper".to_string())
}

/// Ask for administrator rights through the system dialog, as the desktop does.
pub fn run_elevated(executable: &Path, job: &Path) -> Result<i32, String> {
    let command = format!(
        "{} --install {}",
        shell_quote(&executable.to_string_lossy()),
        shell_quote(&job.to_string_lossy())
    );
    run(
        Path::new("/usr/bin/osascript"),
        &[
            "-e".to_string(),
            format!(
                "do shell script {} with administrator privileges",
                apple_script_string(&command)
            ),
        ],
    )
}

/// Wait until no process runs the application, up to 45 seconds.
pub fn wait_for_application_exit(application: &Path) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let output = Command::new("/bin/ps")
            .args(["-axo", "pid=,comm="])
            .output()
            .map_err(|_| "Cannot enumerate CaCrRemote processes".to_string())?;
        if !output.status.success() {
            return Err("Cannot enumerate CaCrRemote processes".to_string());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let running = text.lines().any(|line| {
            let line = line.trim_start();
            let Some((_, command)) = line.split_once(char::is_whitespace) else {
                return false;
            };
            let command = Path::new(command.trim());
            command == application
                || command
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy() == "CaCrRemote")
        });
        if !running {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("CaCrRemote is still running in another session".to_string());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn install_package(package: &Path, _application: &Path) -> Result<(), String> {
    if run(
        Path::new("/usr/sbin/installer"),
        &[
            "-pkg".to_string(),
            package.to_string_lossy().into_owned(),
            "-target".to_string(),
            "/".to_string(),
        ],
    )? != 0
    {
        return Err("The macOS installer could not install the update".to_string());
    }
    Ok(())
}

pub fn restart_arguments() -> Vec<String> {
    Vec::new()
}

pub fn restart(_application: &Path, _arguments: &[String]) -> Result<(), String> {
    launch(Path::new("/usr/bin/open"), &[UPDATE_BUNDLE.to_string()])
}

pub fn restore_services() {}

fn shell_quote(value: &str) -> String {
    let mut result = String::from("'");
    for character in value.chars() {
        if character == '\'' {
            result.push_str("'\\''");
        } else {
            result.push(character);
        }
    }
    result.push('\'');
    result
}

fn apple_script_string(value: &str) -> String {
    let mut result = String::from("\"");
    for character in value.chars() {
        if character == '\\' || character == '"' {
            result.push('\\');
        }
        result.push(character);
    }
    result.push('"');
    result
}

fn lock_prefix(application: &Path) -> String {
    let canonical =
        std::fs::canonicalize(application).unwrap_or_else(|_| application.to_path_buf());
    format!(
        "/var/run/cacrremote-update-{}",
        hex(Sha256::digest(canonical.to_string_lossy().as_bytes()).as_slice())
    )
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

/// Held by the root installer so a second update cannot start mid-install.
pub struct MaintenanceLock {
    _guard: File,
    _status_reader: File,
}

impl MaintenanceLock {
    pub fn new(application: &Path) -> Result<Self, String> {
        if !is_privileged() {
            return Err("Update maintenance requires authorization".to_string());
        }
        let prefix = lock_prefix(application);
        let guard = open_private(Path::new(&format!("{prefix}.lock")))?;
        let metadata = guard
            .metadata()
            .map_err(|_| "Cannot open private update lock".to_string())?;
        // SAFETY: the descriptor stays open in `guard` for the flock.
        if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o077 != 0 {
            return Err("Cannot open private update lock".to_string());
        }
        // SAFETY: the descriptor stays open in `guard` for the lock's lifetime.
        if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("Cannot acquire update lock; another update may be running".to_string());
        }
        // Only root may open the read end; other users observe its lifetime by
        // opening the write end without sending data.
        let status_file = format!("{prefix}.active");
        let status_path = Path::new(&status_file);
        let status = status_path.to_string_lossy();
        // SAFETY: the path is NUL-free (built from hex) and mkfifo only reads it.
        let status_c = std::ffi::CString::new(status.as_bytes())
            .map_err(|_| "Cannot create update status FIFO".to_string())?;
        // SAFETY: status_c is a valid NUL-terminated path.
        if unsafe { libc::mkfifo(status_c.as_ptr(), 0o622) } != 0
            && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
        {
            return Err("Cannot create update status FIFO".to_string());
        }
        let status_reader = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(status_path)
            .map_err(|_| "Cannot publish update maintenance status".to_string())?;
        let status_metadata = status_reader
            .metadata()
            .map_err(|_| "Cannot publish update maintenance status".to_string())?;
        // SAFETY: status_reader is an open descriptor to the FIFO.
        if !status_metadata.file_type().is_fifo()
            || status_metadata.uid() != 0
            || unsafe { libc::fchmod(status_reader.as_raw_fd(), 0o622) } != 0
        {
            return Err("Cannot publish update maintenance status".to_string());
        }
        Ok(Self {
            _guard: guard,
            _status_reader: status_reader,
        })
    }
}

fn open_private(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "Cannot open private update lock".to_string())
}

/// True while a privileged installer holds [`MaintenanceLock`].
pub fn maintenance_active(application: &Path) -> Result<bool, String> {
    let path = format!("{}.active", lock_prefix(application));
    match OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(writer) => {
            let metadata = writer
                .metadata()
                .map_err(|_| "Cannot inspect update maintenance status".to_string())?;
            if !metadata.file_type().is_fifo() || metadata.uid() != 0 {
                return Err("Invalid update maintenance status".to_string());
            }
            Ok(true)
        }
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENXIO)) => {
            Ok(false)
        }
        Err(_) => Err("Cannot inspect update maintenance status".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apple_script_string, helper_path, lock_prefix, maintenance_active, owned_job_directory,
        private_directory, shell_quote, UPDATE_APPLICATION,
    };
    use std::path::Path;

    #[test]
    fn the_application_executable_is_the_helper() {
        let helper = helper_path(Path::new(UPDATE_APPLICATION));
        assert_eq!(helper, Path::new(UPDATE_APPLICATION));
    }

    #[test]
    fn shell_and_applescript_quoting_round_trip_hostile_text() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(apple_script_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn private_directories_are_fresh_and_private() {
        use std::os::unix::fs::MetadataExt as _;
        let first = private_directory().unwrap();
        let second = private_directory().unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::metadata(&first).unwrap().mode() & 0o777, 0o700);
        std::fs::remove_dir(&first).unwrap();
        std::fs::remove_dir(&second).unwrap();
    }

    #[test]
    fn only_this_users_private_directories_own_a_job() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!(
            "cacrremote-job-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(owned_job_directory(&root));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!owned_job_directory(&root));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = root.with_extension("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(!owned_job_directory(&link));
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn maintenance_without_a_fifo_is_not_active() {
        let application = std::env::temp_dir().join(format!(
            "cacrremote-app-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Nothing started an installer for this path, so no FIFO exists.
        assert!(!maintenance_active(&application).unwrap());
    }

    #[test]
    fn the_lock_prefix_is_a_sha256_of_the_application_path() {
        let prefix = lock_prefix(Path::new(UPDATE_APPLICATION));
        assert!(prefix.starts_with("/var/run/cacrremote-update-"));
        let digest = prefix.trim_start_matches("/var/run/cacrremote-update-");
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
