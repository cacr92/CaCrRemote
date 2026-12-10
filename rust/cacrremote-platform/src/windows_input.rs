//! Portable Windows input policy, from `platform/windows/input`.
//!
//! Cursor shape mapping, hidden-reason classification, absolute coordinate
//! math and locked-pointer motion compile and are tested on every host; the
//! Win32 sampling and injection stay in the Windows backend.

use std::time::{Duration, Instant};

use cacrremote_wire::cursor::{CursorHiddenReason, CursorRenderMode, RemoteCursorShape};
use cacrremote_wire::remote_action::{TouchContact, TouchPhase, PEN_BARREL, PEN_ERASER};

/// The system cursors `ShapeFromWindowsCursor` compares against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SystemCursor {
    Help,
    Hand,
    AppStarting,
    Wait,
    Cross,
    IBeam,
    No,
    SizeAll,
    SizeWe,
    SizeNs,
    SizeNeSw,
    SizeNwSe,
    UpArrow,
    #[default]
    Other,
}

/// `ShapeFromWindowsCursor`: the backend maps the handle to `SystemCursor`.
pub fn shape_from_system_cursor(cursor: SystemCursor) -> RemoteCursorShape {
    use RemoteCursorShape as Shape;
    match cursor {
        SystemCursor::Help => Shape::Help,
        SystemCursor::Hand => Shape::Pointer,
        SystemCursor::AppStarting => Shape::Progress,
        SystemCursor::Wait => Shape::Wait,
        SystemCursor::Cross => Shape::Crosshair,
        SystemCursor::IBeam => Shape::Text,
        SystemCursor::No => Shape::NotAllowed,
        SystemCursor::SizeAll => Shape::Move,
        SystemCursor::SizeWe => Shape::EwResize,
        SystemCursor::SizeNs => Shape::NsResize,
        SystemCursor::SizeNeSw => Shape::NeswResize,
        SystemCursor::SizeNwSe => Shape::NwseResize,
        SystemCursor::UpArrow => Shape::NResize,
        SystemCursor::Other => Shape::Default,
    }
}

/// The cursor fields a sample publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorSample {
    pub render_mode: CursorRenderMode,
    pub visible: bool,
    pub shape: RemoteCursorShape,
    pub hidden_reason: CursorHiddenReason,
}

/// `WindowsCursorState::Sample`.
pub fn sample_cursor(
    showing: bool,
    suppressed: bool,
    embedded: bool,
    shape: SystemCursor,
    no_pointing_device: bool,
) -> CursorSample {
    let render_mode = if embedded {
        CursorRenderMode::Embedded
    } else if showing {
        CursorRenderMode::Separate
    } else {
        CursorRenderMode::Hidden
    };
    let visible = render_mode == CursorRenderMode::Separate;
    let hidden_reason = if !showing && !embedded {
        if suppressed {
            CursorHiddenReason::SystemSuppressed
        } else if no_pointing_device {
            CursorHiddenReason::NoPointingDevice
        } else {
            CursorHiddenReason::SystemHidden
        }
    } else {
        CursorHiddenReason::Unspecified
    };
    CursorSample {
        render_mode,
        visible,
        shape: if visible {
            shape_from_system_cursor(shape)
        } else {
            RemoteCursorShape::None
        },
        hidden_reason,
    }
}

/// `ShapeFromWindowsCursor`: compare the handle with the system cursors.
#[cfg(windows)]
pub fn system_cursor_of(
    cursor: windows_sys::Win32::UI::WindowsAndMessaging::HCURSOR,
) -> SystemCursor {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadCursorW, IDC_APPSTARTING, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO,
        IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_UPARROW, IDC_WAIT,
    };

    if cursor.is_null() {
        return SystemCursor::Other;
    }
    let is_system = |resource: *const u16| {
        // SAFETY: system cursor resources live for the process lifetime.
        !resource.is_null() && cursor == unsafe { LoadCursorW(std::ptr::null_mut(), resource) }
    };
    if is_system(IDC_HELP) {
        SystemCursor::Help
    } else if is_system(IDC_HAND) {
        SystemCursor::Hand
    } else if is_system(IDC_APPSTARTING) {
        SystemCursor::AppStarting
    } else if is_system(IDC_WAIT) {
        SystemCursor::Wait
    } else if is_system(IDC_CROSS) {
        SystemCursor::Cross
    } else if is_system(IDC_IBEAM) {
        SystemCursor::IBeam
    } else if is_system(IDC_NO) {
        SystemCursor::No
    } else if is_system(IDC_SIZEALL) {
        SystemCursor::SizeAll
    } else if is_system(IDC_SIZEWE) {
        SystemCursor::SizeWe
    } else if is_system(IDC_SIZENS) {
        SystemCursor::SizeNs
    } else if is_system(IDC_SIZENESW) {
        SystemCursor::SizeNeSw
    } else if is_system(IDC_SIZENWSE) {
        SystemCursor::SizeNwSe
    } else if is_system(IDC_UPARROW) {
        SystemCursor::UpArrow
    } else {
        SystemCursor::Other
    }
}

/// `WindowsCursorState::DetectDeviceAbsence`: no mouse and no Raw Input
/// pointing device. Query failures and RDP keep the locator disabled.
#[cfg(windows)]
pub fn detect_device_absence() -> bool {
    use windows_sys::Win32::UI::Input::{GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEMOUSE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_MOUSEPRESENT, SM_REMOTESESSION,
    };

    // SAFETY: both metrics have no preconditions.
    unsafe {
        if GetSystemMetrics(SM_MOUSEPRESENT) != 0 || GetSystemMetrics(SM_REMOTESESSION) != 0 {
            return false;
        }
    }
    let mut count = 0u32;
    // SAFETY: a null list asks only for the device count.
    if unsafe {
        GetRawInputDeviceList(
            std::ptr::null_mut(),
            &mut count,
            std::mem::size_of::<RAWINPUTDEVICELIST>() as u32,
        )
    } == u32::MAX
        || count > 4096
    {
        return false;
    }
    if count == 0 {
        return true;
    }
    let mut devices: Vec<RAWINPUTDEVICELIST> = (0..count)
        // SAFETY: all-zero is a valid RAWINPUTDEVICELIST.
        .map(|_| unsafe { std::mem::zeroed() })
        .collect();
    // SAFETY: the buffer holds `count` writable entries.
    let read = unsafe {
        GetRawInputDeviceList(
            devices.as_mut_ptr(),
            &mut count,
            std::mem::size_of::<RAWINPUTDEVICELIST>() as u32,
        )
    };
    if read == u32::MAX || read > devices.len() as u32 {
        return false;
    }
    !devices[..read as usize]
        .iter()
        .any(|device| device.dwType == RIM_TYPEMOUSE)
}

/// `WindowsCursorState::NoPointingDevice`: at most one probe per second and
/// two consecutive absent observations.
#[derive(Debug, Default)]
pub struct NoPointingDeviceProbe {
    absent_before: bool,
    absence_confirmed: bool,
    next_check: Option<Instant>,
}

impl NoPointingDeviceProbe {
    pub fn confirmed(&mut self, now: Instant, mut detect_absence: impl FnMut() -> bool) -> bool {
        if self.next_check.is_some_and(|next| now < next) {
            return self.absence_confirmed;
        }
        self.next_check = Some(now + Duration::from_secs(1));
        let absent = detect_absence();
        self.absence_confirmed = absent && self.absent_before;
        self.absent_before = absent;
        self.absence_confirmed
    }
}

/// Largest relative displacement accepted from one packet, in host pixels.
pub const MAX_RELATIVE_MOUSE_DELTA: f32 = 10_000.0;

/// `MouseDisplayCoordinate`: the upper endpoint stays on the last pixel.
pub fn mouse_display_coordinate(value: f32, origin: i32, size: i32) -> i32 {
    let offset = (value.clamp(0.0, 1.0) * size as f32) as i32;
    origin + offset.min(size - 1)
}

/// `NormalizeAbsoluteMouseCoordinate`: the first 16-bit value that lands on
/// this virtual-desktop pixel.
pub fn normalize_absolute_mouse_coordinate(value: i32, origin: i32, size: i32) -> i32 {
    if size <= 1 {
        return 0;
    }
    let pixel = (i64::from(value) - i64::from(origin)).clamp(0, i64::from(size) - 1);
    (65_535i64.min((pixel * 65_536 + i64::from(size) - 1) / i64::from(size))) as i32
}

/// `POINTER_FLAG_*` bits the synthetic-pointer records carry.
pub const POINTER_FLAG_INRANGE: u32 = 0x0000_0002;
pub const POINTER_FLAG_INCONTACT: u32 = 0x0000_0004;
pub const POINTER_FLAG_CANCELED: u32 = 0x0000_8000;
pub const POINTER_FLAG_DOWN: u32 = 0x0001_0000;
pub const POINTER_FLAG_UPDATE: u32 = 0x0002_0000;
pub const POINTER_FLAG_UP: u32 = 0x0004_0000;

/// Half-size of the contact rectangle reported to Windows, in pixels.
pub const TOUCH_CONTACT_RADIUS: i32 = 2;
pub const MAX_TOUCH_PRESSURE: u32 = 1024;

/// One synthetic pointer, detached from the Win32 records so the mapping is
/// tested on every host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowsPointer {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub flags: u32,
    pub pressure: u32,
    pub pen: bool,
    pub tilt: (i32, i32),
    pub eraser: bool,
    pub barrel: bool,
}

/// `TouchContact` to a synthetic pointer in display pixels; `None` rejects a
/// position or id the injector cannot represent.
pub fn windows_touch_point(
    contact: &TouchContact,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> Option<WindowsPointer> {
    if width <= 0 || height <= 0 || !contact.x.is_finite() || !contact.y.is_finite() {
        return None;
    }
    // Windows uses 0 for "no pointer id".
    let id = u32::try_from(contact.id).ok()?.checked_add(1)?;
    let flags = match contact.phase {
        TouchPhase::Down => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        TouchPhase::Move | TouchPhase::Stationary => {
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        }
        TouchPhase::Up => POINTER_FLAG_UP,
        TouchPhase::Cancel => POINTER_FLAG_UP | POINTER_FLAG_CANCELED,
    };
    let (pressure, tilt, eraser, barrel) = match contact.pen {
        Some(pen) => (
            scale_pressure(pen.pressure),
            (pen.tilt_x.clamp(-90, 90), pen.tilt_y.clamp(-90, 90)),
            pen.flags & PEN_ERASER != 0,
            pen.flags & PEN_BARREL != 0,
        ),
        None => (MAX_TOUCH_PRESSURE, (0, 0), false, false),
    };
    Some(WindowsPointer {
        id,
        x: mouse_display_coordinate(contact.x, origin_x, width),
        y: mouse_display_coordinate(contact.y, origin_y, height),
        flags,
        pressure,
        pen: contact.pen.is_some(),
        tilt,
        eraser,
        barrel,
    })
}

fn scale_pressure(pressure: f32) -> u32 {
    if pressure.is_finite() {
        (pressure.clamp(0.0, 1.0) * MAX_TOUCH_PRESSURE as f32).round() as u32
    } else {
        0
    }
}

/// `LockedMouseMotion`: a hidden pointer confined to one pixel converts the
/// absolute position into displacement for the same window and monitor.
#[derive(Debug, Default)]
pub struct LockedMouseMotion {
    window: Option<usize>,
    bounds: Option<(i32, i32, i32, i32)>,
    previous: (i32, i32),
}

impl LockedMouseMotion {
    #[expect(clippy::too_many_arguments, reason = "mirrors the C++ signature")]
    pub fn translate(
        &mut self,
        x: f32,
        y: f32,
        moving: bool,
        foreground: Option<usize>,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> (f32, f32) {
        let bounds = (left, top, left + width, top + height);
        let point = (
            (x.clamp(0.0, 1.0) * (width - 1) as f32).round() as i32,
            (y.clamp(0.0, 1.0) * (height - 1) as f32).round() as i32,
        );
        let delta = if moving && self.window == foreground && self.bounds == Some(bounds) {
            (
                (point.0 - self.previous.0) as f32,
                (point.1 - self.previous.1) as f32,
            )
        } else {
            (0.0, 0.0)
        };
        self.window = foreground;
        self.bounds = Some(bounds);
        self.previous = point;
        delta
    }
}

/// Virtual keys injected with their logical VK, not a scan code, so Windows
/// keeps the left/right distinction the controller observed.
pub fn prefer_side_specific_vk_injection(key_code: u32) -> bool {
    matches!(
        key_code,
        0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0x5B | 0x5C
    )
}

/// `LookupWindowsKeyMetadataFromVk`: explicit extended scan metadata for the
/// navigation, keypad and modifier keys whose E0 prefix MapVirtualKey lacks.
pub fn key_metadata_from_vk(key_code: u32) -> Option<(u32, bool)> {
    Some(match key_code {
        0x21 => (0x49, true), // Page Up
        0x22 => (0x51, true), // Page Down
        0x23 => (0x4F, true), // End
        0x24 => (0x47, true), // Home
        0x25 => (0x4B, true), // Left arrow
        0x26 => (0x48, true), // Up arrow
        0x27 => (0x4D, true), // Right arrow
        0x28 => (0x50, true), // Down arrow
        0x2D => (0x52, true), // Insert
        0x2E => (0x53, true), // Delete
        0x6F => (0x35, true), // Numpad /
        0xA3 => (0x1D, true), // Right Ctrl
        0xA5 => (0x38, true), // Right Alt
        0x5B => (0x5B, true), // Left Win
        0x5C => (0x5C, true), // Right Win
        _ => return None,
    })
}

/// `KEYBDINPUT` fields before SendInput. `dwFlags` uses the Win32
/// `KEYEVENTF_*` bit values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowsKeyboardInput {
    pub vk: u16,
    pub scan: u16,
    pub flags: u32,
}

pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;
pub const KEYEVENTF_SCANCODE: u32 = 0x0008;

/// `BuildWindowsKeyboardInput`: `resolved_scan_code` is the metadata lookup or
/// `MapVirtualKeyW` result the backend supplies for a missing scan code.
pub fn build_windows_keyboard_input(
    key_code: u32,
    is_down: bool,
    scan_code: u32,
    extended: bool,
    resolved_scan_code: u32,
) -> WindowsKeyboardInput {
    let mut input = WindowsKeyboardInput {
        vk: key_code as u16,
        scan: 0,
        flags: if is_down { 0 } else { KEYEVENTF_KEYUP },
    };
    if key_code == 0xE7 {
        // VK_PACKET carries a UTF-16 unit in the controller's scan code.
        input.vk = 0;
        input.scan = scan_code as u16;
        input.flags |= KEYEVENTF_UNICODE;
        return input;
    }
    if key_code == 0x90 {
        // SendInput does not toggle Num Lock from a scan-only event.
        input.scan = 0x45;
        input.flags |= KEYEVENTF_EXTENDEDKEY;
        return input;
    }
    let resolved = if scan_code != 0 {
        (scan_code & 0xFF) | if extended { 0xE000 } else { 0 }
    } else {
        resolved_scan_code
    };
    input.scan = (resolved & 0xFF) as u16;
    if resolved & 0xFF00 != 0 {
        input.flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if (scan_code != 0 || resolved_scan_code != 0) && !prefer_side_specific_vk_injection(key_code) {
        input.vk = 0;
        input.flags |= KEYEVENTF_SCANCODE;
    }
    input
}

/// `BuildWindowsKeyboardInput` without a pre-resolved scan code; the secure
/// input helper forwards raw controller metadata.
#[cfg(target_os = "windows")]
pub fn build_windows_keyboard_input_from_command(
    key_code: u32,
    is_down: bool,
    scan_code: u32,
    extended: bool,
) -> WindowsKeyboardInput {
    let (scan_code, extended) = if scan_code == 0 {
        match key_metadata_from_vk(key_code) {
            Some((scan_code, extended)) => (scan_code, extended),
            None => (0, extended),
        }
    } else {
        (scan_code, extended)
    };
    let resolved_scan_code = if scan_code != 0 {
        (scan_code & 0xFF) | if extended { 0xE000 } else { 0 }
    } else {
        // SAFETY: a pure lookup for the given virtual key.
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW(
                key_code,
                windows_sys::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC_EX,
            )
        }
    };
    build_windows_keyboard_input(key_code, is_down, scan_code, extended, resolved_scan_code)
}

/// One event of `BuildWindowsTextInputs`; the backend sends a down/up pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsTextInputKey {
    Unicode(u16),
    Virtual(u16),
}

/// Validates committed text and turns it into Win32 key events: newlines and
/// tabs become virtual keys, everything else a `KEYEVENTF_UNICODE` unit.
pub fn windows_text_input_keys(text: &str) -> Option<Vec<WindowsTextInputKey>> {
    const MAX_TEXT_INPUT_BYTES: usize = 16 * 1024;
    if text.is_empty() || text.len() > MAX_TEXT_INPUT_BYTES || text.as_bytes().contains(&0) {
        return None;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut keys = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        match unit {
            0x0D => {
                keys.push(WindowsTextInputKey::Virtual(0x0D));
                if units.get(index + 1) == Some(&0x0A) {
                    index += 1;
                }
            }
            0x0A => keys.push(WindowsTextInputKey::Virtual(0x0D)),
            0x09 => keys.push(WindowsTextInputKey::Virtual(0x09)),
            _ => keys.push(WindowsTextInputKey::Unicode(unit)),
        }
        index += 1;
    }
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::remote_action::PenSample;

    #[test]
    fn every_system_cursor_maps_to_a_wire_shape() {
        assert_eq!(
            shape_from_system_cursor(SystemCursor::Hand),
            RemoteCursorShape::Pointer
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::SizeWe),
            RemoteCursorShape::EwResize
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::SizeNeSw),
            RemoteCursorShape::NeswResize
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::Other),
            RemoteCursorShape::Default
        );
    }

    #[test]
    fn cursor_samples_explain_why_a_cursor_is_missing() {
        let visible = sample_cursor(true, false, false, SystemCursor::Hand, false);
        assert_eq!(visible.render_mode, CursorRenderMode::Separate);
        assert!(visible.visible);
        assert_eq!(visible.shape, RemoteCursorShape::Pointer);
        assert_eq!(visible.hidden_reason, CursorHiddenReason::Unspecified);

        let suppressed = sample_cursor(false, true, false, SystemCursor::Hand, true);
        assert_eq!(suppressed.render_mode, CursorRenderMode::Hidden);
        assert!(!suppressed.visible);
        assert_eq!(suppressed.shape, RemoteCursorShape::None);
        assert_eq!(
            suppressed.hidden_reason,
            CursorHiddenReason::SystemSuppressed
        );

        let absent = sample_cursor(false, false, false, SystemCursor::Other, true);
        assert_eq!(absent.hidden_reason, CursorHiddenReason::NoPointingDevice);
        let hidden = sample_cursor(false, false, false, SystemCursor::Other, false);
        assert_eq!(hidden.hidden_reason, CursorHiddenReason::SystemHidden);

        // An embedded cursor is part of the frame and never a hidden reason.
        let embedded = sample_cursor(false, true, true, SystemCursor::Wait, true);
        assert_eq!(embedded.render_mode, CursorRenderMode::Embedded);
        assert_eq!(embedded.hidden_reason, CursorHiddenReason::Unspecified);
    }

    #[test]
    fn absent_devices_need_two_probes_a_second_apart() {
        let start = Instant::now();
        let mut probe = NoPointingDeviceProbe::default();
        let calls = std::cell::Cell::new(0);
        let mut detect = || {
            calls.set(calls.get() + 1);
            true
        };
        assert!(!probe.confirmed(start, &mut detect));
        // The throttle reuses the answer without probing again.
        assert!(!probe.confirmed(start + Duration::from_millis(500), &mut detect));
        assert_eq!(calls.get(), 1);
        assert!(probe.confirmed(start + Duration::from_secs(1), &mut detect));
        assert_eq!(calls.get(), 2);
        // One present observation breaks the streak.
        assert!(!probe.confirmed(start + Duration::from_secs(2), || false));
        assert!(!probe.confirmed(start + Duration::from_secs(3), || true));
        assert!(probe.confirmed(start + Duration::from_secs(4), || true));
    }

    #[test]
    fn absolute_coordinates_stay_inside_the_monitor() {
        assert_eq!(mouse_display_coordinate(0.0, 100, 200), 100);
        assert_eq!(mouse_display_coordinate(1.0, 100, 200), 299);
        assert_eq!(mouse_display_coordinate(-1.0, 0, 200), 0);
        assert_eq!(mouse_display_coordinate(2.0, 0, 200), 199);

        assert_eq!(normalize_absolute_mouse_coordinate(0, 0, 1), 0);
        assert_eq!(normalize_absolute_mouse_coordinate(0, 0, 1920), 0);
        // The last pixel needs the first coordinate that maps back to it.
        assert_eq!(normalize_absolute_mouse_coordinate(1919, 0, 1920), 65_502);
        let middle = 960;
        let encoded = normalize_absolute_mouse_coordinate(middle, 0, 1920);
        assert_eq!((encoded * 1920) / 65_536, middle);
        assert_eq!(
            normalize_absolute_mouse_coordinate(0, 100, 200),
            0,
            "coordinates before the origin clamp to its first pixel"
        );
    }

    #[test]
    fn locked_motion_only_reports_deltas_for_the_same_window_and_monitor() {
        let mut motion = LockedMouseMotion::default();
        assert_eq!(
            motion.translate(0.0, 0.0, true, Some(7), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        assert_eq!(
            motion.translate(0.5, 0.5, true, Some(7), 0, 0, 100, 50),
            (50.0, 25.0)
        );
        // Another window resets the anchor.
        assert_eq!(
            motion.translate(0.6, 0.5, true, Some(8), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        assert_eq!(
            motion.translate(0.7, 0.5, true, Some(8), 0, 0, 100, 50),
            (10.0, 0.0)
        );
        // A non-move sample keeps the anchor but sends no delta.
        assert_eq!(
            motion.translate(0.8, 0.5, false, Some(8), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        // Moving to another monitor also resets.
        assert_eq!(
            motion.translate(0.8, 0.5, true, Some(8), 100, 0, 100, 50),
            (0.0, 0.0)
        );
    }

    #[test]
    fn extended_navigation_keys_keep_their_scan_metadata() {
        assert_eq!(key_metadata_from_vk(0x21), Some((0x49, true)));
        assert_eq!(key_metadata_from_vk(0x2E), Some((0x53, true)));
        assert_eq!(key_metadata_from_vk(0x6F), Some((0x35, true)));
        assert_eq!(key_metadata_from_vk(0x5C), Some((0x5C, true)));
        assert_eq!(key_metadata_from_vk(0x41), None);
        for key in [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C] {
            assert!(prefer_side_specific_vk_injection(key));
        }
        assert!(!prefer_side_specific_vk_injection(0x41));
    }

    #[test]
    fn keyboard_inputs_match_the_windows_rules() {
        // A letter uses its scan code, so SendInput runs the layout mapping.
        let letter = build_windows_keyboard_input(0x41, true, 0x1E, false, 0);
        assert_eq!(
            letter,
            WindowsKeyboardInput {
                vk: 0,
                scan: 0x1E,
                flags: KEYEVENTF_SCANCODE
            }
        );
        // Side-specific modifiers keep the virtual key.
        let shift = build_windows_keyboard_input(0xA0, false, 0x2A, false, 0);
        assert_eq!(
            shift,
            WindowsKeyboardInput {
                vk: 0xA0,
                scan: 0x2A,
                flags: KEYEVENTF_KEYUP
            }
        );
        // Extended keys set the E0 flag; missing scans fall back to the lookup.
        let left = build_windows_keyboard_input(0x25, true, 0, false, 0xE04B);
        assert_eq!(
            left,
            WindowsKeyboardInput {
                vk: 0,
                scan: 0x4B,
                flags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_SCANCODE
            }
        );
        // VK_PACKET carries a UTF-16 unit, and Num Lock needs its explicit scan.
        assert_eq!(
            build_windows_keyboard_input(0xE7, true, 0x4F60, false, 0),
            WindowsKeyboardInput {
                vk: 0,
                scan: 0x4F60,
                flags: KEYEVENTF_UNICODE
            }
        );
        assert_eq!(
            build_windows_keyboard_input(0x90, true, 0, false, 0),
            WindowsKeyboardInput {
                vk: 0x90,
                scan: 0x45,
                flags: KEYEVENTF_EXTENDEDKEY
            }
        );
    }

    #[test]
    fn committed_text_becomes_unicode_and_control_events() {
        assert_eq!(
            windows_text_input_keys("A\r\n\n\t"),
            Some(vec![
                WindowsTextInputKey::Unicode(b'A' as u16),
                WindowsTextInputKey::Virtual(0x0D),
                WindowsTextInputKey::Virtual(0x0D),
                WindowsTextInputKey::Virtual(0x09),
            ])
        );
        // A surrogate pair stays two UTF-16 units.
        assert_eq!(
            windows_text_input_keys("😀"),
            Some(vec![
                WindowsTextInputKey::Unicode(0xD83D),
                WindowsTextInputKey::Unicode(0xDE00),
            ])
        );
        assert_eq!(windows_text_input_keys(""), None);
        assert_eq!(windows_text_input_keys("a\0b"), None);
        assert_eq!(windows_text_input_keys(&"a".repeat(16 * 1024 + 1)), None);
    }

    fn contact(id: i32, phase: TouchPhase, x: f32, y: f32) -> TouchContact {
        TouchContact {
            id,
            phase,
            x,
            y,
            pen: None,
        }
    }

    #[test]
    fn touch_phases_map_to_pointer_flags() {
        let flags = |phase| {
            windows_touch_point(&contact(0, phase, 0.5, 0.5), 0, 0, 100, 100)
                .expect("valid")
                .flags
        };
        assert_eq!(
            flags(TouchPhase::Down),
            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        );
        assert_eq!(
            flags(TouchPhase::Move),
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        );
        assert_eq!(flags(TouchPhase::Up), POINTER_FLAG_UP);
        assert_eq!(
            flags(TouchPhase::Cancel),
            POINTER_FLAG_UP | POINTER_FLAG_CANCELED
        );
    }

    #[test]
    fn touch_points_use_display_pixels_and_full_pressure() {
        let point =
            windows_touch_point(&contact(0, TouchPhase::Down, 0.5, 0.25), 100, 200, 800, 600)
                .expect("valid");
        assert_eq!((point.x, point.y), (500, 350));
        // The wire id starts at zero; Windows reserves zero.
        assert_eq!(point.id, 1);
        assert_eq!(point.pressure, MAX_TOUCH_PRESSURE);
        assert!(!point.pen);
        // The far edge stays on the last pixel.
        let edge = windows_touch_point(&contact(0, TouchPhase::Move, 1.0, 1.0), 0, 0, 800, 600)
            .expect("valid");
        assert_eq!((edge.x, edge.y), (799, 599));
    }

    #[test]
    fn pen_samples_keep_pressure_tilt_and_button_flags() {
        let mut pen = contact(3, TouchPhase::Down, 0.5, 0.5);
        pen.pen = Some(PenSample {
            pressure: 0.5,
            tilt_x: -120,
            tilt_y: 30,
            flags: PEN_BARREL | PEN_ERASER,
        });
        let point = windows_touch_point(&pen, 0, 0, 100, 100).expect("valid");
        assert!(point.pen);
        assert_eq!(point.id, 4);
        assert_eq!(point.pressure, 512);
        assert_eq!(point.tilt, (-90, 30));
        assert!(point.barrel && point.eraser);
    }

    #[test]
    fn impossible_contacts_are_rejected() {
        assert!(
            windows_touch_point(&contact(0, TouchPhase::Down, f32::NAN, 0.5), 0, 0, 100, 100)
                .is_none()
        );
        assert!(
            windows_touch_point(&contact(-1, TouchPhase::Down, 0.5, 0.5), 0, 0, 100, 100).is_none()
        );
        assert!(
            windows_touch_point(&contact(0, TouchPhase::Down, 0.5, 0.5), 0, 0, 0, 100).is_none()
        );
    }
}
