//! One-deadline named-pipe query, ported from
//! `platform/windows/service/named_pipe_deadline.h`.
//!
//! Connecting, writing and every response chunk share one deadline, so a
//! connect timeout cannot hide a synchronous read from an unresponsive peer.

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_MORE_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT, ERROR_SUCCESS, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, SetNamedPipeHandleState,
    WaitNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, Sleep, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

#[derive(Debug, PartialEq, Eq)]
pub struct PipeError {
    pub error: &'static str,
    pub code: u32,
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: the handle is owned by this guard.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

fn remaining(deadline: u64) -> u32 {
    // SAFETY: GetTickCount64 has no preconditions.
    let now = unsafe { GetTickCount64() };
    if now >= deadline {
        0
    } else {
        (deadline - now) as u32
    }
}

pub(super) struct Transfer {
    pub transferred: u32,
    pub complete: bool,
}

pub(super) fn transfer(
    pipe: HANDLE,
    event: HANDLE,
    write: bool,
    data: *mut u8,
    size: u32,
    deadline: u64,
) -> Result<Transfer, u32> {
    if remaining(deadline) == 0 {
        return Err(ERROR_SEM_TIMEOUT);
    }
    // SAFETY: the event is a live manual-reset event.
    unsafe { ResetEvent(event) };
    let mut operation: OVERLAPPED = unsafe { std::mem::zeroed() };
    operation.hEvent = event;
    // SAFETY: `data` stays valid (caller borrow) until this function returns;
    // the cancel path below waits for the operation to finish.
    let complete = unsafe {
        if write {
            WriteFile(pipe, data, size, std::ptr::null_mut(), &mut operation)
        } else {
            ReadFile(pipe, data, size, std::ptr::null_mut(), &mut operation)
        }
    };
    let mut error = if complete != 0 {
        ERROR_SUCCESS
    } else {
        unsafe { GetLastError() }
    };
    if error == ERROR_IO_PENDING {
        // SAFETY: the operation is pending on this event.
        let wait = unsafe { WaitForSingleObject(event, remaining(deadline)) };
        if wait != WAIT_OBJECT_0 {
            error = if wait == WAIT_TIMEOUT {
                ERROR_SEM_TIMEOUT
            } else {
                unsafe { GetLastError() }
            };
            // Keep the OVERLAPPED and buffer alive until cancellation
            // completes.
            unsafe {
                CancelIoEx(pipe, &operation);
                let mut ignored = 0;
                GetOverlappedResult(pipe, &operation, &mut ignored, 1);
            }
            return Err(error);
        }
    } else if error != ERROR_SUCCESS && error != ERROR_MORE_DATA {
        return Err(error);
    }
    // Immediate MORE_DATA also needs GetOverlappedResult: ReadFile may leave
    // its byte-count output at zero even though part of the message was read.
    let mut transferred = 0u32;
    // SAFETY: the OVERLAPPED belongs to this operation and is complete.
    let result = unsafe { GetOverlappedResult(pipe, &operation, &mut transferred, 0) };
    if result == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(Transfer {
            transferred,
            complete: error != ERROR_MORE_DATA,
        })
    }
}

/// Authenticated users may read/write the pipes that carry status and secure
/// input; SYSTEM and administrators keep full control.
pub(super) struct PipeSecurity {
    pub(super) attributes: SECURITY_ATTRIBUTES,
    descriptor: *mut core::ffi::c_void,
}

impl PipeSecurity {
    pub(super) fn new() -> Option<Self> {
        Self::with_sddl("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)")
    }

    /// `IpcSecurityAttributes::Initialize` with an explicit SDDL; the frame
    /// ready event grants authenticated users SYNCHRONIZE only.
    pub(super) fn with_sddl(sddl: &str) -> Option<Self> {
        let sddl: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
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
            unsafe { LocalFree(self.descriptor) };
        }
    }
}

/// One connected message-mode pipe instance plus the event that carries its
/// overlapped operations. The owner closes both once the client is served.
pub(super) struct PipeClient {
    pub pipe: HANDLE,
    pub event: HANDLE,
}

// SAFETY: both are process-wide kernel handles owned solely by this value; a
// detached client thread closes them once, and handles are not thread-affine.
unsafe impl Send for PipeClient {}

impl Drop for PipeClient {
    fn drop(&mut self) {
        if self.pipe != INVALID_HANDLE_VALUE && !self.pipe.is_null() {
            // SAFETY: the instance is owned by this client.
            unsafe {
                DisconnectNamedPipe(self.pipe);
                CloseHandle(self.pipe);
            }
        }
        if !self.event.is_null() {
            // SAFETY: the event is owned by this client.
            unsafe { CloseHandle(self.event) };
        }
    }
}

/// Named-pipe server accept loop: one instance per client, created and closed
/// like `HelperIpcServerLoop`. `stop` aborts a pending connect.
pub(super) struct PipeListener {
    name: Vec<u16>,
    stop: HANDLE,
    security: Option<PipeSecurity>,
    max_instances: u32,
    in_buffer: u32,
    out_buffer: u32,
}

impl PipeListener {
    pub(super) fn new(
        name: &str,
        stop: HANDLE,
        max_instances: u32,
        in_buffer: u32,
        out_buffer: u32,
    ) -> Option<Self> {
        Some(Self {
            name: name.encode_utf16().chain(std::iter::once(0)).collect(),
            stop,
            security: PipeSecurity::new(),
            max_instances,
            in_buffer,
            out_buffer,
        })
    }

    /// Waits for one client; `None` when the stop event fired.
    pub(super) fn accept(&self) -> Option<PipeClient> {
        while self.stop.is_null() || unsafe { WaitForSingleObject(self.stop, 0) } != WAIT_OBJECT_0 {
            let attributes = self
                .security
                .as_ref()
                .map(|security| &security.attributes as *const SECURITY_ATTRIBUTES)
                .unwrap_or(std::ptr::null());
            // SAFETY: the name is NUL-terminated and the security descriptor
            // stays alive in this listener.
            let pipe = unsafe {
                CreateNamedPipeW(
                    self.name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    self.max_instances,
                    self.in_buffer,
                    self.out_buffer,
                    0,
                    attributes,
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                // SAFETY: Sleep only waits on this thread.
                unsafe { Sleep(1000) };
                continue;
            }
            // SAFETY: one manual-reset event for this overlapped connect.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                // SAFETY: the instance was created by this call.
                unsafe { CloseHandle(pipe) };
                return None;
            }
            let mut operation: OVERLAPPED = unsafe { std::mem::zeroed() };
            operation.hEvent = event;
            // SAFETY: the pipe and event are live for the whole connect.
            let mut connected = unsafe { ConnectNamedPipe(pipe, &mut operation) } != 0;
            let connect_error = if connected {
                ERROR_SUCCESS
            } else {
                unsafe { GetLastError() }
            };
            if connected {
                // SAFETY: the event is live.
                unsafe { SetEvent(event) };
            }
            if !connected && connect_error == ERROR_PIPE_CONNECTED {
                // SAFETY: the event is live.
                unsafe { SetEvent(event) };
                connected = true;
            }
            let client = PipeClient { pipe, event };
            if !connected && connect_error != ERROR_IO_PENDING {
                continue;
            }
            if !connected {
                let (handles, count, event_index) = if self.stop.is_null() {
                    ([event, std::ptr::null_mut()], 1, 0)
                } else {
                    ([self.stop, event], 2, 1)
                };
                // SAFETY: both handles are live.
                let wait = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, u32::MAX) };
                if wait != WAIT_OBJECT_0 + event_index {
                    // SAFETY: cancel the pending connect before the client
                    // guard closes the pipe.
                    unsafe {
                        CancelIoEx(pipe, &operation);
                        let mut ignored = 0;
                        GetOverlappedResult(pipe, &operation, &mut ignored, 1);
                    }
                    return None;
                }
            }
            return Some(client);
        }
        None
    }
}
pub fn query_named_pipe(
    name: &str,
    command: &[u8],
    deadline_ms: u32,
) -> Result<Vec<u8>, PipeError> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let deadline = unsafe { GetTickCount64() } + deadline_ms as u64;
    let mut code = ERROR_SUCCESS;
    let mut pipe = Handle(INVALID_HANDLE_VALUE);
    loop {
        let wait = remaining(deadline);
        if wait == 0 {
            break;
        }
        // SAFETY: the name is NUL-terminated; the returned handle is owned below.
        if unsafe { WaitNamedPipeW(wide.as_ptr(), wait) } != 0 {
            let opened = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if opened != INVALID_HANDLE_VALUE {
                pipe = Handle(opened);
                break;
            }
        }
        code = unsafe { GetLastError() };
        if code != ERROR_FILE_NOT_FOUND && code != ERROR_PIPE_BUSY && code != ERROR_SEM_TIMEOUT {
            break;
        }
        // SAFETY: Sleep only waits on this thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(10.min(remaining(deadline))) };
    }
    if pipe.0 == INVALID_HANDLE_VALUE {
        return Err(PipeError {
            error: "pipe_unavailable",
            code: if code == ERROR_SUCCESS {
                ERROR_SEM_TIMEOUT
            } else {
                code
            },
        });
    }
    // SAFETY: the pipe handle is live.
    if unsafe {
        SetNamedPipeHandleState(
            pipe.0,
            &PIPE_READMODE_MESSAGE,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(PipeError {
            error: "pipe_connect_failed",
            code: unsafe { GetLastError() },
        });
    }
    // SAFETY: a manual-reset event with default security.
    let event = Handle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    if event.0.is_null() {
        return Err(PipeError {
            error: "pipe_connect_failed",
            code: unsafe { GetLastError() },
        });
    }
    let command_ptr = command.as_ptr() as *mut u8;
    match transfer(
        pipe.0,
        event.0,
        true,
        command_ptr,
        command.len() as u32,
        deadline,
    ) {
        Ok(done) if done.transferred as usize == command.len() => {}
        Ok(_) => {
            return Err(PipeError {
                error: "pipe_write_failed",
                code: ERROR_SEM_TIMEOUT,
            })
        }
        Err(code) => {
            return Err(PipeError {
                error: "pipe_write_failed",
                code,
            })
        }
    }
    let mut response = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match transfer(
            pipe.0,
            event.0,
            false,
            chunk.as_mut_ptr(),
            chunk.len() as u32,
            deadline,
        ) {
            Ok(done) => {
                response.extend_from_slice(&chunk[..done.transferred as usize]);
                if done.complete {
                    return Ok(response);
                }
            }
            Err(ERROR_MORE_DATA) => {
                // `transfer` reports partial reads through `complete`, so this
                // is only a fallback for unusual drivers.
                return Err(PipeError {
                    error: "pipe_read_failed",
                    code: ERROR_MORE_DATA,
                });
            }
            Err(code) => {
                return Err(PipeError {
                    error: "pipe_read_failed",
                    code,
                })
            }
        }
    }
}
