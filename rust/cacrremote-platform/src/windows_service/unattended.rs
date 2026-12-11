//! Windows unattended-host support, ported from
//! `platform/windows/service/{unattended_config,unattended_security,unattended_power}.*`.
//!
//! The machine identity lives outside every user profile, in a directory that
//! only SYSTEM and Administrators may open. The registry preference decides
//! whether the service launches a host before any user logs in, and the
//! status file is the host's heartbeat towards the service and the GUI.

use std::path::{Path, PathBuf};

pub const UNATTENDED_DIRECTORY_NAME: &str = "CaCrRemoteUnattended";
pub const REGISTRY_KEY: &str = r"SOFTWARE\CaCrRemote\Unattended";
pub const STATUS_FILE: &str = "status.json";
pub const HEARTBEAT_TTL_SECONDS: i64 = 10;

/// The machine profile path under `%ProgramData%`.
pub fn unattended_data_path_from(program_data: &Path) -> PathBuf {
    if program_data.as_os_str().is_empty() {
        return PathBuf::new();
    }
    program_data.join(UNATTENDED_DIRECTORY_NAME)
}

/// The host log directory under `%LOCALAPPDATA%`; kept in the SYSTEM profile
/// so logging survives a damaged machine identity directory.
pub fn unattended_log_path_from(local_app_data: &Path) -> PathBuf {
    if local_app_data.as_os_str().is_empty() {
        return PathBuf::new();
    }
    local_app_data
        .join("CaCrRemote")
        .join("logs")
        .join("unattended")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecurityPolicy {
    pub directory_sddl: &'static str,
    pub system_file_sddl: &'static str,
    pub admin_file_sddl: &'static str,
    pub trusted_sids: &'static [&'static str],
}

pub const DEFAULT_MACHINE_SECURITY_POLICY: SecurityPolicy = SecurityPolicy {
    directory_sddl: "O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
    system_file_sddl: "O:SYG:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)",
    admin_file_sddl: "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)",
    trusted_sids: &["S-1-5-18", "S-1-5-32-544"],
};

pub fn default_machine_security_policy() -> SecurityPolicy {
    DEFAULT_MACHINE_SECURITY_POLICY
}

/// The private `status.json` heartbeat written by an unattended host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostHeartbeat {
    pub online: bool,
    pub server_restarting: bool,
    pub process_id: u32,
    pub session_id: u32,
    pub updated_at: i64,
    pub device_id: String,
    pub password: String,
    pub controllers: Vec<String>,
    pub displays: usize,
}

/// Parse `status.json`; malformed or incomplete content is no heartbeat.
pub fn parse_host_heartbeat(text: &str) -> Option<HostHeartbeat> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let online = object.get("online")?.as_bool()?;
    let updated_at = object.get("updated_at")?.as_i64()?;
    let process_id = object.get("process_id")?.as_u64()? as u32;
    let session_id = object.get("session_id")?.as_u64()? as u32;
    Some(HostHeartbeat {
        online,
        server_restarting: object
            .get("server_restarting")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        process_id,
        session_id,
        updated_at,
        device_id: object
            .get("device_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        password: object
            .get("password")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        controllers: object
            .get("controllers")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        displays: object
            .get("displays")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default() as usize,
    })
}

/// A heartbeat is live only inside the 10 second window and only when its
/// process is still alive in the recorded session.
pub fn heartbeat_is_live(
    heartbeat: &HostHeartbeat,
    now: i64,
    process_alive_in_session: impl FnOnce(u32, u32) -> bool,
) -> bool {
    if heartbeat.updated_at <= 0
        || heartbeat.updated_at > now
        || now - heartbeat.updated_at >= HEARTBEAT_TTL_SECONDS
    {
        return false;
    }
    process_alive_in_session(heartbeat.process_id, heartbeat.session_id)
}

/// `ReadUnattendedHostPresence`: only the presence fields, never credentials.
pub fn host_presence_json(saved: Option<&HostHeartbeat>, live: bool) -> String {
    let Some(saved) = saved.filter(|_| live) else {
        return r#"{"ok":false,"error":"host_status_pending"}"#.to_string();
    };
    serde_json::json!({
        "ok": true,
        "online": saved.online,
        "server_restarting": saved.server_restarting,
        "session_id": saved.session_id,
    })
    .to_string()
}

/// `ReadUnattendedStatus`: the debug status shown by `--unattended-status`.
pub fn unattended_status_json(enabled: bool, saved: Option<&HostHeartbeat>, live: bool) -> String {
    let mut status = serde_json::Map::new();
    status.insert("enabled".into(), serde_json::Value::Bool(enabled));
    status.insert("running".into(), serde_json::Value::Bool(live));
    status.insert("online".into(), serde_json::Value::Bool(false));
    if let Some(saved) = saved {
        status.insert(
            "online".into(),
            serde_json::Value::Bool(live && enabled && saved.online),
        );
        status.insert(
            "server_restarting".into(),
            serde_json::Value::Bool(live && enabled && saved.server_restarting),
        );
        status.insert(
            "process_id".into(),
            serde_json::Value::from(saved.process_id),
        );
        status.insert(
            "session_id".into(),
            serde_json::Value::from(saved.session_id),
        );
        status.insert(
            "updated_at".into(),
            serde_json::Value::from(saved.updated_at),
        );
        status.insert(
            "device_id".into(),
            serde_json::Value::from(saved.device_id.clone()),
        );
        status.insert(
            "password".into(),
            serde_json::Value::from(saved.password.clone()),
        );
        status.insert(
            "controllers".into(),
            serde_json::Value::from(saved.controllers.clone()),
        );
        status.insert("displays".into(), serde_json::Value::from(saved.displays));
        status.insert("mode".into(), serde_json::Value::from("service"));
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(status))
        .unwrap_or_else(|_| "{}".to_string())
}

/// `WriteUnattendedStatus`: split `device@password` and build the heartbeat.
#[allow(clippy::too_many_arguments)]
pub fn status_document(
    identity: &str,
    online: bool,
    session_id: u32,
    process_id: u32,
    updated_at: i64,
    server_restarting: bool,
    controllers: &[String],
    displays: usize,
) -> String {
    let (device_id, password) = match identity.find('@') {
        Some(separator) => (&identity[..separator], &identity[separator + 1..]),
        None => ("", ""),
    };
    serde_json::json!({
        "online": online,
        "server_restarting": !online && server_restarting,
        "mode": "service",
        "process_id": process_id,
        "session_id": session_id,
        "updated_at": updated_at,
        "device_id": device_id,
        "password": password,
        "controllers": controllers,
        "displays": displays,
    })
    .to_string()
}

/// Validate the shared identity version; version 1 is the only layout.
pub fn shared_identity_version_supported(version: Option<u32>) -> bool {
    version == Some(1)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, BOOL, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
        ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, FALSE, GENERIC_READ,
        GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
        GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, EqualSid, GetAce, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetTokenInformation, IsValidSid, IsWellKnownSid, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACL,
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR_CONTROL, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL,
        SYNCHRONIZE, WRITE_DAC,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
        HKEY_LOCAL_MACHINE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD, RRF_RT_REG_DWORD,
        RRF_SUBKEY_WOW6464KEY,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
    };
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_ProgramData, SHGetKnownFolderPath,
    };

    use super::{
        default_machine_security_policy, parse_host_heartbeat, status_document, HostHeartbeat,
        SecurityPolicy, STATUS_FILE,
    };

    pub struct Handle(HANDLE);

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
                // SAFETY: memory from LocalAlloc/LocalFree pairs.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn known_folder(id: &windows_sys::core::GUID) -> PathBuf {
        let mut raw: *mut u16 = null_mut();
        // SAFETY: `raw` receives an allocated string freed below.
        let result = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut raw) };
        if result < 0 || raw.is_null() {
            return PathBuf::new();
        }
        let mut length = 0usize;
        // SAFETY: the returned string is NUL terminated.
        while unsafe { *raw.add(length) } != 0 {
            length += 1;
        }
        let path = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(raw, length) });
        // SAFETY: SHGetKnownFolderPath allocates with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(raw.cast()) };
        PathBuf::from(path)
    }

    pub fn unattended_data_path() -> PathBuf {
        super::unattended_data_path_from(&known_folder(&FOLDERID_ProgramData))
    }

    pub fn unattended_log_path() -> PathBuf {
        super::unattended_log_path_from(&known_folder(&FOLDERID_LocalAppData))
    }

    pub fn is_administrator_process() -> bool {
        let mut sid = [0u8; 68];
        let mut size = sid.len() as u32;
        let mut member: BOOL = FALSE;
        // SAFETY: the buffer is a SECURITY_MAX_SID_SIZE byte array.
        unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                sid.as_mut_ptr().cast(),
                &mut size,
            ) != 0
                && CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut member) != 0
                && member != 0
        }
    }

    pub fn is_local_system_process() -> bool {
        let mut token: HANDLE = null_mut();
        // SAFETY: the token handle is closed at the end.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
        }
        let mut size = 0u32;
        // SAFETY: a null buffer asks for the size.
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size) };
        let mut buffer = vec![0u8; size as usize];
        // SAFETY: the buffer is exactly the reported size.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            ) != 0
        };
        // SAFETY: the token is owned here.
        unsafe { CloseHandle(token) };
        ok && {
            let user = buffer.as_ptr().cast::<TOKEN_USER>();
            // SAFETY: a successful TokenUser query fills the SID pointer.
            unsafe { IsWellKnownSid((*user).User.Sid, WinLocalSystemSid) != 0 }
        }
    }

    fn read_startup_value(name: &str) -> Result<Option<u32>, String> {
        let key = wide(super::REGISTRY_KEY);
        let value_name = wide(name);
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: the buffer and size match one DWORD.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value_name.as_ptr(),
                RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
                null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(format!(
                "cannot read the unattended startup value (Win32={status})"
            ));
        }
        Ok(Some(value))
    }

    fn write_startup_value(key: HKEY, name: &str, value: Option<u32>) -> bool {
        let value_name = wide(name);
        match value {
            None => {
                // SAFETY: an open key and a NUL-terminated value name.
                let status = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
                status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND
            }
            Some(value) => {
                let bytes = value.to_ne_bytes();
                // SAFETY: the byte slice outlives the call.
                unsafe {
                    RegSetValueExW(
                        key,
                        value_name.as_ptr(),
                        0,
                        REG_DWORD,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                    ) == ERROR_SUCCESS
                }
            }
        }
    }

    /// `None` means the value is absent (predates the machine-wide setting).
    pub fn query_unattended_preference() -> Result<Option<bool>, String> {
        match read_startup_value("Enabled")? {
            None => Ok(None),
            Some(value) if value <= 1 => Ok(Some(value == 1)),
            Some(_) => Err("invalid unattended startup preference".to_string()),
        }
    }

    pub fn query_shared_identity_version() -> Result<Option<u32>, String> {
        read_startup_value("SharedIdentityVersion")
    }

    pub fn is_shared_identity_service_configured() -> bool {
        matches!(query_shared_identity_version(), Ok(Some(1)))
    }

    pub fn is_unattended_enabled() -> bool {
        matches!(query_unattended_preference(), Ok(Some(true)))
    }

    fn write_startup_preference(enabled: Option<bool>, version: Option<u32>) -> bool {
        if !is_administrator_process() {
            return false;
        }
        let key_name = wide(super::REGISTRY_KEY);
        let mut key: HKEY = null_mut();
        // SAFETY: the key handle is closed below.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                key_name.as_ptr(),
                0,
                null(),
                0,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                null(),
                &mut key,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return false;
        }
        let ok = write_startup_value(key, "Enabled", enabled.map(u32::from))
            && version.map_or(true, |version| {
                write_startup_value(key, "SharedIdentityVersion", Some(version))
            });
        // SAFETY: the key is owned here.
        unsafe { RegCloseKey(key) };
        ok
    }

    pub fn set_unattended_enabled(enabled: Option<bool>) -> bool {
        write_startup_preference(enabled, if enabled == Some(true) { Some(1) } else { None })
    }

    pub fn restore_unattended_preference(enabled: Option<bool>, version: u32) -> bool {
        write_startup_preference(enabled, Some(version))
    }

    fn file_info(handle: HANDLE) -> Result<BY_HANDLE_FILE_INFORMATION, u32> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is valid and the struct is plain data.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(info)
    }

    fn is_reparse(info: &BY_HANDLE_FILE_INFORMATION) -> bool {
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    fn verify_handle_not_reparse(
        handle: HANDLE,
        expect_directory: bool,
    ) -> Result<BY_HANDLE_FILE_INFORMATION, String> {
        let info = file_info(handle)
            .map_err(|code| format!("GetFileInformationByHandle failed (Win32={code})"))?;
        if is_reparse(&info) {
            return Err("reparse point rejected".to_string());
        }
        if expect_directory {
            if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err("path is not a directory".to_string());
            }
        } else {
            if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err("path is a directory".to_string());
            }
            if info.nNumberOfLinks != 1 {
                return Err(format!(
                    "hardlinked file rejected (links={})",
                    info.nNumberOfLinks
                ));
            }
        }
        Ok(info)
    }

    fn parent_allows_safe_target(target: &Path) -> Result<(), String> {
        let Some(parent) = target.parent() else {
            return Err("target path has no parent directory".to_string());
        };
        if parent.as_os_str().is_empty() {
            return Err("target path has no parent directory".to_string());
        }
        let name = wide(&parent.to_string_lossy());
        // SAFETY: the parent handle is owned by the guard.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                0x80,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("cannot open parent directory (Win32={})", unsafe {
                GetLastError()
            }));
        }
        let handle = Handle(handle);
        let info = file_info(handle.get())
            .map_err(|code| format!("cannot inspect parent directory (Win32={code})"))?;
        if is_reparse(&info) {
            return Err("parent directory reparse point rejected".to_string());
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err("parent path is not a directory".to_string());
        }
        Ok(())
    }

    struct SecurityEvaluation {
        owner_trusted: bool,
        private_access: bool,
        canonical_complete: bool,
        diagnostic: String,
    }

    fn parse_trusted_sids(policy: &SecurityPolicy) -> Vec<PSID> {
        policy
            .trusted_sids
            .iter()
            .filter_map(|text| {
                let name = wide(text);
                let mut sid: PSID = null_mut();
                // SAFETY: the returned SID is freed by LocalMem below.
                if unsafe { ConvertStringSidToSidW(name.as_ptr(), &mut sid) } == 0 {
                    return None;
                }
                Some(sid)
            })
            .collect()
    }

    fn matches_trusted_sid(sid: PSID, trusted: &[PSID]) -> bool {
        if sid.is_null() {
            return false;
        }
        // SAFETY: both SIDs are validated by their producers.
        unsafe {
            IsValidSid(sid) != 0
                && trusted
                    .iter()
                    .any(|candidate| EqualSid(sid, *candidate) != 0)
        }
    }

    fn format_sid(sid: PSID) -> String {
        if sid.is_null() {
            return "invalid-sid".to_string();
        }
        let mut raw: *mut u16 = null_mut();
        // SAFETY: a valid SID produces an allocated string.
        if unsafe {
            windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &mut raw)
        } == 0
        {
            return "unconvertible-sid".to_string();
        }
        let mut length = 0usize;
        // SAFETY: the string is NUL terminated.
        while unsafe { *raw.add(length) } != 0 {
            length += 1;
        }
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(raw, length) });
        let pointer = LocalMem(raw.cast());
        drop(pointer);
        text
    }

    fn evaluate_handle_security(
        handle: HANDLE,
        directory: bool,
        trusted: &[PSID],
    ) -> Result<SecurityEvaluation, String> {
        let mut evaluation = SecurityEvaluation {
            owner_trusted: false,
            private_access: false,
            canonical_complete: false,
            diagnostic: String::new(),
        };
        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSID = null_mut();
        // SAFETY: all out pointers are plain, the descriptor is freed below.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!("GetSecurityInfo failed (Win32={status})"));
        }
        let descriptor = LocalMem(descriptor.cast());
        if !matches_trusted_sid(owner, trusted) {
            evaluation.diagnostic = format!("untrusted owner {}", format_sid(owner));
            return Ok(evaluation);
        }
        evaluation.owner_trusted = true;
        if dacl.is_null() {
            evaluation.diagnostic = "empty or null DACL".to_string();
            return Ok(evaluation);
        }
        // SAFETY: a non-null DACL from GetSecurityInfo is valid.
        let ace_count = unsafe { (*dacl).AceCount };
        if ace_count == 0 {
            evaluation.diagnostic = "empty or null DACL".to_string();
            return Ok(evaluation);
        }
        let required_flags = if directory {
            (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u8
        } else {
            0
        };
        let mut explicit_full_access = vec![false; trusted.len()];
        for index in 0..u32::from(ace_count) {
            let mut raw: *mut c_void = null_mut();
            // SAFETY: the ACL and index are valid.
            if unsafe { GetAce(dacl, index, &mut raw) } == 0 || raw.is_null() {
                evaluation.diagnostic = format!("cannot read ACE at index {index}");
                return Ok(evaluation);
            }
            // SAFETY: an allow ACE has the ACCESS_ALLOWED_ACE layout.
            let ace = unsafe { &*raw.cast::<ACCESS_ALLOWED_ACE>() };
            let ace_sid: PSID = std::ptr::addr_of!(ace.SidStart) as PSID;
            let header = &ace.Header;
            // ACCESS_ALLOWED/DENIED/AUDIT/ALARM are the only known layouts.
            let known_layout = (0..=3).contains(&u32::from(header.AceType));
            if header.AceType != 0
                || !known_layout
                || !matches_trusted_sid(ace_sid, trusted)
                || header.AceFlags & required_flags != required_flags
            {
                evaluation.diagnostic = format!(
                    "unexpected ACE type={} flags=0x{:x} mask=0x{:x} sid={}",
                    header.AceType,
                    header.AceFlags,
                    ace.Mask,
                    format_sid(ace_sid)
                );
                return Ok(evaluation);
            }
            if header.AceFlags & (0x10 | 0x08 | 0x04) == 0
                && ace.Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS
            {
                for (index, sid) in trusted.iter().enumerate() {
                    // SAFETY: both SIDs are valid.
                    if unsafe { EqualSid(ace_sid, *sid) } != 0 {
                        explicit_full_access[index] = true;
                    }
                }
            }
        }
        evaluation.private_access = true;
        let mut control: SECURITY_DESCRIPTOR_CONTROL = 0;
        let mut revision = 0u32;
        // SAFETY: the descriptor came from GetSecurityInfo.
        let protected = unsafe {
            GetSecurityDescriptorControl(descriptor.0.cast(), &mut control, &mut revision) != 0
                && control & SE_DACL_PROTECTED != 0
        };
        if !protected {
            evaluation.diagnostic = "DACL inheritance protection missing".to_string();
            return Ok(evaluation);
        }
        if explicit_full_access.iter().any(|covered| !covered) {
            evaluation.diagnostic = "DACL missing full access for required principal".to_string();
            return Ok(evaluation);
        }
        evaluation.canonical_complete = true;
        Ok(evaluation)
    }

    fn apply_protected_dacl(handle: HANDLE, sddl: &str) -> Result<(), String> {
        let name = wide(sddl);
        let mut descriptor: PSID = null_mut();
        // SAFETY: the returned descriptor is freed by LocalMem.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                name.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(format!(
                "invalid security descriptor SDDL (Win32={})",
                unsafe { GetLastError() }
            ));
        }
        let descriptor = LocalMem(descriptor.cast());
        let mut present: BOOL = FALSE;
        let mut defaulted: BOOL = FALSE;
        let mut acl: *mut ACL = null_mut();
        // SAFETY: a valid descriptor is queried.
        if unsafe {
            GetSecurityDescriptorDacl(descriptor.0.cast(), &mut present, &mut acl, &mut defaulted)
        } == 0
            || present == 0
            || acl.is_null()
        {
            return Err("security descriptor missing DACL".to_string());
        }
        // `SetSecurityInfo` would propagate inheritable ACEs to existing
        // children; the original sets only this directory's descriptor via
        // NtSetSecurityObject, so children keep their own security for
        // independent validation.
        let status = unsafe {
            windows_sys::Win32::Security::Authorization::SetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!("Cannot set directory DACL (Win32={status})"));
        }
        Ok(())
    }

    fn create_directory_if_missing(root: &Path, sddl: &str) -> Result<(), String> {
        let name = wide(sddl);
        let mut descriptor: PSID = null_mut();
        // SAFETY: the descriptor is freed by LocalMem.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                name.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(format!(
                "invalid directory security descriptor (Win32={})",
                unsafe { GetLastError() }
            ));
        }
        let descriptor = LocalMem(descriptor.cast());
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let path = wide(&root.to_string_lossy());
        // SAFETY: the path and descriptor are live for the call.
        let created = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } != 0;
        let error = if created {
            ERROR_SUCCESS
        } else {
            unsafe { GetLastError() }
        };
        if !created && error != ERROR_ALREADY_EXISTS {
            return Err(format!("CreateDirectoryW failed (Win32={error})"));
        }
        Ok(())
    }

    fn open_directory(root: &Path, access: u32) -> WindowsHandle {
        let path = wide(&root.to_string_lossy());
        // SAFETY: the returned handle is owned by the guard.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        WindowsHandle(handle)
    }

    struct WindowsHandle(HANDLE);

    impl WindowsHandle {
        fn get(&self) -> HANDLE {
            self.0
        }
        fn is_valid(&self) -> bool {
            !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE
        }
    }

    impl Drop for WindowsHandle {
        fn drop(&mut self) {
            if self.is_valid() {
                // SAFETY: the handle is owned here.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn prepare_private_directory(root: &Path, create: bool) -> Result<(), String> {
        prepare_private_directory_with(root, create, &default_machine_security_policy())
    }

    pub fn prepare_private_directory_with(
        root: &Path,
        create: bool,
        policy: &SecurityPolicy,
    ) -> Result<(), String> {
        if root.as_os_str().is_empty() {
            return Err("empty directory path".to_string());
        }
        let trusted = parse_trusted_sids(policy);
        if trusted.is_empty() {
            return Err("invalid security policy".to_string());
        }
        let result = (|| {
            parent_allows_safe_target(root)?;
            if create {
                create_directory_if_missing(root, policy.directory_sddl)?;
            }
            let handle = open_directory(root, 0x80 | READ_CONTROL);
            if !handle.is_valid() {
                return Err(format!("cannot open directory (Win32={})", unsafe {
                    GetLastError()
                }));
            }
            verify_handle_not_reparse(handle.get(), true)?;
            let evaluation = evaluate_handle_security(handle.get(), true, &trusted)?;
            if !evaluation.owner_trusted || !evaluation.private_access {
                return Err(evaluation.diagnostic);
            }
            Ok(())
        })();
        for sid in trusted {
            // SAFETY: SIDs allocated by ConvertStringSidToSidW.
            unsafe { LocalFree(sid.cast()) };
        }
        result
    }

    pub fn repair_private_directory(root: &Path, create: bool) -> Result<bool, String> {
        repair_private_directory_with(root, create, &default_machine_security_policy())
    }

    pub fn repair_private_directory_with(
        root: &Path,
        create: bool,
        policy: &SecurityPolicy,
    ) -> Result<bool, String> {
        if root.as_os_str().is_empty() {
            return Err("empty directory path".to_string());
        }
        let trusted = parse_trusted_sids(policy);
        if trusted.is_empty() {
            return Err("invalid security policy".to_string());
        }
        let result = (|| {
            parent_allows_safe_target(root)?;
            if create {
                create_directory_if_missing(root, policy.directory_sddl)?;
            }
            let mut attempt = 0u32;
            let handle = loop {
                let handle = open_directory(root, 0x80 | READ_CONTROL | WRITE_DAC);
                if handle.is_valid() {
                    break handle;
                }
                let code = unsafe { GetLastError() };
                if code != ERROR_SHARING_VIOLATION || attempt == 3 {
                    return Err(format!(
                        "cannot open directory for DACL repair (Win32={code})"
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(250u64 << attempt));
                attempt += 1;
            };
            verify_handle_not_reparse(handle.get(), true)?;
            let evaluation = evaluate_handle_security(handle.get(), true, &trusted)?;
            if !evaluation.owner_trusted {
                return Err(evaluation.diagnostic);
            }
            if evaluation.canonical_complete {
                return Ok(false);
            }
            apply_protected_dacl(handle.get(), policy.directory_sddl)?;
            let verified = evaluate_handle_security(handle.get(), true, &trusted)?;
            if !verified.owner_trusted || !verified.private_access || !verified.canonical_complete {
                return Err(if verified.diagnostic.is_empty() {
                    "post-repair directory verification failed".to_string()
                } else {
                    verified.diagnostic
                });
            }
            Ok(true)
        })();
        for sid in trusted {
            // SAFETY: SIDs allocated by ConvertStringSidToSidW.
            unsafe { LocalFree(sid.cast()) };
        }
        result
    }

    pub fn open_private_machine_file(
        root: &Path,
        path: &Path,
        access: u32,
        sharing: u32,
        creation: u32,
        flags: u32,
    ) -> Result<Handle, String> {
        open_private_machine_file_with(
            root,
            path,
            access,
            sharing,
            creation,
            flags,
            &default_machine_security_policy(),
        )
    }

    pub fn open_private_machine_file_with(
        root: &Path,
        path: &Path,
        access: u32,
        sharing: u32,
        creation: u32,
        flags: u32,
        policy: &SecurityPolicy,
    ) -> Result<Handle, String> {
        if path.parent() != Some(root) {
            return Err("file is outside the private root".to_string());
        }
        let trusted = parse_trusted_sids(policy);
        if trusted.is_empty() {
            return Err("invalid security policy".to_string());
        }
        prepare_private_directory_with(root, false, policy)?;
        let sddl = if is_local_system_process() {
            policy.system_file_sddl
        } else {
            policy.admin_file_sddl
        };
        let name = wide(sddl);
        let mut descriptor: PSID = null_mut();
        // SAFETY: the descriptor is freed by LocalMem.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                name.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(format!(
                "invalid file security descriptor (Win32={})",
                unsafe { GetLastError() }
            ));
        }
        let descriptor = LocalMem(descriptor.cast());
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let file_name = wide(&path.to_string_lossy());
        // SAFETY: the path and descriptor are live for the call.
        let file = unsafe {
            CreateFileW(
                file_name.as_ptr(),
                access | 0x80 | READ_CONTROL,
                sharing,
                &attributes,
                creation,
                flags | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        for sid in &trusted {
            // SAFETY: SIDs allocated by ConvertStringSidToSidW.
            unsafe { LocalFree((*sid).cast()) };
        }
        if file == INVALID_HANDLE_VALUE {
            return Err(format!(
                "cannot open private machine file (Win32={})",
                unsafe { GetLastError() }
            ));
        }
        let handle = Handle(file);
        verify_handle_not_reparse(handle.get(), false)?;
        let evaluation = evaluate_handle_security(handle.get(), false, &trusted)?;
        if evaluation.owner_trusted && evaluation.private_access {
            Ok(handle)
        } else {
            Err(evaluation.diagnostic)
        }
    }

    pub fn write_private_machine_file(
        root: &Path,
        path: &Path,
        contents: &[u8],
        write_through: bool,
    ) -> Result<(), String> {
        let attributes_path = wide(&path.to_string_lossy());
        // SAFETY: a query only.
        let attributes = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(attributes_path.as_ptr())
        };
        if attributes != u32::MAX
            && attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
        {
            return Err("refusing to replace a reparse point or directory".to_string());
        }
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let temporary = path.with_extension(format!(
            "tmp-{}-{}-{}",
            unsafe { GetCurrentProcessId() },
            unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() },
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        {
            let output = open_private_machine_file(
                root,
                &temporary,
                GENERIC_WRITE,
                0,
                1, // CREATE_NEW
                FILE_ATTRIBUTE_NORMAL,
            )?;
            let mut written = 0u32;
            // SAFETY: the buffer outlives the call.
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::WriteFile(
                    output.get(),
                    contents.as_ptr(),
                    contents.len() as u32,
                    &mut written,
                    null_mut(),
                )
            } != 0
                && written == contents.len() as u32
                && (!write_through
                    || unsafe {
                        windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(output.get())
                    } != 0);
            if !ok {
                drop(output);
                let _ = std::fs::remove_file(&temporary);
                return Err("cannot write private machine file".to_string());
            }
        }
        let result = replace_temporary_file(&temporary, path, write_through);
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    fn replace_temporary_file(
        temporary: &Path,
        target: &Path,
        write_through: bool,
    ) -> Result<(), String> {
        let from = wide(&temporary.to_string_lossy());
        let to = wide(&target.to_string_lossy());
        let flags = windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
            | if write_through {
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH
            } else {
                0
            };
        // SAFETY: both paths are NUL terminated and live for the call.
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), flags)
        } == 0
        {
            return Err(format!(
                "cannot replace private machine file (Win32={})",
                unsafe { GetLastError() }
            ));
        }
        Ok(())
    }

    pub fn remove_private_directory(root: &Path) -> Result<(), String> {
        if !is_administrator_process() || root.as_os_str().is_empty() {
            return Err("administrator privileges required".to_string());
        }
        std::fs::remove_dir_all(root).map_err(|error| error.to_string())
    }

    pub fn remove_cacrremote_app_data(app_data: &Path) -> Result<(), String> {
        if !app_data.is_absolute() {
            return Err("invalid app data path".to_string());
        }
        std::fs::remove_dir_all(app_data.join("CaCrRemote")).map_err(|error| error.to_string())
    }

    pub fn remove_uninstall_data() -> Result<(), String> {
        if !is_administrator_process() {
            return Err("administrator privileges required".to_string());
        }
        let local = known_folder(&FOLDERID_LocalAppData);
        let roaming = known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData);
        let windows = known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Windows);
        if local.as_os_str().is_empty()
            || roaming.as_os_str().is_empty()
            || windows.as_os_str().is_empty()
        {
            return Err("cannot resolve known folders".to_string());
        }
        remove_private_directory(&unattended_data_path())?;
        for folder in [local, roaming] {
            remove_cacrremote_app_data(&folder)?;
        }
        let _ = windows;
        Ok(())
    }

    pub fn write_unattended_status(
        identity: &str,
        online: bool,
        session_id: u32,
        server_restarting: bool,
        controllers: &[String],
        displays: usize,
    ) -> Result<(), String> {
        let root = unattended_data_path();
        if root.as_os_str().is_empty() {
            return Err("cannot resolve unattended data path".to_string());
        }
        if is_local_system_process() && prepare_private_directory(&root, false).is_err() {
            repair_private_directory(&root, false)?;
        }
        let document = status_document(
            identity,
            online,
            session_id,
            unsafe { GetCurrentProcessId() },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0),
            server_restarting,
            controllers,
            displays,
        );
        write_private_machine_file(&root, &root.join(STATUS_FILE), document.as_bytes(), false)
    }

    fn read_host_heartbeat() -> Option<HostHeartbeat> {
        if !is_administrator_process()
            || prepare_private_directory(&unattended_data_path(), false).is_err()
        {
            return None;
        }
        let root = unattended_data_path();
        let path = root.join(STATUS_FILE);
        let file = open_private_machine_file(
            &root,
            &path,
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
        )
        .ok()?;
        let mut buffer = [0u8; 4096];
        let mut read = 0u32;
        // SAFETY: the buffer is valid for the call.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                file.get(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut read,
                null_mut(),
            )
        } != 0;
        if !ok || read as usize == buffer.len() {
            return None;
        }
        parse_host_heartbeat(std::str::from_utf8(&buffer[..read as usize]).ok()?)
    }

    fn process_alive_in_session(process_id: u32, session_id: u32) -> bool {
        // SAFETY: OpenProcess returns an owned handle or null.
        let process = unsafe {
            windows_sys::Win32::System::Threading::OpenProcess(
                windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION
                    | SYNCHRONIZE,
                0,
                process_id,
            )
        };
        if process.is_null() {
            return false;
        }
        let handle = Handle(process);
        // SAFETY: the handle is valid.
        if unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle.get(), 0) }
            != windows_sys::Win32::Foundation::WAIT_TIMEOUT
        {
            return false;
        }
        let mut session = 0u32;
        // SAFETY: the process is alive and the out pointer is valid.
        unsafe {
            windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                process_id,
                &mut session,
            ) != 0
                && session == session_id
        }
    }

    pub fn read_unattended_host_presence() -> String {
        let saved = read_host_heartbeat();
        let live = saved.as_ref().is_some_and(|heartbeat| {
            super::heartbeat_is_live(heartbeat, now_seconds(), process_alive_in_session)
        });
        super::host_presence_json(saved.as_ref(), live)
    }

    pub fn read_unattended_status() -> String {
        let saved = read_host_heartbeat();
        let live = saved.as_ref().is_some_and(|heartbeat| {
            super::heartbeat_is_live(heartbeat, now_seconds(), process_alive_in_session)
        });
        super::unattended_status_json(is_unattended_enabled(), saved.as_ref(), live)
    }

    fn now_seconds() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0)
    }

    /// `SharedHostIdentity::Configured`: the machine snapshot exists.
    pub fn shared_identity_configured() -> bool {
        let root = unattended_data_path();
        if root.as_os_str().is_empty() {
            return false;
        }
        let path = root.join("shared-identity.json");
        let name = wide(&path.to_string_lossy());
        // SAFETY: plain attribute query.
        unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(name.as_ptr()) != u32::MAX
        }
    }

    fn process_created(process: HANDLE) -> u64 {
        let mut created: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
        let mut exited: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
        let mut kernel: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
        let mut user: windows_sys::Win32::Foundation::FILETIME = unsafe { std::mem::zeroed() };
        // SAFETY: the process handle is live and the structs are plain output.
        if unsafe {
            windows_sys::Win32::System::Threading::GetProcessTimes(
                process,
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return 0;
        }
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
    }

    fn process_path(process: HANDLE) -> String {
        let mut buffer = [0u16; 32768];
        let mut count = buffer.len() as u32;
        // SAFETY: the buffer is sized as reported.
        if unsafe {
            windows_sys::Win32::System::Threading::QueryFullProcessImageNameW(
                process,
                0,
                buffer.as_mut_ptr(),
                &mut count,
            )
        } == 0
        {
            return String::new();
        }
        String::from_utf16_lossy(&buffer[..count as usize])
    }

    /// `SharedHostIdentity::GuiPresent`: the recorded GUI owner is still the
    /// same process, in the same interactive session, running the same image.
    pub fn gui_present() -> bool {
        (|| -> Result<bool, String> {
            if prepare_private_directory(&unattended_data_path(), false).is_err() {
                return Ok(false);
            }
            let root = unattended_data_path();
            let bytes = read_machine_file(&root, "gui-owner.json", 64 * 1024)?;
            let owner: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            let pid = owner.get("pid").and_then(serde_json::Value::as_u64);
            let created = owner.get("created").and_then(serde_json::Value::as_u64);
            let session = owner.get("session").and_then(serde_json::Value::as_u64);
            let executable = owner
                .get("executable")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let (Some(pid), Some(created), Some(session)) = (pid, created, session) else {
                return Ok(false);
            };
            // SAFETY: OpenProcess returns an owned handle or null.
            let process = unsafe {
                windows_sys::Win32::System::Threading::OpenProcess(
                    windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION
                        | SYNCHRONIZE,
                    0,
                    pid as u32,
                )
            };
            if process.is_null() {
                return Ok(false);
            }
            let process = Handle(process);
            // SAFETY: the handle is live.
            if unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(process.get(), 0)
            } != windows_sys::Win32::Foundation::WAIT_TIMEOUT
            {
                return Ok(false);
            }
            if process_created(process.get()) != created {
                return Ok(false);
            }
            let mut actual = 0u32;
            // SAFETY: plain session query.
            let matched = unsafe {
                windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                    pid as u32,
                    &mut actual,
                )
            } != 0
                && actual != 0
                && u64::from(actual) == session;
            Ok(matched && process_path(process.get()) == executable)
        })()
        .unwrap_or(false)
    }

    fn read_machine_file(root: &Path, name: &str, limit: usize) -> Result<Vec<u8>, String> {
        let path = root.join(name);
        let file = open_private_machine_file(
            root,
            &path,
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
        )?;
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let mut read = 0u32;
            // SAFETY: the buffer and handle are live.
            if unsafe {
                windows_sys::Win32::Storage::FileSystem::ReadFile(
                    file.get(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            } == 0
            {
                return Err("cannot read machine identity file".to_string());
            }
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read as usize]);
            if bytes.len() > limit {
                return Err("machine identity file is too large".to_string());
            }
        }
        Ok(bytes)
    }

    fn unhex(text: &str) -> Result<Vec<u8>, String> {
        if text.len() % 2 != 0 {
            return Err("Invalid identity cache encoding".to_string());
        }
        let nibble = |byte: u8| -> Result<u8, String> {
            match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                _ => Err("Invalid identity cache encoding".to_string()),
            }
        };
        let mut bytes = Vec::with_capacity(text.len() / 2);
        for pair in text.as_bytes().chunks(2) {
            bytes.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
        }
        Ok(bytes)
    }

    fn id_shape_valid(identity: &[u8]) -> bool {
        if identity.first() == Some(&0) {
            return true;
        }
        identity.len() == 17
            && identity[16] == 0
            && identity[9] == b'@'
            && identity[..9].iter().all(u8::is_ascii_digit)
            && identity[10..16].iter().all(|byte| *byte != 0)
    }

    fn validate_cache_v3(bytes: &[u8], allow_unregistered: bool) -> bool {
        if bytes.len() != 448 {
            return false;
        }
        let magic = u32::from_ne_bytes(bytes[0..4].try_into().unwrap_or_default());
        let version = u32::from_ne_bytes(bytes[4..8].try_into().unwrap_or_default());
        let checksum = u32::from_ne_bytes(bytes[444..448].try_into().unwrap_or_default());
        if magic != 0x3344_4358 || version != 3 || checksum != fnv1a(&bytes[..444]) {
            return false;
        }
        let login = &bytes[8..25];
        let self_hosted = &bytes[8 + 71..8 + 88];
        let pending = &bytes[96..113];
        let registered = login.first() != Some(&0) || self_hosted.first() != Some(&0);
        id_shape_valid(login)
            && id_shape_valid(self_hosted)
            && id_shape_valid(pending)
            && (allow_unregistered || registered)
    }

    fn fnv1a(bytes: &[u8]) -> u32 {
        let mut hash = 2_166_136_261u32;
        for byte in bytes {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(16_777_619);
        }
        hash
    }

    /// Trusted-device store validation from `ValidateTrustedDevices`.
    pub fn trusted_devices_store_valid(devices: &serde_json::Value) -> bool {
        let Some(object) = devices.as_object() else {
            return false;
        };
        if object.get("version").and_then(serde_json::Value::as_u64) != Some(2)
            || object.contains_key("private_key")
        {
            return false;
        }
        let Some(list) = object.get("devices").and_then(serde_json::Value::as_array) else {
            return false;
        };
        if list.len() > 128 {
            return false;
        }
        let mut keys = std::collections::BTreeSet::new();
        for device in list {
            let Some(key) = device.get("public_key").and_then(serde_json::Value::as_str) else {
                return false;
            };
            if unhex(key).map(|bytes| bytes.len()) != Ok(32) || !keys.insert(key.to_string()) {
                return false;
            }
            for field in ["name", "device_id"] {
                let Some(label) = device.get(field).and_then(serde_json::Value::as_str) else {
                    return false;
                };
                if label.len() > 128 || label.bytes().any(|byte| byte < 32 || byte == 127) {
                    return false;
                }
            }
        }
        true
    }

    fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
        if std::fs::rename(&temporary, path).is_err() {
            let _ = std::fs::remove_file(path);
            std::fs::rename(&temporary, path).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// The host's machine identity imported into a private per-process cache,
    /// holding the exclusive machine lease for the host's lifetime.
    pub struct HostIdentity {
        pub cache: PathBuf,
        pub trusted: PathBuf,
        pub host_config: String,
        _lease: Handle,
    }

    /// `SharedHostIdentity::AcquireHost`. Requires SYSTEM and a published
    /// machine snapshot; returns the machine cache paths and lease handle.
    pub fn acquire_host_identity() -> Result<HostIdentity, String> {
        if !is_local_system_process() {
            return Err("Machine identity requires SYSTEM".to_string());
        }
        prepare_private_directory(&unattended_data_path(), false)?;
        let root = unattended_data_path();
        let lease = open_private_machine_file(
            &root,
            &root.join("identity-owner.lock"),
            GENERIC_READ | GENERIC_WRITE,
            0,
            windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
        )
        .map_err(|_| "Machine identity is already in use".to_string())?;
        let bytes = read_machine_file(&root, "shared-identity.json", 256 * 1024)?;
        let snapshot: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if snapshot.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("Unsupported shared identity version".to_string());
        }
        let lan_bootstrap = snapshot
            .get("lan_bootstrap")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let cache_bytes = unhex(
            snapshot
                .get("cache_v3")
                .and_then(serde_json::Value::as_str)
                .ok_or("Missing shared identity cache")?,
        )?;
        if !validate_cache_v3(&cache_bytes, lan_bootstrap) {
            return Err("Invalid shared identity cache".to_string());
        }
        let trust_key = snapshot
            .get("trust_private_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("Missing shared device identity key")?;
        if unhex(trust_key)?.len() != 32 {
            return Err("Invalid shared device identity key".to_string());
        }
        let devices = snapshot
            .get("trusted_devices")
            .cloned()
            .ok_or("Missing shared trusted device store")?;
        if !trusted_devices_store_valid(&devices) {
            return Err("Invalid shared trusted device store".to_string());
        }
        let host_config = snapshot
            .get("host_config")
            .and_then(serde_json::Value::as_str)
            .ok_or("Shared host configuration is missing")?
            .to_string();

        let cache = root.join("host");
        let trusted = cache.join("trusted-devices");
        std::fs::create_dir_all(&trusted).map_err(|error| error.to_string())?;
        let identity = serde_json::json!({
            "version": 1,
            "trust_private_key": trust_key,
        });
        write_atomic(
            &trusted.join("identity.json"),
            identity.to_string().as_bytes(),
        )?;
        write_atomic(
            &trusted.join("devices.json"),
            devices.to_string().as_bytes(),
        )?;

        let mut local = cache_bytes.clone();
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        getrandom::getrandom(&mut key).map_err(|_| "Cannot create local cache encryption keys")?;
        getrandom::getrandom(&mut iv).map_err(|_| "Cannot create local cache encryption keys")?;
        local[47..63].copy_from_slice(&key);
        local[63..79].copy_from_slice(&iv);
        let checksum = fnv1a(&local[..444]);
        local[444..448].copy_from_slice(&checksum.to_ne_bytes());
        write_atomic(&cache.join("secure_cache_v3.enc"), &local)?;
        write_atomic(&cache.join("secure_cache_v2.enc"), &local[8..96])?;
        write_atomic(&cache.join("config.ini"), host_config.as_bytes())?;
        Ok(HostIdentity {
            cache,
            trusted,
            host_config,
            _lease: lease,
        })
    }

    fn hex(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            text.push(DIGITS[usize::from(byte >> 4)] as char);
            text.push(DIGITS[usize::from(byte & 15)] as char);
        }
        text
    }

    struct Snapshot {
        cache_v3: Vec<u8>,
        trust_key: String,
        devices: serde_json::Value,
        host_config: String,
        lan_bootstrap: bool,
    }

    fn parse_shared_snapshot(bytes: &[u8]) -> Result<Snapshot, String> {
        let snapshot: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if snapshot.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("Unsupported shared identity version".to_string());
        }
        let lan_bootstrap = snapshot
            .get("lan_bootstrap")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let cache_v3 = unhex(
            snapshot
                .get("cache_v3")
                .and_then(serde_json::Value::as_str)
                .ok_or("Missing shared identity cache")?,
        )?;
        if !validate_cache_v3(&cache_v3, lan_bootstrap) {
            return Err("Invalid shared identity cache".to_string());
        }
        let trust_key = snapshot
            .get("trust_private_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("Missing shared device identity key")?
            .to_string();
        if unhex(&trust_key)?.len() != 32 {
            return Err("Invalid shared device identity key".to_string());
        }
        let devices = snapshot
            .get("trusted_devices")
            .cloned()
            .ok_or("Missing shared trusted device store")?;
        if !trusted_devices_store_valid(&devices) {
            return Err("Invalid shared trusted device store".to_string());
        }
        let host_config = snapshot
            .get("host_config")
            .and_then(serde_json::Value::as_str)
            .ok_or("Shared host configuration is missing")?
            .to_string();
        Ok(Snapshot {
            cache_v3,
            trust_key,
            devices,
            host_config,
            lan_bootstrap,
        })
    }

    fn read_shared_snapshot_bytes() -> Result<Vec<u8>, String> {
        let root = unattended_data_path();
        prepare_private_directory(&root, false)?;
        read_machine_file(&root, "shared-identity.json", 256 * 1024)
    }

    /// The published snapshot, for the running host and diagnostics.
    pub fn read_shared_snapshot() -> Result<Vec<u8>, String> {
        if !is_administrator_process() && !is_local_system_process() {
            return Err("Shared machine identity requires administrator privileges".to_string());
        }
        read_shared_snapshot_bytes()
    }

    /// The GUI keeps encrypting its own thumbnails and saved credentials with
    /// keys that never leave the user profile.
    fn preserve_local_cipher(cache: &Path, local: &mut [u8]) -> Result<(), String> {
        let mut existing = false;
        for name in [
            "secure_cache_v3.enc",
            "secure_cache_v2.enc",
            "secure_cache.enc",
        ] {
            let path = cache.join(name);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            existing = true;
            let (key, iv) = match (name, bytes.len()) {
                ("secure_cache_v3.enc", 448) => {
                    if !validate_cache_v3(&bytes, true) {
                        continue;
                    }
                    (47..63, 63..79)
                }
                ("secure_cache_v2.enc", 88) | ("secure_cache.enc", 72) => (39..55, 55..71),
                _ => continue,
            };
            local[47..63].copy_from_slice(&bytes[key]);
            local[63..79].copy_from_slice(&bytes[iv]);
            return Ok(());
        }
        if existing {
            return Err("Cannot preserve this user's saved-connection encryption keys".to_string());
        }
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        getrandom::getrandom(&mut key).map_err(|_| "Cannot create local cache encryption keys")?;
        getrandom::getrandom(&mut iv).map_err(|_| "Cannot create local cache encryption keys")?;
        local[47..63].copy_from_slice(&key);
        local[63..79].copy_from_slice(&iv);
        Ok(())
    }

    /// The user-session GUI's claim on the machine identity. Keeping the
    /// lease and owner marker alive tells the service to keep the SYSTEM host
    /// running while this window is open.
    pub struct GuiIdentity {
        pub cache: PathBuf,
        pub trusted: PathBuf,
        pub host_config: String,
        owner: PathBuf,
        process_id: u32,
        created: u64,
        _lease: Handle,
    }

    // SAFETY: the only handle is closed in `Drop`; Win32 handles are
    // process-wide objects and may be closed from any thread.
    unsafe impl Send for GuiIdentity {}

    impl Drop for GuiIdentity {
        fn drop(&mut self) {
            let same_owner =
                read_machine_file(&unattended_data_path(), "gui-owner.json", 64 * 1024)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|owner| {
                        owner.get("pid").and_then(serde_json::Value::as_u64)
                            == Some(u64::from(self.process_id))
                            && owner.get("created").and_then(serde_json::Value::as_u64)
                                == Some(self.created)
                    });
            if same_owner {
                let name = wide(&self.owner.to_string_lossy());
                // SAFETY: plain file deletion of the marker we own.
                unsafe {
                    windows_sys::Win32::Storage::FileSystem::DeleteFileW(name.as_ptr());
                }
            }
        }
    }

    /// `SharedHostIdentity::AttachGui`: import the machine identity into this
    /// user's private stores and record GUI presence. Never acquires the
    /// host's lease or the network listeners.
    pub fn attach_gui_identity(cache: &Path, trusted: &Path) -> Result<GuiIdentity, String> {
        if !is_administrator_process() || is_local_system_process() {
            return Err("Shared GUI identity requires an administrator".to_string());
        }
        prepare_private_directory(&unattended_data_path(), true)?;
        let root = unattended_data_path();
        let lease = open_private_machine_file(
            &root,
            &root.join("gui-claim.lock"),
            GENERIC_READ | GENERIC_WRITE,
            0,
            windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
        )
        .map_err(|_| "Cannot acquire the GUI attachment lock".to_string())?;
        if gui_present() {
            return Err("Another GUI is already using this machine identity".to_string());
        }
        let mut session = 0u32;
        // SAFETY: plain session query for this process.
        if unsafe {
            windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                GetCurrentProcessId(),
                &mut session,
            )
        } == 0
            || session == 0
        {
            return Err("A GUI identity requires an interactive session".to_string());
        }
        let process_id = unsafe { GetCurrentProcessId() };
        let created = process_created(unsafe { GetCurrentProcess() });
        let executable = process_path(unsafe { GetCurrentProcess() });
        let owner = root.join("gui-owner.json");
        let owner_document = serde_json::json!({
            "pid": process_id,
            "created": created,
            "session": session,
            "executable": executable,
        });
        write_private_machine_file(&root, &owner, owner_document.to_string().as_bytes(), false)?;
        let identity = attach_gui_identity_files(cache, trusted);
        if identity.is_err() {
            let name = wide(&owner.to_string_lossy());
            // SAFETY: plain file deletion of the marker written above.
            unsafe {
                windows_sys::Win32::Storage::FileSystem::DeleteFileW(name.as_ptr());
            }
        }
        identity.map(|host_config| GuiIdentity {
            cache: cache.to_path_buf(),
            trusted: trusted.to_path_buf(),
            host_config,
            owner,
            process_id,
            created,
            _lease: lease,
        })
    }

    fn attach_gui_identity_files(cache: &Path, trusted: &Path) -> Result<String, String> {
        let snapshot = parse_shared_snapshot(&read_shared_snapshot_bytes()?)?;
        std::fs::create_dir_all(cache).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(trusted).map_err(|error| error.to_string())?;
        let mut local = snapshot.cache_v3.clone();
        preserve_local_cipher(cache, &mut local)?;
        let checksum = fnv1a(&local[..444]);
        local[444..448].copy_from_slice(&checksum.to_ne_bytes());
        let identity = serde_json::json!({
            "version": 1,
            "trust_private_key": snapshot.trust_key,
        });
        write_atomic(
            &trusted.join("identity.json"),
            identity.to_string().as_bytes(),
        )?;
        write_atomic(
            &trusted.join("devices.json"),
            snapshot.devices.to_string().as_bytes(),
        )?;
        write_atomic(&cache.join("secure_cache_v3.enc"), &local)?;
        write_atomic(&cache.join("secure_cache_v2.enc"), &local[8..96])?;
        Ok(snapshot.host_config)
    }

    /// `SharedHostIdentity::Publish`: rewrite the machine snapshot from the
    /// caller's private identity stores. Both the SYSTEM host and the GUI use
    /// it after a configuration or trusted-device change.
    pub fn publish_shared_snapshot(
        cache: &Path,
        trusted: &Path,
        host_config: &str,
    ) -> Result<(), String> {
        if !is_administrator_process() && !is_local_system_process() {
            return Err("Shared machine identity requires administrator privileges".to_string());
        }
        if host_config.is_empty() {
            return Err("Shared host configuration is missing".to_string());
        }
        let current = parse_shared_snapshot(&read_shared_snapshot_bytes()?)?;
        let mut local = std::fs::read(cache.join("secure_cache_v3.enc"))
            .map_err(|_| "Missing valid v3 identity cache".to_string())?;
        if !validate_cache_v3(&local, current.lan_bootstrap) {
            return Err("Invalid identity cache checksum".to_string());
        }
        local[47..63].fill(0);
        local[63..79].fill(0);
        let checksum = fnv1a(&local[..444]);
        local[444..448].copy_from_slice(&checksum.to_ne_bytes());
        let identity_path = if trusted.join("identity.json").is_file() {
            trusted.join("identity.json")
        } else {
            cache.join("identity.json")
        };
        let identity: serde_json::Value = serde_json::from_slice(
            &std::fs::read(identity_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        if identity.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("Invalid existing device identity store".to_string());
        }
        let trust_key = identity
            .get("trust_private_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("Invalid device identity key")?;
        if unhex(trust_key)?.len() != 32 {
            return Err("Invalid device identity key".to_string());
        }
        let devices: serde_json::Value = serde_json::from_slice(
            &std::fs::read(trusted.join("devices.json")).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        if !trusted_devices_store_valid(&devices) {
            return Err("Invalid shared trusted device store".to_string());
        }
        let mut snapshot = serde_json::json!({
            "version": 1,
            "cache_v3": hex(&local),
            "trust_private_key": trust_key,
            "trusted_devices": devices,
            "host_config": host_config,
        });
        if current.lan_bootstrap {
            snapshot["lan_bootstrap"] = serde_json::Value::Bool(true);
        }
        let contents = snapshot.to_string();
        if contents.len() > 256 * 1024 {
            return Err("Shared identity is too large".to_string());
        }
        let root = unattended_data_path();
        write_private_machine_file(
            &root,
            &root.join("shared-identity.json"),
            contents.as_bytes(),
            false,
        )
    }

    pub fn lan_directory() -> PathBuf {
        let root = unattended_data_path();
        if root.as_os_str().is_empty() {
            root
        } else {
            root.join("lan")
        }
    }

    pub fn claim_lan_listeners() -> Result<Handle, String> {
        let root = unattended_data_path();
        prepare_private_directory(&root, false)?;
        open_private_machine_file(
            &root,
            &root.join("lan-listeners.lock"),
            GENERIC_READ | GENERIC_WRITE,
            0,
            windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
        )
    }

    pub fn read_lan_file(path: &Path) -> Result<Vec<u8>, String> {
        let directory = lan_directory();
        if directory.as_os_str().is_empty() || path.parent() != Some(directory.as_path()) {
            return Err("Invalid machine LAN directory".to_string());
        }
        prepare_private_directory(&directory, false)?;
        let file = open_private_machine_file(
            &directory,
            path,
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
        )?;
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let mut read = 0u32;
            // SAFETY: the buffer and handle are live.
            if unsafe {
                windows_sys::Win32::Storage::FileSystem::ReadFile(
                    file.get(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            } == 0
            {
                return Err("Cannot read machine LAN profile".to_string());
            }
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read as usize]);
            if bytes.len() > 65536 {
                return Err("Invalid machine LAN profile size".to_string());
            }
        }
        Ok(bytes)
    }

    pub fn write_lan_file(path: &Path, data: &[u8]) -> Result<(), String> {
        let directory = lan_directory();
        if directory.as_os_str().is_empty() || path.parent() != Some(directory.as_path()) {
            return Err("Invalid machine LAN directory".to_string());
        }
        prepare_private_directory(&directory, false)?;
        write_private_machine_file(&directory, path, data, false)
    }

    /// `PrepareLanProfile`: copies the direct-IP certificate and identity into
    /// the machine LAN directory; `lan/identity.json` is the commit marker.
    pub fn prepare_lan_profile(source: &Path) -> Result<(), String> {
        prepare_private_directory(&unattended_data_path(), true)?;
        let directory = lan_directory();
        prepare_private_directory(&directory, true)?;
        let _claim = open_private_machine_file(
            &directory,
            &directory.join("lan-setup.lock"),
            GENERIC_READ | GENERIC_WRITE,
            0,
            windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
        )
        .map_err(|_| "Machine LAN profile is busy".to_string())?;
        if shared_identity_configured() && directory.join("identity.json").exists() {
            return Ok(());
        }
        for name in [
            "certificate.pem",
            "private-key.pem",
            "password-key",
            "identity.json",
        ] {
            let data = std::fs::read(source.join(name)).map_err(|error| error.to_string())?;
            write_lan_file(&directory.join(name), &data)?;
        }
        Ok(())
    }

    /// `PrepareInitialSnapshot`: called by the GUI/CLI before the service's
    /// first boot-start. Returns an empty string when the snapshot already
    /// exists; otherwise the document to commit after the service starts.
    pub fn prepare_initial_snapshot(
        cache_directory: &Path,
        trusted_directory: &Path,
        host_config: &str,
        ip_only: bool,
    ) -> Result<String, String> {
        if !is_administrator_process() && !is_local_system_process() {
            return Err("Shared machine identity requires administrator privileges".to_string());
        }
        prepare_private_directory(&unattended_data_path(), true)?;
        if shared_identity_configured() {
            return Ok(String::new());
        }
        if gui_present() {
            return Err("Enable shared startup from the running GUI settings".to_string());
        }
        let root = unattended_data_path();
        let _lease = open_private_machine_file(
            &root,
            &root.join("identity-owner.lock"),
            GENERIC_READ | GENERIC_WRITE,
            0,
            windows_sys::Win32::Storage::FileSystem::OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
        )
        .map_err(|_| "Machine identity is already in use".to_string())?;
        let mut cache = std::fs::read(cache_directory.join("secure_cache_v3.enc"))
            .map_err(|_| "Missing valid v3 identity cache".to_string())?;
        if !validate_cache_v3(&cache, ip_only) {
            return Err(if cache.iter().all(|byte| *byte == 0) {
                "Connect once to obtain a device ID before enabling unattended startup".to_string()
            } else {
                "Invalid identity cache checksum".to_string()
            });
        }
        let identity_path = if trusted_directory.join("identity.json").is_file() {
            trusted_directory.join("identity.json")
        } else {
            cache_directory.join("identity.json")
        };
        let identity: serde_json::Value = serde_json::from_slice(
            &std::fs::read(identity_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        if identity.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return Err("Invalid existing device identity store".to_string());
        }
        let trust_key = identity
            .get("trust_private_key")
            .and_then(serde_json::Value::as_str)
            .ok_or("Invalid device identity key")?;
        if unhex(trust_key)?.len() != 32 {
            return Err("Invalid device identity key".to_string());
        }
        let devices: serde_json::Value = serde_json::from_slice(
            &std::fs::read(trusted_directory.join("devices.json"))
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        if !trusted_devices_store_valid(&devices) {
            return Err("Invalid shared trusted device store".to_string());
        }
        if host_config.is_empty() {
            return Err("Shared host configuration is missing".to_string());
        }
        cache[47..63].fill(0);
        cache[63..79].fill(0);
        let checksum = fnv1a(&cache[..444]);
        cache[444..448].copy_from_slice(&checksum.to_ne_bytes());
        let mut snapshot = serde_json::json!({
            "version": 1,
            "cache_v3": hex(&cache),
            "trust_private_key": trust_key,
            "trusted_devices": devices,
            "host_config": host_config,
        });
        if ip_only {
            snapshot["lan_bootstrap"] = serde_json::Value::Bool(true);
        }
        let contents = snapshot.to_string();
        if contents.len() > 256 * 1024 {
            return Err("Shared identity is too large".to_string());
        }
        Ok(contents)
    }

    pub fn commit_initial_snapshot(contents: &str) -> Result<(), String> {
        if contents.is_empty() {
            return Ok(());
        }
        let root = unattended_data_path();
        prepare_private_directory(&root, true)?;
        write_private_machine_file(
            &root,
            &root.join("shared-identity.json"),
            contents.as_bytes(),
            false,
        )
    }

    /// `HasRecentHostStatus`: an old host may publish only the status file.
    pub fn has_recent_host_status(process_id: u32, session_id: u32) -> bool {
        let Some(status) = read_host_heartbeat() else {
            return false;
        };
        let now = now_seconds();
        status.process_id == process_id
            && status.session_id == session_id
            && status.updated_at > 0
            && status.updated_at <= now
            && now - status.updated_at < super::HEARTBEAT_TTL_SECONDS
    }

    pub fn current_session_id() -> u32 {
        let mut session = 0u32;
        // SAFETY: plain session query for this process.
        unsafe {
            windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                GetCurrentProcessId(),
                &mut session,
            );
        }
        session
    }

    /// The service's stop event, opened by the unattended host.
    pub struct HostStopEvent(pub Handle);

    // SAFETY: the handle is owned by the guard and only used for waits.
    unsafe impl Send for HostStopEvent {}

    pub fn open_unattended_stop_event(name: &str) -> Result<HostStopEvent, String> {
        if !name.starts_with("Global\\CaCrRemoteUnattendedStop-") {
            return Err("invalid unattended stop event".to_string());
        }
        let name = wide(name);
        // SAFETY: a simple open; an absent event yields null.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::OpenEventW(SYNCHRONIZE, 0, name.as_ptr())
        };
        if handle.is_null() {
            return Err("cannot open the unattended stop event".to_string());
        }
        Ok(HostStopEvent(Handle(handle)))
    }

    /// Waits for the service stop event or the service lifetime mutex.
    /// 0 = stop requested, 2 = service lifetime ended, 1 = wait failed.
    pub fn wait_for_unattended_stop(stop: &HostStopEvent, lifetime_name: &str) -> i32 {
        let name = wide(lifetime_name);
        // SAFETY: a simple open; an absent mutex means the service is gone.
        let lifetime = unsafe {
            windows_sys::Win32::System::Threading::OpenMutexW(SYNCHRONIZE, 0, name.as_ptr())
        };
        if lifetime.is_null() {
            return 2;
        }
        let lifetime = Handle(lifetime);
        let handles = [stop.0.get(), lifetime.get()];
        // SAFETY: both handles are live for the wait.
        let wait = unsafe {
            windows_sys::Win32::System::Threading::WaitForMultipleObjects(
                2,
                handles.as_ptr(),
                0,
                u32::MAX,
            )
        };
        if wait == windows_sys::Win32::Foundation::WAIT_OBJECT_0 {
            0
        } else if wait == windows_sys::Win32::Foundation::WAIT_OBJECT_0 + 1 {
            2
        } else {
            1
        }
    }

    pub fn prepare_unattended_directory(create: bool) -> Result<(), String> {
        prepare_private_directory(&unattended_data_path(), create)
    }

    pub fn repair_unattended_directory(create: bool) -> Result<bool, String> {
        if !is_local_system_process() && !is_administrator_process() {
            return Err("administrator or SYSTEM privileges required".to_string());
        }
        repair_private_directory(&unattended_data_path(), create)
    }

    pub fn prepare_unattended_directory_for_service() -> Result<bool, String> {
        if !is_local_system_process() {
            return Err("SYSTEM privileges required".to_string());
        }
        repair_private_directory(&unattended_data_path(), true)
    }

    /// The interactive host's subscription to power suspend/resume events.
    pub struct UnattendedPower {
        heartbeat: HANDLE,
        suspended: HANDLE,
        registration: isize,
    }

    // SAFETY: the handles and registration are owned by the struct and only
    // touched by the owning host thread; the callback context points at it.
    unsafe impl Send for UnattendedPower {}

    impl UnattendedPower {
        pub fn new(stop_event_name: &str) -> Box<Self> {
            let heartbeat = open_event(&format!("{stop_event_name}.heartbeat"));
            let suspended = open_event(&format!("{stop_event_name}.suspended"));
            let mut power = Box::new(Self {
                heartbeat,
                suspended,
                registration: 0,
            });
            let mut subscription =
                windows_sys::Win32::System::Power::DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                    Callback: Some(power_callback),
                    Context: (&mut *power as *mut Self).cast(),
                };
            let mut registration: *mut c_void = null_mut();
            // SAFETY: the boxed value owns the heap address used as the
            // callback context until Drop unregisters it.
            let _ = unsafe {
                windows_sys::Win32::System::Power::PowerRegisterSuspendResumeNotification(
                    windows_sys::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_CALLBACK,
                    (&mut subscription as *mut windows_sys::Win32::System::Power::DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS).cast(),
                    &mut registration,
                )
            };
            power.registration = registration as isize;
            power
        }

        pub fn signal_heartbeat(&self) {
            if !self.heartbeat.is_null() {
                // SAFETY: the event handle is owned here.
                unsafe {
                    windows_sys::Win32::System::Threading::SetEvent(self.heartbeat);
                }
            }
        }
    }

    fn open_event(name: &str) -> HANDLE {
        let name = wide(name);
        // SAFETY: a simple open; an absent event yields null.
        unsafe {
            windows_sys::Win32::System::Threading::OpenEventW(
                windows_sys::Win32::System::Threading::EVENT_MODIFY_STATE,
                0,
                name.as_ptr(),
            )
        }
    }

    unsafe extern "system" fn power_callback(
        context: *const c_void,
        event_type: u32,
        _event_data: *const c_void,
    ) -> u32 {
        let power = &*(context.cast::<UnattendedPower>());
        if event_type == windows_sys::Win32::UI::WindowsAndMessaging::PBT_APMSUSPEND {
            if !power.suspended.is_null() {
                windows_sys::Win32::System::Threading::SetEvent(power.suspended);
            }
        } else if event_type == windows_sys::Win32::UI::WindowsAndMessaging::PBT_APMRESUMEAUTOMATIC
            || event_type == windows_sys::Win32::UI::WindowsAndMessaging::PBT_APMRESUMESUSPEND
        {
            power.signal_heartbeat();
            if !power.suspended.is_null() {
                windows_sys::Win32::System::Threading::ResetEvent(power.suspended);
            }
        }
        0
    }

    impl Drop for UnattendedPower {
        fn drop(&mut self) {
            if self.registration != 0 {
                // SAFETY: the registration belongs to this object.
                unsafe {
                    windows_sys::Win32::System::Power::PowerUnregisterSuspendResumeNotification(
                        self.registration,
                    );
                }
            }
            for handle in [self.suspended, self.heartbeat] {
                if !handle.is_null() {
                    // SAFETY: the handle is owned here.
                    unsafe { CloseHandle(handle) };
                }
            }
        }
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_the_program_data_and_local_app_data_folders() {
        assert_eq!(
            unattended_data_path_from(Path::new(r"C:\ProgramData")),
            Path::new(r"C:\ProgramData").join("CaCrRemoteUnattended")
        );
        assert!(unattended_data_path_from(Path::new(""))
            .as_os_str()
            .is_empty());
        assert_eq!(
            unattended_log_path_from(Path::new(r"C:\Users\svc\AppData\Local")),
            Path::new(r"C:\Users\svc\AppData\Local").join("CaCrRemote/logs/unattended")
        );
    }

    #[test]
    fn the_machine_policy_trusts_system_and_administrators() {
        let policy = default_machine_security_policy();
        assert_eq!(policy.trusted_sids, &["S-1-5-18", "S-1-5-32-544"]);
        assert!(policy.directory_sddl.contains("SY"));
        assert!(policy.directory_sddl.contains("BA"));
    }

    #[test]
    fn a_complete_heartbeat_parses_and_partial_ones_do_not() {
        let heartbeat = parse_host_heartbeat(
            r#"{"online":true,"server_restarting":false,"mode":"service","process_id":42,"session_id":1,"updated_at":1000,"device_id":"123456789","password":"secret"}"#,
        )
        .expect("complete heartbeat");
        assert_eq!(heartbeat.process_id, 42);
        assert_eq!(heartbeat.session_id, 1);
        assert!(heartbeat.online);
        assert!(!heartbeat.server_restarting);
        assert_eq!(heartbeat.device_id, "123456789");
        assert!(parse_host_heartbeat(r#"{"online":true}"#).is_none());
        assert!(parse_host_heartbeat("not json").is_none());
    }

    #[test]
    fn heartbeat_liveness_requires_a_fresh_timestamp_and_live_process() {
        let heartbeat = HostHeartbeat {
            online: true,
            server_restarting: false,
            process_id: 7,
            session_id: 2,
            updated_at: 1_000,
            device_id: String::new(),
            password: String::new(),
            controllers: Vec::new(),
            displays: 0,
        };
        assert!(heartbeat_is_live(&heartbeat, 1_005, |pid, session| {
            pid == 7 && session == 2
        }));
        assert!(!heartbeat_is_live(&heartbeat, 1_010, |_, _| true));
        assert!(!heartbeat_is_live(&heartbeat, 999, |_, _| true));
        assert!(!heartbeat_is_live(&heartbeat, 1_005, |_, _| false));
    }

    #[test]
    fn presence_exports_no_credentials() {
        let heartbeat = HostHeartbeat {
            online: true,
            server_restarting: true,
            process_id: 7,
            session_id: 2,
            updated_at: 1_000,
            device_id: "123456789".into(),
            password: "secret".into(),
            controllers: Vec::new(),
            displays: 0,
        };
        let value: serde_json::Value =
            serde_json::from_str(&host_presence_json(Some(&heartbeat), true)).expect("json");
        assert_eq!(value["ok"], true);
        assert_eq!(value["online"], true);
        assert_eq!(value["server_restarting"], true);
        assert_eq!(value["session_id"], 2);
        assert!(value.get("password").is_none());
        assert!(value.get("device_id").is_none());
        assert_eq!(
            host_presence_json(Some(&heartbeat), false),
            r#"{"ok":false,"error":"host_status_pending"}"#
        );
    }

    #[test]
    fn status_document_splits_the_device_identity() {
        let document = status_document("123456789@secret", true, 1, 42, 1000, false, &[], 0);
        let value: serde_json::Value = serde_json::from_str(&document).expect("json");
        assert_eq!(value["device_id"], "123456789");
        assert_eq!(value["password"], "secret");
        assert_eq!(value["mode"], "service");
        assert_eq!(value["server_restarting"], false);
        assert_eq!(value["controllers"], serde_json::json!([]));
        assert_eq!(value["displays"], 0);
        let offline = status_document(
            "identity",
            false,
            1,
            42,
            1000,
            true,
            &["controller-1".to_string()],
            2,
        );
        let value: serde_json::Value = serde_json::from_str(&offline).expect("json");
        assert_eq!(value["server_restarting"], true);
        assert_eq!(value["device_id"], "");
        assert_eq!(value["password"], "");
    }

    #[test]
    fn only_version_one_is_a_supported_shared_identity() {
        assert!(shared_identity_version_supported(Some(1)));
        assert!(!shared_identity_version_supported(Some(0)));
        assert!(!shared_identity_version_supported(Some(2)));
        assert!(!shared_identity_version_supported(None));
    }
}
