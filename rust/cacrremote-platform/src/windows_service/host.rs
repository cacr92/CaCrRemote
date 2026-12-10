//! Windows service host skeleton, ported from
//! `platform/windows/service/service_host.cpp`.
//!
//! This unit installs the SCM lifecycle and the message-mode pipe that answers
//! `ping`/`status`. Session helpers, secure-desktop input and the unattended
//! host build on the same loop.

use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId,
    PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSGetActiveConsoleSessionId, WTSSESSION_NOTIFICATION,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

use super::{pipe, sas, SERVICE_NAME};

pub const SERVICE_PIPE_NAME: &str = r"\\.\pipe\CaCrRemoteService";
const PIPE_BUFFER_BYTES: usize = 6 * 16 * 1024 + 1024;
const INTERACTIVE_STAGE_USER_DESKTOP: &str = "user-desktop";

struct HostState {
    status_handle: SERVICE_STATUS_HANDLE,
    current_state: u32,
    stop_event: HANDLE,
    started_at: u64,
    active_session: u32,
    last_event: u32,
    last_session: u32,
}

struct ServiceHost {
    state: Mutex<HostState>,
}

// SAFETY: Win32 handles are process-wide values, not borrowed memory; the
// mutex serializes every access from the SCM handler and IPC thread.
unsafe impl Send for ServiceHost {}
unsafe impl Sync for ServiceHost {}

// The SCM calls the control handler on the service thread; one host per
// process is the Win32 contract.
static HOST: OnceLock<ServiceHost> = OnceLock::new();

fn host() -> Option<&'static ServiceHost> {
    HOST.get()
}

fn report(host: &ServiceHost, state: u32, exit_code: u32, wait_hint: u32) {
    let mut guard = match host.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.current_state = state;
    if guard.status_handle.is_null() {
        return;
    }
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        },
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    // SAFETY: the handle was returned by the SCM and the status is valid.
    unsafe { SetServiceStatus(guard.status_handle, &status) };
}

fn stop_event(host: &ServiceHost) -> HANDLE {
    match host.state.lock() {
        Ok(guard) => guard.stop_event,
        Err(poisoned) => poisoned.into_inner().stop_event,
    }
}

fn status_json(host: &ServiceHost) -> String {
    let guard = match host.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let now = unsafe { GetTickCount64() };
    let uptime = now.saturating_sub(guard.started_at);
    format!(
        "{{\"ok\":true,\"service\":\"{}\",\"state\":{},\"uptime_ms\":{},\
         \"active_session_id\":{},\"console_session_id\":{},\
         \"interactive_stage\":\"{}\",\"prelogin\":false,\"session_locked\":false,\
         \"last_session_event_id\":{},\"last_session_id\":{}}}",
        SERVICE_NAME,
        guard.current_state,
        uptime,
        guard.active_session,
        unsafe { WTSGetActiveConsoleSessionId() },
        INTERACTIVE_STAGE_USER_DESKTOP,
        guard.last_event,
        guard.last_session,
    )
}

fn fixed_response(command: &str) -> Option<&'static str> {
    match command {
        "ping" => Some("{\"ok\":true,\"reply\":\"pong\"}"),
        _ => None,
    }
}

fn handle_command(host: &ServiceHost, command: &str, client_session: u32) -> String {
    let normalized = command.trim().to_ascii_lowercase();
    if let Some(response) = fixed_response(&normalized) {
        return response.to_string();
    }
    if normalized == "status" {
        return status_json(host);
    }
    if normalized == "sas" {
        // Only a client in the active console session may lock or unlock it.
        if client_session != unsafe { WTSGetActiveConsoleSessionId() } {
            return "{\"ok\":false,\"error\":\"service_session_mismatch\"}".to_string();
        }
        return match sas::send_sas() {
            Ok(()) => "{\"ok\":true,\"sent\":\"sas\"}".to_string(),
            Err(error) => format!(
                "{{\"ok\":false,\"error\":\"{}\",\"error_code\":{}}}",
                error.error, error.code
            ),
        };
    }
    "{\"ok\":false,\"error\":\"unknown_command\"}".to_string()
}

unsafe extern "system" fn service_control(
    control: u32,
    event_type: u32,
    event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    let Some(host) = host() else {
        return 1;
    };
    match control {
        SERVICE_CONTROL_INTERROGATE => {
            let state = match host.state.lock() {
                Ok(guard) => guard.current_state,
                Err(poisoned) => poisoned.into_inner().current_state,
            };
            report(host, state, 0, 0);
            0
        }
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(host, SERVICE_STOP_PENDING, 0, 20000);
            // SAFETY: the event is owned by the host.
            unsafe { SetEvent(stop_event(host)) };
            0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let mut session_id = 0xFFFF_FFFF;
            if !event_data.is_null() {
                // SAFETY: the SCM supplies a WTSSESSION_NOTIFICATION for this
                // control.
                session_id =
                    unsafe { (*(event_data as *const WTSSESSION_NOTIFICATION)).dwSessionId };
            }
            if let Ok(mut guard) = host.state.lock() {
                guard.last_event = event_type;
                guard.last_session = session_id;
            }
            0
        }
        _ => 1,
    }
}

unsafe extern "system" fn console_control(control: u32) -> i32 {
    if control > 2 {
        // CTRL_CLOSE_EVENT and CTRL_SHUTDOWN_EVENT are 2 and 6; CTRL_C and
        // CTRL_BREAK are 0 and 1.
        if control != 6 {
            return 0;
        }
    }
    if let Some(host) = host() {
        // SAFETY: the event is owned by the host.
        unsafe { SetEvent(stop_event(host)) };
    }
    1
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    run_service_loop(true);
}

fn create_stop_event() -> HANDLE {
    // SAFETY: a manual-reset event with default security.
    unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }
}

fn initialize_host(as_service: bool) -> Result<&'static ServiceHost, i32> {
    if host().is_none() {
        let stop = create_stop_event();
        if stop.is_null() {
            return Err((unsafe { GetLastError() }) as i32);
        }
        let _ = HOST.set(ServiceHost {
            state: Mutex::new(HostState {
                status_handle: std::ptr::null_mut(),
                current_state: SERVICE_STOPPED,
                stop_event: stop,
                started_at: unsafe { GetTickCount64() },
                active_session: unsafe { WTSGetActiveConsoleSessionId() },
                last_event: 0,
                last_session: 0xFFFF_FFFF,
            }),
        });
    }
    let host = host().ok_or(1)?;
    if as_service {
        let name: Vec<u16> = SERVICE_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: the name and callback stay valid for the service lifetime.
        let handle = unsafe {
            RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(service_control), std::ptr::null())
        };
        if handle.is_null() {
            return Err((unsafe { GetLastError() }) as i32);
        }
        if let Ok(mut guard) = host.state.lock() {
            guard.status_handle = handle;
        }
    }
    Ok(host)
}

struct PipeSecurity {
    attributes: SECURITY_ATTRIBUTES,
    descriptor: *mut core::ffi::c_void,
}

impl PipeSecurity {
    fn new() -> Option<Self> {
        // Authenticated users may query status; the SCM registration already
        // limits starting the service to administrators.
        let sddl: Vec<u16> = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the SDDL is NUL-terminated and the descriptor is freed on drop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return None;
        }
        Some(Self {
            attributes: SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            },
            descriptor,
        })
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: the descriptor was allocated by the conversion above.
            unsafe { windows_sys::Win32::Foundation::LocalFree(self.descriptor) };
        }
    }
}

fn ipc_loop(host: &'static ServiceHost) {
    let stop = stop_event(host);
    let security = PipeSecurity::new();
    let attributes = security
        .as_ref()
        .map(|security| &security.attributes as *const SECURITY_ATTRIBUTES)
        .unwrap_or(std::ptr::null());
    let name: Vec<u16> = SERVICE_PIPE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: one manual-reset event for overlapped connects.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return;
    }
    let mut pipe = INVALID_HANDLE_VALUE;
    while unsafe { WaitForSingleObject(stop, 0) } != WAIT_OBJECT_0 {
        if pipe == INVALID_HANDLE_VALUE {
            // SAFETY: the name is NUL-terminated and the security descriptor
            // stays alive for the loop.
            pipe = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    attributes,
                )
            };
        }
        if pipe == INVALID_HANDLE_VALUE {
            // SAFETY: Sleep only waits on this thread.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1000) };
            continue;
        }
        let mut operation: windows_sys::Win32::System::IO::OVERLAPPED =
            unsafe { std::mem::zeroed() };
        operation.hEvent = event;
        // SAFETY: the event is live.
        unsafe { windows_sys::Win32::System::Threading::ResetEvent(event) };
        // SAFETY: the pipe is owned by this loop.
        let connected = unsafe { ConnectNamedPipe(pipe, &mut operation) };
        let mut connect_error = if connected != 0 {
            ERROR_SUCCESS
        } else {
            unsafe { GetLastError() }
        };
        if connected != 0 {
            // SAFETY: the event is live.
            unsafe { SetEvent(event) };
        }
        if connected == 0 && connect_error == ERROR_PIPE_CONNECTED {
            unsafe { SetEvent(event) };
            connect_error = ERROR_SUCCESS;
        }
        if connected == 0 && connect_error != ERROR_IO_PENDING {
            // SAFETY: the handle is owned by this loop.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(pipe);
            }
            pipe = INVALID_HANDLE_VALUE;
            continue;
        }
        if connected == 0 {
            let handles = [stop, event];
            // SAFETY: both handles are live.
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) };
            if wait != WAIT_OBJECT_0 + 1 {
                // SAFETY: cancel the pending connect before closing.
                unsafe {
                    windows_sys::Win32::System::IO::CancelIoEx(pipe, &operation);
                    let mut ignored = 0;
                    windows_sys::Win32::System::IO::GetOverlappedResult(
                        pipe,
                        &operation,
                        &mut ignored,
                        1,
                    );
                }
                break;
            }
        }
        let mut buffer = vec![0u8; PIPE_BUFFER_BYTES];
        let deadline = unsafe { GetTickCount64() } + 1000;
        let read = pipe::transfer(
            pipe,
            event,
            false,
            buffer.as_mut_ptr(),
            (buffer.len() - 1) as u32,
            deadline,
        );
        if let Ok(done) = read {
            if done.complete && done.transferred > 0 {
                let command = String::from_utf8_lossy(&buffer[..done.transferred as usize]);
                let mut client_session = 0xFFFF_FFFF;
                // SAFETY: the pipe is connected; the client identity comes
                // from the kernel, never from the command payload.
                let response = if unsafe { GetNamedPipeClientSessionId(pipe, &mut client_session) }
                    == 0
                {
                    let code = unsafe { GetLastError() };
                    format!(
                        "{{\"ok\":false,\"error\":\"client_session_query_failed\",\"error_code\":{code}}}"
                    )
                } else {
                    handle_command(host, &command, client_session)
                };
                let write_deadline = unsafe { GetTickCount64() } + 1000;
                let _ = pipe::transfer(
                    pipe,
                    event,
                    true,
                    response.as_ptr() as *mut u8,
                    response.len() as u32,
                    write_deadline,
                );
                // SAFETY: the pipe is connected.
                unsafe { FlushFileBuffers(pipe) };
            }
        }
        // SAFETY: the pipe is connected or still owned by this loop.
        unsafe { DisconnectNamedPipe(pipe) };
    }
    if pipe != INVALID_HANDLE_VALUE {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(pipe);
            windows_sys::Win32::Foundation::CloseHandle(event);
        }
    } else {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(event) };
    }
}

fn run_service_loop(as_service: bool) -> i32 {
    let host = match initialize_host(as_service) {
        Ok(host) => host,
        Err(code) => return code,
    };
    if as_service {
        report(host, SERVICE_START_PENDING, 0, 10000);
    } else {
        // SAFETY: the handler is process-wide.
        unsafe { SetConsoleCtrlHandler(Some(console_control), 1) };
    }
    let stop = stop_event(host);
    std::thread::spawn(move || ipc_loop(host));
    report(host, SERVICE_RUNNING, 0, 0);
    // SAFETY: the stop event is live for the whole loop.
    unsafe { WaitForSingleObject(stop, u32::MAX) };
    report(host, SERVICE_STOP_PENDING, 0, 20000);
    // The IPC thread observes the stop event; give an in-flight request the
    // same 1s deadline as its read/write before the process reports STOPPED.
    std::thread::sleep(std::time::Duration::from_millis(100));
    report(host, SERVICE_STOPPED, 0, 0);
    0
}

/// Runs under the Service Control Manager (`--service`).
pub fn run_as_service() -> i32 {
    let name: Vec<u16> = SERVICE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_ptr() as *mut u16,
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: the table is NUL-terminated and lives for the call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        (unsafe { GetLastError() }) as i32
    } else {
        0
    }
}

/// Runs the same loop from a console (`--console`).
pub fn run_in_console() -> i32 {
    run_service_loop(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_is_a_fixed_response() {
        assert_eq!(
            fixed_response("ping"),
            Some("{\"ok\":true,\"reply\":\"pong\"}")
        );
        assert_eq!(fixed_response("status"), None);
        assert_eq!(fixed_response("input:"), None);
        assert_eq!(PIPE_BUFFER_BYTES, 6 * 16 * 1024 + 1024);
        assert_eq!(INTERACTIVE_STAGE_USER_DESKTOP, "user-desktop");
    }
}
