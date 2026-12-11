//! Windows service registration, ported from
//! `platform/windows/service/service_host.cpp`.
//!
//! The GUI uses these entry points to register, repair, start and stop the
//! `CaCrRemoteService` host that owns pre-login sessions.

use std::path::{Path, PathBuf};

pub const SERVICE_NAME: &str = "CaCrRemoteService";
pub const SERVICE_DISPLAY_NAME: &str = "CaCrRemote Service";
pub const SESSION_HELPER_FILE: &str = "cacrremote_session_helper.exe";

pub const SERVICE_AUTO_START: u32 = 2;
pub const SERVICE_DEMAND_START: u32 = 3;
pub const SERVICE_DISABLED: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceRegistrationState {
    NotInstalled,
    Current,
    RepairRequired,
    QueryFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceRegistration {
    pub state: ServiceRegistrationState,
    pub error_code: u32,
    pub start_type: u32,
}

pub fn service_command(binary: &Path) -> String {
    format!("\"{}\" --service", binary.display())
}

/// The registered command must be this executable plus `--service`; Windows
/// compares service paths case-insensitively and accepts either separator.
pub fn is_current_service_command(command: &str, binary: &Path) -> bool {
    let command = command.trim_start();
    let Some(rest) = command.strip_prefix('"') else {
        return false;
    };
    let Some(closing) = rest.find('"') else {
        return false;
    };
    if rest[closing + 1..].trim() != "--service" {
        return false;
    }
    normalize_windows_path(&rest[..closing]) == normalize_windows_path(&binary.to_string_lossy())
}

fn normalize_windows_path(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub fn registration_state(
    binary: &Path,
    registered_command: Option<&str>,
    start_type: u32,
    helper_present: bool,
) -> ServiceRegistrationState {
    let Some(command) = registered_command else {
        return ServiceRegistrationState::RepairRequired;
    };
    if start_type == SERVICE_DISABLED
        || !helper_present
        || !binary.is_file()
        || !is_current_service_command(command, binary)
    {
        return ServiceRegistrationState::RepairRequired;
    }
    ServiceRegistrationState::Current
}

pub fn session_helper_path(service_binary: &Path) -> PathBuf {
    service_binary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SESSION_HELPER_FILE)
}

/// The service launches `cacrremote_session_helper.exe` from its own
/// directory; the helper is this same executable. Refresh the copy on every
/// install, repair and service start so updates cannot leave it stale. A
/// helper still running from the old build keeps the old file open, which is
/// fine because the service stops it before the next start.
#[cfg(any(windows, test))]
pub fn refresh_session_helper(binary: &Path) -> bool {
    let helper = session_helper_path(binary);
    if helper == binary || !binary.is_file() {
        return false;
    }
    match std::fs::copy(binary, &helper) {
        Ok(_) => true,
        Err(_) => helper.is_file(),
    }
}

pub fn start_type_for_unattended(unattended: bool) -> u32 {
    if unattended {
        SERVICE_AUTO_START
    } else {
        SERVICE_DEMAND_START
    }
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use windows_sys::Win32::Foundation::{
        GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_SERVICE_ALREADY_RUNNING,
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_NOT_ACTIVE,
        ERROR_SUCCESS,
    };
    use windows_sys::Win32::Security::Authorization::{
        GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, SET_ACCESS,
        SE_SERVICE, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, WinAuthenticatedUserSid, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
        PSID, SECURITY_MAX_SID_SIZE,
    };
    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows_sys::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
        CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceConfigW,
        QueryServiceStatusEx, StartServiceW, QUERY_SERVICE_CONFIGW, SC_ACTION, SC_ACTION_RESTART,
        SC_HANDLE, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
        SERVICE_ALL_ACCESS, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_FAILURE_ACTIONS,
        SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG,
        SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP,
        SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::Threading::Sleep;

    const DELETE_ACCESS: u32 = 0x0001_0000;
    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const SERVICE_START_ACCESS: u32 = 0x0010;

    struct ScHandle(SC_HANDLE);

    impl Drop for ScHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle came from the service control manager and
                // is closed exactly once here.
                unsafe { CloseServiceHandle(self.0) };
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn manager(access: u32) -> Result<ScHandle, u32> {
        // SAFETY: null names open the local manager.
        let handle = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), access) };
        if handle.is_null() {
            Err(unsafe { GetLastError() })
        } else {
            Ok(ScHandle(handle))
        }
    }

    fn open(manager: &ScHandle, access: u32) -> Result<ScHandle, u32> {
        let name = wide(SERVICE_NAME);
        // SAFETY: the manager handle is live and the name is NUL-terminated.
        let handle = unsafe { OpenServiceW(manager.0, name.as_ptr(), access) };
        if handle.is_null() {
            Err(unsafe { GetLastError() })
        } else {
            Ok(ScHandle(handle))
        }
    }

    /// Authenticated users may start and inspect the service without being
    /// administrators, so the GUI can reconnect after a reboot.
    fn grant_authenticated_start(service: SC_HANDLE) -> bool {
        let mut descriptor: PSID = std::ptr::null_mut();
        let mut dacl: *mut windows_sys::Win32::Security::ACL = std::ptr::null_mut();
        // SAFETY: `service` is a live service handle; the returned descriptor
        // and ACL are freed below.
        if unsafe {
            GetSecurityInfo(
                service,
                SE_SERVICE,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        } != ERROR_SUCCESS
        {
            return false;
        }
        let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut sid_size = SECURITY_MAX_SID_SIZE;
        // SAFETY: `sid` is large enough for any well-known SID.
        if unsafe {
            CreateWellKnownSid(
                WinAuthenticatedUserSid,
                std::ptr::null_mut(),
                sid.as_mut_ptr().cast(),
                &mut sid_size,
            )
        } == 0
        {
            // SAFETY: GetSecurityInfo allocated the descriptor above.
            unsafe { LocalFree(descriptor) };
            return false;
        }
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: SERVICE_START_ACCESS
                | SERVICE_QUERY_STATUS
                | SERVICE_QUERY_CONFIG,
            grfAccessMode: SET_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: sid.as_mut_ptr().cast(),
            },
        };
        let mut updated: *mut windows_sys::Win32::Security::ACL = std::ptr::null_mut();
        // SAFETY: one explicit entry, the existing ACL may be null.
        let acl_error = unsafe { SetEntriesInAclW(1, &access, dacl, &mut updated) };
        if acl_error != ERROR_SUCCESS {
            unsafe { LocalFree(descriptor) };
            return false;
        }
        // SAFETY: the service handle and the new ACL are valid.
        let applied = unsafe {
            SetSecurityInfo(
                service,
                SE_SERVICE,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                updated,
                std::ptr::null_mut(),
            )
        } == ERROR_SUCCESS;
        unsafe {
            LocalFree(updated as *mut core::ffi::c_void);
            LocalFree(descriptor);
        }
        applied
    }

    fn configure_recovery(service: SC_HANDLE) -> bool {
        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 15000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 60000,
            },
        ];
        let recovery = windows_sys::Win32::System::Services::SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86400,
            lpRebootMsg: std::ptr::null_mut(),
            lpCommand: std::ptr::null_mut(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        // SAFETY: the structure and its action array stay alive for the call.
        (unsafe {
            ChangeServiceConfig2W(
                service,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                (&raw const recovery).cast(),
            )
        }) != 0
    }

    pub fn query_registration(binary: &Path) -> ServiceRegistration {
        let Ok(manager) = manager(SC_MANAGER_CONNECT) else {
            return failed(unsafe { GetLastError() });
        };
        let service = match open(&manager, SERVICE_QUERY_CONFIG) {
            Ok(service) => service,
            Err(code) if code == ERROR_SERVICE_DOES_NOT_EXIST => {
                return ServiceRegistration {
                    state: ServiceRegistrationState::NotInstalled,
                    error_code: ERROR_SUCCESS,
                    start_type: SERVICE_DEMAND_START,
                }
            }
            Err(code) => return failed(code),
        };
        // QueryServiceConfig documents an 8 KiB maximum. A single query also
        // avoids a size-query race with an installer changing the registration.
        let mut buffer = [0u8; 8192];
        let mut needed = 0u32;
        // SAFETY: the buffer is 8 KiB and correctly aligned by its u64 field.
        let queried = unsafe {
            QueryServiceConfigW(
                service.0,
                buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>(),
                buffer.len() as u32,
                &mut needed,
            )
        } != 0;
        if !queried {
            return failed(unsafe { GetLastError() });
        }
        // SAFETY: a successful query filled the buffer with the structure.
        let config = unsafe { &*(buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>()) };
        let command = expand(config.lpBinaryPathName);
        let helper_present = session_helper_path(binary).is_file();
        ServiceRegistration {
            state: registration_state(
                binary,
                command.as_deref(),
                config.dwStartType,
                helper_present,
            ),
            error_code: ERROR_SUCCESS,
            start_type: config.dwStartType,
        }
    }

    fn failed(code: u32) -> ServiceRegistration {
        ServiceRegistration {
            state: ServiceRegistrationState::QueryFailed,
            error_code: code,
            start_type: SERVICE_DEMAND_START,
        }
    }

    fn expand(value: *const u16) -> Option<String> {
        if value.is_null() {
            return None;
        }
        // SAFETY: the config query returned a NUL-terminated string.
        let size = unsafe { ExpandEnvironmentStringsW(value, std::ptr::null_mut(), 0) };
        if size == 0 {
            return None;
        }
        let mut buffer = vec![0u16; size as usize];
        // SAFETY: the buffer is sized by the previous call.
        let length =
            unsafe { ExpandEnvironmentStringsW(value, buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 || length > buffer.len() as u32 {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..length as usize - 1]))
    }

    pub fn install(binary: &Path, start_type: u32) -> Result<(), u32> {
        if !refresh_session_helper(binary) {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        let manager = manager(SC_MANAGER_ALL_ACCESS)?;
        let name = wide(SERVICE_NAME);
        let display = wide(SERVICE_DISPLAY_NAME);
        let command = wide(&service_command(binary));
        // SAFETY: all strings are NUL-terminated and the manager is live.
        let created = unsafe {
            CreateServiceW(
                manager.0,
                name.as_ptr(),
                display.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                start_type,
                SERVICE_ERROR_NORMAL,
                command.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        let service = if created.is_null() {
            // SAFETY: GetLastError has no preconditions.
            let error = unsafe { GetLastError() };
            if error != ERROR_SERVICE_EXISTS {
                return Err(error);
            }
            let service = open(
                &manager,
                SERVICE_CHANGE_CONFIG
                    | SERVICE_QUERY_STATUS
                    | SERVICE_START_ACCESS
                    | READ_CONTROL
                    | WRITE_DAC,
            )?;
            // SAFETY: the service handle is live and the command is valid.
            if unsafe {
                ChangeServiceConfigW(
                    service.0,
                    SERVICE_NO_CHANGE,
                    start_type,
                    SERVICE_NO_CHANGE,
                    command.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    display.as_ptr(),
                )
            } == 0
            {
                return Err(unsafe { GetLastError() });
            }
            service
        } else {
            ScHandle(created)
        };
        if !grant_authenticated_start(service.0) {
            return Err(unsafe { GetLastError() });
        }
        if !configure_recovery(service.0) {
            return Err(unsafe { GetLastError() });
        }
        Ok(())
    }

    pub fn set_start_type(start_type: u32) -> Result<(), u32> {
        let manager = manager(SC_MANAGER_CONNECT)?;
        let service = match open(&manager, SERVICE_CHANGE_CONFIG) {
            Ok(service) => service,
            Err(code)
                if start_type == SERVICE_DEMAND_START && code == ERROR_SERVICE_DOES_NOT_EXIST =>
            {
                return Ok(());
            }
            Err(code) => return Err(code),
        };
        // SAFETY: the service handle is live; null strings leave them unchanged.
        let changed = unsafe {
            ChangeServiceConfigW(
                service.0,
                SERVICE_NO_CHANGE,
                start_type,
                SERVICE_NO_CHANGE,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if changed == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(())
        }
    }

    pub fn repair(binary: &Path) -> bool {
        if !binary.is_file() || !refresh_session_helper(binary) {
            return false;
        }
        // If the old process cannot stop, leave its path registered so the next
        // launch can still detect and retry the relocation.
        stop(20_000).is_ok()
            && install(binary, SERVICE_DEMAND_START).is_ok()
            && start().is_ok()
            && query_registration(binary).state == ServiceRegistrationState::Current
    }

    pub fn uninstall() -> Result<(), u32> {
        let manager = manager(SC_MANAGER_ALL_ACCESS)?;
        let service = match open(
            &manager,
            DELETE_ACCESS | SERVICE_STOP | SERVICE_QUERY_STATUS,
        ) {
            Ok(service) => service,
            Err(code) if code == ERROR_SERVICE_DOES_NOT_EXIST => return Ok(()),
            Err(code) => return Err(code),
        };
        // Keep the handle open while the SCM deletes the registration.
        if let Err(code) = stop(20_000) {
            if code != ERROR_SERVICE_DOES_NOT_EXIST {
                return Err(code);
            }
        }
        // SAFETY: the service handle is live.
        if unsafe { DeleteService(service.0) } == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(())
        }
    }

    pub fn start() -> Result<(), u32> {
        let manager = manager(SC_MANAGER_CONNECT)?;
        let service = match open(&manager, SERVICE_START) {
            Ok(service) => service,
            Err(code) if code == ERROR_SERVICE_DOES_NOT_EXIST => return Err(code),
            Err(code) => return Err(code),
        };
        // SAFETY: the service handle is live and no arguments are passed.
        if unsafe { StartServiceW(service.0, 0, std::ptr::null()) } == 0 {
            let error = unsafe { GetLastError() };
            if error != ERROR_SERVICE_ALREADY_RUNNING {
                return Err(error);
            }
        }
        Ok(())
    }

    fn service_status(service: SC_HANDLE) -> Result<SERVICE_STATUS_PROCESS, u32> {
        // SAFETY: a zeroed service status is a valid starting value.
        let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
        let mut needed = 0u32;
        // SAFETY: the structure is writable and the handle is live.
        if unsafe {
            QueryServiceStatusEx(
                service,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(unsafe { GetLastError() });
        }
        Ok(status)
    }

    pub fn stop(timeout_ms: u32) -> Result<(), u32> {
        let manager = manager(SC_MANAGER_CONNECT)?;
        let service = match open(&manager, SERVICE_STOP | SERVICE_QUERY_STATUS) {
            Ok(service) => service,
            Err(code) if code == ERROR_SERVICE_DOES_NOT_EXIST => return Ok(()),
            Err(code) => return Err(code),
        };
        let status = service_status(service.0)?;
        if status.dwCurrentState != windows_sys::Win32::System::Services::SERVICE_STOPPED
            && status.dwCurrentState != windows_sys::Win32::System::Services::SERVICE_STOP_PENDING
        {
            // SAFETY: a zeroed service status is a valid output buffer.
            let mut stopped: SERVICE_STATUS = unsafe { std::mem::zeroed() };
            // SAFETY: the handle is live and the status is writable.
            if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut stopped) } == 0 {
                let error = unsafe { GetLastError() };
                if error != ERROR_SERVICE_NOT_ACTIVE {
                    return Err(error);
                }
            }
        }
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        while std::time::Instant::now() < deadline {
            if service_status(service.0)?.dwCurrentState
                == windows_sys::Win32::System::Services::SERVICE_STOPPED
            {
                return Ok(());
            }
            // SAFETY: Sleep only waits on this thread.
            unsafe { Sleep(200) };
        }
        Err(windows_sys::Win32::Foundation::ERROR_TIMEOUT)
    }
}

#[cfg(windows)]
pub use win32::{install, query_registration, repair, set_start_type, start, stop, uninstall};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_command_quotes_the_binary_and_selects_service_mode() {
        assert_eq!(
            service_command(Path::new(r"C:\Program Files\CaCrRemote\CaCrRemote.exe")),
            r#""C:\Program Files\CaCrRemote\CaCrRemote.exe" --service"#
        );
    }

    #[test]
    fn registered_command_must_match_this_executable() {
        let binary = Path::new(r"C:\Program Files\CaCrRemote\CaCrRemote.exe");
        assert!(is_current_service_command(
            r#"  "C:\Program Files\CaCrRemote\CaCrRemote.exe" --service"#,
            binary
        ));
        assert!(is_current_service_command(
            r#""c:/program files/cacrremote/cacrremote.exe" --service"#,
            binary
        ));
        assert!(!is_current_service_command(
            r#""C:\Other\CaCrRemote.exe" --service"#,
            binary
        ));
        assert!(!is_current_service_command(
            r#""C:\Program Files\CaCrRemote\CaCrRemote.exe""#,
            binary
        ));
        assert!(!is_current_service_command(
            r#""C:\Program Files\CaCrRemote\CaCrRemote.exe" --console"#,
            binary
        ));
        assert!(!is_current_service_command(
            "CaCrRemote.exe --service",
            binary
        ));
        assert!(!is_current_service_command(r#""C:\broken"#, binary));
    }

    #[test]
    fn registration_requires_current_command_start_type_and_helper() {
        let binary = Path::new(r"C:\Program Files\CaCrRemote\CaCrRemote.exe");
        let command = r#""C:\Program Files\CaCrRemote\CaCrRemote.exe" --service"#;
        // The expected binary does not exist on the test host.
        assert_eq!(
            registration_state(binary, Some(command), SERVICE_DEMAND_START, true),
            ServiceRegistrationState::RepairRequired
        );
        // Start type and command checks still classify deterministic cases.
        assert_eq!(
            registration_state(binary, Some(command), SERVICE_DISABLED, true),
            ServiceRegistrationState::RepairRequired
        );
        assert_eq!(
            registration_state(binary, None, SERVICE_DEMAND_START, true),
            ServiceRegistrationState::RepairRequired
        );
        assert_eq!(
            registration_state(binary, Some(command), SERVICE_DEMAND_START, false),
            ServiceRegistrationState::RepairRequired
        );
    }

    #[test]
    fn existing_binary_with_a_matching_command_is_current() {
        let mut binary = std::env::temp_dir();
        binary.push("cacrremote-service-registration-test.exe");
        std::fs::write(&binary, b"test").unwrap();
        let command = service_command(&binary);
        assert_eq!(
            registration_state(&binary, Some(&command), SERVICE_DEMAND_START, true),
            ServiceRegistrationState::Current
        );
        std::fs::remove_file(&binary).unwrap();
    }

    #[test]
    fn session_helper_lives_beside_the_service_binary() {
        let directory = std::env::temp_dir().join("cacrremote");
        assert_eq!(
            session_helper_path(&directory.join("CaCrRemote.exe")),
            directory.join(SESSION_HELPER_FILE)
        );
    }

    #[test]
    fn refresh_copies_the_binary_next_to_itself() {
        let directory =
            std::env::temp_dir().join(format!("cacrremote-helper-refresh-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join("CaCrRemote.exe");
        std::fs::write(&binary, b"service binary").unwrap();
        let helper = session_helper_path(&binary);
        assert!(refresh_session_helper(&binary));
        assert_eq!(std::fs::read(&helper).unwrap(), b"service binary");
        std::fs::write(&binary, b"updated").unwrap();
        assert!(refresh_session_helper(&binary));
        assert_eq!(std::fs::read(&helper).unwrap(), b"updated");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn unattended_service_starts_with_windows_not_on_demand() {
        assert_eq!(start_type_for_unattended(true), SERVICE_AUTO_START);
        assert_eq!(start_type_for_unattended(false), SERVICE_DEMAND_START);
    }
}
