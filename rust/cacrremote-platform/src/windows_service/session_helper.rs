//! Session helper process, ported from
//! `platform/windows/service/session_helper_main.cpp` (the status helper and
//! its virtual-display jobs) and `service_lifetime.h`.
//!
//! The service starts one helper inside the interactive session. It samples
//! the desktop, lock and credential-UI state once a second, answers the
//! status pipe and runs plug/unplug jobs on a worker so the pipe stays
//! responsive. Secure-desktop input and capture run in the secure input
//! helper and are ported with the capture unit.

use std::sync::{Arc, Mutex, MutexGuard};

use super::helper::{
    helper_error_json, is_secure_input_desktop, lock_app_visible,
    parse_virtual_display_plug_command, session_locked_or_fallback, virtual_display_status_json,
    HelperStatus, SessionUiProcesses, VirtualDisplayStatus, PRIVACY_DISPLAY_PLUG_COMMAND,
    PRIVACY_DISPLAY_UNPLUG_COMMAND, VIRTUAL_DISPLAY_PLUG_PREFIX, VIRTUAL_DISPLAY_STATUS_COMMAND,
    VIRTUAL_DISPLAY_UNPLUG_COMMAND,
};
use super::secure_input::parse_uint_prefix;

/// `kSessionHelperStatePollMs`: the desktop switch hook shortens the wait.
pub const SESSION_HELPER_STATE_POLL_MS: u32 = 1000;

pub const SESSION_HELPER_USAGE: &str = "CaCrRemote session helper\n  \
     --session-helper             Run helper loop\n  \
     --secure-input-helper        Run Winlogon input helper\n  \
     --session-id <id>            Expected target session id\n  \
     --stop-event <name>          Global stop event name\n";

/// Unknown arguments are ignored, as in the original loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HelperArguments {
    pub run_helper: bool,
    pub run_secure_input_helper: bool,
    /// `0xFFFFFFFF` when no `--session-id` was given.
    pub expected_session_id: u32,
    pub stop_event: String,
    pub service_lifetime: String,
}

impl HelperArguments {
    pub fn parse(arguments: &[String]) -> Self {
        let mut parsed = Self {
            expected_session_id: u32::MAX,
            ..Default::default()
        };
        let mut index = 1;
        while index < arguments.len() {
            match arguments[index].as_str() {
                "--session-helper" => parsed.run_helper = true,
                "--secure-input-helper" => parsed.run_secure_input_helper = true,
                "--session-id" if index + 1 < arguments.len() => {
                    index += 1;
                    // stoul keeps a numeric prefix; a value it cannot parse
                    // would have thrown in the original, so keep the default.
                    parsed.expected_session_id =
                        parse_uint_prefix(&arguments[index]).unwrap_or(u32::MAX);
                }
                "--stop-event" if index + 1 < arguments.len() => {
                    index += 1;
                    parsed.stop_event = arguments[index].clone();
                }
                "--service-lifetime" if index + 1 < arguments.len() => {
                    index += 1;
                    parsed.service_lifetime = arguments[index].clone();
                }
                _ => {}
            }
            index += 1;
        }
        parsed
    }
}

/// One `UpdateHelperState` sample; `sample_started_tick` is taken before the
/// process enumeration so the service can reject a pre-unlock reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HelperObservation {
    pub sample_started_tick: u64,
    pub processes: SessionUiProcesses,
    pub reported_lock: Option<bool>,
    pub desktop_available: bool,
    pub desktop_error_code: u32,
    pub desktop_name: String,
}

pub fn apply_helper_observation(status: &mut HelperStatus, observation: HelperObservation) {
    let secure_desktop_active = is_secure_input_desktop(
        observation.desktop_available,
        &observation.desktop_name,
        observation.desktop_error_code,
    );
    let session_locked = session_locked_or_fallback(
        observation.reported_lock,
        observation.processes,
        secure_desktop_active,
    );
    status.session_locked = session_locked;
    status.input_desktop_available = observation.desktop_available;
    status.input_desktop_error_code = observation.desktop_error_code;
    status.input_desktop = observation.desktop_name;
    status.lock_app_visible = lock_app_visible(session_locked, observation.processes);
    status.logon_ui_visible = observation.processes.logon;
    status.consent_ui_visible = observation.processes.consent;
    status.secure_desktop_active = secure_desktop_active;
    status.sample_started_tick = observation.sample_started_tick;
}

/// Device operations the virtual-display job drives on its worker thread.
/// The Windows implementation wraps `windows_virtual_display`; tests record.
pub trait VirtualDisplayOperations: Send + Sync + 'static {
    type Plug: Default + Send + 'static;
    fn status(&self) -> VirtualDisplayStatus;
    fn provision(
        &self,
        width: i32,
        height: i32,
        for_privacy: bool,
        plug: &mut Self::Plug,
    ) -> Result<usize, String>;
    fn release(&self, count: usize, for_privacy: bool, plug: &mut Self::Plug)
        -> Result<(), String>;
}

#[derive(Clone, Copy)]
enum JobAction {
    Plug {
        width: i32,
        height: i32,
        for_privacy: bool,
    },
    Unplug {
        for_privacy: bool,
    },
}

impl JobAction {
    fn for_privacy(self) -> bool {
        match self {
            JobAction::Plug { for_privacy, .. } | JobAction::Unplug { for_privacy } => for_privacy,
        }
    }

    /// Status text the GUI polls; an unplug is always reported as "unplug".
    fn name(self) -> &'static str {
        match self {
            JobAction::Plug { for_privacy, .. } => {
                if for_privacy {
                    "privacy-plug"
                } else {
                    "plug"
                }
            }
            JobAction::Unplug { .. } => "unplug",
        }
    }
}

#[derive(Default)]
struct JobState {
    worker: Option<std::thread::JoinHandle<()>>,
    busy: bool,
    /// Monitors this helper plugged and has not yet unplugged. Unplug releases
    /// only these, so a monitor the user plugged for other work survives.
    plugged_by_helper: usize,
    plugged_for_privacy: usize,
    /// An unplug that arrived while a plug was running; the worker honours it
    /// on completion so a cancelled session never leaves a monitor behind.
    unplug_queued: bool,
    last_action: String,
    last_error: String,
}

impl JobState {
    fn owned(&self, for_privacy: bool) -> usize {
        if for_privacy {
            self.plugged_for_privacy
        } else {
            self.plugged_by_helper
        }
    }

    fn owned_mut(&mut self, for_privacy: bool) -> &mut usize {
        if for_privacy {
            &mut self.plugged_for_privacy
        } else {
            &mut self.plugged_by_helper
        }
    }
}

/// `VirtualDisplayJobState`: serial jobs behind one busy flag. Status stays
/// responsive because the state lock is never held across a driver call.
pub struct VirtualDisplayJob<O: VirtualDisplayOperations> {
    operations: Arc<O>,
    state: Arc<Mutex<JobState>>,
    privacy_plug: Arc<Mutex<O::Plug>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these locks.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<O: VirtualDisplayOperations> VirtualDisplayJob<O> {
    pub fn new(operations: O) -> Self {
        Self {
            operations: Arc::new(operations),
            state: Arc::new(Mutex::new(JobState::default())),
            privacy_plug: Arc::new(Mutex::new(O::Plug::default())),
        }
    }

    /// `HandleVirtualDisplayCommand`: `None` when the command is not ours.
    pub fn handle_command(&self, command: &str, trusted: bool) -> Option<String> {
        if command == VIRTUAL_DISPLAY_STATUS_COMMAND {
            let status = self.operations.status();
            let state = lock(&self.state);
            return Some(virtual_display_status_json(
                &status,
                state.busy,
                &state.last_action,
                &state.last_error,
            ));
        }
        let privacy_unplug = command == PRIVACY_DISPLAY_UNPLUG_COMMAND;
        let unplug = privacy_unplug || command == VIRTUAL_DISPLAY_UNPLUG_COMMAND;
        let plug_request = !unplug && command.starts_with(VIRTUAL_DISPLAY_PLUG_PREFIX);
        // Plug/unplug install a driver and change the desktop's topology as
        // SYSTEM; only a CaCrRemote executable in this helper's folder may ask.
        if (unplug || plug_request) && !trusted {
            return Some(helper_error_json("virtual_display_client_not_allowed", 5));
        }
        if unplug {
            let action = JobAction::Unplug {
                for_privacy: privacy_unplug,
            };
            let plug_action = if privacy_unplug {
                "privacy-plug"
            } else {
                "plug"
            };
            {
                let mut state = lock(&self.state);
                if state.busy && state.last_action == plug_action {
                    state.unplug_queued = true;
                    return Some("{\"ok\":true,\"pending\":true,\"queued\":true}".to_string());
                }
            }
            return Some(self.start_job(action));
        }
        if plug_request {
            if command == PRIVACY_DISPLAY_PLUG_COMMAND {
                return Some(self.start_job(JobAction::Plug {
                    width: 0,
                    height: 0,
                    for_privacy: true,
                }));
            }
            if let Some((width, height)) = parse_virtual_display_plug_command(command, true) {
                return Some(self.start_job(JobAction::Plug {
                    width,
                    height,
                    for_privacy: true,
                }));
            }
            if let Some((width, height)) = parse_virtual_display_plug_command(command, false) {
                return Some(self.start_job(JobAction::Plug {
                    width,
                    height,
                    for_privacy: false,
                }));
            }
            return Some(helper_error_json("invalid_virtual_display_mode", 0));
        }
        None
    }

    fn start_job(&self, action: JobAction) -> String {
        let mut state = lock(&self.state);
        if state.busy {
            return helper_error_json("virtual_display_busy", 0);
        }
        // A finished worker no longer touches the lock; joining under it is
        // safe and keeps the next job's ownership count final.
        if let Some(worker) = state.worker.take() {
            let _ = worker.join();
        }
        state.busy = true;
        state.unplug_queued = false;
        state.last_action = action.name().to_string();
        state.last_error.clear();
        let for_privacy = action.for_privacy();
        let operations = Arc::clone(&self.operations);
        let job_state = Arc::clone(&self.state);
        let plug = Arc::clone(&self.privacy_plug);
        let spawned = std::thread::Builder::new()
            .name("virtual-display".to_string())
            .spawn(move || {
                let mut error = String::new();
                let mut ok = match action {
                    JobAction::Plug {
                        width,
                        height,
                        for_privacy,
                    } => match operations.provision(width, height, for_privacy, &mut lock(&plug)) {
                        Ok(plugged) => {
                            *lock(&job_state).owned_mut(for_privacy) += plugged;
                            true
                        }
                        Err(failure) => {
                            error = failure;
                            false
                        }
                    },
                    JobAction::Unplug { for_privacy } => {
                        let count = lock(&job_state).owned(for_privacy);
                        match operations.release(count, for_privacy, &mut lock(&plug)) {
                            Ok(()) => {
                                *lock(&job_state).owned_mut(for_privacy) = 0;
                                true
                            }
                            Err(failure) => {
                                error = failure;
                                false
                            }
                        }
                    }
                };
                let mut state = lock(&job_state);
                let owned = state.owned(for_privacy);
                if state.unplug_queued && owned > 0 {
                    // Consume cancellation and publish completion under the
                    // same lock; a later unplug starts its own job and sees
                    // the final count.
                    drop(state);
                    let released = operations.release(owned, for_privacy, &mut lock(&plug));
                    state = lock(&job_state);
                    match released {
                        Ok(()) => *state.owned_mut(for_privacy) = 0,
                        Err(failure) => {
                            ok = false;
                            error = failure;
                        }
                    }
                }
                state.unplug_queued = false;
                state.busy = false;
                state.last_error = if ok {
                    String::new()
                } else if error.is_empty() {
                    "unknown".to_string()
                } else {
                    error
                };
            });
        match spawned {
            Ok(worker) => {
                state.worker = Some(worker);
                "{\"ok\":true,\"pending\":true}".to_string()
            }
            // The original throws when thread creation fails; keep the job
            // usable instead of leaving `busy` stuck.
            Err(_) => {
                state.busy = false;
                state.last_error = "unknown".to_string();
                helper_error_json("virtual_display_failed", 0)
            }
        }
    }
}

impl<O: VirtualDisplayOperations> Drop for VirtualDisplayJob<O> {
    fn drop(&mut self) {
        let worker = lock(&self.state).worker.take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, HANDLE, MAX_PATH, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{FlushFileBuffers, SYNCHRONIZE};
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenEventW, OpenMutexW, OpenProcess,
        QueryFullProcessImageNameW, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage,
        EVENT_SYSTEM_DESKTOPSWITCH, MSG, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT,
        WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_USER,
    };

    use crate::windows_virtual_display::{
        provision, provision_privacy, query_status, release, release_privacy, PrivacyPlug,
        VirtualDisplayMode,
    };

    use super::super::helper::{
        helper_error_json, helper_status_json, input_desktop_info, is_virtual_display_mutation,
        query_session_lock_state, query_session_ui_processes, session_helper_pipe, HelperStatus,
        SESSION_HELPER_STATUS_COMMAND,
    };
    use super::super::pipe::{self, PipeListener};
    use super::super::{configure_windows_shutdown_order, WindowsShutdownRole};
    use super::{
        apply_helper_observation, HelperArguments, HelperObservation, VirtualDisplayJob,
        VirtualDisplayOperations, SESSION_HELPER_STATE_POLL_MS, SESSION_HELPER_USAGE,
    };

    /// `IsTrustedVirtualDisplayClient`: this folder's CaCrRemote.exe only.
    fn trusted_virtual_display_client(pipe_handle: HANDLE) -> bool {
        let mut client_pid = 0u32;
        // SAFETY: the pipe is connected; identity comes from the kernel.
        if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_pid) } == 0 {
            return false;
        }
        // SAFETY: the returned process handle is closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
        if process.is_null() {
            return false;
        }
        let mut image = vec![0u16; MAX_PATH as usize];
        let mut length = image.len() as u32;
        // SAFETY: the buffer is writable for `length` units.
        let queried =
            unsafe { QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut length) } != 0
                && length > 0;
        // SAFETY: the process handle was opened by this call.
        unsafe { CloseHandle(process) };
        if !queried {
            return false;
        }
        let client = PathBuf::from(OsString::from_wide(&image[..length as usize]));

        let mut own = vec![0u16; MAX_PATH as usize];
        // SAFETY: a null module asks for this executable's path.
        let own_length =
            unsafe { GetModuleFileNameW(std::ptr::null_mut(), own.as_mut_ptr(), MAX_PATH) };
        if own_length == 0 || own_length >= MAX_PATH {
            return false;
        }
        let own = PathBuf::from(OsString::from_wide(&own[..own_length as usize]));

        let allowed = client.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .eq_ignore_ascii_case("CaCrRemote.exe")
        });
        if !allowed {
            return false;
        }
        fn directory(path: &Path) -> PathBuf {
            let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
            std::fs::canonicalize(&parent).unwrap_or(parent)
        }
        directory(&client)
            .to_string_lossy()
            .eq_ignore_ascii_case(&directory(&own).to_string_lossy())
    }

    static DESKTOP_SWITCH_EVENT: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn desktop_switch_win_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        _window: *mut core::ffi::c_void,
        _id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if event != EVENT_SYSTEM_DESKTOPSWITCH {
            return;
        }
        let handle = DESKTOP_SWITCH_EVENT.load(Ordering::Relaxed) as HANDLE;
        if !handle.is_null() {
            // SAFETY: the wait loop stores a live event before hooking.
            unsafe { windows_sys::Win32::System::Threading::SetEvent(handle) };
        }
    }

    fn ensure_message_queue() {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: a null window asks for this thread's queue.
        unsafe {
            PeekMessageW(
                &mut message,
                std::ptr::null_mut(),
                WM_USER,
                WM_USER,
                PM_NOREMOVE,
            )
        };
    }

    fn pump_messages() {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: a null window drains this thread's queue.
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// `WaitForSessionHelperStateChange`: `true` keeps the loop running.
    fn wait_for_state_change(stop_event: HANDLE, desktop_switch_event: HANDLE) -> bool {
        let mut handles: [HANDLE; 2] = [std::ptr::null_mut(); 2];
        let mut count = 0u32;
        if !stop_event.is_null() {
            handles[count as usize] = stop_event;
            count += 1;
        }
        let switch_index = (!desktop_switch_event.is_null()).then_some(count);
        if !desktop_switch_event.is_null() {
            handles[count as usize] = desktop_switch_event;
            count += 1;
        }
        // SAFETY: every listed handle is live for the call.
        let result = unsafe {
            MsgWaitForMultipleObjects(
                count,
                if count == 0 {
                    std::ptr::null()
                } else {
                    handles.as_ptr()
                },
                0,
                SESSION_HELPER_STATE_POLL_MS,
                QS_ALLINPUT,
            )
        };
        if result == WAIT_OBJECT_0 + count {
            pump_messages();
            return true;
        }
        if !stop_event.is_null() && result == WAIT_OBJECT_0 {
            return false;
        }
        if result == WAIT_FAILED {
            return false;
        }
        if switch_index.is_some_and(|index| result == WAIT_OBJECT_0 + index) {
            return true;
        }
        result == WAIT_TIMEOUT
    }

    fn update_helper_state(state: &Mutex<HelperStatus>) {
        let sample_started_tick = unsafe { GetTickCount64() };
        let session_id = super::lock(state).session_id;
        let processes = query_session_ui_processes(session_id);
        // Process enumeration can straddle an unlock; observe the input
        // desktop afterwards.
        let desktop = input_desktop_info();
        let reported_lock = query_session_lock_state(session_id);
        let mut status = super::lock(state);
        apply_helper_observation(
            &mut status,
            HelperObservation {
                sample_started_tick,
                processes,
                reported_lock,
                desktop_available: desktop.available,
                desktop_error_code: desktop.error_code,
                desktop_name: desktop.name,
            },
        );
    }

    fn handle_helper_command(
        command: &str,
        state: &Mutex<HelperStatus>,
        job: &VirtualDisplayJob<WindowsVirtualDisplay>,
        trusted: bool,
    ) -> String {
        if command == SESSION_HELPER_STATUS_COMMAND {
            let status = super::lock(state);
            return helper_status_json(&status);
        }
        if command == "ping" {
            return "{\"ok\":true,\"reply\":\"pong\"}".to_string();
        }
        if let Some(response) = job.handle_command(command, trusted) {
            return response;
        }
        helper_error_json("unknown_command", 0)
    }

    fn helper_ipc_server_loop(
        stop_event: HANDLE,
        session_id: u32,
        state: Arc<Mutex<HelperStatus>>,
        job: Arc<VirtualDisplayJob<WindowsVirtualDisplay>>,
    ) {
        let Some(listener) =
            PipeListener::new(&session_helper_pipe(session_id), stop_event, 1, 4096, 4096)
        else {
            return;
        };
        while let Some(client) = listener.accept() {
            let mut buffer = vec![0u8; 1023];
            let deadline = unsafe { GetTickCount64() } + 1000;
            let read = pipe::transfer(
                client.pipe,
                client.event,
                false,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                deadline,
            );
            if let Ok(done) = read {
                if done.complete && done.transferred > 0 {
                    let command = String::from_utf8_lossy(&buffer[..done.transferred as usize]);
                    let trusted = is_virtual_display_mutation(&command)
                        && trusted_virtual_display_client(client.pipe);
                    let response = handle_helper_command(&command, &state, &job, trusted);
                    let write_deadline = unsafe { GetTickCount64() } + 1000;
                    let _ = pipe::transfer(
                        client.pipe,
                        client.event,
                        true,
                        response.as_ptr() as *mut u8,
                        response.len() as u32,
                        write_deadline,
                    );
                    // SAFETY: the pipe is connected.
                    unsafe { FlushFileBuffers(client.pipe) };
                }
            }
        }
    }

    /// `ServiceLifetimeWatcher`: terminate the helper as soon as the service's
    /// global mutex goes away, including abandoned ownership after a crash.
    #[derive(Default)]
    struct ServiceLifetimeWatcher {
        lifetime: HANDLE,
        cancel: HANDLE,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl ServiceLifetimeWatcher {
        fn start(&mut self, name: &str) -> bool {
            if !self.lifetime.is_null() || name.is_empty() {
                return false;
            }
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: the name is NUL-terminated.
            self.lifetime = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr()) };
            if self.lifetime.is_null() {
                return false;
            }
            // SAFETY: one manual-reset cancel event with default security.
            self.cancel = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    1,
                    0,
                    std::ptr::null(),
                )
            };
            if self.cancel.is_null() {
                return false;
            }
            let lifetime = SendHandle(self.lifetime);
            let cancel = SendHandle(self.cancel);
            self.thread = std::thread::Builder::new()
                .name("service-lifetime".to_string())
                .spawn(move || {
                    let handles = [lifetime.raw(), cancel.raw()];
                    // SAFETY: both handles stay open for the process lifetime.
                    let result = unsafe {
                        windows_sys::Win32::System::Threading::WaitForMultipleObjects(
                            2,
                            handles.as_ptr(),
                            0,
                            u32::MAX,
                        )
                    };
                    if result != WAIT_OBJECT_0 + 1 {
                        // SAFETY: terminating this process needs no handle.
                        unsafe { TerminateProcess(GetCurrentProcess(), ERROR_BROKEN_PIPE) };
                    }
                })
                .ok();
            self.thread.is_some()
        }
    }

    impl Drop for ServiceLifetimeWatcher {
        fn drop(&mut self) {
            if !self.cancel.is_null() {
                // SAFETY: the event is owned by this watcher.
                unsafe { windows_sys::Win32::System::Threading::SetEvent(self.cancel) };
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            // SAFETY: both handles are owned by this watcher.
            unsafe {
                if !self.cancel.is_null() {
                    CloseHandle(self.cancel);
                }
                if !self.lifetime.is_null() {
                    CloseHandle(self.lifetime);
                }
            }
        }
    }

    struct WindowsVirtualDisplay;

    impl VirtualDisplayOperations for WindowsVirtualDisplay {
        type Plug = PrivacyPlug;

        fn status(&self) -> super::VirtualDisplayStatus {
            query_status()
        }

        fn provision(
            &self,
            width: i32,
            height: i32,
            for_privacy: bool,
            plug: &mut Self::Plug,
        ) -> Result<usize, String> {
            let mode = VirtualDisplayMode { width, height };
            if for_privacy {
                provision_privacy(mode, plug)
            } else {
                provision(mode)
            }
        }

        fn release(
            &self,
            count: usize,
            for_privacy: bool,
            plug: &mut Self::Plug,
        ) -> Result<(), String> {
            if count == 0 {
                return Ok(());
            }
            if for_privacy {
                // The guard records one connector; more means the driver's
                // arrival order no longer matches what was recorded.
                if count != 1 {
                    return Err("usbmmidd_privacy_target_order_changed".to_string());
                }
                release_privacy(plug)
            } else {
                for _ in 0..count {
                    release()?;
                }
                Ok(())
            }
        }
    }

    /// HANDLE is a process-wide value, not borrowed memory; the IPC thread may
    /// use the same stop event the main thread waits on.
    struct SendHandle(HANDLE);

    // SAFETY: Win32 handles are usable from any thread of the process.
    unsafe impl Send for SendHandle {}

    impl SendHandle {
        /// A method so a `move` closure captures the Send wrapper, not the
        /// raw pointer inside it.
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    pub fn run(arguments: &[String]) -> i32 {
        let _ = configure_windows_shutdown_order(WindowsShutdownRole::Helper);
        // SAFETY: no preconditions; older systems keep their default.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

        let parsed = HelperArguments::parse(arguments);
        if !parsed.run_helper && !parsed.run_secure_input_helper {
            print!("{SESSION_HELPER_USAGE}");
            return 0;
        }

        let mut lifetime = ServiceLifetimeWatcher::default();
        if !parsed.service_lifetime.is_empty() && !lifetime.start(&parsed.service_lifetime) {
            return 1;
        }

        let mut current_session_id = u32::MAX;
        // SAFETY: plain out-parameter query.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut current_session_id) };

        let stop_event = if parsed.stop_event.is_empty() {
            std::ptr::null_mut()
        } else {
            let wide: Vec<u16> = parsed
                .stop_event
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: the name is NUL-terminated.
            let handle = unsafe { OpenEventW(SYNCHRONIZE, 0, wide.as_ptr()) };
            if handle.is_null() {
                return 1;
            }
            handle
        };

        if parsed.run_secure_input_helper {
            // shortcut: the secure input helper, which also serves secure
            // desktop frames, lands with the capture unit; until then this
            // mode starts nothing and exits with 2.
            if !stop_event.is_null() {
                // SAFETY: the event was opened above.
                unsafe { CloseHandle(stop_event) };
            }
            return 2;
        }

        let status = HelperStatus {
            session_id: current_session_id,
            process_id: unsafe { GetCurrentProcessId() },
            started_at_tick: unsafe { GetTickCount64() },
            ..Default::default()
        };
        // The session id is only a hint for the log; the pipe names carry it.
        let _ = parsed.expected_session_id;
        let state = Arc::new(Mutex::new(status));
        update_helper_state(&state);

        ensure_message_queue();
        // SAFETY: an auto-reset event, as in the original watcher.
        let desktop_switch_event = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
            )
        };
        let mut hook: HWINEVENTHOOK = std::ptr::null_mut();
        if !desktop_switch_event.is_null() {
            DESKTOP_SWITCH_EVENT.store(desktop_switch_event as isize, Ordering::Relaxed);
            // SAFETY: the callback and event live for the process lifetime.
            hook = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_DESKTOPSWITCH,
                    EVENT_SYSTEM_DESKTOPSWITCH,
                    std::ptr::null_mut(),
                    Some(desktop_switch_win_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
        }

        let job = Arc::new(VirtualDisplayJob::new(WindowsVirtualDisplay));
        let ipc_state = Arc::clone(&state);
        let ipc_job = Arc::clone(&job);
        let ipc_stop = SendHandle(stop_event);
        let ipc_thread = std::thread::Builder::new()
            .name("helper-ipc".to_string())
            .spawn(move || {
                helper_ipc_server_loop(ipc_stop.raw(), current_session_id, ipc_state, ipc_job)
            })
            .ok();

        while wait_for_state_change(stop_event, desktop_switch_event) {
            update_helper_state(&state);
        }

        if let Some(thread) = ipc_thread {
            let _ = thread.join();
        }
        if !hook.is_null() {
            // SAFETY: the hook was installed above.
            unsafe { UnhookWinEvent(hook) };
        }
        DESKTOP_SWITCH_EVENT.store(0, Ordering::Relaxed);
        // SAFETY: both handles are owned by this function.
        unsafe {
            if !desktop_switch_event.is_null() {
                CloseHandle(desktop_switch_event);
            }
            if !stop_event.is_null() {
                CloseHandle(stop_event);
            }
        }
        0
    }
}

#[cfg(target_os = "windows")]
pub use windows_imp::run;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    #[test]
    fn arguments_keep_the_original_parsing_rules() {
        let arguments: Vec<String> = [
            "helper.exe",
            "--session-helper",
            "--session-id",
            "12abc",
            "--stop-event",
            "Global\\Stop",
            "--service-lifetime",
            "Global\\Life",
        ]
        .iter()
        .map(|value| value.to_string())
        .collect();
        let parsed = HelperArguments::parse(&arguments);
        assert!(parsed.run_helper);
        assert!(!parsed.run_secure_input_helper);
        assert_eq!(parsed.expected_session_id, 12);
        assert_eq!(parsed.stop_event, "Global\\Stop");
        assert_eq!(parsed.service_lifetime, "Global\\Life");

        let parsed = HelperArguments::parse(&[
            "helper.exe".to_string(),
            "--secure-input-helper".to_string(),
        ]);
        assert!(!parsed.run_helper);
        assert!(parsed.run_secure_input_helper);
        assert_eq!(parsed.expected_session_id, u32::MAX);

        // stoul wraps a negative prefix; a valueless flag is ignored.
        let parsed = HelperArguments::parse(&[
            "helper.exe".to_string(),
            "--session-id".to_string(),
            "-2".to_string(),
            "--session-id".to_string(),
        ]);
        assert_eq!(parsed.expected_session_id, 4_294_967_294);

        let parsed = HelperArguments::parse(&[
            "helper.exe".to_string(),
            "--session-id".to_string(),
            "abc".to_string(),
        ]);
        assert_eq!(parsed.expected_session_id, u32::MAX);
        assert_eq!(
            HelperArguments::parse(&["helper.exe".to_string()]),
            HelperArguments {
                expected_session_id: u32::MAX,
                ..Default::default()
            }
        );
    }

    #[test]
    fn observation_updates_the_status_fields() {
        let mut status = HelperStatus {
            session_id: 3,
            process_id: 77,
            started_at_tick: 5,
            ..Default::default()
        };
        apply_helper_observation(
            &mut status,
            HelperObservation {
                sample_started_tick: 1000,
                processes: SessionUiProcesses {
                    logon: true,
                    ..Default::default()
                },
                reported_lock: None,
                desktop_available: false,
                desktop_error_code: 5,
                desktop_name: String::new(),
            },
        );
        assert!(status.session_locked);
        assert!(status.logon_ui_visible);
        assert!(status.secure_desktop_active);
        assert!(!status.lock_app_visible);
        assert_eq!(status.input_desktop_error_code, 5);
        assert_eq!(status.sample_started_tick, 1000);

        apply_helper_observation(
            &mut status,
            HelperObservation {
                sample_started_tick: 2000,
                processes: SessionUiProcesses {
                    lock_app: true,
                    ..Default::default()
                },
                reported_lock: Some(false),
                desktop_available: true,
                desktop_error_code: 0,
                desktop_name: "Default".to_string(),
            },
        );
        assert!(!status.session_locked);
        assert!(!status.secure_desktop_active);
        assert!(!status.lock_app_visible);
        assert_eq!(status.input_desktop, "Default");

        apply_helper_observation(
            &mut status,
            HelperObservation {
                sample_started_tick: 3000,
                processes: SessionUiProcesses {
                    lock_app: true,
                    ..Default::default()
                },
                reported_lock: Some(true),
                desktop_available: true,
                desktop_error_code: 0,
                desktop_name: "Default".to_string(),
            },
        );
        assert!(status.session_locked);
        assert!(status.lock_app_visible);
        assert_eq!(status.sample_started_tick, 3000);
    }

    type Gate = Arc<(Mutex<bool>, Condvar)>;

    #[derive(Default)]
    struct FakeOperations {
        gate: Mutex<Option<Gate>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeOperations {
        fn record(&self, call: String) {
            lock(&self.calls).push(call);
        }

        fn calls(&self) -> Vec<String> {
            lock(&self.calls).clone()
        }
    }

    impl VirtualDisplayOperations for FakeOperations {
        type Plug = ();

        fn status(&self) -> VirtualDisplayStatus {
            VirtualDisplayStatus {
                package_available: true,
                package_directory: "pkg".to_string(),
                driver_installed: true,
                plugged_monitors: 0,
            }
        }

        fn provision(
            &self,
            width: i32,
            height: i32,
            for_privacy: bool,
            _plug: &mut (),
        ) -> Result<usize, String> {
            self.record(format!("provision:{width}x{height}:{for_privacy}"));
            let gate = lock(&self.gate).clone();
            if let Some(gate) = gate {
                let (mutex, ready) = &*gate;
                let mut open = lock(mutex);
                while !*open {
                    open = ready.wait(open).unwrap();
                }
            }
            Ok(1)
        }

        fn release(&self, count: usize, for_privacy: bool, _plug: &mut ()) -> Result<(), String> {
            self.record(format!("release:{count}:{for_privacy}"));
            Ok(())
        }
    }

    fn wait_idle<O: VirtualDisplayOperations>(job: &VirtualDisplayJob<O>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&job.state).busy {
            assert!(Instant::now() < deadline, "job did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn job_runs_plug_and_reports_status() {
        let job = Arc::new(VirtualDisplayJob::new(FakeOperations::default()));
        assert_eq!(
            job.handle_command("virtual-display-plug:1920x1080", true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        wait_idle(&job);
        assert_eq!(job.operations.calls(), ["provision:1920x1080:false"]);
        assert_eq!(
            job.handle_command(VIRTUAL_DISPLAY_STATUS_COMMAND, false),
            Some(
                "{\"busy\":false,\"driver_installed\":true,\"last_action\":\"plug\",\
                 \"last_error\":\"\",\"ok\":true,\"package_available\":true,\
                 \"package_directory\":\"pkg\",\"plugged_monitors\":0}"
                    .to_string()
            )
        );
        assert_eq!(
            job.handle_command(VIRTUAL_DISPLAY_UNPLUG_COMMAND, true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        wait_idle(&job);
        assert_eq!(
            job.operations.calls(),
            ["provision:1920x1080:false", "release:1:false"]
        );
        assert!(job
            .handle_command(VIRTUAL_DISPLAY_STATUS_COMMAND, false)
            .unwrap()
            .contains("\"last_action\":\"unplug\""));
    }

    #[test]
    fn unplug_waits_for_a_running_plug() {
        let gate: Gate = Arc::new((Mutex::new(false), Condvar::new()));
        let operations = FakeOperations::default();
        *lock(&operations.gate) = Some(Arc::clone(&gate));
        let job = Arc::new(VirtualDisplayJob::new(operations));
        assert_eq!(
            job.handle_command("virtual-display-plug:800x600", true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        // The worker is blocked inside provision: refuse a second job and
        // queue the unplug instead of losing it.
        assert_eq!(
            job.handle_command("virtual-display-plug:800x600", true),
            Some("{\"error\":\"virtual_display_busy\",\"ok\":false}".to_string())
        );
        assert_eq!(
            job.handle_command(VIRTUAL_DISPLAY_UNPLUG_COMMAND, true),
            Some("{\"ok\":true,\"pending\":true,\"queued\":true}".to_string())
        );
        let (mutex, ready) = &*gate;
        *lock(mutex) = true;
        ready.notify_all();
        wait_idle(&job);
        assert_eq!(
            job.operations.calls(),
            ["provision:800x600:false", "release:1:false"]
        );
        assert!(!lock(&job.state).busy);
        assert_eq!(lock(&job.state).plugged_by_helper, 0);
    }

    #[test]
    fn privacy_plug_uses_the_privacy_operations() {
        let job = Arc::new(VirtualDisplayJob::new(FakeOperations::default()));
        assert_eq!(
            job.handle_command("virtual-display-plug:privacy:1024x768", true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        wait_idle(&job);
        assert_eq!(job.operations.calls(), ["provision:1024x768:true"]);
        assert_eq!(
            job.handle_command(PRIVACY_DISPLAY_UNPLUG_COMMAND, true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        wait_idle(&job);
        assert_eq!(
            job.operations.calls(),
            ["provision:1024x768:true", "release:1:true"]
        );
        // The bare privacy plug carries no size.
        assert_eq!(
            job.handle_command(PRIVACY_DISPLAY_PLUG_COMMAND, true),
            Some("{\"ok\":true,\"pending\":true}".to_string())
        );
        wait_idle(&job);
        assert_eq!(
            job.operations.calls(),
            [
                "provision:1024x768:true",
                "release:1:true",
                "provision:0x0:true"
            ]
        );
    }

    #[test]
    fn job_rejects_untrusted_mutations_and_unknown_commands() {
        let job = Arc::new(VirtualDisplayJob::new(FakeOperations::default()));
        assert_eq!(
            job.handle_command("virtual-display-plug:800x600", false),
            Some(
                "{\"code\":5,\"error\":\"virtual_display_client_not_allowed\",\"ok\":false}"
                    .to_string()
            )
        );
        assert_eq!(
            job.handle_command(VIRTUAL_DISPLAY_UNPLUG_COMMAND, false),
            Some(
                "{\"code\":5,\"error\":\"virtual_display_client_not_allowed\",\"ok\":false}"
                    .to_string()
            )
        );
        assert_eq!(job.handle_command("status", false), None);
        assert_eq!(
            job.handle_command("virtual-display-plug:bogus", true),
            Some("{\"error\":\"invalid_virtual_display_mode\",\"ok\":false}".to_string())
        );
        assert!(job.operations.calls().is_empty());
    }
}
