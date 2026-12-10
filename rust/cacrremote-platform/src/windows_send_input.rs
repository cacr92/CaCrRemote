//! Windows mouse, keyboard, text and native touch/pen injection, from
//! `apps/desktop/src/platform/windows/input/{mouse,keyboard,touch,pen}/*`.
//!
//! Touch and pen use synthetic pointer devices (`InjectSyntheticPointerInput`);
//! the rest use `SendInput`.
//!
//! Only the direct user-desktop path is ported: the host runs in the
//! interactive session, so a locked or non-default desktop rejects injection
//! instead of routing through the C++ service helper. Coordinates and key
//! translation reuse the portable policy in [`crate::windows_input`].

use std::mem::size_of;

use cacrremote_wire::remote_action::{
    Key, KeyFlag, Mouse, MouseFlag, TouchContact, MAX_TOUCH_CONTACTS,
};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC_EX, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows_sys::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_CHANGE_NONE, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_MASK_PRESSURE, PEN_MASK_TILT_X,
    PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_FLAG_NONE, TOUCH_MASK_CONTACTAREA,
    TOUCH_MASK_PRESSURE, WHEEL_DELTA,
};

use crate::windows_input::{
    build_windows_keyboard_input, key_metadata_from_vk, mouse_display_coordinate,
    normalize_absolute_mouse_coordinate, windows_text_input_keys, windows_touch_point,
    WindowsPointer, WindowsTextInputKey, MAX_RELATIVE_MOUSE_DELTA, POINTER_FLAG_CANCELED,
    POINTER_FLAG_UP, TOUCH_CONTACT_RADIUS,
};

/// `kInjectedKeyboardInputMarker`.
pub const INJECTED_KEYBOARD_INPUT_MARKER: usize = 0x4353_444B;
/// `kInjectedMouseInputMarker`.
pub const INJECTED_MOUSE_INPUT_MARKER: usize = 0x4353_444D;

/// Monitor bounds in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Injects remote input into the current user desktop.
pub struct WindowsInputInjector {
    displays: Vec<DisplayBounds>,
    pressed_buttons: u8,
    touch_device: Option<SyntheticDevice>,
    pen_device: Option<SyntheticDevice>,
    /// Contacts Windows still holds down, so a disconnect can lift them.
    active_touch: Vec<WindowsPointer>,
}

/// Owns a `HSYNTHETICPOINTERDEVICE`; `None` where the system is too old.
struct SyntheticDevice(usize);

impl SyntheticDevice {
    fn create(kind: POINTER_INPUT_TYPE, max_count: u32) -> Option<Self> {
        // SAFETY: the feedback mode is a plain enum value; null means the
        // system has no synthetic pointer support.
        let handle =
            unsafe { CreateSyntheticPointerDevice(kind, max_count, POINTER_FEEDBACK_NONE) };
        (!handle.is_null()).then_some(Self(handle as usize))
    }

    fn handle(&self) -> HSYNTHETICPOINTERDEVICE {
        self.0 as HSYNTHETICPOINTERDEVICE
    }
}

impl Drop for SyntheticDevice {
    fn drop(&mut self) {
        // SAFETY: the handle was created once by `create` and is dropped once.
        unsafe { DestroySyntheticPointerDevice(self.handle()) };
    }
}

/// Whether the host can inject native touch at all; callers advertise the
/// capability from this instead of the OS version.
pub fn native_touch_available() -> bool {
    SyntheticDevice::create(PT_TOUCH, MAX_TOUCH_CONTACTS as u32).is_some()
}

impl WindowsInputInjector {
    pub fn new(displays: Vec<DisplayBounds>) -> Self {
        Self {
            displays,
            pressed_buttons: 0,
            touch_device: SyntheticDevice::create(PT_TOUCH, MAX_TOUCH_CONTACTS as u32),
            pen_device: SyntheticDevice::create(PT_PEN, 1),
            active_touch: Vec::new(),
        }
    }

    /// Ignores an empty update, like `UpdateDisplayInfoList`.
    pub fn set_displays(&mut self, displays: Vec<DisplayBounds>) {
        if !displays.is_empty() {
            self.displays = displays;
        }
    }

    pub fn pressed_buttons(&self) -> u8 {
        self.pressed_buttons
    }

    fn display(&self, index: i32) -> Option<DisplayBounds> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.displays.get(index).copied())
    }

    /// `SendMouseCommand`; returns false when the event could not be injected.
    pub fn send_mouse(&mut self, mouse: &Mouse, display_index: i32) -> bool {
        if !mouse.x.is_finite() || !mouse.y.is_finite() {
            return false;
        }
        let Some(display) = self.display(display_index) else {
            return false;
        };
        if display.width <= 0 || display.height <= 0 {
            return false;
        }

        let mut dx = 0i32;
        let mut dy = 0i32;
        let mut mouse_data = 0u32;
        let mut flags = 0u32;
        if mouse.relative {
            if mouse.flag == MouseFlag::Move {
                if !mouse.dx.is_finite() || !mouse.dy.is_finite() {
                    return false;
                }
                dx = clamp_relative(mouse.dx);
                dy = clamp_relative(mouse.dy);
                flags = MOUSEEVENTF_MOVE;
            }
        } else {
            dx = mouse_display_coordinate(mouse.x, display.x, display.width);
            dy = mouse_display_coordinate(mouse.y, display.y, display.height);
        }

        flags |= match mouse.flag {
            MouseFlag::LeftDown => MOUSEEVENTF_LEFTDOWN,
            MouseFlag::LeftUp => MOUSEEVENTF_LEFTUP,
            MouseFlag::RightDown => MOUSEEVENTF_RIGHTDOWN,
            MouseFlag::RightUp => MOUSEEVENTF_RIGHTUP,
            MouseFlag::MiddleDown => MOUSEEVENTF_MIDDLEDOWN,
            MouseFlag::MiddleUp => MOUSEEVENTF_MIDDLEUP,
            MouseFlag::WheelVertical => {
                mouse_data = wheel_data(mouse);
                MOUSEEVENTF_WHEEL
            }
            MouseFlag::WheelHorizontal => {
                mouse_data = wheel_data(mouse);
                MOUSEEVENTF_HWHEEL
            }
            MouseFlag::Move => 0,
        };

        if !mouse.relative {
            // SAFETY: plain system metrics query.
            let (left, top, width, height) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            if width <= 0 || height <= 0 {
                return false;
            }
            dx = normalize_absolute_mouse_coordinate(dx, left, width);
            dy = normalize_absolute_mouse_coordinate(dy, top, height);
            flags |= MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        }

        let input = INPUT {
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
        };
        // SAFETY: one initialized INPUT is passed with its exact size.
        if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
            return false;
        }
        if flags & MOUSEEVENTF_LEFTDOWN != 0 {
            self.pressed_buttons |= 1;
        }
        if flags & MOUSEEVENTF_RIGHTDOWN != 0 {
            self.pressed_buttons |= 2;
        }
        if flags & MOUSEEVENTF_MIDDLEDOWN != 0 {
            self.pressed_buttons |= 4;
        }
        if flags & MOUSEEVENTF_LEFTUP != 0 {
            self.pressed_buttons &= !1;
        }
        if flags & MOUSEEVENTF_RIGHTUP != 0 {
            self.pressed_buttons &= !2;
        }
        if flags & MOUSEEVENTF_MIDDLEUP != 0 {
            self.pressed_buttons &= !4;
        }
        true
    }

    /// `SendKeyboardCommand`; a key without a mapping is still a successful
    /// no-op, matching the macOS backend.
    pub fn send_key(&mut self, key: &Key) -> bool {
        let key_code = key.key_value as u32;
        let down = key.flag == KeyFlag::KeyDown;
        let (scan_code, extended) = if key.scan_code == 0 {
            match key_metadata_from_vk(key_code) {
                Some((scan_code, extended)) => (scan_code, extended),
                None => (0, key.extended),
            }
        } else {
            (key.scan_code, key.extended)
        };
        let resolved_scan_code = if scan_code != 0 {
            (scan_code & 0xFF) | if extended { 0xE000 } else { 0 }
        } else {
            // SAFETY: a pure lookup for the given virtual key.
            unsafe { MapVirtualKeyW(key_code, MAPVK_VK_TO_VSC_EX) }
        };
        let plan =
            build_windows_keyboard_input(key_code, down, scan_code, extended, resolved_scan_code);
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
        // SAFETY: one initialized INPUT is passed with its exact size.
        (unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) }) == 1
    }

    /// `SendTextCommand`: one batch keeps surrogate pairs and releases
    /// together; a partially sent batch releases its dangling down event.
    pub fn send_text(&mut self, text: &str) -> bool {
        let Some(keys) = windows_text_input_keys(text) else {
            return false;
        };
        let mut inputs = Vec::with_capacity(keys.len() * 2);
        for key in keys {
            let event = match key {
                WindowsTextInputKey::Unicode(unit) => KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: INJECTED_KEYBOARD_INPUT_MARKER,
                },
                WindowsTextInputKey::Virtual(key) => KEYBDINPUT {
                    wVk: key,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: INJECTED_KEYBOARD_INPUT_MARKER,
                },
            };
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: event },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        dwFlags: event.dwFlags | KEYEVENTF_KEYUP,
                        ..event
                    },
                },
            });
        }
        let count = inputs.len() as u32;
        // SAFETY: the vector holds exactly `count` initialized INPUTs.
        let sent = unsafe { SendInput(count, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent == count {
            return true;
        }
        if sent < count && sent % 2 != 0 {
            if let Some(release) = inputs.get(sent as usize) {
                // SAFETY: one remaining initialized INPUT is passed.
                unsafe { SendInput(1, release, size_of::<INPUT>() as i32) };
            }
        }
        false
    }

    /// `ReleasePressedButtons`: sends one event clearing every requested bit.
    pub fn release_mouse(&mut self, mask: u8) -> bool {
        let pressed = self.pressed_buttons & mask & 7;
        if pressed == 0 {
            return true;
        }
        let mut flags = 0u32;
        if pressed & 1 != 0 {
            flags |= MOUSEEVENTF_LEFTUP;
        }
        if pressed & 2 != 0 {
            flags |= MOUSEEVENTF_RIGHTUP;
        }
        if pressed & 4 != 0 {
            flags |= MOUSEEVENTF_MIDDLEUP;
        }
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: INJECTED_MOUSE_INPUT_MARKER,
                },
            },
        };
        // SAFETY: one initialized INPUT is passed with its exact size.
        if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
            return false;
        }
        self.pressed_buttons &= !pressed;
        true
    }

    pub fn release_all(&mut self) -> bool {
        // A disconnect leaves no contact behind for Windows to keep down.
        self.cancel_touch();
        self.release_mouse(7)
    }

    /// Injects one touch frame; an empty frame cancels the active gesture.
    pub fn send_touch(&mut self, contacts: &[TouchContact], display_index: i32) -> bool {
        if contacts.len() > MAX_TOUCH_CONTACTS {
            return false;
        }
        let Some(display) = self.display(display_index) else {
            return false;
        };
        if display.width <= 0 || display.height <= 0 {
            return false;
        }
        if contacts.is_empty() {
            self.cancel_touch();
            return true;
        }
        let mut points = Vec::with_capacity(contacts.len());
        for contact in contacts {
            let Some(point) =
                windows_touch_point(contact, display.x, display.y, display.width, display.height)
            else {
                return false;
            };
            points.push(point);
        }
        if !self.inject_pointers(&points) {
            return false;
        }
        for point in points {
            if point.flags & (POINTER_FLAG_UP | POINTER_FLAG_CANCELED) != 0 {
                self.active_touch
                    .retain(|active| active.id != point.id || active.pen != point.pen);
            } else if let Some(active) = self
                .active_touch
                .iter_mut()
                .find(|active| active.id == point.id && active.pen == point.pen)
            {
                *active = point;
            } else {
                self.active_touch.push(point);
            }
        }
        true
    }

    fn cancel_touch(&mut self) {
        if self.active_touch.is_empty() {
            return;
        }
        let points: Vec<WindowsPointer> = self
            .active_touch
            .drain(..)
            .map(|mut point| {
                point.flags = POINTER_FLAG_UP | POINTER_FLAG_CANCELED;
                point
            })
            .collect();
        let _ = self.inject_pointers(&points);
    }

    fn inject_pointers(&self, points: &[WindowsPointer]) -> bool {
        let mut injected = true;
        for pen in [false, true] {
            let records: Vec<POINTER_TYPE_INFO> = points
                .iter()
                .filter(|point| point.pen == pen)
                .map(pointer_record)
                .collect();
            if records.is_empty() {
                continue;
            }
            let device = if pen {
                &self.pen_device
            } else {
                &self.touch_device
            };
            let Some(device) = device else {
                injected = false;
                continue;
            };
            // SAFETY: the records are initialized and live for the call.
            let sent = unsafe {
                InjectSyntheticPointerInput(device.handle(), records.as_ptr(), records.len() as u32)
            };
            injected &= sent != 0;
        }
        injected
    }
}

fn pointer_record(point: &WindowsPointer) -> POINTER_TYPE_INFO {
    let pointer_info = windows_sys::Win32::UI::Input::Pointer::POINTER_INFO {
        pointerType: if point.pen { PT_PEN } else { PT_TOUCH },
        pointerId: point.id,
        frameId: 0,
        pointerFlags: point.flags,
        sourceDevice: std::ptr::null_mut(),
        hwndTarget: std::ptr::null_mut(),
        ptPixelLocation: POINT {
            x: point.x,
            y: point.y,
        },
        ptHimetricLocation: POINT { x: 0, y: 0 },
        ptPixelLocationRaw: POINT {
            x: point.x,
            y: point.y,
        },
        ptHimetricLocationRaw: POINT { x: 0, y: 0 },
        dwTime: 0,
        historyCount: 0,
        InputData: 0,
        dwKeyStates: 0,
        PerformanceCount: 0,
        ButtonChangeType: POINTER_CHANGE_NONE,
    };
    let contact = RECT {
        left: point.x - TOUCH_CONTACT_RADIUS,
        top: point.y - TOUCH_CONTACT_RADIUS,
        right: point.x + TOUCH_CONTACT_RADIUS,
        bottom: point.y + TOUCH_CONTACT_RADIUS,
    };
    let mut record = POINTER_TYPE_INFO {
        r#type: if point.pen { PT_PEN } else { PT_TOUCH },
        Anonymous: POINTER_TYPE_INFO_0 {
            touchInfo: POINTER_TOUCH_INFO {
                pointerInfo: pointer_info,
                touchFlags: TOUCH_FLAG_NONE,
                touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
                rcContact: contact,
                rcContactRaw: contact,
                orientation: 0,
                pressure: point.pressure,
            },
        },
    };
    if point.pen {
        record.Anonymous.penInfo = POINTER_PEN_INFO {
            pointerInfo: pointer_info,
            penFlags: u32::from(point.eraser) * PEN_FLAG_ERASER
                + u32::from(point.barrel) * PEN_FLAG_BARREL,
            penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
            pressure: point.pressure,
            rotation: 0,
            tiltX: point.tilt.0,
            tiltY: point.tilt.1,
        };
    }
    record
}

fn clamp_relative(value: f32) -> i32 {
    value
        .clamp(-MAX_RELATIVE_MOUSE_DELTA, MAX_RELATIVE_MOUSE_DELTA)
        .round() as i32
}

fn wheel_data(mouse: &Mouse) -> u32 {
    if mouse.wheel_delta != 0 {
        mouse.wheel_delta as u32
    } else {
        mouse.s.wrapping_mul(WHEEL_DELTA as i32) as u32
    }
}
