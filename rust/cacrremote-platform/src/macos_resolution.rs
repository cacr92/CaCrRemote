//! Mac display-mode selection, from `apps/desktop/src/platform/macos/screen_capturer/display_resolution_mac.h`.
//!
//! The decision over mode metadata (density, refresh, active mode) is plain
//! Rust; `query`/`apply`/`capture` read and change live `CGDisplayModeRef`s.

use std::ptr::NonNull;

use objc2_core_foundation::{
    kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFArray,
    CFBoolean, CFDictionary, CFRetained, CFString,
};
use objc2_core_graphics::{
    kCGDisplayShowDuplicateLowResolutionModes, CGDirectDisplayID, CGDisplayCopyAllDisplayModes,
    CGDisplayCopyDisplayMode, CGDisplayIsActive, CGDisplayIsOnline, CGDisplayMode,
    CGDisplayModelNumber, CGDisplaySerialNumber, CGDisplaySetDisplayMode, CGDisplayVendorNumber,
    CGError,
};

use cacrremote_wire::display_resolution::{
    valid_display_resolution, DisplayResolution, DisplayResolutionInfo, MAX_RESOLUTION_DISPLAYS,
};

pub const MAX_DISPLAY_RESOLUTION_MODES: usize = 256;
const MAX_DIMENSION: i32 = 32768;
const MODE_INTERLACED: u32 = 0x0000_0040;
const MODE_STRETCHED: u32 = 0x0000_0800;

/// The CoreGraphics mode fields the selection reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayModeInfo {
    pub width: i32,
    pub height: i32,
    pub pixel_width: i32,
    pub pixel_height: i32,
    pub refresh_rate: f64,
    pub io_mode_id: u32,
    pub usable_for_desktop_gui: bool,
    pub interlaced: bool,
    pub stretched: bool,
}

impl DisplayModeInfo {
    /// Desktop dimensions shown in the picker; `None` mirrors `{}`.
    fn resolution(&self) -> Option<(i32, i32)> {
        if self.width > 0
            && self.height > 0
            && self.width <= MAX_DIMENSION
            && self.height <= MAX_DIMENSION
        {
            Some((self.width, self.height))
        } else {
            None
        }
    }

    /// Retina backing size; `None` mirrors `std::nullopt`.
    fn pixel_size(&self) -> Option<(i32, i32)> {
        if self.pixel_width > 0
            && self.pixel_height > 0
            && self.pixel_width <= MAX_DIMENSION
            && self.pixel_height <= MAX_DIMENSION
        {
            Some((self.pixel_width, self.pixel_height))
        } else {
            None
        }
    }

    fn density(&self) -> f64 {
        if self.width <= 0 {
            0.0
        } else {
            self.pixel_width as f64 / self.width as f64
        }
    }
}

fn rank(mode: &DisplayModeInfo, current: &DisplayModeInfo) -> (f64, f64, bool) {
    (
        (mode.density() - current.density()).abs(),
        (mode.refresh_rate - current.refresh_rate).abs(),
        mode.io_mode_id != current.io_mode_id,
    )
}

/// `MacResolutionModes::Choices`: indices into `modes`, largest size first,
/// one mode per desktop resolution. `current` must be one of `modes`; the
/// active mode stays selectable when the list is truncated.
pub fn choose_display_modes(
    current: &DisplayModeInfo,
    modes: &[DisplayModeInfo],
    pixel_size: Option<(i32, i32)>,
) -> Vec<usize> {
    let Some(current_size) = current.resolution() else {
        return Vec::new();
    };
    let current_index = modes.iter().position(|mode| mode == current);
    let include_current =
        current_index.is_some() && (pixel_size.is_none() || current.pixel_size() == pixel_size);

    let mut unique: std::collections::BTreeMap<(i32, i32), usize> = Default::default();
    if include_current {
        unique.insert(current_size, current_index.expect("checked above"));
    }

    for (index, mode) in modes.iter().enumerate() {
        if pixel_size.is_some() && mode.pixel_size() != pixel_size {
            continue;
        }
        let Some(size) = mode.resolution() else {
            continue;
        };
        if !mode.usable_for_desktop_gui || mode.interlaced || mode.stretched {
            continue;
        }
        match unique.get(&size) {
            Some(&found) if rank(mode, current) >= rank(&modes[found], current) => {}
            Some(_) | None => {
                unique.insert(size, index);
            }
        }
    }

    let mut result = Vec::new();
    for (key, index) in unique.iter().rev() {
        result.push(*index);
        if result.len() == MAX_DISPLAY_RESOLUTION_MODES {
            if include_current && *key > current_size {
                // The active mode is smaller than every kept size.
                if let Some(last) = result.last_mut() {
                    *last = current_index.expect("include_current");
                }
            }
            break;
        }
    }
    result
}

fn resolution_of(mode: &DisplayModeInfo) -> Option<DisplayResolution> {
    mode.resolution()
        .map(|(width, height)| DisplayResolution { width, height })
}

fn mode_info(mode: &CGDisplayMode) -> DisplayModeInfo {
    let size = |value: usize| i32::try_from(value).unwrap_or(MAX_DIMENSION + 1);
    let flags = CGDisplayMode::io_flags(Some(mode));
    DisplayModeInfo {
        width: size(CGDisplayMode::width(Some(mode))),
        height: size(CGDisplayMode::height(Some(mode))),
        pixel_width: size(CGDisplayMode::pixel_width(Some(mode))),
        pixel_height: size(CGDisplayMode::pixel_height(Some(mode))),
        refresh_rate: CGDisplayMode::refresh_rate(Some(mode)),
        io_mode_id: CGDisplayMode::io_display_mode_id(Some(mode)) as u32,
        usable_for_desktop_gui: CGDisplayMode::is_usable_for_desktop_gui(Some(mode)),
        interlaced: flags & MODE_INTERLACED != 0,
        stretched: flags & MODE_STRETCHED != 0,
    }
}

/// Stable identity of the native output: the same display keeps its key across
/// mode changes, and a replaced display on the same id does not.
/// The native build appends the display UUID; vendor/model/serial carry the
/// same identity and are the fields this binding exposes.
fn key_from_parts(id: CGDirectDisplayID, vendor: u32, model: u32, serial: u32) -> String {
    format!("{id}|{vendor:08x}:{model:08x}:{serial:08x}")
}

/// `ResolveMacResolutionDisplay`: online, active, with a native identity.
pub fn display_key(id: CGDirectDisplayID) -> Option<String> {
    if id == 0 || !CGDisplayIsOnline(id) || !CGDisplayIsActive(id) {
        return None;
    }
    Some(key_from_parts(
        id,
        CGDisplayVendorNumber(id),
        CGDisplayModelNumber(id),
        CGDisplaySerialNumber(id),
    ))
}

/// The active Retina scaling modes are omitted from the default enumeration.
fn display_modes(id: CGDirectDisplayID) -> Option<CFRetained<CFArray>> {
    let mut keys: [*const std::ffi::c_void; 1] = [std::ptr::null()];
    let mut values: [*const std::ffi::c_void; 1] = [std::ptr::null()];
    // SAFETY: both extern statics are immutable CF objects published by
    // CoreGraphics/CoreFoundation.
    unsafe {
        keys[0] = kCGDisplayShowDuplicateLowResolutionModes as *const CFString as *const _;
        values[0] = kCFBooleanTrue? as *const CFBoolean as *const _;
    }
    // SAFETY: both arrays hold one CF object of the type the dictionary reads,
    // and the type callbacks retain them for the dictionary's lifetime.
    let options = unsafe {
        CFDictionary::new(
            None,
            keys.as_mut_ptr(),
            values.as_mut_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    };
    // SAFETY: the array returns retained display modes owned by the array.
    unsafe { CGDisplayCopyAllDisplayModes(id, options.as_deref()) }
}

fn mode_at(array: &CFArray, index: usize) -> Option<&CGDisplayMode> {
    // SAFETY: the array owns its elements; the borrow lives as long as it does.
    let pointer = unsafe { array.value_at_index(index as isize) };
    (!pointer.is_null()).then(|| unsafe { &*pointer.cast::<CGDisplayMode>() })
}

fn modes_of(array: &CFArray) -> Vec<DisplayModeInfo> {
    (0..array.count().max(0) as usize)
        .filter_map(|index| mode_at(array, index).map(mode_info))
        .collect()
}

fn matches_mode(
    mode: &DisplayModeInfo,
    resolution: DisplayResolution,
    pixel_size: Option<DisplayResolution>,
) -> bool {
    resolution_of(mode) == Some(resolution)
        && pixel_size.map_or(true, |pixels| {
            mode.pixel_size()
                .is_some_and(|size| (size.0, size.1) == (pixels.width, pixels.height))
        })
}

fn same_mode(left: &DisplayModeInfo, right: &DisplayModeInfo) -> bool {
    left.resolution() == right.resolution()
        && left.pixel_size() == right.pixel_size()
        && left.refresh_rate == right.refresh_rate
}

/// `QueryMacDisplayResolutions` over the host's display list, in wire order.
pub fn query_display_resolutions(displays: &[CGDirectDisplayID]) -> Vec<DisplayResolutionInfo> {
    let mut result = Vec::new();
    for (index, &id) in displays.iter().take(MAX_RESOLUTION_DISPLAYS).enumerate() {
        let Some(display_key) = display_key(id) else {
            continue;
        };
        let Some(current_mode) = CGDisplayCopyDisplayMode(id) else {
            continue;
        };
        let current = mode_info(&current_mode);
        let Some(resolution) = resolution_of(&current) else {
            continue;
        };
        let mut modes = Vec::new();
        if let Some(array) = display_modes(id) {
            let available = modes_of(&array);
            modes = choose_display_modes(&current, &available, None)
                .into_iter()
                .filter_map(|index| resolution_of(&available[index]))
                .collect();
        }
        result.push(DisplayResolutionInfo {
            display_id: index as i32,
            display_key,
            current: resolution,
            modes,
            pixel_size: current
                .pixel_size()
                .map(|(width, height)| DisplayResolution { width, height }),
        });
    }
    result
}

/// `ApplyMacDisplayResolution`: a synchronous mode change, never persisted.
pub fn apply_display_resolution(
    id: CGDirectDisplayID,
    key: &str,
    resolution: DisplayResolution,
    pixel_size: Option<DisplayResolution>,
) -> bool {
    if !valid_display_resolution(&resolution) || display_key(id).as_deref() != Some(key) {
        return false;
    }
    let Some(current_mode) = CGDisplayCopyDisplayMode(id) else {
        return false;
    };
    let current = mode_info(&current_mode);
    if matches_mode(&current, resolution, pixel_size) {
        return true;
    }
    let Some(array) = display_modes(id) else {
        return false;
    };
    let available = modes_of(&array);
    for index in choose_display_modes(
        &current,
        &available,
        pixel_size.map(|pixels| (pixels.width, pixels.height)),
    ) {
        if !matches_mode(&available[index], resolution, pixel_size) {
            continue;
        }
        let Some(mode) = mode_at(&array, index) else {
            return false;
        };
        let mode = unsafe { CFRetained::retain(NonNull::from(mode)) };
        // SAFETY: the mode outlives the call; `None` keeps the change dynamic.
        if unsafe { CGDisplaySetDisplayMode(id, Some(&mode), None) } != CGError::Success {
            return false;
        }
        let accepted = CGDisplayCopyDisplayMode(id)
            .is_some_and(|applied| matches_mode(&mode_info(&applied), resolution, pixel_size));
        if !accepted {
            // SAFETY: restore the exact mode that was active on entry.
            unsafe { CGDisplaySetDisplayMode(id, Some(&current_mode), None) };
        }
        return accepted;
    }
    false
}

/// `MacResolutionModes::AtRefreshRate` + `CGDisplaySetDisplayMode`: change only
/// the refresh rate of CaCrRemote's own headless display.
pub fn set_display_refresh_rate(id: CGDirectDisplayID, hz: u32) -> bool {
    let Some(current_mode) = CGDisplayCopyDisplayMode(id) else {
        return false;
    };
    let desktop = (
        CGDisplayMode::width(Some(&current_mode)),
        CGDisplayMode::height(Some(&current_mode)),
    );
    let pixels = (
        CGDisplayMode::pixel_width(Some(&current_mode)),
        CGDisplayMode::pixel_height(Some(&current_mode)),
    );
    let Some(array) = display_modes(id) else {
        return false;
    };
    for index in 0..array.count().max(0) as usize {
        let Some(mode) = mode_at(&array, index) else {
            continue;
        };
        let same_size = (
            CGDisplayMode::width(Some(mode)),
            CGDisplayMode::height(Some(mode)),
        ) == desktop
            && (
                CGDisplayMode::pixel_width(Some(mode)),
                CGDisplayMode::pixel_height(Some(mode)),
            ) == pixels;
        if !same_size || (CGDisplayMode::refresh_rate(Some(mode)) - f64::from(hz)).abs() >= 0.5 {
            continue;
        }
        let mode = unsafe { CFRetained::retain(NonNull::from(mode)) };
        // SAFETY: the mode outlives the call; `None` keeps the change dynamic.
        return unsafe { CGDisplaySetDisplayMode(id, Some(&mode), None) } == CGError::Success;
    }
    false
}

/// `CaptureMacDisplayResolution`: the closure restores the exact active mode.
pub fn capture_display_resolution(
    id: CGDirectDisplayID,
    key: &str,
) -> Option<Box<dyn FnMut() -> bool>> {
    if display_key(id).as_deref() != Some(key) {
        return None;
    }
    let original = CGDisplayCopyDisplayMode(id)?;
    let original = mode_info(&original);
    let key = key.to_string();
    Some(Box::new(move || {
        if display_key(id).as_deref() != Some(key.as_str()) {
            return false;
        }
        let Some(current) = CGDisplayCopyDisplayMode(id) else {
            return false;
        };
        if same_mode(&mode_info(&current), &original) {
            return true;
        }
        let Some(restore) = restore_mode(id, &original) else {
            return false;
        };
        // SAFETY: `restore` is a live mode reference from this display.
        if unsafe { CGDisplaySetDisplayMode(id, Some(&restore), None) } != CGError::Success {
            return false;
        }
        CGDisplayCopyDisplayMode(id)
            .is_some_and(|applied| same_mode(&mode_info(&applied), &original))
    }))
}

/// Finds the live mode still matching the captured metadata.
fn restore_mode(
    id: CGDirectDisplayID,
    original: &DisplayModeInfo,
) -> Option<CFRetained<CGDisplayMode>> {
    let array = display_modes(id)?;
    (0..array.count().max(0) as usize).find_map(|index| {
        let mode = mode_at(&array, index)?;
        same_mode(&mode_info(mode), original)
            .then(|| unsafe { CFRetained::retain(NonNull::from(mode)) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: i32, height: i32, refresh: f64) -> DisplayModeInfo {
        DisplayModeInfo {
            width,
            height,
            pixel_width: width,
            pixel_height: height,
            refresh_rate: refresh,
            io_mode_id: 1,
            usable_for_desktop_gui: true,
            interlaced: false,
            stretched: false,
        }
    }

    #[test]
    fn prefers_the_current_density_and_refresh_then_the_active_mode() {
        let current = mode(1920, 1080, 60.0);
        let mut other_io = mode(1920, 1080, 60.0);
        other_io.io_mode_id = 2;
        let mut faster = mode(1920, 1080, 120.0);
        faster.io_mode_id = 1;
        let modes = [mode(2560, 1440, 60.0), other_io, faster, current];
        let chosen = choose_display_modes(&current, &modes, None);
        let sizes: Vec<(i32, i32)> = chosen
            .iter()
            .map(|index| (modes[*index].width, modes[*index].height))
            .collect();
        assert_eq!(sizes, vec![(2560, 1440), (1920, 1080)]);
        // Of the 1920x1080 candidates the current mode wins: same density,
        // same refresh and same IO mode.
        assert_eq!(chosen[1], 3);
    }

    #[test]
    fn skips_unusable_interlaced_and_stretched_modes() {
        let current = mode(1280, 720, 60.0);
        let mut unusable = mode(1920, 1080, 60.0);
        unusable.usable_for_desktop_gui = false;
        let mut interlaced = mode(1600, 900, 60.0);
        interlaced.interlaced = true;
        let mut stretched = mode(1366, 768, 60.0);
        stretched.stretched = true;
        let modes = [unusable, interlaced, stretched, current];
        assert_eq!(choose_display_modes(&current, &modes, None), vec![3]);
    }

    #[test]
    fn pixel_size_filters_retina_modes_and_the_active_entry() {
        let mut current = mode(960, 540, 60.0);
        current.pixel_width = 1920;
        current.pixel_height = 1080;
        let mut retina = mode(960, 540, 60.0);
        retina.pixel_width = 1920;
        retina.pixel_height = 1080;
        retina.io_mode_id = 3;
        let modes = [retina, current];
        // With the matching backing size the active mode stays selectable.
        assert_eq!(
            choose_display_modes(&current, &modes, Some((1920, 1080))),
            vec![1]
        );
        // Asking for another backing size excludes the current mode entirely.
        assert!(choose_display_modes(&current, &modes, Some((3840, 2160))).is_empty());
    }

    #[test]
    fn invalid_current_mode_yields_no_choices() {
        let mut current = mode(0, 1080, 60.0);
        current.width = 0;
        assert!(choose_display_modes(&current, &[mode(1920, 1080, 60.0)], None).is_empty());
        let mut huge = mode(1920, 1080, 60.0);
        huge.width = 32769;
        assert!(choose_display_modes(&huge, &[mode(1920, 1080, 60.0)], None).is_empty());
    }

    #[test]
    fn display_key_names_the_same_output_identically() {
        assert_eq!(
            key_from_parts(3, 0x610, 0xa032, 0),
            "3|00000610:0000a032:00000000"
        );
        assert_ne!(
            key_from_parts(3, 0x610, 0xa032, 0),
            key_from_parts(3, 0x610, 0xa032, 1)
        );
    }

    #[test]
    fn mode_matching_checks_pixel_size() {
        let mut retina = mode(960, 540, 60.0);
        retina.pixel_width = 1920;
        retina.pixel_height = 1080;
        let target = DisplayResolution {
            width: 960,
            height: 540,
        };
        let retina_pixels = DisplayResolution {
            width: 1920,
            height: 1080,
        };
        assert!(matches_mode(&retina, target, None));
        assert!(matches_mode(&retina, target, Some(retina_pixels)));
        assert!(!matches_mode(
            &retina,
            target,
            Some(DisplayResolution {
                width: 3840,
                height: 2160
            })
        ));
        assert!(!matches_mode(
            &retina,
            DisplayResolution {
                width: 1280,
                height: 720
            },
            None
        ));
    }

    #[test]
    fn queried_modes_are_valid_and_include_the_active_size() {
        // Offscreen/headless sessions report no online display; the query is
        // still expected to return only self-consistent entries.
        for info in query_display_resolutions(&[objc2_core_graphics::CGMainDisplayID()]) {
            assert!(valid_display_resolution(&info.current));
            assert!(info.modes.contains(&info.current));
        }
    }

    #[test]
    fn truncation_keeps_the_active_mode_selectable() {
        let mut current = mode(10, 10, 60.0);
        current.pixel_width = 10;
        current.pixel_height = 10;
        let mut modes: Vec<DisplayModeInfo> = (0..300)
            .map(|index| mode(100 + index, 100 + index, 60.0))
            .collect();
        modes.push(current);
        let chosen = choose_display_modes(&current, &modes, None);
        assert_eq!(chosen.len(), MAX_DISPLAY_RESOLUTION_MODES);
        assert_eq!(chosen.last(), Some(&300));
    }
}
