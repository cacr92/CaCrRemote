//! Controller-side Windows keyboard capture, from
//! `platform/windows/input/keyboard/keyboard_capturer.cpp`.
//!
//! The C++ client installed a `WH_KEYBOARD_LL` hook for the whole desktop and
//! only forwarded keys while its own window was foreground. The Tauri client
//! receives ordinary keys through the focused WebView, which covers the same
//! keys, so this hook only intercepts what the WebView never sees: the Win
//! key, Alt chords (Alt+Tab, Alt+F4, Alt+Esc) and Ctrl+Esc. It forwards those
//! edges with their scan code; text, dead keys and IME composition stay on the
//! WebView path (ADR-032). The hook is inert unless the controller window is
//! foreground and a session holds control.

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    MAPVK_VSC_TO_VK_EX,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG,
    PM_NOREMOVE, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::keyboard_capture_chords::{ChordState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};
use crate::windows_send_input::INJECTED_KEYBOARD_INPUT_MARKER;

const WM_RELEASE_CAPTURED_KEYS: u32 = 0x8224;

enum CapturedEvent {
    Key(ForwardedKey),
    ToggleFullscreen,
}

struct Callbacks {
    /// Whether a focused session is connected and this controller holds control.
    enabled: Box<dyn Fn() -> bool + Send + Sync>,
    forward: mpsc::Sender<CapturedEvent>,
}

fn callbacks() -> &'static Mutex<Option<Arc<Callbacks>>> {
    static CALLBACKS: OnceLock<Mutex<Option<Arc<Callbacks>>>> = OnceLock::new();
    CALLBACKS.get_or_init(|| Mutex::new(None))
}

fn wake_target() -> &'static Mutex<Option<JoinHandle<()>>> {
    static THREAD: OnceLock<Mutex<Option<JoinHandle<()>>>> = OnceLock::new();
    THREAD.get_or_init(|| Mutex::new(None))
}

fn dispatch_target() -> &'static Mutex<Option<JoinHandle<()>>> {
    static THREAD: OnceLock<Mutex<Option<JoinHandle<()>>>> = OnceLock::new();
    THREAD.get_or_init(|| Mutex::new(None))
}

fn focused() -> &'static AtomicBool {
    static FOCUSED: AtomicBool = AtomicBool::new(false);
    &FOCUSED
}

fn keyboard_focused() -> &'static AtomicBool {
    static FOCUSED: AtomicBool = AtomicBool::new(false);
    &FOCUSED
}

fn request_key_release() {
    let thread_id = *hook_thread_id()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if thread_id != 0 {
        // SAFETY: the hook thread owns a message queue while installed.
        unsafe { PostThreadMessageW(thread_id, WM_RELEASE_CAPTURED_KEYS, 0, 0) };
    }
}

/// Updates whether this application owns the foreground keyboard focus.
pub fn set_focused(value: bool) {
    focused().store(value, Ordering::Relaxed);
    if !value {
        request_key_release();
    }
}

/// Updates whether the remote screen's keyboard input owns WebView focus.
pub fn set_keyboard_focused(value: bool) {
    keyboard_focused().store(value, Ordering::Relaxed);
    if !value {
        request_key_release();
    }
}

fn hook_thread_id() -> &'static Mutex<u32> {
    static THREAD_ID: OnceLock<Mutex<u32>> = OnceLock::new();
    THREAD_ID.get_or_init(|| Mutex::new(0))
}

#[derive(Clone, Copy)]
struct ForwardedKey {
    slot: i32,
    key: i32,
    down: bool,
    scan_code: u32,
    extended: bool,
}

thread_local! {
    static CHORDS: std::cell::RefCell<ChordState> = std::cell::RefCell::new(ChordState::default());
    /// Key identity and scan code for each intercepted down edge.
    static FORWARDED: std::cell::RefCell<Vec<ForwardedKey>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn pass(code: i32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: forwarding an unmodified hook chain call is the documented path.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn side_specific(vk: u32, scan: u32, extended: bool) -> u32 {
    if vk != VK_SHIFT && vk != VK_CONTROL && vk != VK_MENU {
        return vk;
    }
    let code = (scan & 0xFF) | if extended { 0xE000 } else { 0 };
    // SAFETY: a pure lookup for the given scan code.
    let side = unsafe { MapVirtualKeyW(code, MAPVK_VSC_TO_VK_EX) };
    if side == 0 {
        vk
    } else {
        side
    }
}

/// `MaskLocalWinPress`: Windows already saw the Win down, so give the shell an
/// unassigned key before the real up or releasing Win opens Start.
fn mask_local_win_press() {
    // SAFETY: zeroed INPUT is a valid starting point; both entries are filled.
    let mut inputs: [INPUT; 2] = unsafe { std::mem::zeroed() };
    for input in &mut inputs {
        input.r#type = INPUT_KEYBOARD;
        input.Anonymous.ki = KEYBDINPUT {
            wVk: 0xE8,
            wScan: 0,
            dwFlags: 0,
            time: 0,
            dwExtraInfo: INJECTED_KEYBOARD_INPUT_MARKER,
        };
    }
    inputs[1].Anonymous.ki.dwFlags = KEYEVENTF_KEYUP;
    // SAFETY: two fully initialized INPUT records, sized as SendInput expects.
    if unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) } == 1 {
        // SAFETY: the second record is the matching key-up if only the down was accepted.
        unsafe { SendInput(1, &inputs[1], size_of::<INPUT>() as i32) };
    }
}

fn release_forwarded(callbacks: &Callbacks) {
    let keys = FORWARDED.with(|forwarded| std::mem::take(&mut *forwarded.borrow_mut()));
    for mut key in keys {
        key.down = false;
        let _ = callbacks.forward.send(CapturedEvent::Key(key));
    }
    CHORDS.with(|chords| chords.borrow_mut().reset());
}

// SAFETY: the OS calls this with a `KBDLLHOOKSTRUCT` while the hook is live.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code < 0 {
        return pass(code, wparam, lparam);
    }
    let Some(callbacks) = callbacks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    else {
        return pass(code, wparam, lparam);
    };
    // SAFETY: for `WH_KEYBOARD_LL` the OS passes a `KBDLLHOOKSTRUCT`.
    let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    let injected = info.dwExtraInfo == INJECTED_KEYBOARD_INPUT_MARKER;
    let down = wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize;
    let up = wparam == WM_KEYUP as usize || wparam == WM_SYSKEYUP as usize;
    if injected || (!down && !up) {
        return pass(code, wparam, lparam);
    }

    let enabled = focused().load(Ordering::Relaxed)
        && keyboard_focused().load(Ordering::Relaxed)
        && (callbacks.enabled)();
    if !enabled {
        release_forwarded(&callbacks);
        return pass(code, wparam, lparam);
    }

    let extended = info.flags & LLKHF_EXTENDED != 0;
    let vk = side_specific(info.vkCode, info.scanCode, extended);
    // The original capturer used slot 255 to distinguish keypad Enter.
    let slot = if vk == 0x0D && extended {
        0xFF
    } else {
        vk as i32
    };
    let already_forwarded =
        FORWARDED.with(|forwarded| forwarded.borrow().iter().any(|key| key.slot == slot));
    if up {
        let tracked = FORWARDED.with(|forwarded| {
            let mut forwarded = forwarded.borrow_mut();
            forwarded
                .iter()
                .position(|key| key.slot == slot)
                .map(|index| forwarded.remove(index))
        });
        if let Some(mut key) = tracked {
            key.down = false;
            let _ = callbacks.forward.send(CapturedEvent::Key(key));
            CHORDS.with(|chords| {
                chords
                    .borrow_mut()
                    .handle(vk, false, false, info.time, false);
            });
            return 1;
        }
    }

    let decision = CHORDS.with(|chords| {
        chords
            .borrow_mut()
            .handle(vk, down, down && already_forwarded, info.time, enabled)
    });
    if decision.local_fullscreen {
        if !decision.toggle_fullscreen
            || callbacks
                .forward
                .send(CapturedEvent::ToggleFullscreen)
                .is_ok()
        {
            return 1;
        }
        CHORDS.with(|chords| chords.borrow_mut().cancel_fullscreen());
    }
    if !decision.intercept {
        return pass(code, wparam, lparam);
    }
    if down && !already_forwarded && (vk == VK_LWIN || vk == VK_RWIN) {
        mask_local_win_press();
    }
    if callbacks
        .forward
        .send(CapturedEvent::Key(ForwardedKey {
            slot,
            key: vk as i32,
            down,
            scan_code: info.scanCode & 0xFF,
            extended,
        }))
        .is_ok()
    {
        if down && !already_forwarded {
            FORWARDED.with(|forwarded| {
                forwarded.borrow_mut().push(ForwardedKey {
                    slot,
                    key: vk as i32,
                    down: true,
                    scan_code: info.scanCode & 0xFF,
                    extended,
                })
            });
        }
        1
    } else {
        // The session could not take it; leave the key to Windows.
        if down {
            CHORDS.with(|chords| {
                chords
                    .borrow_mut()
                    .handle(vk, false, false, info.time, false);
            });
        }
        pass(code, wparam, lparam)
    }
}

/// Starts the hook on a dedicated message-loop thread. `enabled` reports
/// whether a focused session holds control; dispatch sends key edges and local
/// fullscreen requests away from the low-level hook callback.
pub fn start(
    enabled: impl Fn() -> bool + Send + Sync + 'static,
    forward: impl Fn(i32, bool, u32, bool) + Send + Sync + 'static,
    toggle_fullscreen: impl Fn() + Send + Sync + 'static,
) -> Result<(), String> {
    stop();
    let (events, received) = mpsc::channel::<CapturedEvent>();
    let dispatch = thread::Builder::new()
        .name("cacrremote-keyboard-dispatch".into())
        .spawn(move || {
            while let Ok(event) = received.recv() {
                match event {
                    CapturedEvent::Key(event) => {
                        forward(event.key, event.down, event.scan_code, event.extended);
                    }
                    CapturedEvent::ToggleFullscreen => toggle_fullscreen(),
                }
            }
        })
        .map_err(|error| format!("Cannot start the keyboard dispatch thread: {error}"))?;
    *dispatch_target()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(dispatch);
    *callbacks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(Callbacks {
        enabled: Box::new(enabled),
        forward: events,
    }));
    let (ready, started) = mpsc::channel();
    let thread = match thread::Builder::new()
        .name("cacrremote-keyboard-capture".into())
        .spawn(move || capture_thread(ready))
    {
        Ok(thread) => thread,
        Err(error) => {
            stop();
            return Err(format!("Cannot start the keyboard capture thread: {error}"));
        }
    };
    *wake_target()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
    match started.recv() {
        Ok(result) => {
            if result.is_err() {
                stop();
            }
            result
        }
        Err(_) => {
            stop();
            Err("The keyboard capture thread stopped before installing".into())
        }
    }
}

/// Removes the hook and releases any key still held remotely.
pub fn stop() {
    let thread_id = {
        let mut thread_id = hook_thread_id()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *thread_id)
    };
    if thread_id != 0 {
        // SAFETY: posting to a thread of this process is always allowed.
        unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
    }
    let thread = wake_target()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(thread) = thread {
        let _ = thread.join();
    }
    focused().store(false, Ordering::Relaxed);
    keyboard_focused().store(false, Ordering::Relaxed);
    callbacks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let dispatch = dispatch_target()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(dispatch) = dispatch {
        let _ = dispatch.join();
    }
}

fn capture_thread(ready: mpsc::Sender<Result<(), String>>) {
    let thread_id = unsafe { GetCurrentThreadId() };
    *hook_thread_id()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = thread_id;
    // Low-level hooks deliver callbacks to the thread that installed them,
    // and that thread needs a message queue.
    let mut message: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: a zero window and PM_NOREMOVE only create this thread's queue.
    unsafe {
        PeekMessageW(
            &mut message,
            std::ptr::null_mut(),
            0x0400,
            0x0400,
            PM_NOREMOVE,
        )
    };
    // SAFETY: the callback lives for the whole process, and a null module name
    // asks for this process's module.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            GetModuleHandleW(std::ptr::null()),
            0,
        )
    };
    if hook.is_null() {
        *hook_thread_id()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = 0;
        let _ = ready.send(Err(
            "Cannot install the Windows keyboard capture hook".into()
        ));
        return;
    }
    let _ = ready.send(Ok(()));
    loop {
        // SAFETY: `message` is a valid MSG for the duration of the loop.
        let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        if message.message == WM_RELEASE_CAPTURED_KEYS {
            if let Some(callbacks) = callbacks()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
            {
                release_forwarded(&callbacks);
            }
            continue;
        }
        // SAFETY: the message came from GetMessageW on this thread.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    // SAFETY: `hook` was installed above and is still installed.
    unsafe { UnhookWindowsHookEx(hook) };
    if let Some(callbacks) = callbacks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        release_forwarded(&callbacks);
    }
    *hook_thread_id()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = 0;
}
