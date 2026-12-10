//! RDP session handoff, ported from
//! `platform/windows/service/rdp_session_handoff.cpp`.
//!
//! `resume-rdp-session` moves a disconnected RDP login to the console with the
//! same routing `tscon /dest:console` performs. The caller is identified by its
//! kernel pipe identity, never by command payload, and a console that already
//! has a session is never displaced.

pub const NO_SESSION: u32 = 0xFFFF_FFFF;

/// `WTS_CONNECTSTATE_CLASS` values used by the handoff gate.
pub const WTS_ACTIVE: i32 = 0;
pub const WTS_CONNECTED: i32 = 1;
pub const WTS_DISCONNECTED: i32 = 4;
/// `WTSClientProtocolType` 2 marks a Remote Desktop client.
pub const RDP_CLIENT_PROTOCOL: u16 = 2;

/// The session facts the decision needs; `None` means the query failed.
#[derive(Clone, Copy, Debug)]
pub struct SessionHandoffProbe {
    pub client_session: u32,
    pub console_session: u32,
    /// The service already saw this client's remote-connect notification.
    pub observed_remote_session: bool,
    pub source_state: Option<i32>,
    pub source_protocol: Option<u16>,
    pub source_user: Option<char>,
    pub console_user: Option<char>,
    pub console_state: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionHandoff {
    /// The client is already on the console.
    AlreadyConsole,
    /// Ask Windows to move the session to the console.
    Request,
    Refuse(&'static str),
}

/// `ValidateSessions` followed by the identity checks' final destination.
pub fn decide_session_handoff(probe: &SessionHandoffProbe) -> SessionHandoff {
    if probe.client_session == probe.console_session {
        return SessionHandoff::AlreadyConsole;
    }
    if probe.console_session == 0 || probe.console_session == NO_SESSION {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    }
    let Some(source_state) = probe.source_state else {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    };
    if !probe.observed_remote_session && probe.source_protocol.is_none() {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    }
    let Some(source_user) = probe.source_user else {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    };
    let Some(console_user) = probe.console_user else {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    };
    let Some(console_state) = probe.console_state else {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    };
    if source_user == '\0' {
        return SessionHandoff::Refuse("rdp_handoff_state_unavailable");
    }
    if source_state != WTS_DISCONNECTED
        || (!probe.observed_remote_session && probe.source_protocol != Some(RDP_CLIENT_PROTOCOL))
    {
        return SessionHandoff::Refuse("rdp_handoff_session_not_disconnected");
    }
    // Even a locked console with the same account must not be displaced.
    if console_user != '\0' || (console_state != WTS_CONNECTED && console_state != WTS_ACTIVE) {
        return SessionHandoff::Refuse("rdp_handoff_console_busy");
    }
    SessionHandoff::Request
}

#[cfg(windows)]
mod windows_imp {
    use std::path::{Path, PathBuf};
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Globalization::CompareStringOrdinal;
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, IsWellKnownSid, TokenSessionId, TokenUser,
        WinLocalSystemSid, PSID, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows_sys::Win32::System::Pipes::{
        GetNamedPipeClientProcessId, GetNamedPipeClientSessionId,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTSClientProtocolType, WTSConnectSessionW, WTSConnectState,
        WTSDisconnected, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
        WTSQueryUserToken, WTSUserName, WTS_CURRENT_SERVER_HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    };

    use super::*;

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: the handle is owned by this guard.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    fn read_token_user(token: HANDLE) -> Option<Vec<u8>> {
        let mut bytes = 0u32;
        // SAFETY: a size query against a live token.
        unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut bytes) };
        if bytes == 0 {
            return None;
        }
        let mut data = vec![0u8; bytes as usize];
        // SAFETY: the buffer is exactly the size the size query asked for.
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                data.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        } == 0
        {
            return None;
        }
        Some(data)
    }

    fn token_sid(data: &[u8]) -> PSID {
        // SAFETY: GetTokenInformation filled a TOKEN_USER; read unaligned
        // because the byte buffer has no stronger alignment guarantee.
        unsafe {
            ptr::read_unaligned(data.as_ptr().cast::<TOKEN_USER>())
                .User
                .Sid
        }
    }

    fn running_as_system() -> bool {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: plain token out-parameter; closed by the guard.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let token = Handle(token);
        let Some(user) = read_token_user(token.0) else {
            return false;
        };
        // SAFETY: the SID came from a successful TOKEN_USER query.
        unsafe { IsWellKnownSid(token_sid(&user), WinLocalSystemSid) != 0 }
    }

    fn query_session_value<T: Copy>(session: u32, field: i32) -> Option<T> {
        let mut data: windows_sys::core::PWSTR = ptr::null_mut();
        let mut bytes = 0u32;
        // SAFETY: WTS allocates the buffer, freed below.
        if unsafe {
            WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session,
                field,
                &mut data,
                &mut bytes,
            )
        } == 0
            || data.is_null()
            || (bytes as usize) < std::mem::size_of::<T>()
        {
            if !data.is_null() {
                // SAFETY: the buffer came from WTS.
                unsafe { WTSFreeMemory(data.cast()) };
            }
            return None;
        }
        // SAFETY: the queried buffer holds at least one T.
        let value = unsafe { ptr::read_unaligned(data.cast::<T>()) };
        // SAFETY: the buffer came from WTS.
        unsafe { WTSFreeMemory(data.cast()) };
        Some(value)
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn expected_client_path() -> Option<Vec<u16>> {
        let mut buffer = vec![0u16; 32768];
        // SAFETY: the buffer is sized and the module name is NUL-terminated.
        let length = unsafe { GetModuleFileNameW(ptr::null_mut(), buffer.as_mut_ptr(), 32768) };
        if length == 0 || length as usize >= buffer.len() {
            return None;
        }
        buffer.truncate(length as usize);
        let service = PathBuf::from(String::from_utf16_lossy(&buffer));
        Some(wide_path(&service.parent()?.join("cacrremote.exe")))
    }

    fn is_installed_client(process: HANDLE) -> bool {
        let Some(expected) = expected_client_path() else {
            return false;
        };
        let mut client = vec![0u16; 32768];
        let mut capacity = client.len() as u32;
        // SAFETY: the buffer and its capacity are exact.
        if unsafe { QueryFullProcessImageNameW(process, 0, client.as_mut_ptr(), &mut capacity) }
            == 0
        {
            return false;
        }
        client.truncate(capacity as usize);
        client.push(0);
        // SAFETY: both paths are NUL-terminated UTF-16 strings.
        unsafe {
            CompareStringOrdinal(expected.as_ptr(), -1, client.as_ptr(), -1, 1) == 2
            // CSTR_EQUAL
        }
    }

    fn verify_owner(process: HANDLE, session: u32) -> bool {
        let mut caller: HANDLE = ptr::null_mut();
        // SAFETY: plain token out-parameter; closed by the guard.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut caller) } == 0 {
            return false;
        }
        let caller = Handle(caller);
        let mut token_session = NO_SESSION;
        let mut bytes = 0u32;
        // SAFETY: the output is a u32 and its size is exact.
        if unsafe {
            GetTokenInformation(
                caller.0,
                TokenSessionId,
                (&mut token_session as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
                &mut bytes,
            )
        } == 0
            || token_session != session
        {
            return false;
        }
        let Some(caller_user) = read_token_user(caller.0) else {
            return false;
        };
        let mut owner: HANDLE = ptr::null_mut();
        // SAFETY: plain token out-parameter; closed by the guard.
        if unsafe { WTSQueryUserToken(session, &mut owner) } == 0 {
            return false;
        }
        let owner = Handle(owner);
        let Some(owner_user) = read_token_user(owner.0) else {
            return false;
        };
        // SAFETY: both SIDs came from successful TOKEN_USER queries.
        unsafe { EqualSid(token_sid(&caller_user), token_sid(&owner_user)) != 0 }
    }

    fn probe_sessions(client_session: u32, observed_remote: bool) -> SessionHandoffProbe {
        let console_session = unsafe { WTSGetActiveConsoleSessionId() };
        SessionHandoffProbe {
            client_session,
            console_session,
            observed_remote_session: observed_remote,
            source_state: query_session_value::<i32>(client_session, WTSConnectState),
            // Only queried for a session the service did not see connect.
            source_protocol: if observed_remote {
                None
            } else {
                query_session_value::<u16>(client_session, WTSClientProtocolType)
            },
            source_user: query_session_value::<u16>(client_session, WTSUserName)
                .map(|value| char::from_u32(u32::from(value)).unwrap_or('\0')),
            console_user: query_session_value::<u16>(console_session, WTSUserName)
                .map(|value| char::from_u32(u32::from(value)).unwrap_or('\0')),
            console_state: query_session_value::<i32>(console_session, WTSConnectState),
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RdpHandoffResult {
        pub error: Option<&'static str>,
        pub error_code: u32,
        pub already_console: bool,
    }

    impl RdpHandoffResult {
        fn refused(error: &'static str, code: u32) -> Self {
            Self {
                error: Some(error),
                error_code: code,
                already_console: false,
            }
        }

        fn accepted(already_console: bool) -> Self {
            Self {
                error: None,
                error_code: ERROR_SUCCESS,
                already_console,
            }
        }
    }

    fn validate_sessions(client_session: u32, observed_remote: bool) -> SessionHandoff {
        decide_session_handoff(&probe_sessions(client_session, observed_remote))
    }

    /// `HandoffDisconnectedRdpSession`: identity from the kernel pipe, path and
    /// owner must match the installed client, then WTS moves the session.
    ///
    /// # Safety
    ///
    /// `pipe` must be a live connected server pipe handle.
    pub unsafe fn handoff_disconnected_rdp_session(
        pipe: HANDLE,
        client_session: u32,
        observed_remote_session: bool,
    ) -> RdpHandoffResult {
        if !running_as_system() {
            return RdpHandoffResult::refused("rdp_handoff_requires_service", 0);
        }
        if client_session == 0 || client_session == NO_SESSION {
            return RdpHandoffResult::refused("rdp_handoff_client_denied", ERROR_ACCESS_DENIED);
        }
        let mut pid = 0u32;
        let mut pipe_session = NO_SESSION;
        // SAFETY: both are plain out-parameters on a connected pipe.
        if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0
            || unsafe { GetNamedPipeClientSessionId(pipe, &mut pipe_session) } == 0
        {
            return RdpHandoffResult::refused("rdp_handoff_client_denied", unsafe {
                GetLastError()
            });
        }
        if pipe_session != client_session {
            return RdpHandoffResult::refused("rdp_handoff_client_denied", ERROR_ACCESS_DENIED);
        }
        // SAFETY: plain process handle; owned by the guard.
        let process = Handle(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        });
        if process.0.is_null() {
            return RdpHandoffResult::refused("rdp_handoff_process_query_failed", unsafe {
                GetLastError()
            });
        }
        if !is_installed_client(process.0) {
            return RdpHandoffResult::refused(
                "rdp_handoff_client_path_mismatch",
                ERROR_ACCESS_DENIED,
            );
        }
        if !verify_owner(process.0, client_session) {
            return RdpHandoffResult::refused("rdp_handoff_owner_unverified", ERROR_ACCESS_DENIED);
        }
        let console_session = unsafe { WTSGetActiveConsoleSessionId() };
        match validate_sessions(client_session, observed_remote_session) {
            SessionHandoff::Request => {}
            SessionHandoff::AlreadyConsole => return RdpHandoffResult::accepted(true),
            SessionHandoff::Refuse(error) => return RdpHandoffResult::refused(error, 0),
        }

        // Recheck before acting: WTS enumeration and token queries can span a
        // logon, reconnect or console switch. Keep the process handle so a
        // reused PID cannot slip in, and refuse a moved console destination.
        // SAFETY: plain non-blocking query on the owned process handle.
        if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT
            || !verify_owner(process.0, client_session)
        {
            return RdpHandoffResult::refused("rdp_handoff_client_denied", ERROR_ACCESS_DENIED);
        }
        let current_console = unsafe { WTSGetActiveConsoleSessionId() };
        match decide_session_handoff(&SessionHandoffProbe {
            console_session: current_console,
            ..probe_sessions(client_session, observed_remote_session)
        }) {
            SessionHandoff::Request => {}
            SessionHandoff::AlreadyConsole => return RdpHandoffResult::accepted(true),
            SessionHandoff::Refuse(error) => return RdpHandoffResult::refused(error, 0),
        }
        if console_session != current_console {
            return RdpHandoffResult::refused("rdp_handoff_console_changed", 0);
        }
        // Asynchronous: the capture/status loops observe the WTS change; the
        // single service IPC thread must stay available for status and input.
        let empty = [0u16];
        // SAFETY: `empty` is an empty NUL-terminated string.
        if unsafe { WTSConnectSessionW(client_session, current_console, empty.as_ptr(), 0) } == 0 {
            return RdpHandoffResult::refused("rdp_handoff_connect_failed", unsafe {
                GetLastError()
            });
        }
        RdpHandoffResult::accepted(false)
    }

    /// True while this process runs inside a disconnected RDP session.
    pub fn is_current_process_session_disconnected() -> bool {
        let mut session = NO_SESSION;
        // SAFETY: plain out-parameter query.
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
            return false;
        }
        query_session_value::<i32>(session, WTSConnectState) == Some(WTSDisconnected)
    }
}

#[cfg(windows)]
pub use windows_imp::{
    handoff_disconnected_rdp_session, is_current_process_session_disconnected, RdpHandoffResult,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> SessionHandoffProbe {
        SessionHandoffProbe {
            client_session: 2,
            console_session: 1,
            observed_remote_session: false,
            source_state: Some(WTS_DISCONNECTED),
            source_protocol: Some(RDP_CLIENT_PROTOCOL),
            source_user: Some('a'),
            console_user: Some('\0'),
            console_state: Some(WTS_CONNECTED),
        }
    }

    #[test]
    fn a_disconnected_rdp_login_requests_the_handoff() {
        assert_eq!(decide_session_handoff(&probe()), SessionHandoff::Request);
        // A notification the service already saw skips the protocol query.
        let observed = SessionHandoffProbe {
            observed_remote_session: true,
            source_protocol: None,
            ..probe()
        };
        assert_eq!(decide_session_handoff(&observed), SessionHandoff::Request);
    }

    #[test]
    fn the_console_session_never_moves() {
        let same = SessionHandoffProbe {
            client_session: 1,
            ..probe()
        };
        assert_eq!(
            decide_session_handoff(&same),
            SessionHandoff::AlreadyConsole
        );
    }

    #[test]
    fn failed_session_queries_refuse_with_state_unavailable() {
        for broken in [
            SessionHandoffProbe {
                console_state: None,
                ..probe()
            },
            SessionHandoffProbe {
                source_state: None,
                ..probe()
            },
            SessionHandoffProbe {
                source_protocol: None,
                ..probe()
            },
            SessionHandoffProbe {
                source_user: None,
                ..probe()
            },
            SessionHandoffProbe {
                source_user: Some('\0'),
                ..probe()
            },
            SessionHandoffProbe {
                console_user: None,
                ..probe()
            },
        ] {
            assert_eq!(
                decide_session_handoff(&broken),
                SessionHandoff::Refuse("rdp_handoff_state_unavailable")
            );
        }
        for console in [0, NO_SESSION] {
            let broken = SessionHandoffProbe {
                console_session: console,
                ..probe()
            };
            assert_eq!(
                decide_session_handoff(&broken),
                SessionHandoff::Refuse("rdp_handoff_state_unavailable")
            );
        }
    }

    #[test]
    fn only_a_disconnected_rdp_session_moves() {
        for broken in [
            SessionHandoffProbe {
                source_state: Some(WTS_ACTIVE),
                ..probe()
            },
            SessionHandoffProbe {
                source_protocol: Some(1),
                ..probe()
            },
        ] {
            assert_eq!(
                decide_session_handoff(&broken),
                SessionHandoff::Refuse("rdp_handoff_session_not_disconnected")
            );
        }
    }

    #[test]
    fn an_occupied_console_is_never_displaced() {
        for busy in [
            SessionHandoffProbe {
                console_user: Some('b'),
                ..probe()
            },
            SessionHandoffProbe {
                console_state: Some(WTS_DISCONNECTED),
                ..probe()
            },
        ] {
            assert_eq!(
                decide_session_handoff(&busy),
                SessionHandoff::Refuse("rdp_handoff_console_busy")
            );
        }
    }
}
