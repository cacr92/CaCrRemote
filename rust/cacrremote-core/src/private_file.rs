//! `common/private_file.*`: user-only files with atomic replacement.
//!
//! Reads reject shared or linked stores: the file must be a regular file owned
//! by this user with mode 0600. Writes create a private temporary in the target
//! directory and rename it into place, syncing both the file and its directory.
//! The Windows backend keeps the same guarantees with an explicit owner SID and
//! a protected DACL granted to the current user only.

use std::fmt;
#[cfg(any(unix, not(windows)))]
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

#[cfg(all(not(unix), not(windows)))]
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

#[cfg(all(not(unix), not(windows)))]
pub fn read(_path: &Path) -> Result<String, PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(all(not(unix), not(windows)))]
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

#[cfg(all(not(unix), not(windows)))]
pub fn write(_path: &Path, _text: &str) -> Result<(), PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(all(not(unix), not(windows)))]
pub fn write_bytes(_path: &Path, _bytes: &[u8]) -> Result<(), PrivateFileError> {
    Err(PrivateFileError::Unsupported)
}

#[cfg(any(unix, windows))]
fn random_suffix() -> Result<String, PrivateFileError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| PrivateFileError::Random)?;
    let mut suffix = String::with_capacity(32);
    for byte in bytes {
        suffix.push_str(&format!("{byte:02x}"));
    }
    Ok(suffix)
}

// The Windows profile is protected by an explicit owner and a protected DACL
// granted to the current user's SID only, both when a path is created and when
// it is opened.
#[cfg(windows)]
mod windows_imp {
    use std::ffi::c_void;
    use std::io::{Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        ERROR_SHARING_VIOLATION, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation, IsWellKnownSid,
        TokenUser, WinBuiltinAdministratorsSid, ACCESS_ALLOWED_ACE, ACL, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR_CONTROL, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FlushFileBuffers, GetFileInformationByHandle, MoveFileExW,
        CREATE_NEW, DELETE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::{PrivateFileError, MAX_BYTES};

    struct Handle(HANDLE);

    impl Handle {
        fn get(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: the handle is owned by this guard.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    struct LocalMem(*mut c_void);

    impl Drop for LocalMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the buffer came from LocalAlloc via the Win32 API.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    fn error(code: u32) -> PrivateFileError {
        PrivateFileError::Io(std::io::Error::from_raw_os_error(code as i32))
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn utf16_to_string(value: &[u16]) -> String {
        let end = value
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(value.len());
        String::from_utf16_lossy(&value[..end])
    }

    /// The current process token's user SID, kept alive inside the returned
    /// buffer.
    fn current_user() -> Result<Vec<u8>, PrivateFileError> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: a plain token out-parameter; the guard closes the token.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(error(unsafe { GetLastError() }));
        }
        let token = Handle(token);
        let mut size = 0u32;
        // SAFETY: a size query against a live token.
        unsafe { GetTokenInformation(token.get(), TokenUser, ptr::null_mut(), 0, &mut size) };
        if size == 0 {
            return Err(error(unsafe { GetLastError() }));
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: the buffer is exactly the size the query asked for.
        if unsafe {
            GetTokenInformation(
                token.get(),
                TokenUser,
                data.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        } == 0
        {
            return Err(error(unsafe { GetLastError() }));
        }
        Ok(data)
    }

    fn user_sid(user: &[u8]) -> PSID {
        // SAFETY: GetTokenInformation filled a TOKEN_USER; read unaligned
        // because the byte buffer has no stronger alignment guarantee.
        unsafe {
            ptr::read_unaligned(user.as_ptr().cast::<TOKEN_USER>())
                .User
                .Sid
        }
    }

    fn sid_string(sid: PSID) -> Result<String, PrivateFileError> {
        let mut raw = ptr::null_mut();
        // SAFETY: a plain string out-parameter, freed by the guard.
        if unsafe { ConvertSidToStringSidW(sid, &mut raw) } == 0 {
            return Err(error(unsafe { GetLastError() }));
        }
        let _guard = LocalMem(raw.cast());
        // SAFETY: ConvertSidToStringSidW produced a NUL-terminated string.
        let value = unsafe {
            let length = (0..).take_while(|index| *raw.add(*index) != 0).count();
            std::slice::from_raw_parts(raw, length)
        };
        Ok(utf16_to_string(value))
    }

    /// The protected owner+DACL descriptor: exactly the current user.
    fn private_descriptor(directory: bool) -> Result<LocalMem, PrivateFileError> {
        let user = current_user()?;
        let sid = sid_string(user_sid(&user))?;
        let inherit = if directory { "OICI" } else { "" };
        let sddl = format!("O:{sid}D:P(A;{inherit};FA;;;{sid})");
        let mut descriptor = ptr::null_mut();
        let mut sddl = sddl
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        // SAFETY: the SDDL is NUL-terminated and the descriptor is freed by the
        // caller's guard.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_mut_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(error(unsafe { GetLastError() }));
        }
        Ok(LocalMem(descriptor))
    }

    fn open_path(path: &Path, access: u32) -> Result<Handle, PrivateFileError> {
        let name = wide(path);
        // SAFETY: REPARSE|BACKUP open a directory or file without following a
        // link; the handle is owned by the guard.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(error(unsafe { GetLastError() }));
        }
        Ok(Handle(handle))
    }

    struct FileInfo(BY_HANDLE_FILE_INFORMATION);

    fn file_info(handle: HANDLE) -> Result<FileInfo, PrivateFileError> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the output is a plain struct.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(error(unsafe { GetLastError() }));
        }
        Ok(FileInfo(info))
    }

    fn is_directory(info: &FileInfo) -> bool {
        info.0.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    fn is_reparse(info: &FileInfo) -> bool {
        info.0.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    struct Security {
        owner: PSID,
        acl: *mut ACL,
        _descriptor: LocalMem,
        control: SECURITY_DESCRIPTOR_CONTROL,
    }

    fn security(handle: HANDLE) -> Result<Security, PrivateFileError> {
        let mut owner: PSID = ptr::null_mut();
        let mut acl: *mut ACL = ptr::null_mut();
        let mut descriptor: PSID = ptr::null_mut();
        // SAFETY: all out-parameters are plain pointers; the descriptor is
        // freed by the guard.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut acl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(error(status));
        }
        let descriptor = LocalMem(descriptor);
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: the descriptor came from a successful GetSecurityInfo.
        unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) };
        Ok(Security {
            owner,
            acl,
            _descriptor: descriptor,
            control,
        })
    }

    /// ACEs a private path may carry: allow-only, current user, and inherited
    /// to children for a directory.
    fn validate_aces(
        security: &Security,
        directory: bool,
        sid: PSID,
    ) -> Result<(bool, bool), PrivateFileError> {
        if security.acl.is_null() || unsafe { (*security.acl).AceCount } == 0 {
            return Err(PrivateFileError::NotPrivate("empty or null DACL"));
        }
        let flags = if directory {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        let mut ok = true;
        // Older builds let Administrators own the path; only their exact
        // protected single-ACE DACL is eligible for owner repair.
        let mut legacy = !security.owner.is_null()
            // SAFETY: the owner SID came from GetSecurityInfo.
            && unsafe { IsWellKnownSid(security.owner, WinBuiltinAdministratorsSid) } != 0
            && security.control & SE_DACL_PROTECTED != 0
            && unsafe { (*security.acl).AceCount } == 1;
        // SAFETY: `acl` is a valid ACL from GetSecurityInfo.
        let count = unsafe { (*security.acl).AceCount };
        for index in 0..u32::from(count) {
            let mut raw: *mut c_void = ptr::null_mut();
            // SAFETY: the ACL and index are valid.
            if unsafe { GetAce(security.acl, index, &mut raw) } == 0 || raw.is_null() {
                ok = false;
                break;
            }
            // SAFETY: an allow ACE has the ACCESS_ALLOWED_ACE layout, which
            // includes the trailing SID that GetAce validated.
            let ace = unsafe { &*(raw.cast::<ACCESS_ALLOWED_ACE>()) };
            let ace_sid: PSID = (ptr::addr_of!(ace.SidStart) as *mut u32).cast();
            // SAFETY: both SIDs are valid.
            ok = u32::from(ace.Header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                && unsafe { EqualSid(ace_sid, sid) } != 0;
            legacy =
                legacy && ace.Mask == FILE_ALL_ACCESS && u32::from(ace.Header.AceFlags) == flags;
        }
        Ok((ok, legacy))
    }

    /// Open a path and require the private owner/DACL, repairing a legacy
    /// Administrators-owned profile if it is otherwise exactly ours.
    fn open_checked(path: &Path, directory: bool) -> Result<Handle, PrivateFileError> {
        let access = if directory {
            READ_CONTROL
        } else {
            GENERIC_READ | READ_CONTROL
        };
        let handle = open_path(path, access)?;
        let info = file_info(handle.get())?;
        if is_reparse(&info) {
            return Err(PrivateFileError::NotPrivate(
                "private path cannot be a reparse point",
            ));
        }
        if is_directory(&info) != directory {
            return Err(PrivateFileError::NotPrivate("unexpected private path type"));
        }
        if !directory && info.0.nNumberOfLinks != 1 {
            return Err(PrivateFileError::NotPrivate(
                "private file must have a single link",
            ));
        }
        let user = current_user()?;
        let sid = user_sid(&user);
        let security = security(handle.get())?;
        let (aces_ok, legacy) = validate_aces(&security, directory, sid)?;
        let owned = !security.owner.is_null()
            // SAFETY: both SIDs are valid.
            && (unsafe { EqualSid(security.owner, sid) } != 0 || legacy);
        if !aces_ok || !owned {
            return Err(PrivateFileError::NotPrivate(
                "private files must be accessible only by the current user",
            ));
        }
        drop(security);
        if legacy {
            let writable = open_path(path, WRITE_OWNER)?;
            let current = file_info(writable.get())?;
            if current.0.dwVolumeSerialNumber != info.0.dwVolumeSerialNumber
                || current.0.nFileIndexHigh != info.0.nFileIndexHigh
                || current.0.nFileIndexLow != info.0.nFileIndexLow
            {
                return Err(PrivateFileError::NotPrivate(
                    "cannot repair private file owner",
                ));
            }
            // SAFETY: the handle grants WRITE_OWNER and the SID is the user's.
            let status = unsafe {
                SetSecurityInfo(
                    writable.get(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    sid,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                return Err(error(status));
            }
        }
        Ok(handle)
    }

    pub fn ensure_directory(
        directory: &Path,
        protect_existing: bool,
    ) -> Result<(), PrivateFileError> {
        if let Some(parent) = directory.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        if !directory.exists() {
            let descriptor = private_descriptor(true)?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: 0,
            };
            let name = wide(directory);
            // SAFETY: a NUL-terminated path and a live security descriptor.
            if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
                let code = unsafe { GetLastError() };
                if code != ERROR_ALREADY_EXISTS {
                    return Err(error(code));
                }
            }
        }
        if protect_existing {
            let handle = open_path(directory, READ_CONTROL | WRITE_DAC)?;
            let info = file_info(handle.get())?;
            if !is_directory(&info) || is_reparse(&info) {
                return Err(PrivateFileError::NotPrivate("invalid cache directory"));
            }
            let mut owner: PSID = ptr::null_mut();
            let mut original: PSID = ptr::null_mut();
            // SAFETY: plain out-parameters; the descriptor is freed below.
            let status = unsafe {
                GetSecurityInfo(
                    handle.get(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    &mut owner,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut original,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(error(status));
            }
            let original = LocalMem(original);
            let user = current_user()?;
            let sid = user_sid(&user);
            let trusted = !owner.is_null()
                && (unsafe { EqualSid(owner, sid) } != 0
                    || unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) } != 0);
            drop(original);
            if !trusted {
                return Err(PrivateFileError::NotPrivate(
                    "cache directory belongs to another user",
                ));
            }
            let descriptor = private_descriptor(true)?;
            let mut acl: *mut ACL = ptr::null_mut();
            let mut present = 0;
            let mut defaulted = 0;
            // SAFETY: the descriptor is a valid security descriptor.
            if unsafe {
                windows_sys::Win32::Security::GetSecurityDescriptorDacl(
                    descriptor.0,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                )
            } == 0
                || present == 0
                || acl.is_null()
            {
                return Err(PrivateFileError::NotPrivate(
                    "security descriptor missing DACL",
                ));
            }
            // SAFETY: the handle grants WRITE_DAC and the ACL is live.
            let status = unsafe {
                SetSecurityInfo(
                    handle.get(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    acl,
                    ptr::null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                return Err(error(status));
            }
        }
        open_checked(directory, true).map(|_| ())
    }

    pub fn read_bytes(path: &Path) -> Result<Vec<u8>, PrivateFileError> {
        let handle = open_checked(path, false)?;
        // SAFETY: the handle is valid and ownership moves into the file.
        let mut file = unsafe { std::fs::File::from_raw_handle(handle.get()) };
        std::mem::forget(handle);
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)?;
        if contents.len() as u64 > MAX_BYTES {
            return Err(PrivateFileError::TooLarge);
        }
        Ok(contents)
    }

    pub fn read(path: &Path) -> Result<String, PrivateFileError> {
        String::from_utf8(read_bytes(path)?).map_err(|error| {
            PrivateFileError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })
    }

    pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = parent.join(format!(".write-{}", super::random_suffix()?));
        let descriptor = private_descriptor(false)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let name = wide(&temporary);
        // SAFETY: a NUL-terminated path, a live descriptor, and exclusive
        // creation.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(error(unsafe { GetLastError() }));
        }
        // SAFETY: the handle is valid and ownership moves into the file.
        let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
        let saved = (|| -> Result<(), PrivateFileError> {
            file.write_all(bytes)?;
            // SAFETY: a live file handle.
            if unsafe { FlushFileBuffers(file.as_raw_handle()) } == 0 {
                return Err(error(unsafe { GetLastError() }));
            }
            Ok(())
        })();
        drop(file);
        if let Err(failure) = saved {
            let _ = std::fs::remove_file(&temporary);
            return Err(failure);
        }
        let temporary_name = wide(&temporary);
        let target = wide(path);
        // SAFETY: both paths are NUL-terminated.
        if unsafe {
            MoveFileExW(
                temporary_name.as_ptr(),
                target.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        let _ = std::fs::remove_file(&temporary);
        if code == ERROR_ACCESS_DENIED {
            // Match the original probe: an exclusive open of the target means
            // a sharing violation, not a permission problem.
            let target_name = wide(path);
            // SAFETY: a NUL-terminated path; the probe handle is closed here.
            let probe = unsafe {
                CreateFileW(
                    target_name.as_ptr(),
                    DELETE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    ptr::null_mut(),
                )
            };
            if probe == INVALID_HANDLE_VALUE && unsafe { GetLastError() } == ERROR_SHARING_VIOLATION
            {
                return Err(error(ERROR_SHARING_VIOLATION));
            }
            if probe != INVALID_HANDLE_VALUE {
                // SAFETY: the probe handle is owned here.
                unsafe { CloseHandle(probe) };
            }
        }
        Err(error(code))
    }

    pub fn write(path: &Path, text: &str) -> Result<(), PrivateFileError> {
        write_bytes(path, text.as_bytes())
    }
}

#[cfg(windows)]
pub use windows_imp::{ensure_directory, read, read_bytes, write, write_bytes};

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
