//! Per-user role locks: a POSIX `flock` or a Windows named mutex.
//!
//! A role is owned by holding an exclusive OS object for the guard's life, so
//! the OS releases it on exit, including crashes, and there is no PID file to
//! age out.

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::sync::Mutex;

#[cfg(windows)]
use windows_sys::Win32::Foundation::CloseHandle;

#[cfg(unix)]
type Handle = std::fs::File;
#[cfg(windows)]
type Handle = usize;
#[cfg(not(any(unix, windows)))]
type Handle = ();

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
    handle: Mutex<Option<Handle>>,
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
        #[cfg(unix)]
        {
            // SAFETY: geteuid has no preconditions and cannot fail.
            let uid = unsafe { libc::geteuid() };
            // A fixed local path also coordinates launches with different TMPDIR
            // settings; O_CLOEXEC keeps the lock out of unrelated child processes.
            let path = format!("/tmp/{}-{}-{}.lock", self.application, uid, role.name());
            let file = match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) => {
                    return InstanceResult::Error(format!(
                        "Cannot open single-instance lock: {error}"
                    ));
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
        #[cfg(windows)]
        {
            acquire_windows(&self.application, role, &mut handle)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = role;
            InstanceResult::Error(
                "Single-instance locks are not supported on this platform".to_string(),
            )
        }
    }

    /// Close rather than unlock: a forked child may share the same open file
    /// description, and the lock must live exactly as long as this guard.
    pub fn release(&self) {
        if let Ok(mut handle) = self.handle.lock() {
            if let Some(handle) = handle.take() {
                #[cfg(windows)]
                // SAFETY: the handle is the mutex created in `try_acquire`.
                unsafe {
                    CloseHandle(handle as *mut core::ffi::c_void);
                }
                #[cfg(not(windows))]
                drop(handle);
            }
        }
    }
}

/// The current user's SID as text; the login task name carries it so one task
/// exists per user. Shared with the Windows autostart backend.
#[cfg(windows)]
pub(crate) fn current_user_sid() -> Result<String, String> {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the process pseudo-handle needs no release and `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(format!(
            "Cannot read current user token: {}",
            // SAFETY: no preconditions.
            unsafe { GetLastError() }
        ));
    }
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the required size only.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size) };
    if size == 0 {
        // SAFETY: `token` was returned by OpenProcessToken.
        unsafe { CloseHandle(token) };
        return Err("Cannot size the current user SID".to_string());
    }
    // Over-allocate to an 8-byte boundary so TOKEN_USER is aligned.
    let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
    // SAFETY: the buffer is aligned and `size` bytes long.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut c_void,
            size,
            &mut size,
        )
    };
    // SAFETY: `token` was returned by OpenProcessToken.
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return Err("Cannot read the current user SID".to_string());
    }
    // SAFETY: GetTokenInformation filled the buffer with a TOKEN_USER.
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let mut string: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `user.User.Sid` is a live SID inside the buffer.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut string) } == 0 {
        return Err("Cannot format the current user SID".to_string());
    }
    let mut len = 0usize;
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated string.
    unsafe {
        while *string.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: the scan above found the terminator.
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(string, len) });
    // SAFETY: the string was allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(string as HLOCAL) };
    Ok(sid)
}

#[cfg(windows)]
fn acquire_windows(
    application: &str,
    role: InstanceRole,
    handle: &mut Option<Handle>,
) -> InstanceResult {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexExW;

    // Requesting only SYNCHRONIZE lets an unelevated launch recognise the same
    // user's elevated instance, as the native build does.
    const SYNCHRONIZE: u32 = 0x0010_0000;

    let sid = match current_user_sid() {
        Ok(sid) => sid,
        Err(error) => return InstanceResult::Error(error),
    };
    let name = mutex_name(application, &sid, role);
    // SAFETY: `name` is NUL-terminated and no attributes are requested.
    let mutex = unsafe { CreateMutexExW(std::ptr::null(), name.as_ptr(), 0, SYNCHRONIZE) };
    // SAFETY: no preconditions.
    let code = unsafe { GetLastError() };
    if mutex.is_null() {
        return InstanceResult::Error(format!("Cannot create single-instance mutex: {code}"));
    }
    if code == ERROR_ALREADY_EXISTS {
        // SAFETY: this process owns the handle it just opened.
        unsafe { CloseHandle(mutex) };
        return InstanceResult::AlreadyRunning;
    }
    *handle = Some(mutex as usize);
    InstanceResult::Acquired
}

/// `Global\<application>.<user SID>.<role>`: one object per user and role,
/// so an elevated and an unelevated launch see the same instance.
#[cfg(windows)]
fn mutex_name(application: &str, sid: &str, role: InstanceRole) -> Vec<u16> {
    format!("Global\\{application}.{sid}.{}", role.name())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(all(test, unix))]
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::{mutex_name, InstanceResult, InstanceRole, SingleInstanceGuard};

    fn application() -> String {
        format!(
            "CaCrRemoteTest{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after the epoch")
                .as_nanos()
        )
    }

    #[test]
    fn mutex_names_carry_the_user_sid_and_role() {
        let name = String::from_utf16(&mutex_name(
            "CaCrRemote",
            "S-1-5-21-1",
            InstanceRole::Client,
        ))
        .expect("wide name");
        assert_eq!(
            name.trim_end_matches('\0'),
            "Global\\CaCrRemote.S-1-5-21-1.client"
        );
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
        assert_eq!(
            first.try_acquire(InstanceRole::Client),
            InstanceResult::Acquired
        );
        assert_eq!(
            second.try_acquire(InstanceRole::Client),
            InstanceResult::AlreadyRunning
        );
        // Roles stay independent, like the POSIX locks.
        assert_eq!(
            second.try_acquire(InstanceRole::Launcher),
            InstanceResult::Acquired
        );
        first.release();
        assert_eq!(
            second.try_acquire(InstanceRole::Client),
            InstanceResult::Acquired
        );
    }
}
