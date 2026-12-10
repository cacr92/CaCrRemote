//! Secure desktop input, ported from `Inject{Keyboard,Mouse,Text}Input` and
//! `ScopedInteractiveDesktop` in `session_helper_main.cpp` /
//! `interactive_desktop.h`.
//!
//! `SendInput` needs playback access on the attached desktop, so every
//! injection binds the input desktop (or the observed stage name) first and
//! restores the thread's original desktop afterwards.

use std::mem::size_of;

use windows_sys::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_GEN_FAILURE, ERROR_INVALID_PARAMETER,
    ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION, ERROR_SUCCESS,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenDesktopW, OpenInputDesktop,
    SetThreadDesktop, DESKTOP_CREATEWINDOW, DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS,
    DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS, HDESK, UOI_IO, UOI_NAME,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::windows_input::{
    build_windows_keyboard_input_from_command, normalize_absolute_mouse_coordinate,
};
use crate::windows_send_input::{
    build_text_inputs, send_text_inputs, INJECTED_KEYBOARD_INPUT_MARKER,
    INJECTED_MOUSE_INPUT_MARKER,
};

use super::{
    desktop_name_for_interactive_stage, desktop_switch_details, mouse_plan, MouseAction,
    SecureInputResult, SecureKeyboardCommand, SecureMouseRequest, SecureTextInputRequest,
};

const WHEEL_DELTA: u32 = 120;

/// `SendInput` requires playback access on the attached desktop.
const DESKTOP_ACCESS: u32 = DESKTOP_CREATEWINDOW
    | DESKTOP_WRITEOBJECTS
    | DESKTOP_READOBJECTS
    | DESKTOP_SWITCHDESKTOP
    | DESKTOP_JOURNALPLAYBACK;

fn last_error() -> u32 {
    // SAFETY: GetLastError has no preconditions.
    unsafe { GetLastError() }
}

fn desktop_name(desktop: HDESK) -> String {
    if desktop.is_null() {
        return String::new();
    }
    let mut bytes_needed = 0u32;
    // SAFETY: a size query against a live desktop handle.
    unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            std::ptr::null_mut(),
            0,
            &mut bytes_needed,
        )
    };
    if bytes_needed == 0 {
        return String::new();
    }
    let mut name = vec![0u16; bytes_needed as usize / 2];
    // SAFETY: the buffer is exactly the size the query asked for.
    if unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            bytes_needed,
            &mut bytes_needed,
        )
    } == 0
    {
        return String::new();
    }
    while name.last() == Some(&0) {
        name.pop();
    }
    String::from_utf16_lossy(&name)
}

fn current_thread_desktop_name() -> String {
    // SAFETY: the thread desktop is a borrowed handle; it is never closed.
    desktop_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) })
}

/// `ScopedInteractiveDesktop`: binds the input desktop (or a fallback name)
/// to this thread and restores the original desktop on drop.
pub struct ScopedInteractiveDesktop {
    original: HDESK,
    desktop: HDESK,
    name: String,
}

impl ScopedInteractiveDesktop {
    pub fn new() -> Self {
        // SAFETY: the thread desktop is a borrowed handle.
        let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        Self {
            original,
            desktop: std::ptr::null_mut(),
            name: String::new(),
        }
    }

    /// A cached desktop can still open after it stopped being visible, so the
    /// live input desktop always wins over the fallback name.
    pub fn bind(&mut self, fallback_name: &str) -> bool {
        // SAFETY: the returned desktop is closed below or kept by this guard.
        let mut desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_ACCESS) };
        if desktop.is_null() && !fallback_name.is_empty() {
            let wide: Vec<u16> = fallback_name
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: the name is NUL-terminated; the handle is tracked.
            desktop = unsafe { OpenDesktopW(wide.as_ptr(), 0, 0, DESKTOP_ACCESS) };
        }
        if desktop.is_null() {
            return false;
        }
        // SAFETY: the desktop handle is live and owned by this call.
        if unsafe { SetThreadDesktop(desktop) } == 0 {
            let error = last_error();
            // SAFETY: the handle was opened by this call.
            unsafe {
                CloseDesktop(desktop);
                SetLastError(error);
            }
            return false;
        }
        if !self.desktop.is_null() {
            // SAFETY: the previous desktop was bound by this guard.
            unsafe { CloseDesktop(self.desktop) };
        }
        self.desktop = desktop;
        self.name = desktop_name(desktop);
        true
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// `IsInputDesktop`: the bound desktop is still the one receiving input.
    pub fn is_input_desktop(&self) -> bool {
        if self.name.is_empty() {
            return false;
        }
        // SAFETY: the returned handle is closed below and only read.
        let input = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
        if input.is_null() {
            return false;
        }
        let name = desktop_name(input);
        // SAFETY: the handle was opened by this call.
        unsafe { CloseDesktop(input) };
        self.name.eq_ignore_ascii_case(&name)
    }

    pub fn is_receiving_input(&self) -> bool {
        let mut receiving = 0i32;
        !self.desktop.is_null()
            && unsafe {
                GetUserObjectInformationW(
                    self.desktop,
                    UOI_IO,
                    (&raw mut receiving).cast(),
                    size_of::<i32>() as u32,
                    std::ptr::null_mut(),
                )
            } != 0
            && receiving != 0
    }
}

impl Default for ScopedInteractiveDesktop {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ScopedInteractiveDesktop {
    fn drop(&mut self) {
        if !self.desktop.is_null() {
            // SAFETY: restore before closing; Windows cannot close a desktop
            // that this thread still uses.
            unsafe {
                SetThreadDesktop(self.original);
                CloseDesktop(self.desktop);
            }
        }
    }
}

fn failure(
    error: &str,
    error_code: u32,
    mut details: super::DesktopSwitchDetails,
) -> SecureInputResult {
    details.current_desktop = current_thread_desktop_name();
    SecureInputResult::failure(error, error_code, details)
}

/// `EnsureThreadInteractiveDesktopForStage`; the desktop stays bound for the
/// caller's whole injection.
fn ensure_thread_interactive_desktop(
    interactive_stage: &str,
    interactive_desktop: &str,
) -> Result<(ScopedInteractiveDesktop, super::DesktopSwitchDetails), SecureInputResult> {
    let mut desktop = ScopedInteractiveDesktop::new();
    let mut details = desktop_switch_details(
        interactive_stage,
        interactive_desktop,
        &current_thread_desktop_name(),
    );
    let fallback = desktop_name_for_interactive_stage(interactive_stage, interactive_desktop)
        .unwrap_or("Winlogon");
    if !desktop.bind(fallback) {
        let error = last_error();
        return Err(failure("switch_interactive_desktop_failed", error, details));
    }
    if !desktop.is_receiving_input() {
        return Err(failure(
            "switch_interactive_desktop_failed",
            ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION,
            details,
        ));
    }
    details.target_desktop = desktop.name().to_string();
    details.current_desktop = details.target_desktop.clone();
    Ok((desktop, details))
}

fn absolute_move_input(x: i32, y: i32) -> INPUT {
    // SAFETY: GetSystemMetrics has no preconditions.
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: normalize_absolute_mouse_coordinate(x, left, width),
                dy: normalize_absolute_mouse_coordinate(y, top, height),
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: INJECTED_MOUSE_INPUT_MARKER,
            },
        },
    }
}

/// `BuildMouseInputs`' click/wheel event; precise wheel flags (9/10) carry
/// the high-resolution delta instead of notches.
fn action_input(request: &SecureMouseRequest, action: MouseAction) -> INPUT {
    let mut dx = 0;
    let mut dy = 0;
    let mut mouse_data = 0u32;
    let flags = match action {
        MouseAction::RelativeMove => {
            dx = request.x;
            dy = request.y;
            MOUSEEVENTF_MOVE
        }
        MouseAction::LeftDown => MOUSEEVENTF_LEFTDOWN,
        MouseAction::LeftUp => MOUSEEVENTF_LEFTUP,
        MouseAction::RightDown => MOUSEEVENTF_RIGHTDOWN,
        MouseAction::RightUp => MOUSEEVENTF_RIGHTUP,
        MouseAction::MiddleDown => MOUSEEVENTF_MIDDLEDOWN,
        MouseAction::MiddleUp => MOUSEEVENTF_MIDDLEUP,
        MouseAction::Wheel {
            horizontal,
            precise,
        } => {
            mouse_data = if precise {
                request.wheel as u32
            } else {
                (request.wheel as u32).wrapping_mul(WHEEL_DELTA)
            };
            if horizontal {
                MOUSEEVENTF_HWHEEL
            } else {
                MOUSEEVENTF_WHEEL
            }
        }
    };
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_MOUSE_INPUT_MARKER,
            },
        },
    }
}

pub fn inject_keyboard(command: &SecureKeyboardCommand) -> SecureInputResult {
    let (_desktop, details) = match ensure_thread_interactive_desktop(
        &command.interactive_stage,
        &command.interactive_desktop,
    ) {
        Ok(pair) => pair,
        Err(failure) => return failure,
    };
    let plan = build_windows_keyboard_input_from_command(
        command.key_code as u32,
        command.is_down,
        command.scan_code,
        command.extended,
    );
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: plan.vk,
                wScan: plan.scan,
                dwFlags: plan.flags,
                time: 0,
                dwExtraInfo: INJECTED_KEYBOARD_INPUT_MARKER,
            },
        },
    };
    // SAFETY: SetLastError has no preconditions.
    unsafe { SetLastError(ERROR_SUCCESS) };
    // SAFETY: one initialized INPUT is passed with its exact size.
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    if sent != 1 {
        return failure("send_input_failed", last_error(), details);
    }
    SecureInputResult::success(details)
}

pub fn inject_mouse(request: &SecureMouseRequest) -> SecureInputResult {
    let (_desktop, details) = match ensure_thread_interactive_desktop(
        &request.interactive_stage,
        &request.interactive_desktop,
    ) {
        Ok(pair) => pair,
        Err(failure) => return failure,
    };
    let Some(plan) = mouse_plan(request.relative, request.flag) else {
        return failure("invalid_mouse_flag", ERROR_INVALID_PARAMETER, details);
    };
    let mut inputs = Vec::with_capacity(2);
    if plan.absolute_move {
        inputs.push(absolute_move_input(request.x, request.y));
    }
    if let Some(action) = plan.action {
        inputs.push(action_input(request, action));
    }
    // SAFETY: SetLastError has no preconditions.
    unsafe { SetLastError(ERROR_SUCCESS) };
    let count = inputs.len() as u32;
    // SAFETY: the vector holds exactly `count` initialized INPUTs.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent != count {
        return failure("send_input_failed", last_error(), details);
    }
    SecureInputResult::success(details)
}

pub fn inject_text(request: &SecureTextInputRequest) -> SecureInputResult {
    let Some(inputs) = build_text_inputs(&request.text) else {
        let details = desktop_switch_details(
            &request.stage,
            &request.desktop,
            &current_thread_desktop_name(),
        );
        return SecureInputResult::failure("invalid_text_input", ERROR_INVALID_PARAMETER, details);
    };
    let (_desktop, details) =
        match ensure_thread_interactive_desktop(&request.stage, &request.desktop) {
            Ok(pair) => pair,
            Err(failure) => return failure,
        };
    let sent = send_text_inputs(&inputs);
    if sent != inputs.len() as u32 {
        let error = last_error();
        return failure(
            "send_input_failed",
            if error == ERROR_SUCCESS {
                ERROR_GEN_FAILURE
            } else {
                error
            },
            details,
        );
    }
    SecureInputResult::success(details)
}
