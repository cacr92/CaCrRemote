//! `platform/common/posix_single_instance.cpp`: per-user role locks.
//!
//! A role is owned by holding an exclusive `flock` on a fixed `/tmp` path, so
//! the OS releases it on exit, including crashes, and there is no PID file to
//! age out.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceRole {
    Launcher,
    Client,
    ServiceCli,
}

impl InstanceRole {
    pub fn name(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Client => "client",
            Self::ServiceCli => "service-cli",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstanceResult {
    Acquired,
    AlreadyRunning,
    Error(String),
}

/// The application name becomes part of a `/tmp` file name.
pub fn valid_instance_application(application: &str) -> bool {
    !application.is_empty()
        && application.len() <= 100
        && application
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub struct SingleInstanceGuard {
    application: String,
    handle: Mutex<Option<File>>,
}

impl SingleInstanceGuard {
    pub fn new(application: impl Into<String>) -> Self {
        Self {
            application: application.into(),
            handle: Mutex::new(None),
        }
    }

    /// Acquiring the same role again keeps the held lock, as the desktop does.
    pub fn try_acquire(&self, role: InstanceRole) -> InstanceResult {
        let Ok(mut handle) = self.handle.lock() else {
            return InstanceResult::Error("Single-instance state is unavailable".to_string());
        };
        if handle.is_some() {
            return InstanceResult::Acquired;
        }
        if !valid_instance_application(&self.application) {
            return InstanceResult::Error("Invalid single-instance application name".to_string());
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        // A fixed local path also coordinates launches with different TMPDIR
        // settings; O_CLOEXEC keeps the lock out of unrelated child processes.
        let path = format!("/tmp/{}-{}-{}.lock", self.application, uid, role.name());
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) => {
                return InstanceResult::Error(format!("Cannot open single-instance lock: {error}"));
            }
        };
        let owned = file
            .metadata()
            .map(|meta| meta.is_file() && meta.uid() == uid)
            .unwrap_or(false);
        if !owned {
            return InstanceResult::Error(
                "Single-instance lock is not a regular file owned by this user".to_string(),
            );
        }
        // SAFETY: flock only takes the descriptor; the file stays open in `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            *handle = Some(file);
            return InstanceResult::Acquired;
        }
        let error = std::io::Error::last_os_error();
        let busy = error
            .raw_os_error()
            .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN);
        if busy {
            InstanceResult::AlreadyRunning
        } else {
            InstanceResult::Error(format!("Cannot acquire single-instance lock: {error}"))
        }
    }

    /// Close rather than unlock: a forked child may share the same open file
    /// description, and the lock must live exactly as long as this guard.
    pub fn release(&self) {
        if let Ok(mut handle) = self.handle.lock() {
            *handle = None;
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::{valid_instance_application, InstanceResult, InstanceRole, SingleInstanceGuard};
    use std::os::unix::fs::MetadataExt;

    fn application() -> String {
        format!(
            "CaCrRemoteTest{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    #[test]
    fn application_names_match_the_portable_character_set() {
        assert!(valid_instance_application("CaCrRemote"));
        assert!(valid_instance_application("CaCrRemote-1_2"));
        assert!(valid_instance_application(&"a".repeat(100)));
        assert!(!valid_instance_application(""));
        assert!(!valid_instance_application(&"a".repeat(101)));
        assert!(!valid_instance_application("bad/name"));
        assert!(!valid_instance_application("desk top"));
        assert!(!valid_instance_application("跨屏"));
    }

    #[test]
    fn one_role_is_owned_until_released() {
        let name = application();
        let first = SingleInstanceGuard::new(name.clone());
        let second = SingleInstanceGuard::new(name.clone());
        assert_eq!(
            first.try_acquire(InstanceRole::Client),
            InstanceResult::Acquired
        );
        // Acquiring again on the same guard keeps its own lock.
        assert_eq!(
            first.try_acquire(InstanceRole::Client),
            InstanceResult::Acquired
        );
        assert_eq!(
            second.try_acquire(InstanceRole::Client),
            InstanceResult::AlreadyRunning
        );
        // Roles are independent, as the launcher and client run side by side.
        assert_eq!(
            second.try_acquire(InstanceRole::Launcher),
            InstanceResult::Acquired
        );
        first.release();
        assert_eq!(
            second.try_acquire(InstanceRole::Client),
            InstanceResult::Acquired
        );
        std::fs::remove_file(lock_path(&name, InstanceRole::Client)).unwrap();
        std::fs::remove_file(lock_path(&name, InstanceRole::Launcher)).unwrap();
    }

    #[test]
    fn the_lock_file_is_private_to_this_user() {
        let name = application();
        let guard = SingleInstanceGuard::new(name.clone());
        assert_eq!(
            guard.try_acquire(InstanceRole::ServiceCli),
            InstanceResult::Acquired
        );
        let path = lock_path(&name, InstanceRole::ServiceCli);
        let metadata = std::fs::metadata(&path).unwrap();
        // SAFETY: geteuid has no preconditions and cannot fail.
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
        assert_eq!(metadata.mode() & 0o777, 0o600);
        drop(guard);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_invalid_name_is_refused_before_touching_the_file_system() {
        let guard = SingleInstanceGuard::new("../escape");
        assert!(matches!(
            guard.try_acquire(InstanceRole::Client),
            InstanceResult::Error(_)
        ));
    }

    #[test]
    fn a_planted_symlink_is_not_followed() {
        let name = application();
        let path = lock_path(&name, InstanceRole::Client);
        let target = std::env::temp_dir().join(format!("{name}-target"));
        std::fs::write(&target, b"x").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let guard = SingleInstanceGuard::new(name);
        assert!(matches!(
            guard.try_acquire(InstanceRole::Client),
            InstanceResult::Error(_)
        ));
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&target).unwrap();
    }

    fn lock_path(application: &str, role: InstanceRole) -> std::path::PathBuf {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        std::path::PathBuf::from(format!("/tmp/{}-{}-{}.lock", application, uid, role.name()))
    }
}
