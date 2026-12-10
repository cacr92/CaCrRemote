//! Windows crash-recovery daemon, from `platform/windows/runtime_daemon.cpp`.
//!
//! The GUI starts `--windows-daemon <owner> <stop> <ready> <args...>` with
//! those three handles inherited. The child watches the owner process and
//! restarts the GUI one second after it exits, unless Windows is shutting down
//! or the user signed out; a message-only window would not receive
//! `WM_QUERYENDSESSION`, so the watcher owns a hidden ordinary window instead.

use std::ffi::OsString;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetHandleInformation, GetLastError, SetHandleInformation,
    DUPLICATE_SAME_ACCESS, ERROR_CLASS_ALREADY_EXISTS, ERROR_PROCESS_ABORTED, HANDLE, HANDLE_FLAGS,
    HINSTANCE, HWND, LPARAM, LRESULT, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetCurrentProcessId, GetProcessId, InitializeProcThreadAttributeList, SetEvent,
    TerminateProcess, UpdateProcThreadAttribute, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_NO_WINDOW, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
    GetWindowLongPtrW, MsgWaitForMultipleObjectsEx, PeekMessageW, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, MSG, MWMO_INPUTAVAILABLE,
    PM_REMOVE, QS_ALLINPUT, SM_SHUTTINGDOWN, WM_ENDSESSION, WM_NCCREATE, WM_QUERYENDSESSION,
    WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};

use crate::runtime_daemon::WINDOWS_DAEMON_ARGUMENT;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
const RESTART_DELAY: Duration = Duration::from_secs(1);
const WINDOW_CLASS: &str = "CaCrRemote.RuntimeDaemon";
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

// SAFETY: opaque pointer-like handles with no Rust aliasing.
struct Handle(HANDLE);

// SAFETY: process and event handles are process-wide values without thread
// affinity; the mutex serializes every use.
unsafe impl Send for Handle {}

impl Handle {
    fn take(&mut self) -> Option<HANDLE> {
        if self.0.is_invalid() {
            return None;
        }
        let handle = self.0;
        self.0 = HANDLE(ptr::null_mut());
        Some(handle)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(handle) = self.take() {
            // SAFETY: the handle is owned by this value and closed once.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

struct State {
    initialized: bool,
    executable: OsString,
    /// The GUI's own arguments, replayed after a crash.
    arguments: Vec<OsString>,
    process: Handle,
    stop: Handle,
}

impl State {
    fn new() -> Self {
        Self {
            initialized: false,
            executable: OsString::new(),
            arguments: Vec::new(),
            process: Handle(HANDLE(ptr::null_mut())),
            stop: Handle(HANDLE(ptr::null_mut())),
        }
    }

    fn stop(&mut self) {
        let stop = self.stop.take();
        let process = self.process.take();
        if let Some(stop) = stop {
            // SAFETY: the event is owned by this value.
            unsafe {
                let _ = SetEvent(stop);
            }
        }
        if let Some(process) = process {
            // SAFETY: the process handle is owned by this value.
            unsafe {
                if WaitForSingleObject(process, STARTUP_TIMEOUT.as_millis() as u32) != WAIT_OBJECT_0
                {
                    // The handle still identifies our helper even if its PID was reused.
                    let _ = TerminateProcess(process, ERROR_PROCESS_ABORTED.0);
                    let _ = WaitForSingleObject(process, STARTUP_TIMEOUT.as_millis() as u32);
                }
                let _ = CloseHandle(process);
            }
        }
        if let Some(stop) = stop {
            // SAFETY: the event is owned by this value.
            unsafe {
                let _ = CloseHandle(stop);
            }
        }
    }
}

fn instance() -> &'static Mutex<State> {
    static DAEMON: OnceLock<Mutex<State>> = OnceLock::new();
    DAEMON.get_or_init(|| Mutex::new(State::new()))
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    instance()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn initialize(arguments: Vec<OsString>) {
    let mut state = lock();
    state.stop();
    state.initialized = true;
    state.arguments = arguments;
    state.executable = std::env::current_exe()
        .map(|path| path.into_os_string())
        .unwrap_or_default();
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let mut state = lock();
    // Configuration-only callers and the unattended service do not own a
    // GUI watcher.
    if !state.initialized {
        return Ok(());
    }
    if !enabled {
        state.stop();
        return Ok(());
    }
    if state.process.0.is_invalid() {
        // Not running yet.
    } else {
        // SAFETY: the handle is owned by the state.
        if unsafe { WaitForSingleObject(state.process.0, 0) } == WAIT_TIMEOUT {
            return Ok(());
        }
        state.stop();
    }
    if state.executable.is_empty() {
        return Err("Resolve daemon executable failed (Windows error 2)".into());
    }
    let (process, stop) = start(&state)?;
    state.process = Handle(process);
    state.stop = Handle(stop);
    Ok(())
}

pub fn shutdown(restart: bool) {
    let mut state = lock();
    if restart {
        // Leave the helper armed until this process exits and releases its
        // leases.
        let _ = state.process.take();
        let _ = state.stop.take();
    } else {
        state.stop();
    }
}

fn start(state: &State) -> Result<(HANDLE, HANDLE), String> {
    // SAFETY: the current process pseudo-handle is always valid.
    let process = unsafe { GetCurrentProcess() };
    let mut owner = HANDLE(ptr::null_mut());
    // SAFETY: `owner` is writable; duplicating the process pseudo-handle is
    // allowed and the duplicate may be inherited.
    if unsafe {
        DuplicateHandle(
            process,
            process,
            process,
            &mut owner,
            SYNCHRONIZE_ACCESS | PROCESS_QUERY_LIMITED_INFORMATION.0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .is_err()
    {
        return Err(failed("Duplicate daemon owner"));
    }
    let owner = Handle(owner);
    let security = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    // SAFETY: manual-reset unnamed events with an inheritable security block.
    let stop = unsafe { CreateEventW(Some(&security), true, false, PCWSTR::null()) };
    let ready = unsafe { CreateEventW(Some(&security), true, false, PCWSTR::null()) };
    let (Ok(stop), Ok(ready)) = (stop, ready) else {
        return Err(failed("Create daemon events"));
    };
    let mut stop = Handle(stop);
    let ready = Handle(ready);

    let inherited = [owner.0, stop.0, ready.0];
    let mut bytes = 0usize;
    // SAFETY: the first call only measures the attribute list.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut bytes) };
    let mut storage = vec![0u8; bytes];
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
    // SAFETY: the buffer is sized by the previous call.
    if unsafe {
        InitializeProcThreadAttributeList(Some(startup.lpAttributeList), 1, None, &mut bytes)
    }
    .is_err()
    {
        return Err(failed("Initialize daemon handle list"));
    }
    // Inherit only these private handles, never GUI locks, sockets or files.
    // SAFETY: the list and handles stay alive for the call.
    let listed = unsafe {
        UpdateProcThreadAttribute(
            startup.lpAttributeList,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherited.as_ptr().cast()),
            std::mem::size_of_val(&inherited),
            None,
            None,
        )
    };
    if listed.is_err() {
        // SAFETY: the list was initialized above.
        unsafe { DeleteProcThreadAttributeList(startup.lpAttributeList) };
        return Err(failed("Initialize daemon handle list"));
    }

    let mut command = quote_argument(&state.executable.to_string_lossy());
    command.push(' ');
    command.push_str(WINDOWS_DAEMON_ARGUMENT);
    for handle in inherited {
        command.push(' ');
        command.push_str(&(handle.0 as usize).to_string());
    }
    for argument in &state.arguments {
        command.push(' ');
        command.push_str(&quote_argument(&argument.to_string_lossy()));
    }
    let application = wide(&state.executable.to_string_lossy());
    let mut command_line: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: wide strings and the attribute list stay valid for the call; the
    // handle list restricts inheritance to the three daemon events.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut child,
        )
    };
    // SAFETY: the list was initialized above and is no longer needed.
    unsafe { DeleteProcThreadAttributeList(startup.lpAttributeList) };
    if created.is_err() {
        return Err(failed("Start daemon"));
    }
    let mut process = Handle(child.hProcess);
    // SAFETY: the thread handle is owned here.
    unsafe {
        let _ = CloseHandle(child.hThread);
    };
    let wait = [process.0, ready.0];
    // SAFETY: both handles are owned and valid.
    if unsafe { WaitForMultipleObjects(&wait, false, STARTUP_TIMEOUT.as_millis() as u32) }
        != WAIT_EVENT(WAIT_OBJECT_0.0 + 1)
    {
        // SAFETY: the events and process are owned here.
        unsafe {
            let _ = SetEvent(stop.0);
            let _ = TerminateProcess(process.0, ERROR_PROCESS_ABORTED.0);
        }
        return Err(failed("Wait for daemon readiness"));
    }
    let (Some(process), Some(stop)) = (process.take(), stop.take()) else {
        return Err(failed("Wait for daemon readiness"));
    };
    let _ = ready;
    let _ = owner;
    Ok((process, stop))
}

fn failed(operation: &str) -> String {
    // SAFETY: GetLastError reads the calling thread's error slot.
    let code = unsafe { GetLastError().0 };
    format!(
        "{operation} failed (Windows error {})",
        if code == 0 { 31 } else { code }
    )
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `QuoteArgument`: the Windows command-line quoting rules.
fn quote_argument(value: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for character in value.chars() {
        if character == '\\' {
            slashes += 1;
            continue;
        }
        let count = if character == '"' {
            slashes * 2 + 1
        } else {
            slashes
        };
        result.extend(std::iter::repeat('\\').take(count));
        result.push(character);
        slashes = 0;
    }
    result.extend(std::iter::repeat('\\').take(slashes * 2));
    result.push('"');
    result
}

struct SessionState {
    query_pending: bool,
    ending: bool,
}

// SAFETY: the window procedure runs on this thread while the state is alive.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE carries a `CREATESTRUCTW` with our pointer.
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        // SAFETY: the pointer is the `SessionState` passed to `CreateWindowExW`.
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    }
    // SAFETY: the slot holds the state pointer stored above.
    let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut SessionState;
    if !state.is_null() {
        // SAFETY: the state outlives the window; only this thread touches it.
        let state = unsafe { &mut *state };
        if message == WM_QUERYENDSESSION {
            state.query_pending = true;
            return LRESULT(1);
        }
        if message == WM_ENDSESSION {
            state.query_pending = false;
            state.ending = wparam.0 != 0;
            return LRESULT(0);
        }
    }
    // SAFETY: unhandled messages belong to the default procedure.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

struct SessionWindow {
    window: HWND,
    state: Box<SessionState>,
}

impl SessionWindow {
    fn create(owner: u32) -> Option<Self> {
        let mut state = Box::new(SessionState {
            query_pending: false,
            ending: false,
        });
        // SAFETY: the module handle has no preconditions.
        let instance = unsafe { GetModuleHandleW(None) }.ok()?;
        let class = wide(WINDOW_CLASS);
        let window_class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        // SAFETY: the class description is valid for the call.
        if unsafe { RegisterClassW(&window_class) } == 0 {
            // SAFETY: GetLastError reads this thread's error slot.
            if unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
                return None;
            }
        }
        let title = wide(&owner.to_string());
        // SAFETY: the pointers and the state stay valid for the call; the
        // window proc stores the state pointer for its lifetime.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(HINSTANCE(instance.0)),
                Some(&mut *state as *mut SessionState as *const core::ffi::c_void),
            )
        }
        .ok()?;
        Some(Self { window, state })
    }

    fn pump(&mut self) {
        let mut message = MSG::default();
        // SAFETY: the message slot is writable and belongs to this thread.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                self.state.ending = true;
            }
            // SAFETY: standard message dispatch for this thread.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for SessionWindow {
    fn drop(&mut self) {
        // SAFETY: the window is owned by this value.
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

/// Runs the watcher when this process is the daemon child.
pub fn run(arguments: &[OsString]) -> i32 {
    if arguments.len() < 5 || arguments[1] != WINDOWS_DAEMON_ARGUMENT {
        return 1;
    }
    let parse = |index: usize| {
        arguments[index]
            .to_str()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value != 0)
            .map(|value| HANDLE(value as *mut core::ffi::c_void))
    };
    let (Some(owner), Some(stop), Some(ready)) = (parse(2), parse(3), parse(4)) else {
        return 1;
    };
    // SAFETY: the handles are the inherited daemon handles.
    let owner_id = unsafe { GetProcessId(owner) };
    // SAFETY: the pseudo-handle comparison is a plain read.
    let own_id = unsafe { GetCurrentProcessId() };
    if owner_id == 0 || owner_id == own_id {
        return 1;
    }
    for handle in [owner, stop, ready] {
        let mut flags = 0u32;
        // SAFETY: the flag slot is writable and the handle belongs to us.
        if unsafe { GetHandleInformation(handle, &mut flags) }.is_err()
            || flags & windows::Win32::Foundation::HANDLE_FLAG_INHERIT.0 == 0
            || unsafe {
                SetHandleInformation(
                    handle,
                    windows::Win32::Foundation::HANDLE_FLAG_INHERIT.0,
                    HANDLE_FLAGS(0),
                )
            }
            .is_err()
        {
            return 1;
        }
    }
    let mut session = match SessionWindow::create(owner_id) {
        Some(session) => session,
        None => return 1,
    };
    // SAFETY: the ready event is owned by this process.
    if unsafe { SetEvent(ready) }.is_err() {
        return 1;
    }

    let mut exited = false;
    let mut restart_at = Instant::now();
    loop {
        session.pump();
        let stopping = session.state.ending
            // SAFETY: reads the event's state only.
            || unsafe { WaitForSingleObject(stop, 0) } == WAIT_OBJECT_0;
        if stopping {
            return 0;
        }
        let now = Instant::now();
        // SAFETY: reads the system shutdown flag only.
        let shutting_down = unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0;
        if exited && now >= restart_at && !session.state.query_pending && !shutting_down {
            break;
        }
        let timeout = if exited && now < restart_at {
            restart_at.saturating_duration_since(now).as_millis() as u32
        } else {
            u32::MAX
        };
        let watched = [stop, owner];
        let handles: &[HANDLE] = if exited { &watched[..1] } else { &watched };
        // SAFETY: handles come from `watched`, which outlives the call.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(Some(handles), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result == WAIT_OBJECT_0 {
            return 0;
        }
        if !exited && result == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            exited = true;
            restart_at = Instant::now() + RESTART_DELAY;
        } else if result != WAIT_EVENT(handles.len() as u32) && result != WAIT_TIMEOUT {
            return 1;
        }
    }

    let Ok(executable) = std::env::current_exe() else {
        return 1;
    };
    let mut command = quote_argument(&executable.to_string_lossy());
    for argument in &arguments[5..] {
        command.push(' ');
        command.push_str(&quote_argument(&argument.to_string_lossy()));
    }
    let application = wide(&executable.to_string_lossy());
    let mut command_line: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let mut child = PROCESS_INFORMATION::default();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: the strings stay valid for the call and no handle is inherited.
    let relaunched = unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &startup,
            &mut child,
        )
    };
    if relaunched.is_err() {
        return 1;
    }
    // SAFETY: both handles are owned here.
    unsafe {
        let _ = CloseHandle(child.hThread);
        let _ = CloseHandle(child.hProcess);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::quote_argument;

    #[test]
    fn arguments_are_quoted_for_the_create_process_command_line() {
        assert_eq!(
            quote_argument(r"C:\CaCrRemote\CaCrRemote.exe"),
            r#""C:\CaCrRemote\CaCrRemote.exe""#
        );
        assert_eq!(quote_argument("plain"), r#""plain""#);
        assert_eq!(quote_argument("a\\\"b"), r#""a\\\"b""#);
        assert_eq!(quote_argument("trailing\\"), r#""trailing\\""#);
        assert_eq!(quote_argument(""), r#""""#);
    }
}
