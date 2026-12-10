//! Windows display-mode selection, from
//! `platform/windows/screen_capturer/display_resolution_win.h`.
//!
//! A controller's request is checked against the modes the host announced,
//! applied with a dynamic (non-persistent) mode change, verified, and rolled
//! back on failure. The original mode is captured per display for restore.

use std::collections::BTreeMap;
use std::ffi::c_void;

use cacrremote_wire::display_resolution::{
    valid_display_resolution, DisplayResolution, DisplayResolutionInfo,
    MAX_DISPLAY_RESOLUTION_MODES, MAX_RESOLUTION_DISPLAYS,
};
use windows_sys::Win32::Foundation::POINTL;
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, CDS_TEST,
    DEVMODEW, DISPLAY_DEVICEW, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_DISPLAYFIXEDOUTPUT,
    DM_DISPLAYFLAGS, DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_INTERLACED, DM_PELSHEIGHT,
    DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS, MONITORINFO, MONITORINFOEXW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;

const MAX_DIMENSION: u32 = 32768;
const MAX_ENUMERATED_MODES: u32 = 16384;

fn zeroed_mode() -> DEVMODEW {
    // SAFETY: all zeroes is a valid bit pattern for this plain C struct.
    unsafe { std::mem::zeroed() }
}

fn enumerate(device: &[u16], index: u32) -> Option<DEVMODEW> {
    let mut mode = zeroed_mode();
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: `device` is NUL-terminated UTF-16 and `mode` is writable.
    (unsafe { EnumDisplaySettingsW(device.as_ptr(), index, &mut mode) } != 0).then_some(mode)
}

fn change(device: &[u16], mode: &DEVMODEW, flags: u32) -> i32 {
    // SAFETY: the device name and mode live for the call; no window or
    // parameters are needed for a display-only change.
    unsafe {
        ChangeDisplaySettingsExW(
            device.as_ptr(),
            mode,
            std::ptr::null_mut(),
            flags,
            std::ptr::null(),
        )
    }
}

fn orientation(mode: &DEVMODEW) -> (POINTL, u32, u32) {
    // SAFETY: the union arm read here is the one display modes populate.
    unsafe {
        (
            mode.Anonymous1.Anonymous2.dmPosition,
            mode.Anonymous1.Anonymous2.dmDisplayOrientation,
            mode.Anonymous1.Anonymous2.dmDisplayFixedOutput,
        )
    }
}

fn display_flags(mode: &DEVMODEW) -> u32 {
    // SAFETY: `dmDisplayFlags` is the legacy arm of the same union as `dmNup`.
    unsafe { mode.Anonymous2.dmDisplayFlags }
}

fn set_orientation(mode: &mut DEVMODEW, position: POINTL, orientation: u32, fixed_output: u32) {
    // Writing Copy union arms is safe; the module reads back the same arm.
    mode.Anonymous1.Anonymous2.dmPosition = position;
    mode.Anonymous1.Anonymous2.dmDisplayOrientation = orientation;
    mode.Anonymous1.Anonymous2.dmDisplayFixedOutput = fixed_output;
}

#[cfg(test)]
fn set_display_flags(mode: &mut DEVMODEW, flags: u32) {
    mode.Anonymous2.dmDisplayFlags = flags;
}

fn resolution(mode: &DEVMODEW) -> DisplayResolution {
    DisplayResolution {
        width: mode.dmPelsWidth as i32,
        height: mode.dmPelsHeight as i32,
    }
}

fn same_mode(left: &DEVMODEW, right: &DEVMODEW) -> bool {
    let (left_position, left_orientation, left_fixed) = orientation(left);
    let (right_position, right_orientation, right_fixed) = orientation(right);
    left.dmPelsWidth == right.dmPelsWidth
        && left.dmPelsHeight == right.dmPelsHeight
        && left.dmBitsPerPel == right.dmBitsPerPel
        && left.dmDisplayFrequency == right.dmDisplayFrequency
        && display_flags(left) == display_flags(right)
        && (right.dmFields & DM_DISPLAYORIENTATION == 0 || left_orientation == right_orientation)
        && (right.dmFields & DM_DISPLAYFIXEDOUTPUT == 0 || left_fixed == right_fixed)
        && (right.dmFields & DM_POSITION == 0
            || left_position.x == right_position.x && left_position.y == right_position.y)
}

/// `WindowsResolutionModes`: one mode per desktop size, nearest refresh rate
/// to the current mode, largest first.
fn resolution_modes(device: &[u16], current: &DEVMODEW) -> Vec<DEVMODEW> {
    let current_position = orientation(current);
    let mut modes: BTreeMap<(u32, u32), DEVMODEW> = BTreeMap::new();
    for index in 0..MAX_ENUMERATED_MODES {
        let Some(mut mode) = enumerate(device, index) else {
            break;
        };
        let size = resolution(&mode);
        if mode.dmBitsPerPel != current.dmBitsPerPel
            || display_flags(&mode) & DM_INTERLACED != 0
            || mode.dmPelsWidth > MAX_DIMENSION
            || mode.dmPelsHeight > MAX_DIMENSION
            || !valid_display_resolution(&size)
        {
            continue;
        }
        // Keep the desktop placement, orientation and scaling of the current
        // mode while changing only the resolution/refresh.
        set_orientation(
            &mut mode,
            current_position.0,
            current_position.1,
            current_position.2,
        );
        mode.dmFields = DM_PELSWIDTH
            | DM_PELSHEIGHT
            | DM_BITSPERPEL
            | DM_DISPLAYFLAGS
            | DM_DISPLAYFREQUENCY
            | (current.dmFields & (DM_POSITION | DM_DISPLAYORIENTATION | DM_DISPLAYFIXEDOUTPUT));
        let key = (mode.dmPelsWidth, mode.dmPelsHeight);
        let nearest =
            |frequency: u32| (i64::from(frequency) - i64::from(current.dmDisplayFrequency)).abs();
        match modes.get(&key) {
            Some(found)
                if nearest(found.dmDisplayFrequency) <= nearest(mode.dmDisplayFrequency) => {}
            _ => {
                modes.insert(key, mode);
            }
        }
    }
    modes
        .into_iter()
        .rev()
        .map(|(_, mode)| mode)
        .take(MAX_DISPLAY_RESOLUTION_MODES)
        .collect()
}

fn utf16z(value: &[u16]) -> Vec<u16> {
    let mut text = value.to_vec();
    if let Some(nul) = text.iter().position(|unit| *unit == 0) {
        text.truncate(nul);
    }
    text.push(0);
    text
}

fn utf16_to_string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

/// `ResolveWindowsResolutionDisplay`: monitor handle to device name and a
/// key that survives a mode change but not a different monitor on the output.
fn resolve(monitor: usize) -> Option<(Vec<u16>, String)> {
    let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `cbSize` matches the extended structure and it is writable.
    let ok = unsafe {
        GetMonitorInfoW(
            monitor as *mut c_void,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    };
    if ok == 0 {
        return None;
    }
    let device = utf16z(&info.szDevice);
    let mut target: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
    target.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
    // SAFETY: `device` is NUL-terminated and `target` is writable.
    let found = unsafe {
        EnumDisplayDevicesW(
            device.as_ptr(),
            0,
            &mut target,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
    };
    if found == 0 || target.DeviceID[0] == 0 {
        return None;
    }
    let key = format!(
        "{}|{}",
        utf16_to_string(&info.szDevice),
        utf16_to_string(&target.DeviceID)
    );
    Some((device, key))
}

fn current_mode(device: &[u16]) -> Option<DEVMODEW> {
    enumerate(device, ENUM_CURRENT_SETTINGS)
}

/// The host's display list in wire order, with the modes it can switch to.
pub fn query_display_resolutions(monitors: &[usize]) -> Vec<DisplayResolutionInfo> {
    let mut result = Vec::new();
    for (index, &monitor) in monitors.iter().take(MAX_RESOLUTION_DISPLAYS).enumerate() {
        let Some((device, display_key)) = resolve(monitor) else {
            continue;
        };
        let Some(current) = current_mode(&device) else {
            continue;
        };
        let size = resolution(&current);
        if !valid_display_resolution(&size) {
            continue;
        }
        result.push(DisplayResolutionInfo {
            display_id: index as i32,
            display_key,
            current: size,
            modes: resolution_modes(&device, &current)
                .iter()
                .map(resolution)
                .collect(),
            pixel_size: None,
        });
    }
    result
}

/// `ApplyWindowsDisplayResolution`: a dynamic mode change, never persisted.
pub fn apply_display_resolution(monitor: usize, key: &str, resolution: DisplayResolution) -> bool {
    if !valid_display_resolution(&resolution) {
        return false;
    }
    let Some((device, display_key)) = resolve(monitor) else {
        return false;
    };
    if display_key != key {
        return false;
    }
    let Some(original) = current_mode(&device) else {
        return false;
    };
    let Some(mode) = resolution_modes(&device, &original)
        .into_iter()
        .find(|mode| {
            mode.dmPelsWidth == resolution.width as u32
                && mode.dmPelsHeight == resolution.height as u32
        })
    else {
        return false;
    };
    if same_mode(&original, &mode) {
        return true;
    }
    if change(&device, &mode, CDS_TEST) != DISP_CHANGE_SUCCESSFUL {
        return false;
    }
    // Flags 0 changes the display dynamically; the registry stays untouched.
    if change(&device, &mode, 0) != DISP_CHANGE_SUCCESSFUL {
        return false;
    }
    if current_mode(&device).is_some_and(|applied| same_mode(&applied, &mode)) {
        return true;
    }
    change(&device, &original, 0);
    false
}

/// `CaptureWindowsDisplayResolution`: restores this monitor's exact mode.
pub fn capture_display_resolution(monitor: usize, key: &str) -> Option<Box<dyn FnMut() -> bool>> {
    let (device, display_key) = resolve(monitor)?;
    if display_key != key {
        return None;
    }
    let original = current_mode(&device)?;
    let key = key.to_string();
    Some(Box::new(move || {
        // Never restore a saved mode on a different monitor in this output.
        let Some((device, display_key)) = resolve(monitor) else {
            return false;
        };
        if display_key != key {
            return false;
        }
        let Some(current) = current_mode(&device) else {
            return false;
        };
        if same_mode(&current, &original) {
            return true;
        }
        if change(&device, &original, CDS_TEST) != DISP_CHANGE_SUCCESSFUL
            || change(&device, &original, 0) != DISP_CHANGE_SUCCESSFUL
        {
            return false;
        }
        current_mode(&device).is_some_and(|applied| same_mode(&applied, &original))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_monitor_without_a_device_name_resolves_to_nothing() {
        assert!(resolve(0).is_none());
    }

    #[test]
    fn device_names_are_nul_terminated_and_readable() {
        let name: Vec<u16> = "\\\\.\\DISPLAY1\0".encode_utf16().collect();
        assert_eq!(utf16z(&name), name);
        assert_eq!(utf16_to_string(&name), "\\\\.\\DISPLAY1");
        let unterminated: Vec<u16> = "abc".encode_utf16().collect();
        assert_eq!(
            utf16z(&unterminated),
            [b'a' as u16, b'b' as u16, b'c' as u16, 0]
        );
        assert_eq!(utf16_to_string(&unterminated), "abc");
    }

    #[test]
    fn only_valid_resolutions_reach_the_wire() {
        assert!(!valid_display_resolution(&DisplayResolution {
            width: 0,
            height: 720
        }));
        assert!(valid_display_resolution(&DisplayResolution {
            width: 32768,
            height: 32768
        }));
    }

    #[test]
    fn flags_round_trip_through_the_union() {
        let mut mode = zeroed_mode();
        set_display_flags(&mut mode, DM_INTERLACED);
        assert_eq!(display_flags(&mode), DM_INTERLACED);
    }
}
