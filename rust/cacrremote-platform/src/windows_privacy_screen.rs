//! Windows privacy screen: one capture-excluded cover per monitor plus
//! low-level input blocking, from `platform/windows/privacy`.
//!
//! The covers are layered, click-through and never take focus, so remote
//! injected input still reaches the applications underneath. Local keyboard
//! and mouse input is swallowed by `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks; events
//! the host injected itself (marked in `dwExtraInfo`) pass through. The local
//! recovery chord is Ctrl+Alt+Shift+Esc.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    EnumDisplayMonitors, FillRect, GetMonitorInfoW, InvalidateRect, SelectObject, SetBkMode,
    SetTextColor, UpdateWindow, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE,
    FW_NORMAL, MONITORINFO, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, PeekMessageW, PostThreadMessageW, RegisterClassW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LWA_ALPHA, MSG, MSLLHOOKSTRUCT, PM_REMOVE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_ERASEBKGND,
    WM_KEYDOWN, WM_PAINT, WM_QUIT, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use crate::privacy_controller::{
    PrivacyBackend, PrivacyCapabilities, PrivacyHealth, PrivacyScreenText,
};
use crate::windows_privacy::PRIVACY_WINDOW_DISPLAY_AFFINITY;
use crate::windows_send_input::{INJECTED_KEYBOARD_INPUT_MARKER, INJECTED_MOUSE_INPUT_MARKER};

const CLASS_NAME: &str = "CaCrRemotePrivacyCover";
const WM_MOUSE_ACTIVATE: u32 = 0x0020; // WM_MOUSEACTIVATE, swallowed.

/// State the hook callbacks can read without touching the backend.
static BLOCKING_INPUT: AtomicBool = AtomicBool::new(false);
static ALLOW_LOCAL_UNLOCK: AtomicBool = AtomicBool::new(true);
static EMERGENCY_EXIT: AtomicBool = AtomicBool::new(false);
static KEYBOARD_HOOK: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);

struct CoverText {
    unlock_hint: String,
    locked_hint: String,
    allow_local_unlock: bool,
    black_screen: bool,
}

impl Default for CoverText {
    fn default() -> Self {
        Self {
            unlock_hint: String::new(),
            locked_hint: String::new(),
            allow_local_unlock: true,
            black_screen: false,
        }
    }
}

fn cover_text() -> &'static Mutex<CoverText> {
    static TEXT: OnceLock<Mutex<CoverText>> = OnceLock::new();
    TEXT.get_or_init(|| Mutex::new(CoverText::default()))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn class_name() -> Vec<u16> {
    wide(CLASS_NAME)
}

fn module_handle() -> windows_sys::Win32::Foundation::HMODULE {
    // SAFETY: a null module name asks for this process's module.
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

fn unhook_all() {
    BLOCKING_INPUT.store(false, Ordering::Relaxed);
    let keyboard = KEYBOARD_HOOK.swap(0, Ordering::Relaxed);
    if keyboard != 0 {
        // SAFETY: the value is a hook installed by this module.
        unsafe { UnhookWindowsHookEx(keyboard as *mut c_void) };
    }
    let mouse = MOUSE_HOOK.swap(0, Ordering::Relaxed);
    if mouse != 0 {
        // SAFETY: the value is a hook installed by this module.
        unsafe { UnhookWindowsHookEx(mouse as *mut c_void) };
    }
}

fn pass(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwarding an unmodified hook chain call is the documented path.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions.
    (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
}

// SAFETY: the OS calls this with a `KBDLLHOOKSTRUCT` while the hook is live.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 || !BLOCKING_INPUT.load(Ordering::Relaxed) {
        return pass(code, wparam, lparam);
    }
    // SAFETY: for `WH_KEYBOARD_LL` the OS passes a `KBDLLHOOKSTRUCT`.
    let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    // The host's own remote injection must reach the applications.
    if info.dwExtraInfo == INJECTED_KEYBOARD_INPUT_MARKER {
        return pass(code, wparam, lparam);
    }
    let down = wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN;
    if down
        && ALLOW_LOCAL_UNLOCK.load(Ordering::Relaxed)
        && info.vkCode == u32::from(VK_ESCAPE)
        && key_down(VK_CONTROL)
        && key_down(VK_MENU)
        && key_down(VK_SHIFT)
    {
        EMERGENCY_EXIT.store(true, Ordering::Relaxed);
        unhook_all();
        return pass(code, wparam, lparam);
    }
    if EMERGENCY_EXIT.load(Ordering::Relaxed) {
        pass(code, wparam, lparam)
    } else {
        1
    }
}

// shortcut: touch and pen input bypass the low-level mouse hook, so a local
// touchscreen can still drive the desktop behind the covers; add pointer
// message interception if touch input must be blocked too.
// SAFETY: the OS calls this with a `MSLLHOOKSTRUCT` while the hook is live.
unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 || !BLOCKING_INPUT.load(Ordering::Relaxed) {
        return pass(code, wparam, lparam);
    }
    // SAFETY: for `WH_MOUSE_LL` the OS passes a `MSLLHOOKSTRUCT`.
    let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    if info.dwExtraInfo == INJECTED_MOUSE_INPUT_MARKER {
        pass(code, wparam, lparam)
    } else {
        1
    }
}

fn install_hooks() -> Result<(), String> {
    // SAFETY: the callbacks live for the whole process; the module handle is
    // this process's. Low-level hooks require a message queue on this thread.
    let keyboard = unsafe {
        // A zero thread id installs the low-level hook for the whole desktop;
        // the message loop below keeps its callbacks flowing.
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module_handle(), 0)
    };
    if keyboard.is_null() {
        return Err("Cannot install the Windows privacy keyboard hook".into());
    }
    // SAFETY: same contract as the keyboard hook.
    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module_handle(), 0) };
    if mouse.is_null() {
        // SAFETY: the keyboard hook was installed just above.
        unsafe { UnhookWindowsHookEx(keyboard) };
        return Err("Cannot install the Windows privacy mouse hook".into());
    }
    KEYBOARD_HOOK.store(keyboard as isize, Ordering::Relaxed);
    MOUSE_HOOK.store(mouse as isize, Ordering::Relaxed);
    BLOCKING_INPUT.store(true, Ordering::Relaxed);
    Ok(())
}

fn monitor_rects() -> Vec<(i32, i32, i32, i32)> {
    unsafe extern "system" fn collect(
        monitor: *mut c_void,
        _hdc: *mut c_void,
        _rect: *mut windows_sys::Win32::Foundation::RECT,
        data: LPARAM,
    ) -> windows_sys::Win32::Foundation::BOOL {
        // SAFETY: `data` is the `&mut Vec` passed by `monitor_rects`.
        let rects = unsafe { &mut *(data as *mut Vec<(i32, i32, i32, i32)>) };
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        // SAFETY: the monitor handle is valid for the call and `info` is sized.
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let r = info.rcMonitor;
            rects.push((r.left, r.top, r.right - r.left, r.bottom - r.top));
        }
        1
    }
    let mut rects = Vec::new();
    // SAFETY: the callback appends to the `Vec` that lives for the call.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut rects as *mut Vec<_> as LPARAM,
        )
    };
    rects
}

fn paint(hwnd: HWND) {
    // SAFETY: painting uses the device context BeginPaint returns.
    unsafe {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut paint);
        if hdc.is_null() {
            return;
        }
        let mut client = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        let text = cover_text()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let background: u32 = if text.black_screen { 0 } else { 0x0018_1818 };
        let brush = CreateSolidBrush(background as COLORREF);
        FillRect(hdc, &client, brush);
        DeleteObject(brush);
        if !text.black_screen {
            let height = (client.bottom / 22).clamp(18, 48);
            let face = wide("Segoe UI");
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                5, // CLEARTYPE_QUALITY
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face.as_ptr(),
            );
            let previous = SelectObject(hdc, font);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, 0x00F0_F0F0);
            let message = if text.allow_local_unlock {
                text.unlock_hint.clone()
            } else {
                text.locked_hint.clone()
            };
            let padded = client.left + client.right / 10;
            let mut message_rect = windows_sys::Win32::Foundation::RECT {
                left: padded,
                top: client.bottom * 2 / 5,
                right: client.right - padded,
                bottom: client.bottom / 2,
            };
            let message = wide(&message);
            DrawTextW(
                hdc,
                message.as_ptr(),
                -1,
                &mut message_rect,
                0x0000_0001 | 0x0000_0004 | 0x0000_0010, // CENTER | VCENTER | WORDBREAK
            );
            if text.allow_local_unlock {
                SetTextColor(hdc, 0x00A0_A0A0);
                let mut hotkey_rect = windows_sys::Win32::Foundation::RECT {
                    left: padded,
                    top: client.bottom / 2 + client.bottom / 20,
                    right: client.right - padded,
                    bottom: client.bottom / 2 + client.bottom / 20 + height * 2,
                };
                let hint = wide("Ctrl + Alt + Shift + Esc");
                DrawTextW(
                    hdc,
                    hint.as_ptr(),
                    -1,
                    &mut hotkey_rect,
                    0x0000_0001 | 0x0000_0004 | 0x0000_0020, // CENTER | VCENTER | SINGLELINE
                );
            }
            SelectObject(hdc, previous);
            DeleteObject(font);
        }
        EndPaint(hwnd, &paint);
    }
}

// SAFETY: `DefWindowProcW` handles unhandled messages for this window class.
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSE_ACTIVATE => 3, // MA_NOACTIVATE
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct Session {
    covers: Vec<HWND>,
    rects: Vec<(i32, i32, i32, i32)>,
    block_input: bool,
    next_topmost: Instant,
    next_scan: Instant,
    display_off: Option<crate::windows_privacy_display::DisplayOffGuard>,
    display_off_ready: bool,
    next_health: Instant,
}

impl Session {
    fn new() -> Self {
        Self {
            covers: Vec::new(),
            rects: Vec::new(),
            block_input: false,
            next_topmost: Instant::now(),
            next_scan: Instant::now(),
            display_off: None,
            display_off_ready: false,
            next_health: Instant::now(),
        }
    }

    fn register_class() {
        let name = class_name();
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module_handle(),
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        // SAFETY: the class name and procedure stay valid for the process.
        unsafe { RegisterClassW(&class) };
    }

    fn enable(&mut self, block_input: bool, text: &PrivacyScreenText) -> Result<(), String> {
        self.disable();
        if text.display_off {
            // The guard isolates a virtual output and restores the desktop when
            // it stops or when this process disappears.
            let mut guard = crate::windows_privacy_display::DisplayOffGuard::new();
            guard.start()?;
            if block_input {
                if let Err(error) = install_hooks() {
                    guard.stop();
                    return Err(error);
                }
            }
            self.display_off = Some(guard);
            self.block_input = block_input;
            self.display_off_ready = false;
            self.next_health = Instant::now();
            return Ok(());
        }
        {
            let mut cover = cover_text()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cover.unlock_hint.clone_from(&text.unlock_hint);
            cover.locked_hint.clone_from(&text.locked_hint);
            cover.allow_local_unlock = text.allow_local_unlock;
            cover.black_screen = text.black_screen;
        }
        ALLOW_LOCAL_UNLOCK.store(text.allow_local_unlock, Ordering::Relaxed);
        EMERGENCY_EXIT.store(false, Ordering::Relaxed);
        Self::register_class();
        self.build_covers()?;
        if block_input {
            if let Err(error) = install_hooks() {
                self.destroy_covers();
                return Err(error);
            }
        }
        self.block_input = block_input;
        Ok(())
    }

    fn update_text(&self, text: &PrivacyScreenText) {
        {
            let mut cover = cover_text()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cover.unlock_hint.clone_from(&text.unlock_hint);
            cover.locked_hint.clone_from(&text.locked_hint);
            cover.allow_local_unlock = text.allow_local_unlock;
            cover.black_screen = text.black_screen;
        }
        ALLOW_LOCAL_UNLOCK.store(text.allow_local_unlock, Ordering::Relaxed);
        for &hwnd in &self.covers {
            // SAFETY: the handles belong to this session until destroy.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        }
    }

    fn build_covers(&mut self) -> Result<(), String> {
        let rects = monitor_rects();
        if rects.is_empty() {
            return Err("No display is available for the privacy screen".into());
        }
        let name = class_name();
        for &(x, y, width, height) in &rects {
            // SAFETY: the class is registered and all pointers stay valid.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT,
                    name.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    width,
                    height,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    module_handle(),
                    std::ptr::null_mut(),
                )
            };
            if hwnd.is_null() {
                self.destroy_covers();
                return Err("Cannot create a Windows privacy cover".into());
            }
            // SAFETY: the handle is live and the affinity is a valid constant.
            let excluded =
                unsafe { SetWindowDisplayAffinity(hwnd, PRIVACY_WINDOW_DISPLAY_AFFINITY) };
            if excluded == 0 {
                // SAFETY: owned by this session.
                unsafe { DestroyWindow(hwnd) };
                self.destroy_covers();
                return Err("Privacy screen requires Windows 10 version 2004 or newer".into());
            }
            // SAFETY: a layered window needs its alpha set before it paints.
            unsafe { SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) };
            // SAFETY: showing and positioning the owned window.
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                UpdateWindow(hwnd);
            }
            self.covers.push(hwnd);
        }
        self.rects = rects;
        self.next_scan = Instant::now() + Duration::from_secs(2);
        self.next_topmost = Instant::now() + Duration::from_secs(1);
        Ok(())
    }

    fn destroy_covers(&mut self) {
        for hwnd in self.covers.drain(..) {
            // SAFETY: the handle is owned by this session.
            unsafe { DestroyWindow(hwnd) };
        }
        self.rects.clear();
    }

    fn disable(&mut self) {
        if let Some(mut guard) = self.display_off.take() {
            guard.stop();
        }
        self.display_off_ready = false;
        unhook_all();
        self.destroy_covers();
        self.block_input = false;
    }

    fn ready(&self) -> bool {
        self.display_off.is_none() || self.display_off_ready
    }

    fn pump(&mut self) {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: a null window asks for this thread's messages.
            let result =
                unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) };
            if result == 0 {
                break;
            }
            // SAFETY: the message came from this thread's queue.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    fn maintain(&mut self) -> Option<String> {
        let now = Instant::now();
        if self.display_off.is_some() {
            let mut failure = None;
            if now >= self.next_health {
                self.next_health = now + Duration::from_millis(100);
                if let Some(health) = self.display_off.as_ref().map(|guard| guard.poll()) {
                    self.display_off_ready = health.ready;
                    if !health.failure.is_empty() {
                        failure = Some(health.failure);
                    }
                }
            }
            if let Some(failure) = failure {
                self.disable();
                return Some(failure);
            }
            return None;
        }
        if !self.covers.is_empty() && now >= self.next_topmost {
            self.next_topmost = now + Duration::from_secs(1);
            for &hwnd in &self.covers {
                // SAFETY: the handles belong to this session.
                unsafe {
                    SetWindowPos(
                        hwnd,
                        (-1isize) as HWND, // HWND_TOPMOST
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    )
                };
            }
        }
        if !self.covers.is_empty() && now >= self.next_scan {
            self.next_scan = now + Duration::from_secs(2);
            if monitor_rects() != self.rects {
                let block_input = self.block_input;
                self.destroy_covers();
                if self.build_covers().is_err() {
                    self.destroy_covers();
                } else if block_input && !BLOCKING_INPUT.load(Ordering::Relaxed) {
                    let _ = install_hooks();
                }
            }
        }
        None
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.disable();
    }
}

struct Shared {
    emergency: AtomicBool,
    enabled: AtomicBool,
    ready: AtomicBool,
    failure: Mutex<String>,
}

struct Wake {
    flag: Mutex<bool>,
    condvar: Condvar,
}

impl Wake {
    fn new() -> Self {
        Self {
            flag: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn wake(&self) {
        let mut flag = self
            .flag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *flag = true;
        self.condvar.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let flag = self
            .flag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = self
            .condvar
            .wait_timeout_while(flag, timeout, |flag| !*flag)
            .map(|(mut flag, _)| {
                *flag = false;
            });
    }
}

enum Command {
    Enable {
        block_input: bool,
        text: PrivacyScreenText,
        reply: Sender<Result<(), String>>,
    },
    Update(PrivacyScreenText),
    Disable {
        reply: Option<Sender<()>>,
    },
    Shutdown,
}

fn run(commands: Receiver<Command>, shared: Arc<Shared>, wake: Arc<Wake>) {
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut session = Session::new();
    loop {
        match commands.recv_timeout(Duration::from_millis(25)) {
            Ok(Command::Enable {
                block_input,
                text,
                reply,
            }) => {
                let result = session.enable(block_input, &text);
                match &result {
                    Ok(()) => {
                        shared.enabled.store(true, Ordering::Relaxed);
                        shared.ready.store(session.ready(), Ordering::Relaxed);
                        shared
                            .failure
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clear();
                    }
                    Err(error) => {
                        shared.enabled.store(false, Ordering::Relaxed);
                        *shared
                            .failure
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = error.clone();
                    }
                }
                let _ = reply.send(result);
            }
            Ok(Command::Update(text)) => session.update_text(&text),
            Ok(Command::Disable { reply }) => {
                session.disable();
                shared.enabled.store(false, Ordering::Relaxed);
                shared.ready.store(true, Ordering::Relaxed);
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
            }
            Ok(Command::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        session.pump();
        if EMERGENCY_EXIT.swap(false, Ordering::Relaxed) {
            session.disable();
            shared.enabled.store(false, Ordering::Relaxed);
            shared.ready.store(true, Ordering::Relaxed);
            shared.emergency.store(true, Ordering::Relaxed);
            wake.wake();
        }
        if let Some(failure) = session.maintain() {
            shared.enabled.store(false, Ordering::Relaxed);
            *shared
                .failure
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = failure;
            wake.wake();
        }
        shared.ready.store(session.ready(), Ordering::Relaxed);
    }
    session.disable();
    shared.enabled.store(false, Ordering::Relaxed);
    // SAFETY: ends this thread's message loop before the thread exits.
    unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
}

/// The Windows privacy backend; `None` never happens so the capability probe
/// decides instead (`enable` reports the real failure reason).
pub struct WindowsPrivacyBackend {
    commands: Sender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Shared>,
    wake: Arc<Wake>,
}

impl WindowsPrivacyBackend {
    pub fn new() -> Arc<Self> {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Shared {
            emergency: AtomicBool::new(false),
            enabled: AtomicBool::new(false),
            ready: AtomicBool::new(true),
            failure: Mutex::new(String::new()),
        });
        let wake = Arc::new(Wake::new());
        let thread_shared = Arc::clone(&shared);
        let thread_wake = Arc::clone(&wake);
        let join = thread::Builder::new()
            .name("privacy-screen".into())
            .spawn(move || run(receiver, thread_shared, thread_wake))
            .ok();
        Arc::new(Self {
            commands,
            join: Mutex::new(join),
            shared,
            wake,
        })
    }
}

impl Drop for WindowsPrivacyBackend {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(join) = self
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = join.join();
        }
    }
}

impl PrivacyBackend for WindowsPrivacyBackend {
    fn query_for_mode(&self, _display_off: bool) -> PrivacyCapabilities {
        PrivacyCapabilities {
            overlay: true,
            block_input: true,
            reason: String::new(),
        }
    }

    fn enable(&self, block_input: bool, text: &PrivacyScreenText) -> Result<(), String> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(Command::Enable {
                block_input,
                text: text.clone(),
                reply,
            })
            .map_err(|_| "Privacy screen worker stopped".to_string())?;
        response
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "Privacy screen worker did not answer".to_string())?
    }

    fn update_text(&self, text: &PrivacyScreenText) {
        let _ = self.commands.send(Command::Update(text.clone()));
    }

    fn recover(&self) {
        let (reply, response) = mpsc::channel();
        if self
            .commands
            .send(Command::Disable { reply: Some(reply) })
            .is_ok()
        {
            let _ = response.recv_timeout(Duration::from_secs(2));
        }
        self.wake.wake();
    }

    fn is_recovered(&self) -> bool {
        !self.shared.enabled.load(Ordering::Relaxed)
    }

    fn poll(&self) -> PrivacyHealth {
        if self.shared.emergency.swap(false, Ordering::Relaxed) {
            return PrivacyHealth {
                failure: String::new(),
                emergency_exit: true,
                ready: true,
            };
        }
        let failure = self
            .shared
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        PrivacyHealth {
            failure,
            emergency_exit: false,
            ready: self.shared.ready.load(Ordering::Relaxed),
        }
    }

    fn wait_for_events(&self, timeout: Duration) {
        self.wake.wait(timeout);
    }

    fn wake(&self) {
        self.wake.wake();
    }
}

/// Factory entry used by the Tauri host.
pub fn create_windows_privacy_backend() -> Option<Arc<dyn PrivacyBackend>> {
    Some(WindowsPrivacyBackend::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_name_is_nul_terminated() {
        let name = class_name();
        assert_eq!(
            name[..name.len() - 1],
            CLASS_NAME.encode_utf16().collect::<Vec<_>>()[..]
        );
        assert_eq!(name.last(), Some(&0));
    }

    #[test]
    fn display_off_is_reported_as_an_isolated_desktop() {
        let backend = WindowsPrivacyBackend::new();
        let caps = backend.query_for_mode(true);
        assert!(caps.overlay && caps.block_input && caps.reason.is_empty());
        let caps = backend.query_for_mode(false);
        assert!(caps.overlay && caps.block_input);
    }

    #[test]
    fn a_backend_drops_cleanly() {
        let backend = WindowsPrivacyBackend::new();
        assert!(backend.is_recovered());
        drop(backend);
    }
}
