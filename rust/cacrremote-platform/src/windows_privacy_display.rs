//! Windows display-off privacy, from `platform/windows/privacy/privacy_display_off.*`.
//!
//! The GUI starts this binary as a guard with three inherited handles: the
//! owner process, a stop event and a ready event. The guard removes every
//! physical output from the desktop, keeps the usbmmidd target as the only
//! source, and restores the saved layout afterwards — including on owner exit.
//! Display-off privacy therefore shows a black remote desktop while the local
//! screens have no active source.

use std::ffi::{c_void, OsStr, OsString};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_PIXELFORMAT_32BPP, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE,
    QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_USE_DATABASE_CURRENT, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, DUPLICATE_HANDLE_OPTIONS, ERROR_ALREADY_EXISTS,
    ERROR_BAD_CONFIGURATION, ERROR_BUSY, ERROR_CANCELLED, ERROR_DEVICE_NOT_AVAILABLE,
    ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_INVALID_STATE, ERROR_NOT_FOUND,
    ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, ResetEvent, SetEvent,
    UpdateProcThreadAttribute, WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW,
};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITORINFOEXW,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, IsZoomed, SetWindowPos, GWL_STYLE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME,
};

use crate::windows_virtual_display::{
    choose_usbmmidd_display_mode, is_usbmmidd_target, query_attached_physical_mode,
    read_display_config, resolve_virtual_mode, PrivacyProvisioner, VirtualDisplayMode,
};

/// The guard argument; the GUI re-executes itself with it and the three
/// inherited handles.
pub const GUARD_ARGUMENT: &str = "--windows-privacy-display-guard";

const ISOLATION_EVENT: PCWSTR = w!("Local\\CaCrRemote.PrivacyIsolatedOutput");
const OWNER_MUTEX: PCWSTR = w!("Local\\CaCrRemote.PrivacyDisplayOff");
const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
const STILL_ACTIVE: u32 = 259;
const PATH_ACTIVE: u32 = 1;
const MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

/// Runs the guard only when the first argument asks for it.
pub fn run(arguments: &[OsString]) -> Option<i32> {
    (arguments.get(1).and_then(|argument| argument.to_str()) == Some(GUARD_ARGUMENT))
        .then(|| run_guard(arguments))
}

fn parse_handle(argument: &OsStr) -> Option<HANDLE> {
    let value = argument.to_str()?.parse::<usize>().ok()?;
    (value != 0).then_some(HANDLE(value as *mut c_void))
}

fn signaled(handles: &[HANDLE]) -> bool {
    // SAFETY: the handles are live for the call.
    unsafe { WaitForMultipleObjects(handles, false, 0) != WAIT_TIMEOUT }
}

/// `WindowsPrivacyDisplayOff`: the GUI's handle on the guard process.
pub struct DisplayOffGuard {
    process: HANDLE,
    stop: HANDLE,
    ready: HANDLE,
}

impl Default for DisplayOffGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayOffGuard {
    pub fn new() -> Self {
        Self {
            process: HANDLE::default(),
            stop: HANDLE::default(),
            ready: HANDLE::default(),
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: true.into(),
        };
        // SAFETY: the attributes are initialized and the names are null.
        let stop = match unsafe { CreateEventW(Some(&security), true, false, PCWSTR::null()) } {
            Ok(handle) => handle,
            Err(_) => return Err("Cannot create display recovery channel".into()),
        };
        // SAFETY: same as above.
        let ready = match unsafe { CreateEventW(Some(&security), true, false, PCWSTR::null()) } {
            Ok(handle) => handle,
            Err(_) => {
                let _ = unsafe { CloseHandle(stop) };
                return Err("Cannot create display recovery channel".into());
            }
        };
        let mut parent = HANDLE::default();
        // SAFETY: both handles belong to this process and `parent` is writable.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut parent,
                SYNCHRONIZE_ACCESS,
                true,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        };
        if duplicated.is_err() {
            let _ = unsafe { CloseHandle(stop) };
            let _ = unsafe { CloseHandle(ready) };
            return Err("Cannot create display recovery channel".into());
        }
        let Ok(executable) = std::env::current_exe() else {
            let _ = unsafe { CloseHandle(stop) };
            let _ = unsafe { CloseHandle(ready) };
            let _ = unsafe { CloseHandle(parent) };
            return Err("Cannot locate the display guard".into());
        };
        let executable_text = executable.to_string_lossy().into_owned();
        let mut command: Vec<u16> = format!(
            "\"{executable_text}\" {} {} {} {}",
            GUARD_ARGUMENT, parent.0 as usize, stop.0 as usize, ready.0 as usize
        )
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
        let inherited = [parent, stop, ready];
        let mut bytes = 0usize;
        // SAFETY: the first call only measures the attribute list.
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut bytes) };
        let mut storage = vec![0u8; bytes];
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        // SAFETY: the buffer is sized by the previous call.
        if unsafe {
            InitializeProcThreadAttributeList(Some(startup.lpAttributeList), 1, None, &mut bytes)
        }
        .is_err()
        {
            let _ = unsafe { CloseHandle(stop) };
            let _ = unsafe { CloseHandle(ready) };
            let _ = unsafe { CloseHandle(parent) };
            return Err("Cannot prepare display recovery channel".into());
        }
        // SAFETY: the list and handles stay alive for the call.
        let listed = unsafe {
            UpdateProcThreadAttribute(
                startup.lpAttributeList,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherited.as_ptr().cast()),
                size_of::<[HANDLE; 3]>(),
                None,
                None,
            )
        };
        if listed.is_err() {
            unsafe { DeleteProcThreadAttributeList(startup.lpAttributeList) };
            let _ = unsafe { CloseHandle(stop) };
            let _ = unsafe { CloseHandle(ready) };
            let _ = unsafe { CloseHandle(parent) };
            return Err("Cannot prepare display recovery channel".into());
        }
        let application = executable
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: the strings and attribute list stay valid for the call; the
        // child inherits exactly the three handles named above.
        let created = unsafe {
            CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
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
            let _ = unsafe { CloseHandle(stop) };
            let _ = unsafe { CloseHandle(ready) };
            let _ = unsafe { CloseHandle(parent) };
            return Err("Cannot start Windows display recovery guard".into());
        }
        // SAFETY: the thread handle is owned here.
        let _ = unsafe { CloseHandle(child.hThread) };
        self.process = child.hProcess;
        self.stop = stop;
        self.ready = ready;
        Ok(())
    }

    pub fn poll(&self) -> GuardHealth {
        if self.process.is_invalid() {
            return GuardHealth {
                failure: "Windows display isolation is not running".into(),
                ready: false,
            };
        }
        let mut code = 0u32;
        // SAFETY: `process` is a live process handle.
        if unsafe { GetExitCodeProcess(self.process, &mut code) }.is_err() || code != STILL_ACTIVE {
            return GuardHealth {
                failure: format!(
                    "Cannot maintain virtual display isolation (Windows error {code})"
                ),
                ready: false,
            };
        }
        // SAFETY: the event handle is live.
        if unsafe { WaitForSingleObject(self.stop, 0) } == WAIT_OBJECT_0 {
            return GuardHealth {
                failure: "Windows display isolation interrupted".into(),
                ready: false,
            };
        }
        GuardHealth {
            failure: String::new(),
            // SAFETY: the event handle is live.
            ready: unsafe { WaitForSingleObject(self.ready, 0) } == WAIT_OBJECT_0,
        }
    }

    pub fn active(&self) -> bool {
        !self.process.is_invalid()
    }

    pub fn stop(&mut self) {
        if self.process.is_invalid() {
            return;
        }
        // SAFETY: the handle is live while `process` is set.
        let _ = unsafe { SetEvent(self.stop) };
        // SAFETY: a short wait only detects prompt recovery.
        if unsafe { WaitForSingleObject(self.process, 100) } != WAIT_OBJECT_0 {
            return;
        }
        // SAFETY: the guard exited; close every owned handle once.
        unsafe {
            let _ = CloseHandle(self.process);
            let _ = CloseHandle(self.stop);
            let _ = CloseHandle(self.ready);
        }
        self.process = HANDLE::default();
        self.stop = HANDLE::default();
        self.ready = HANDLE::default();
    }
}

impl Drop for DisplayOffGuard {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: null handles are skipped; the rest are owned by the guard.
        unsafe {
            if !self.process.is_invalid() {
                let _ = CloseHandle(self.process);
            }
            if !self.stop.is_invalid() {
                let _ = CloseHandle(self.stop);
            }
            if !self.ready.is_invalid() {
                let _ = CloseHandle(self.ready);
            }
        }
        self.process = HANDLE::default();
        self.stop = HANDLE::default();
        self.ready = HANDLE::default();
    }
}

/// What the privacy worker reports for the guard while display-off is active.
pub struct GuardHealth {
    pub failure: String,
    pub ready: bool,
}

#[derive(Clone)]
struct Layout {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Layout {
    fn read(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Option<Self> {
        let (paths, modes) = read_display_config(flags)?;
        (!paths.is_empty()).then_some(Self { paths, modes })
    }

    fn source_mode(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Option<&DISPLAYCONFIG_MODE_INFO> {
        let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        self.modes
            .get(index)
            .filter(|mode| mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
    }

    fn connected_path_to(
        &self,
        target: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_TARGET_INFO,
    ) -> Option<&DISPLAYCONFIG_PATH_INFO> {
        self.paths
            .iter()
            .find(|path| path.targetInfo.targetAvailable.as_bool() && same_target(path, target))
    }

    fn usbmmidd_path(&self, previous: Option<&Layout>) -> Option<&DISPLAYCONFIG_PATH_INFO> {
        self.paths.iter().find(|path| {
            path.targetInfo.targetAvailable.as_bool()
                && previous.map_or(true, |previous| {
                    previous.connected_path_to(&path.targetInfo).is_none()
                })
                && is_usbmmidd_target(&path.targetInfo)
        })
    }

    fn apply(&self) -> bool {
        // SAFETY: the supplied arrays describe this snapshot.
        (unsafe {
            SetDisplayConfig(
                Some(&self.paths),
                Some(&self.modes),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        }) == 0
    }
}

fn same_target(
    path: &DISPLAYCONFIG_PATH_INFO,
    target: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_TARGET_INFO,
) -> bool {
    path.targetInfo.id == target.id
        && path.targetInfo.adapterId.LowPart == target.adapterId.LowPart
        && path.targetInfo.adapterId.HighPart == target.adapterId.HighPart
}

fn source_mode_info(
    path: &DISPLAYCONFIG_PATH_INFO,
    width: u32,
    height: u32,
) -> DISPLAYCONFIG_MODE_INFO {
    let mut mode = DISPLAYCONFIG_MODE_INFO {
        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: path.sourceInfo.id,
        adapterId: path.sourceInfo.adapterId,
        ..Default::default()
    };
    mode.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
        width,
        height,
        pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
        ..Default::default()
    };
    mode
}

/// CCD can validate and apply a source mode even before a connected output has
/// a GDI device on the desktop; try each possible source for this target.
fn isolate_at_exact_mode(
    layout: &Layout,
    target: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_TARGET_INFO,
    size: VirtualDisplayMode,
    watched: &[HANDLE],
) -> bool {
    for path in &layout.paths {
        if !path.targetInfo.targetAvailable.as_bool() || !same_target(path, target) {
            continue;
        }
        if signaled(watched) {
            return false;
        }
        let mode = source_mode_info(path, size.width as u32, size.height as u32);
        let mut selected = *path;
        selected.flags = PATH_ACTIVE;
        selected.sourceInfo.Anonymous.modeInfoIdx = 0;
        selected.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
        // SAFETY: one path and its source mode, as the API expects.
        if unsafe {
            SetDisplayConfig(
                Some(&[selected]),
                Some(&[mode]),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            )
        } == 0
        {
            return true;
        }
    }
    false
}

/// Announces the isolated desktop once the requested mode is applied, then
/// holds until the GUI stops or disappears.
fn hold_isolated_display(
    target: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_TARGET_INFO,
    expected: VirtualDisplayMode,
    watched: &[HANDLE],
    state: HANDLE,
    ready: HANDLE,
) -> u32 {
    let mut announced = false;
    loop {
        let Some(active) = Layout::read(QDC_ONLY_ACTIVE_PATHS) else {
            return ERROR_INVALID_STATE.0;
        };
        let Some(path) = active.paths.first() else {
            return ERROR_INVALID_STATE.0;
        };
        if active.paths.len() != 1
            || !path.targetInfo.targetAvailable.as_bool()
            || !same_target(path, target)
        {
            return ERROR_INVALID_STATE.0;
        }
        if !announced {
            let Some(applied) = active.source_mode(path) else {
                return ERROR_BAD_CONFIGURATION.0;
            };
            let applied = unsafe { applied.Anonymous.sourceMode };
            if applied.width != expected.width as u32 || applied.height != expected.height as u32 {
                return ERROR_BAD_CONFIGURATION.0;
            }
            // SAFETY: both event handles are owned by the guard.
            if unsafe { SetEvent(state) }.is_err() || unsafe { SetEvent(ready) }.is_err() {
                return unsafe { GetLastError() }.0;
            }
            announced = true;
        }
        // SAFETY: two live handles, bounded wait.
        if unsafe { WaitForMultipleObjects(watched, false, 100) } != WAIT_TIMEOUT {
            break;
        }
    }
    ERROR_SUCCESS.0
}

fn covers(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

fn same_rect(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// Keeps new DPI entry points out of the import table for older Windows, as the
/// original does; display-off itself already requires Windows 10 2004.
struct PhysicalCoordinates {
    previous: DPI_AWARENESS_CONTEXT,
}

impl PhysicalCoordinates {
    fn new() -> Self {
        // SAFETY: both calls only change this thread's awareness.
        let mut previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() {
            previous =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) };
        }
        Self { previous }
    }

    fn active(&self) -> bool {
        !self.previous.is_null()
    }
}

impl Drop for PhysicalCoordinates {
    fn drop(&mut self) {
        if !self.previous.is_null() {
            // SAFETY: restoring the previous context of this thread.
            unsafe { SetThreadDpiAwarenessContext(self.previous) };
        }
    }
}

struct MonitorInfo {
    device: [u16; 32],
    monitor: RECT,
    work: RECT,
}

/// Explorer can publish the reserved taskbar area after an app has already
/// maximized against the full monitor. Preserve the app's own frame margins.
struct MaximizedWindow {
    hwnd: windows_sys::Win32::Foundation::HWND,
    thread: u32,
    process: u32,
    style: i32,
    dpi: u32,
    bounds: RECT,
    monitor: MonitorInfo,
    work_area_seen: bool,
}

impl MaximizedWindow {
    fn read(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<Self> {
        // SAFETY: every call only reads the given window.
        if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsZoomed(hwnd) } == 0 {
            return None;
        }
        let mut process = 0u32;
        // SAFETY: `process` is writable.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
        // SAFETY: reads this window's style.
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
        if thread == 0 || style & WS_THICKFRAME as i32 == 0 || style & WS_POPUP as i32 != 0 {
            return None;
        }
        let mut bounds: RECT = unsafe { std::mem::zeroed() };
        // SAFETY: `bounds` is writable.
        if unsafe { GetWindowRect(hwnd, &mut bounds) } == 0 {
            return None;
        }
        // SAFETY: a null monitor result means the window is not on a monitor.
        let monitor = unsafe { MonitorFromWindow(hwnd, 0) };
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` is writable and its size is set.
        if unsafe {
            GetMonitorInfoW(
                monitor,
                &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
            )
        } == 0
        {
            return None;
        }
        Some(Self {
            hwnd,
            thread,
            process,
            style: style & (WS_OVERLAPPEDWINDOW | WS_POPUP) as i32,
            // SAFETY: reads the window's DPI; a destroy race yields 0.
            dpi: unsafe { GetDpiForWindow(hwnd) },
            bounds,
            monitor: MonitorInfo {
                device: info.szDevice,
                monitor: info.monitorInfo.rcMonitor,
                work: info.monitorInfo.rcWork,
            },
            work_area_seen: false,
        })
    }

    /// Rechecks on the original monitor after its work area and DPI settle.
    /// Restored, minimized, moved and fullscreen windows are left alone.
    fn restore_if_ready(&mut self) -> bool {
        let Some(current) = Self::read(self.hwnd) else {
            return true;
        };
        if current.thread != self.thread
            || current.process != self.process
            || current.style != self.style
        {
            return true;
        }
        let device_matches = String::from_utf16_lossy(&current.monitor.device)
            .trim_end_matches('\0')
            .eq_ignore_ascii_case(
                String::from_utf16_lossy(&self.monitor.device).trim_end_matches('\0'),
            );
        let matched = current.dpi == self.dpi
            && device_matches
            && same_rect(&current.monitor.monitor, &self.monitor.monitor)
            && same_rect(&current.monitor.work, &self.monitor.work);
        let ready = matched && self.work_area_seen;
        self.work_area_seen = matched;
        if !ready {
            return false;
        }
        if !covers(&current.bounds, &self.monitor.monitor)
            || same_rect(&current.bounds, &self.monitor.monitor)
        {
            return true;
        }
        // SAFETY: the window is still the same process/thread and the resize
        // is asynchronous and non-activating.
        (unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                self.bounds.left,
                self.bounds.top,
                self.bounds.right - self.bounds.left,
                self.bounds.bottom - self.bounds.top,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            )
        }) != 0
    }
}

unsafe extern "system" fn save_maximized(
    hwnd: windows_sys::Win32::Foundation::HWND,
    context: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::BOOL {
    // SAFETY: the pointer comes from `EnumWindows`' caller in this module.
    let windows = unsafe { &mut *(context as *mut Vec<MaximizedWindow>) };
    if let Some(window) = MaximizedWindow::read(hwnd) {
        if covers(&window.bounds, &window.monitor.work)
            && !covers(&window.bounds, &window.monitor.monitor)
        {
            windows.push(window);
        }
    }
    1
}

fn taskbar_rect() -> Option<RECT> {
    // SAFETY: both calls only read the shell taskbar.
    let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd").as_ptr(), null()) };
    if taskbar.is_null() {
        return None;
    }
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: `rect` is writable.
    (unsafe { GetWindowRect(taskbar, &mut rect) } != 0).then_some(rect)
}

enum AcquireOutcome {
    Acquired,
    Cancelled,
    Failed,
}

/// Runs the blocking provisioner on a worker so stop and owner exit can be
/// observed while the installer runs; a cancelled or failed plug is released.
fn acquire_with_cancel(
    display: &mut PrivacyProvisioner,
    requested: VirtualDisplayMode,
    watched: &[HANDLE],
) -> AcquireOutcome {
    let mut worker = std::mem::take(display);
    let (sender, receiver) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("privacy-display-provision".into())
        .spawn(move || {
            let result = worker.acquire(requested);
            let _ = sender.send((worker, result));
        });
    if spawned.is_err() {
        return AcquireOutcome::Failed;
    }
    let mut cancelled = false;
    loop {
        if !cancelled && signaled(watched) {
            cancelled = true;
        }
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok((mut worker, result)) => {
                if cancelled {
                    worker.release();
                    return AcquireOutcome::Cancelled;
                }
                if result.is_ok() {
                    *display = worker;
                    return AcquireOutcome::Acquired;
                }
                worker.release();
                return AcquireOutcome::Failed;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return AcquireOutcome::Failed,
        }
    }
}

/// Keeps the borrowed connector plugged and isolates it as the only source.
fn isolate_display(
    watched: &[HANDLE],
    state: HANDLE,
    ready: HANDLE,
    display: &mut PrivacyProvisioner,
    layout_changed: &mut bool,
) -> u32 {
    let Some(mut active) = Layout::read(QDC_ALL_PATHS) else {
        return ERROR_BAD_CONFIGURATION.0;
    };
    let mut target = active.usbmmidd_path(None).cloned();
    // Snapshot the physical desktop before a plug or isolation can change it.
    let physical = query_attached_physical_mode().filter(|mode| mode.width > 0);
    let mut requested = physical.unwrap_or_default();
    let have_physical = physical.is_some();
    let choose_resolution = have_physical
        || target
            .as_ref()
            .map_or(true, |target| target.flags & PATH_ACTIVE == 0);
    if choose_resolution && !have_physical {
        requested = resolve_virtual_mode(true);
    }
    if let Some(current) = &target {
        if have_physical && isolate_at_exact_mode(&active, &current.targetInfo, requested, watched)
        {
            *layout_changed = true;
            let result =
                hold_isolated_display(&current.targetInfo, requested, watched, state, ready);
            if result != ERROR_BAD_CONFIGURATION.0 {
                return result;
            }
        }
    }
    if target.is_none() || have_physical {
        if signaled(watched) {
            return ERROR_CANCELLED.0;
        }
        let before = active.clone();
        let borrowed = target;
        let acquired = match acquire_with_cancel(display, requested, watched) {
            AcquireOutcome::Acquired => true,
            AcquireOutcome::Cancelled => return ERROR_CANCELLED.0,
            AcquireOutcome::Failed => {
                if borrowed.is_none() {
                    return ERROR_DEVICE_NOT_AVAILABLE.0;
                }
                false
            }
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        target = None;
        loop {
            if let Some(current) = Layout::read(QDC_ALL_PATHS) {
                if acquired {
                    target = current.usbmmidd_path(Some(&before)).cloned();
                }
                if target.is_none() {
                    if let Some(borrowed) = &borrowed {
                        target = current.connected_path_to(&borrowed.targetInfo).cloned();
                    }
                }
            }
            if target.is_some() {
                break;
            }
            if signaled(watched) {
                return ERROR_CANCELLED.0;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let Some(found) = target else {
            return ERROR_NOT_FOUND.0;
        };
        target = Some(found);
        let Some(current) = Layout::read(QDC_ALL_PATHS) else {
            return ERROR_BAD_CONFIGURATION.0;
        };
        active = current;
    }
    // The branches above always resolve a target or return.
    let Some(mut selected) = target else {
        return ERROR_NOT_FOUND.0;
    };
    if selected.flags & PATH_ACTIVE == 0 {
        // Inactive CCD paths have no source or target mode. Let Windows select
        // an initial mode for a valid source/target pair, then size it.
        let mut result = ERROR_BAD_CONFIGURATION.0 as i32;
        for path in &active.paths {
            if !path.targetInfo.targetAvailable.as_bool()
                || !same_target(path, &selected.targetInfo)
            {
                continue;
            }
            if signaled(watched) {
                return ERROR_CANCELLED.0;
            }
            let mut candidate = *path;
            candidate.flags = PATH_ACTIVE;
            candidate.sourceInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
            candidate.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
            // SAFETY: one path, no explicit mode; Windows fills the modes.
            result = unsafe {
                SetDisplayConfig(
                    Some(&[candidate]),
                    Some(&[]),
                    SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
                )
            };
            if result == 0 {
                break;
            }
        }
        if result != 0 {
            return result as u32;
        }
        *layout_changed = true;
        let Some(refreshed) = Layout::read(QDC_ONLY_ACTIVE_PATHS) else {
            return ERROR_INVALID_STATE.0;
        };
        let Some(first) = refreshed.paths.first() else {
            return ERROR_INVALID_STATE.0;
        };
        if refreshed.paths.len() != 1
            || !first.targetInfo.targetAvailable.as_bool()
            || !same_target(first, &selected.targetInfo)
        {
            return ERROR_INVALID_STATE.0;
        }
        selected = *first;
        active = refreshed;
    }
    let Some(current_mode) = active.source_mode(&selected) else {
        return ERROR_BAD_CONFIGURATION.0;
    };
    let mut mode = *current_mode;
    let mut source = unsafe { mode.Anonymous.sourceMode };
    // Keep a headless session's existing size. When there was a physical
    // desktop, match it even if the selected virtual display was already active.
    if choose_resolution
        && (source.width != requested.width as u32 || source.height != requested.height as u32)
    {
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: selected.sourceInfo.adapterId,
                id: selected.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes this writable structure.
        if unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0 {
            if let Some(chosen) = choose_usbmmidd_display_mode(&name.viewGdiDeviceName, requested) {
                source.width = chosen.width as u32;
                source.height = chosen.height as u32;
            }
        }
    }
    // With a single output the desktop starts at (0, 0). Supplying its source
    // mode stops Windows from substituting the IDD's preferred resolution.
    source.position.x = 0;
    source.position.y = 0;
    mode.Anonymous.sourceMode = source;
    selected.sourceInfo.Anonymous.modeInfoIdx = 0;
    selected.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
    if signaled(watched) {
        return ERROR_CANCELLED.0;
    }
    // SAFETY: one path with its explicit source mode.
    if unsafe {
        SetDisplayConfig(
            Some(&[selected]),
            Some(&[mode]),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    } != 0
    {
        return ERROR_BAD_CONFIGURATION.0;
    }
    *layout_changed = true;
    hold_isolated_display(
        &selected.targetInfo,
        VirtualDisplayMode {
            width: source.width as i32,
            height: source.height as i32,
        },
        watched,
        state,
        ready,
    )
}

fn restore_layout(original: &Layout) -> bool {
    if original.apply() {
        return true;
    }
    for _attempt in 0..10 {
        thread::sleep(Duration::from_millis(100));
        if original.apply() {
            return true;
        }
    }
    false
}

fn restore_maximized(mut windows: Vec<MaximizedWindow>, track_taskbar: bool, taskbar: RECT) {
    if windows.is_empty() {
        return;
    }
    // rcWork can briefly match while Explorer is still using the IDD's taskbar
    // height. Wait for both, bounded in case the layout changed.
    for _attempt in 0..30 {
        thread::sleep(Duration::from_millis(100));
        if track_taskbar {
            let current = taskbar_rect();
            if current.map_or(true, |current| !same_rect(&current, &taskbar)) {
                for window in &mut windows {
                    window.work_area_seen = false;
                }
                continue;
            }
        }
        windows.retain_mut(|window| !window.restore_if_ready());
        if windows.is_empty() {
            break;
        }
    }
}

fn run_guard(arguments: &[OsString]) -> i32 {
    if arguments.len() != 5 {
        return ERROR_INVALID_PARAMETER.0 as i32;
    }
    let watched = [
        parse_handle(&arguments[2]).unwrap_or_default(),
        parse_handle(&arguments[3]).unwrap_or_default(),
    ];
    let ready = parse_handle(&arguments[4]).unwrap_or_default();
    if ready.is_invalid() || signaled(&watched) {
        return ERROR_INVALID_HANDLE.0 as i32;
    }
    // SAFETY: a fresh, non-inheritable, initially owned mutex.
    let owner = match unsafe { CreateMutexW(None, true, OWNER_MUTEX) } {
        Ok(owner) => owner,
        Err(_) => return unsafe { GetLastError() }.0 as i32,
    };
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let Some(original) = Layout::read(QDC_ONLY_ACTIVE_PATHS) else {
        let _ = unsafe { CloseHandle(owner) };
        return if already {
            ERROR_BUSY.0 as i32
        } else {
            ERROR_BAD_CONFIGURATION.0 as i32
        };
    };
    if already {
        let _ = unsafe { CloseHandle(owner) };
        return ERROR_BUSY.0 as i32;
    }
    // SAFETY: a fresh, manual-reset, non-inheritable event.
    let state = match unsafe { CreateEventW(None, true, false, ISOLATION_EVENT) } {
        Ok(state) => state,
        Err(_) => {
            let _ = unsafe { CloseHandle(owner) };
            return unsafe { GetLastError() }.0 as i32;
        }
    };
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        let _ = unsafe { CloseHandle(state) };
        let _ = unsafe { CloseHandle(owner) };
        return ERROR_BUSY.0 as i32;
    }
    let coordinates = PhysicalCoordinates::new();
    let mut maximized = Vec::new();
    if coordinates.active() {
        // SAFETY: the callback only fills the vector for this call.
        unsafe {
            EnumWindows(
                Some(save_maximized),
                &mut maximized as *mut Vec<MaximizedWindow> as isize,
            );
        }
    }
    let taskbar = taskbar_rect();
    let track_taskbar = !maximized.is_empty() && taskbar.is_some();
    let taskbar = taskbar.unwrap_or_else(|| unsafe { std::mem::zeroed() });
    let mut display = PrivacyProvisioner::default();
    let mut layout_changed = false;
    let result = isolate_display(&watched, state, ready, &mut display, &mut layout_changed);
    if !layout_changed && !display.needs_release() {
        let _ = unsafe { CloseHandle(state) };
        let _ = unsafe { CloseHandle(owner) };
        return result as i32;
    }
    // SAFETY: the event is owned by this process.
    let _ = unsafe { ResetEvent(state) };
    let _ = unsafe { SetEvent(watched[1]) };
    // Release an owned IDD while the driver can still enumerate it as
    // attached. Its removal may change the default monitor; reapply the saved
    // topology last.
    display.release();
    let mut restored = restore_layout(&original);
    while !restored {
        // A removed connector can invalidate the snapshot. The display
        // database selects Windows' saved topology for attached devices.
        // SAFETY: an empty apply asks Windows for its current database layout.
        if unsafe { SetDisplayConfig(Some(&[]), Some(&[]), SDC_APPLY | SDC_USE_DATABASE_CURRENT) }
            == 0
        {
            break;
        }
        thread::sleep(Duration::from_secs(1));
        restored = restore_layout(&original);
    }
    if restored {
        restore_maximized(maximized, track_taskbar, taskbar);
    }
    let _ = unsafe { CloseHandle(state) };
    let _ = unsafe { CloseHandle(owner) };
    result as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_argument_must_be_first() {
        let argument = |value: &str| OsString::from(value);
        assert!(run(&[argument("C:\\CaCrRemote.exe")]).is_none());
        assert!(run(&[argument("C:\\CaCrRemote.exe"), argument("--autostart"),]).is_none());
        assert_eq!(
            run(&[
                argument("C:\\CaCrRemote.exe"),
                argument(GUARD_ARGUMENT),
                argument("1"),
                argument("2"),
                argument("3"),
            ]),
            Some(ERROR_INVALID_HANDLE.0 as i32)
        );
    }
}
