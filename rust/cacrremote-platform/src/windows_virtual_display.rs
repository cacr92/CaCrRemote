//! Windows virtual display for headless hosts, from
//! `platform/windows/virtual_display/usbmmidd_*`.
//!
//! The installer prepares the Amyuni usbmmidd indirect display driver next to
//! the executable. Plugging and unplugging a connector go through that
//! package's installer (`enableidd 1` / `enableidd 0`), then the host picks a
//! mode the driver advertises. Both commands need an elevated token, so a
//! standard-user session reports an error and the host keeps its old behavior.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
    DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL, DM_PELSHEIGHT,
    DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
};

/// A requested virtual-screen size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplayMode {
    pub width: i32,
    pub height: i32,
}

/// `kDefaultVirtualDisplayMode`: a 1080p screen covers most headless hosts.
pub const DEFAULT_MODE: VirtualDisplayMode = VirtualDisplayMode {
    width: 1920,
    height: 1080,
};

const HARDWARE_ID: &str = "usbmmidd";
const ADAPTER_DESCRIPTION: &str = "USB Mobile Monitor Virtual Display";
const PACKAGE_DIRECTORIES: [&str; 3] = ["usbmmidd_v2", "usbmmidd", "drivers\\usbmmidd_v2"];
const INSTALLERS: [&str; 2] = ["deviceinstaller64.exe", "deviceinstaller.exe"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const PLUG_TIMEOUT: Duration = Duration::from_secs(10);
const UNPLUG_TIMEOUT: Duration = Duration::from_secs(10);

struct Package {
    directory: PathBuf,
    installer: PathBuf,
}

struct Adapter {
    device_name: [u16; 32],
    attached: bool,
}

/// `ContainsCaseInsensitive`: the identifiers here are ASCII.
fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    needle.is_empty()
        || haystack
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
}

/// `IsUsbmmiddAdapter`: the IDD adapter carries the hardware id in its PnP id;
/// the description is the second signal for older packages.
fn is_usbmmidd(device_string: &str, device_id: &str) -> bool {
    contains_case_insensitive(device_id, HARDWARE_ID)
        || contains_case_insensitive(device_string, ADAPTER_DESCRIPTION)
}

/// `ChooseVirtualDisplayMode`: exact match first; otherwise the largest mode
/// that fits inside the request, so a 4K request on a 1080p-only package still
/// yields the best available picture; otherwise the smallest offered mode.
pub fn choose_mode(
    supported: &[VirtualDisplayMode],
    requested: VirtualDisplayMode,
) -> Option<VirtualDisplayMode> {
    let area = |mode: &VirtualDisplayMode| i64::from(mode.width) * i64::from(mode.height);
    let mut best: Option<VirtualDisplayMode> = None;
    let mut smallest: Option<VirtualDisplayMode> = None;
    for &mode in supported {
        if mode.width <= 0 || mode.height <= 0 {
            continue;
        }
        if mode == requested {
            return Some(mode);
        }
        if mode.width <= requested.width
            && mode.height <= requested.height
            && best.map_or(true, |current| area(&mode) > area(&current))
        {
            best = Some(mode);
        }
        if smallest.map_or(true, |current| area(&mode) < area(&current)) {
            smallest = Some(mode);
        }
    }
    best.or(smallest)
}

fn from_units(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// usbmmidd adapters, attached to the desktop or not.
fn adapters() -> Vec<Adapter> {
    let mut found = Vec::new();
    for index in 0.. {
        // SAFETY: all-zeroes is a valid `DISPLAY_DEVICEW`; `cb` is set and the
        // structure is writable for the duration of the call.
        let mut device: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: a null device asks for adapters, the name array is writable.
        let ok = unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) };
        if ok == 0 {
            break;
        }
        if is_usbmmidd(
            &from_units(&device.DeviceString),
            &from_units(&device.DeviceID),
        ) {
            found.push(Adapter {
                device_name: device.DeviceName,
                attached: device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0,
            });
        }
    }
    found
}

fn attached_count() -> usize {
    adapters().iter().filter(|adapter| adapter.attached).count()
}

fn enumerate(device: &[u16], index: u32) -> Option<DEVMODEW> {
    // SAFETY: all-zeroes is a valid `DEVMODEW`; `cb` is set and it is writable.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: the device name is NUL-terminated and `mode` is writable.
    (unsafe { EnumDisplaySettingsW(device.as_ptr(), index, &mut mode) } != 0).then_some(mode)
}

/// The 32-bit modes the driver offers, one entry per size, in driver order.
fn supported_modes(device: &[u16]) -> Vec<VirtualDisplayMode> {
    let mut modes = Vec::new();
    for index in 0.. {
        let Some(mode) = enumerate(device, index) else {
            break;
        };
        if mode.dmBitsPerPel != 32 {
            continue;
        }
        let candidate = VirtualDisplayMode {
            width: mode.dmPelsWidth as i32,
            height: mode.dmPelsHeight as i32,
        };
        if !modes.contains(&candidate) {
            modes.push(candidate);
        }
    }
    modes
}

/// `ApplyUsbmmiddDisplayMode` without the physical-display guard: a temporary
/// (non-persistent) mode change on the virtual output only.
fn apply_mode(device: &[u16], requested: VirtualDisplayMode) -> Result<(), String> {
    if let Some(current) = enumerate(device, ENUM_CURRENT_SETTINGS) {
        if current.dmPelsWidth == requested.width as u32
            && current.dmPelsHeight == requested.height as u32
        {
            return Ok(());
        }
    }
    let chosen = choose_mode(&supported_modes(device), requested)
        .ok_or_else(|| "usbmmidd_no_display_modes".to_string())?;
    // SAFETY: all-zeroes is a valid `DEVMODEW`; only the fields named in
    // `dmFields` are read by the API.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL;
    mode.dmPelsWidth = chosen.width as u32;
    mode.dmPelsHeight = chosen.height as u32;
    mode.dmBitsPerPel = 32;
    // SAFETY: device name and mode outlive the call; no window is involved.
    let result = unsafe {
        ChangeDisplaySettingsExW(
            device.as_ptr(),
            &mode,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if result != DISP_CHANGE_SUCCESSFUL {
        return Err(format!("usbmmidd_mode_change_failed:{result}"));
    }
    Ok(())
}

/// `LocateUsbmmiddPackage`: folder next to the executable, as the installer
/// and portable archive lay it out.
fn locate() -> Option<Package> {
    let directory = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))?;
    for name in PACKAGE_DIRECTORIES {
        let root = directory.join(name);
        for installer in INSTALLERS {
            let installer = root.join(installer);
            if installer.is_file() {
                return Some(Package {
                    directory: root,
                    installer,
                });
            }
        }
    }
    None
}

/// Runs the package installer hidden, in its own folder (it resolves
/// `usbmmIdd.dll` relative to the working directory).
fn run_installer(package: &Package, arguments: &[&str]) -> Result<(), String> {
    let mut child = Command::new(&package.installer)
        .args(arguments)
        .current_dir(&package.directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| "usbmmidd_installer_launch_failed".to_string())?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => Ok(()),
                    Some(code) => Err(format!("usbmmidd_installer_exit:{code}")),
                    None => Err("usbmmidd_installer_exit".into()),
                };
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("usbmmidd_installer_timeout".into());
            }
            Ok(None) => {
                sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())))
            }
            Err(_) => return Err("usbmmidd_installer_wait_failed".into()),
        }
    }
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        sleep(POLL_INTERVAL.min(remaining));
    }
}

/// `ProvisionUsbmmiddDisplay` for a headless desktop: plug one connector unless
/// the driver already attached one, then apply the requested mode.
///
/// Returns the number of connectors this call plugged, so the caller releases
/// only what it owns. Mode selection is best effort, as in the original: a
/// plugged display on the driver's default mode still captures.
pub fn provision(requested: VirtualDisplayMode) -> Result<usize, String> {
    let package = locate().ok_or_else(|| "usbmmidd_package_missing".to_string())?;
    let before = attached_count();
    if before == 0 {
        run_installer(&package, &["enableidd", "1"])?;
        if !wait_until(PLUG_TIMEOUT, || attached_count() > 0) {
            return Err("usbmmidd_monitor_not_attached".into());
        }
    }
    let Some(adapter) = adapters().into_iter().find(|adapter| adapter.attached) else {
        return Err("usbmmidd_monitor_not_attached".into());
    };
    let _ = apply_mode(&adapter.device_name, requested);
    Ok(usize::from(before == 0))
}

/// `ReleaseUsbmmiddDisplays`: unplug the connector(s) this host plugged.
pub fn release() -> Result<(), String> {
    // A connector Windows removed from the desktop still exists as an adapter,
    // so presence here is the adapter list, not the attached count.
    let before = adapters().len();
    if before == 0 {
        return Ok(());
    }
    let package = locate().ok_or_else(|| "usbmmidd_package_missing".to_string())?;
    run_installer(&package, &["enableidd", "0"])?;
    if !wait_until(UNPLUG_TIMEOUT, || adapters().len() < before) {
        return Err("usbmmidd_monitor_still_attached".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: i32, height: i32) -> VirtualDisplayMode {
        VirtualDisplayMode { width, height }
    }

    #[test]
    fn exact_mode_wins_over_a_larger_fit() {
        let supported = [mode(1280, 720), mode(1920, 1080), mode(2560, 1440)];
        assert_eq!(
            choose_mode(&supported, mode(1920, 1080)),
            Some(mode(1920, 1080))
        );
    }

    #[test]
    fn oversized_request_falls_back_to_the_largest_fitting_mode() {
        let supported = [mode(1280, 720), mode(1920, 1080), mode(2560, 1440)];
        assert_eq!(
            choose_mode(&supported, mode(3840, 2160)),
            Some(mode(2560, 1440))
        );
        assert_eq!(
            choose_mode(&supported, mode(1600, 900)),
            Some(mode(1280, 720))
        );
    }

    #[test]
    fn a_request_below_every_mode_yields_the_smallest() {
        let supported = [mode(1920, 1080), mode(1280, 720)];
        assert_eq!(
            choose_mode(&supported, mode(800, 600)),
            Some(mode(1280, 720))
        );
    }

    #[test]
    fn invalid_sizes_never_win() {
        assert_eq!(choose_mode(&[], mode(1920, 1080)), None);
        let supported = [mode(0, 0), mode(-1, 600), mode(1920, 1080)];
        assert_eq!(
            choose_mode(&supported, mode(800, 600)),
            Some(mode(1920, 1080))
        );
        assert_eq!(choose_mode(&[mode(0, 0)], mode(1920, 1080)), None);
    }

    #[test]
    fn adapters_match_the_hardware_id_or_the_description() {
        assert!(is_usbmmidd("", "root\\usbmmidd\\0000"));
        assert!(is_usbmmidd("USB Mobile Monitor Virtual Display", ""));
        assert!(is_usbmmidd("", "root\\usbmmidd\\0000"));
        assert!(!is_usbmmidd(
            "Intel(R) UHD Graphics",
            "PCI\\VEN_8086&DEV_9A60"
        ));
    }

    #[test]
    fn identifiers_compare_case_insensitively() {
        assert!(contains_case_insensitive("USBMMIDD", "usbmmidd"));
        assert!(contains_case_insensitive("usbmmidd", "usbmmidd"));
        assert!(!contains_case_insensitive("usbmmid", "usbmmidd"));
        assert!(contains_case_insensitive("anything", ""));
    }
}
