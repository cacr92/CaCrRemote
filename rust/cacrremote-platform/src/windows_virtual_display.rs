//! Windows virtual display for headless hosts, from
//! `platform/windows/virtual_display/usbmmidd_*`.
//!
//! The installer prepares the Amyuni usbmmidd indirect display driver next to
//! the executable. Plugging and unplugging a connector go through that
//! package's installer (`enableidd 1` / `enableidd 0`), then the host picks a
//! mode the driver advertises. Both commands need an elevated token, so a
//! standard-user session reports an error and the host keeps its old behavior.

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_PATH_TARGET_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, QDC_ALL_PATHS,
    QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceRegistryPropertyW, DIGCF_PRESENT, GUID_DEVCLASS_DISPLAY, SPDRP_HARDWAREID,
    SP_DEVINFO_DATA,
};
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
    DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICE_REMOTE, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL,
    DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_BINARY, RRF_RT_REG_BINARY,
    RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

/// A requested virtual-screen size, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

/// `DeviceHasUsbmmiddHardwareId`: REG_MULTI_SZ hardware ids, any of which
/// contains the driver's id.
fn device_has_usbmmidd_hardware_id(device_info: isize, device: &SP_DEVINFO_DATA) -> bool {
    let mut required = 0u32;
    // SAFETY: a size query for the hardware-id property.
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            device_info,
            device,
            SPDRP_HARDWAREID,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            &mut required,
        )
    };
    if required == 0 {
        return false;
    }
    let mut buffer = vec![0u16; required as usize / 2 + 2];
    // SAFETY: the buffer is at least the size the query asked for.
    if unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            device_info,
            device,
            SPDRP_HARDWAREID,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 2) as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return false;
    }
    let mut index = 0;
    while index < buffer.len() && buffer[index] != 0 {
        let end = buffer[index..]
            .iter()
            .position(|&c| c == 0)
            .map(|offset| index + offset)
            .unwrap_or(buffer.len());
        if contains_case_insensitive(&String::from_utf16_lossy(&buffer[index..end]), HARDWARE_ID) {
            return true;
        }
        index = end + 1;
    }
    false
}

/// `IsUsbmmiddDriverInstalled`: the root-enumerated device node exists even
/// while the driver is idle; the adapter list is the fallback.
fn is_driver_installed() -> bool {
    // SAFETY: the set is destroyed below.
    let set = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVCLASS_DISPLAY,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT,
        )
    };
    if set == -1 {
        return !adapters().is_empty();
    }
    let mut device: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
    device.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
    let mut installed = false;
    let mut index = 0;
    while !installed && unsafe { SetupDiEnumDeviceInfo(set, index, &mut device) } != 0 {
        installed = device_has_usbmmidd_hardware_id(set, &device);
        index += 1;
    }
    // SAFETY: the set came from SetupDiGetClassDevsW.
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    installed || !adapters().is_empty()
}

/// `QueryUsbmmiddStatus`: what the helper reports before and after a job.
pub fn query_status() -> crate::windows_service::VirtualDisplayStatus {
    let package = locate();
    crate::windows_service::VirtualDisplayStatus {
        package_available: package.is_some(),
        package_directory: package
            .as_ref()
            .map(|package| package.directory.to_string_lossy().into_owned())
            .unwrap_or_default(),
        driver_installed: is_driver_installed(),
        plugged_monitors: attached_count() as u32,
    }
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

// The remembered physical mode, from `usbmmidd_virtual_display.cpp`: one
// atomic record per hive so a headless host starts at the resolution the last
// real screen used. HKLM also serves a pre-login SYSTEM host.
const REMEMBERED_KEY: &str = "SOFTWARE\\CaCrRemote";
const REMEMBERED_MODE_VALUE: &str = "LastAttachedDisplayModeV2";
const REMEMBERED_MODE_LEGACY_VALUE: &str = "LastAttachedDisplayMode";
const REMEMBERED_RECORD_SIZE: usize = 16;
const MAX_DISPLAY_EDGE: i32 = 16384;
const DISPLAYCONFIG_PATH_ACTIVE: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RememberedMode {
    mode: VirtualDisplayMode,
    observed_at: u64,
}

static REMEMBERED_MODE: Mutex<Option<RememberedMode>> = Mutex::new(None);

fn valid_mode(mode: VirtualDisplayMode) -> bool {
    mode.width > 0
        && mode.height > 0
        && mode.width <= MAX_DISPLAY_EDGE
        && mode.height <= MAX_DISPLAY_EDGE
}

fn encode_remembered(record: RememberedMode) -> [u8; REMEMBERED_RECORD_SIZE] {
    let mut bytes = [0u8; REMEMBERED_RECORD_SIZE];
    bytes[0..4].copy_from_slice(&record.mode.width.to_ne_bytes());
    bytes[4..8].copy_from_slice(&record.mode.height.to_ne_bytes());
    bytes[8..16].copy_from_slice(&record.observed_at.to_ne_bytes());
    bytes
}

fn decode_remembered(bytes: &[u8]) -> Option<RememberedMode> {
    if bytes.len() != REMEMBERED_RECORD_SIZE {
        return None;
    }
    let record = RememberedMode {
        mode: VirtualDisplayMode {
            width: i32::from_ne_bytes(bytes[0..4].try_into().ok()?),
            height: i32::from_ne_bytes(bytes[4..8].try_into().ok()?),
        },
        observed_at: u64::from_ne_bytes(bytes[8..16].try_into().ok()?),
    };
    valid_mode(record.mode).then_some(record)
}

/// The packed DWORD earlier versions wrote as `width << 16 | height`.
fn legacy_remembered(packed: u32) -> Option<RememberedMode> {
    let mode = VirtualDisplayMode {
        width: (packed >> 16) as i32,
        height: (packed & 0xffff) as i32,
    };
    valid_mode(mode).then_some(RememberedMode {
        mode,
        observed_at: 0,
    })
}

/// 100 ns ticks since 1601, the unit `GetSystemTimeAsFileTime` stores.
fn filetime_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64 / 100 + 116_444_736_000_000_000)
        .unwrap_or(0)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_remembered(hive: HKEY) -> Option<RememberedMode> {
    let subkey = wide(REMEMBERED_KEY);
    let value = wide(REMEMBERED_MODE_VALUE);
    let mut bytes = [0u8; REMEMBERED_RECORD_SIZE];
    let mut size = bytes.len() as u32;
    let mut kind = 0u32;
    // SAFETY: both names are NUL-terminated and the buffer is 16 bytes, as
    // `size` states; the flags pin the 64-bit registry view.
    let status = unsafe {
        RegGetValueW(
            hive,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY | RRF_SUBKEY_WOW6464KEY,
            &mut kind,
            bytes.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status == 0 && size as usize == REMEMBERED_RECORD_SIZE {
        if let Some(record) = decode_remembered(&bytes) {
            return Some(record);
        }
    }
    let legacy = wide(REMEMBERED_MODE_LEGACY_VALUE);
    let mut packed = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the value name is NUL-terminated and `packed` is four bytes.
    let status = unsafe {
        RegGetValueW(
            hive,
            subkey.as_ptr(),
            legacy.as_ptr(),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            &mut kind,
            (&mut packed as *mut u32).cast(),
            &mut size,
        )
    };
    (status == 0).then(|| legacy_remembered(packed)).flatten()
}

fn write_remembered(hive: HKEY, record: RememberedMode) {
    let subkey = wide(REMEMBERED_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the name is NUL-terminated; the null security attributes and
    // disposition pointer are documented as optional.
    let status = unsafe {
        RegCreateKeyExW(
            hive,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || key.is_null() {
        return;
    }
    let value = wide(REMEMBERED_MODE_VALUE);
    let bytes = encode_remembered(record);
    // SAFETY: `key` is open for writing and `bytes` outlives the call.
    unsafe {
        RegSetValueExW(
            key,
            value.as_ptr(),
            0,
            REG_BINARY,
            bytes.as_ptr(),
            bytes.len() as u32,
        );
        RegCloseKey(key);
    }
}

fn is_embedded_or_virtual_target(technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_MIRACAST
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
        || technology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
}

/// `HasDisplayTargetIdentity`: EDID, a monitor interface, or a built-in/IDD
/// target; a phantom monitor path is not an identity.
fn has_display_target_identity(target: &DISPLAYCONFIG_TARGET_DEVICE_NAME) -> bool {
    // SAFETY: the flags union is initialized by the driver query.
    let edid_valid = unsafe { target.flags.Anonymous.Anonymous._bitfield } & 1 != 0;
    is_embedded_or_virtual_target(target.outputTechnology)
        || edid_valid
        || (target.monitorDevicePath[0] != 0
            && !contains_case_insensitive(
                &from_units(&target.monitorDevicePath),
                "Default_Monitor",
            ))
}

fn device_name_text(units: &[u16]) -> String {
    from_units(units)
}

fn display_header(
    kind: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_TYPE,
    size: usize,
    adapter_id: LUID,
    id: u32,
) -> windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER {
    windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size as u32,
        adapterId: adapter_id,
        id,
    }
}

/// `ActivePhysicalDisplays`: GDI device names of active non-indirect outputs.
/// `false` means CCD could not be queried, so callers may fall back to GDI.
fn active_physical_displays() -> (Vec<String>, bool) {
    let mut queried = false;
    for _attempt in 0..4 {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        // SAFETY: both counts are writable.
        if unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        } != ERROR_SUCCESS
        {
            break;
        }
        queried = true;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count.max(1) as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count.max(1) as usize];
        // SAFETY: the buffers have the sizes the previous call asked for.
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        // A topology change between the two calls needs a fresh size.
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            break;
        }
        let mut devices = Vec::new();
        for path in paths.iter().take(path_count as usize) {
            if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0
                || !path.targetInfo.targetAvailable.as_bool()
            {
                continue;
            }
            if path.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
                || path.targetInfo.outputTechnology
                    == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
            {
                continue;
            }
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: display_header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(),
                    path.targetInfo.adapterId,
                    path.targetInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the header describes this writable structure.
            if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0
                || !has_display_target_identity(&target)
            {
                continue;
            }
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: display_header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
                    path.sourceInfo.adapterId,
                    path.sourceInfo.id,
                ),
                ..Default::default()
            };
            // SAFETY: the header describes this writable structure.
            if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
                continue;
            }
            devices.push(device_name_text(&source.viewGdiDeviceName));
        }
        return (devices, queried);
    }
    (Vec::new(), queried)
}

/// `ReadWindowsDisplayConfig`: one consistent CCD snapshot, including targets
/// Windows has connected but left off the desktop.
pub fn read_display_config(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    for _attempt in 0..4 {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        // SAFETY: both counts are writable and the query only reads them.
        if unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) }
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count.max(1) as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count.max(1) as usize];
        // SAFETY: the buffers have the sizes the previous call asked for.
        let result = unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            return None;
        }
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        return Some((paths, modes));
    }
    None
}

/// `IsUsbmmiddDisplayTarget`: identify the target adapter, so a mirrored
/// physical target sharing the GDI source is not mistaken for the IDD.
pub fn is_usbmmidd_target(target: &DISPLAYCONFIG_PATH_TARGET_INFO) -> bool {
    let mut adapter = DISPLAYCONFIG_ADAPTER_NAME {
        header: display_header(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size_of::<DISPLAYCONFIG_ADAPTER_NAME>(),
            target.adapterId,
            0,
        ),
        ..Default::default()
    };
    // SAFETY: the header describes this writable structure.
    if unsafe { DisplayConfigGetDeviceInfo(&mut adapter.header) } != 0 {
        return false;
    }
    if contains_case_insensitive(&from_units(&adapter.adapterDevicePath), HARDWARE_ID) {
        return true;
    }
    // Older packages report the IDD through the monitor's friendly name.
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: display_header(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(),
            target.adapterId,
            target.id,
        ),
        ..Default::default()
    };
    // SAFETY: the header describes this writable structure.
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) }) == 0
        && (contains_case_insensitive(&from_units(&name.monitorFriendlyDeviceName), HARDWARE_ID)
            || contains_case_insensitive(
                &from_units(&name.monitorFriendlyDeviceName),
                ADAPTER_DESCRIPTION,
            )
            || contains_case_insensitive(&from_units(&name.monitorDevicePath), HARDWARE_ID))
}

/// `FindUsbmmiddDisplayDeviceName`: GDI name of the attached virtual output.
pub fn find_usbmmidd_display_device_name() -> Option<[u16; 32]> {
    adapters()
        .into_iter()
        .find(|adapter| adapter.attached)
        .map(|adapter| adapter.device_name)
}

/// `ChooseUsbmmiddDisplayMode`: the driver's modes for a GDI device name.
pub fn choose_usbmmidd_display_mode(
    device: &[u16],
    requested: VirtualDisplayMode,
) -> Option<VirtualDisplayMode> {
    choose_mode(&supported_modes(device), requested)
}

/// A connected usbmmidd target: adapter LUID and target id.
pub type UsbmmiddTarget = (i32, u32, u32);

/// Connected IDD targets, including ones Windows left off the desktop.
pub fn connected_usbmmidd_targets() -> Option<std::collections::BTreeSet<UsbmmiddTarget>> {
    let (paths, _) = read_display_config(QDC_ALL_PATHS)?;
    Some(
        paths
            .iter()
            .filter(|path| {
                path.targetInfo.targetAvailable.as_bool() && is_usbmmidd_target(&path.targetInfo)
            })
            .map(|path| {
                (
                    path.targetInfo.adapterId.HighPart,
                    path.targetInfo.adapterId.LowPart,
                    path.targetInfo.id,
                )
            })
            .collect(),
    )
}

/// `UsbmmiddPrivacyPlug`: what the guard borrowed and what it plugged itself.
/// usbmmidd unplugs the newest connector first, so the sets prove the next
/// `enableidd 0` removes our connector and not someone else's.
#[derive(Clone, Debug, Default)]
pub struct PrivacyPlug {
    enabled: bool,
    previous: std::collections::BTreeSet<UsbmmiddTarget>,
    added: Option<UsbmmiddTarget>,
}

impl PrivacyPlug {
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

/// `ProvisionUsbmmiddDisplay` for the privacy guard. The installer is expected
/// to have prepared the driver (as for the headless host); plugging needs the
/// elevated token the guard inherits.
pub fn provision_privacy(
    _requested: VirtualDisplayMode,
    plug: &mut PrivacyPlug,
) -> Result<usize, String> {
    let package = locate().ok_or_else(|| "usbmmidd_package_missing".to_string())?;
    let previous =
        connected_usbmmidd_targets().ok_or_else(|| "usbmmidd_display_query_failed".to_string())?;
    let before = previous.len();
    let mut plugged = 0;
    // Reuse a connector already attached by the host or the user; only a
    // headless desktop needs a new one. The guard sizes it after isolation.
    if before == 0 {
        run_installer(&package, &["enableidd", "1"])?;
        plugged = 1;
    }
    let deadline = Instant::now() + PLUG_TIMEOUT;
    loop {
        if let Some(connected) = connected_usbmmidd_targets() {
            if plugged == 0 || connected.len() == before + 1 {
                if let Some(added) = connected.difference(&previous).next() {
                    *plug = PrivacyPlug {
                        enabled: true,
                        previous: previous.clone(),
                        added: Some(*added),
                    };
                    return Ok(plugged);
                }
                *plug = PrivacyPlug {
                    enabled: true,
                    previous: previous.clone(),
                    added: None,
                };
                return Ok(plugged);
            }
        }
        if Instant::now() >= deadline {
            // The plug command may still have reached the driver; undo our
            // newest connector before reporting failure.
            if plugged > 0 {
                let _ = run_installer(&package, &["enableidd", "0"]);
            }
            return Err("usbmmidd_monitor_not_attached".into());
        }
        sleep(POLL_INTERVAL);
    }
}

/// `ReleaseUsbmmiddDisplays` for a privacy plug: unplug only our connector and
/// only while the driver's order still matches what was recorded.
pub fn release_privacy(plug: &mut PrivacyPlug) -> Result<(), String> {
    if !plug.enabled {
        return Ok(());
    }
    let mut connected = match connected_usbmmidd_targets() {
        Some(connected) => connected,
        None => return Err("usbmmidd_display_query_failed".into()),
    };
    let Some(added) = plug.added else {
        // Only a borrowed connector was reused; there is nothing to unplug.
        *plug = PrivacyPlug::default();
        return Ok(());
    };
    if !connected.contains(&added) || connected == plug.previous {
        *plug = PrivacyPlug::default();
        return Ok(());
    }
    connected.remove(&added);
    if connected != plug.previous {
        return Err("usbmmidd_privacy_target_order_changed".into());
    }
    let package = locate().ok_or_else(|| "usbmmidd_package_missing".to_string())?;
    run_installer(&package, &["enableidd", "0"])?;
    if !wait_until(UNPLUG_TIMEOUT, || {
        connected_usbmmidd_targets().is_some_and(|now| now.len() < plug.previous.len() + 1)
    }) {
        return Err("usbmmidd_monitor_still_attached".into());
    }
    *plug = PrivacyPlug::default();
    Ok(())
}

/// The privacy guard's virtual display ownership.
#[derive(Default)]
pub struct PrivacyProvisioner {
    plug: PrivacyPlug,
}

impl PrivacyProvisioner {
    /// `Acquire` without the session helper: a same-token local plug, tracked so
    /// a borrowed connector is never unplugged.
    pub fn acquire(&mut self, requested: VirtualDisplayMode) -> Result<(), String> {
        provision_privacy(requested, &mut self.plug).map(|_| ())
    }

    pub fn release(&mut self) {
        let _ = release_privacy(&mut self.plug);
    }

    pub fn needs_release(&self) -> bool {
        // A borrowed connector is not ours to unplug.
        self.plug.added.is_some()
    }
}

/// `QueryAttachedPhysicalDisplayMode`: the primary real monitor's current
/// pixel mode, or `None` for a headless or RDP desktop.
pub fn query_attached_physical_mode() -> Option<VirtualDisplayMode> {
    // SAFETY: GetSystemMetrics has no preconditions.
    if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
        return None;
    }
    let (sources, queried) = active_physical_displays();
    let mut attached: Option<VirtualDisplayMode> = None;
    for index in 0.. {
        // SAFETY: all-zeroes is a valid `DISPLAY_DEVICEW`; `cb` is set.
        let mut adapter: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        adapter.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: a null device asks for adapters; the structure is writable.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut adapter, 0) } == 0 {
            break;
        }
        let flags = adapter.StateFlags;
        if flags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0
            || flags & (DISPLAY_DEVICE_MIRRORING_DRIVER | DISPLAY_DEVICE_REMOTE) != 0
            || is_usbmmidd(
                &from_units(&adapter.DeviceString),
                &from_units(&adapter.DeviceID),
            )
        {
            continue;
        }
        // A converter can keep a stale GDI monitor after its target vanished;
        // once CCD answers, require the corresponding active path.
        if queried
            && !sources
                .iter()
                .any(|device| device.eq_ignore_ascii_case(&from_units(&adapter.DeviceName)))
        {
            continue;
        }
        let mut present = false;
        for child in 0.. {
            // SAFETY: all-zeroes is a valid `DISPLAY_DEVICEW`; `cb` is set.
            let mut monitor: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
            monitor.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            // SAFETY: enumerates monitors of a live adapter name.
            if unsafe { EnumDisplayDevicesW(adapter.DeviceName.as_ptr(), child, &mut monitor, 0) }
                == 0
            {
                break;
            }
            present = monitor.StateFlags & DISPLAY_DEVICE_ACTIVE != 0
                && monitor.DeviceID[0] != 0
                && !contains_case_insensitive(&from_units(&monitor.DeviceID), "Default_Monitor");
            if present {
                break;
            }
        }
        let Some(mode) = enumerate(&adapter.DeviceName, ENUM_CURRENT_SETTINGS) else {
            continue;
        };
        let current = VirtualDisplayMode {
            width: mode.dmPelsWidth as i32,
            height: mode.dmPelsHeight as i32,
        };
        if !present || !valid_mode(current) {
            continue;
        }
        if attached.is_none() || flags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            attached = Some(current);
        }
        if flags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            break;
        }
    }
    attached
}

/// `ResolveVirtualDisplayMode`: remember the attached screen's mode for the
/// next headless start, preferring the newest record across both hives.
pub fn resolve_virtual_mode(remember_attached: bool) -> VirtualDisplayMode {
    let mut remembered = REMEMBERED_MODE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut saved = remembered.unwrap_or_default();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        if let Some(record) = read_remembered(hive) {
            if valid_mode(record.mode)
                && (!valid_mode(saved.mode) || record.observed_at > saved.observed_at)
            {
                saved = record;
            }
        }
    }
    // A reattached screen may briefly clone the fallback monitor; only a
    // desktop without any usbmmidd output describes the user's real mode.
    if remember_attached && attached_count() == 0 {
        if let Some(mode) = query_attached_physical_mode() {
            if !valid_mode(saved.mode) || saved.mode != mode {
                saved = RememberedMode {
                    mode,
                    observed_at: filetime_now(),
                };
            }
            // Propagate a record another process or hive observed first.
            for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                let current = read_remembered(hive);
                if current.is_some_and(|record| {
                    record.mode == saved.mode && record.observed_at == saved.observed_at
                }) {
                    continue;
                }
                write_remembered(hive, saved);
            }
        }
    }
    *remembered = Some(saved);
    if valid_mode(saved.mode) {
        saved.mode
    } else {
        DEFAULT_MODE
    }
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

    #[test]
    fn remembered_records_round_trip_with_their_timestamp() {
        let record = RememberedMode {
            mode: mode(2560, 1440),
            observed_at: 133_000_000_000_000_001,
        };
        assert_eq!(decode_remembered(&encode_remembered(record)), Some(record));
        assert_eq!(decode_remembered(&[0; 15]), None);
    }

    #[test]
    fn legacy_packed_modes_migrate_only_when_valid() {
        assert_eq!(
            legacy_remembered(1920 << 16 | 1080),
            Some(RememberedMode {
                mode: mode(1920, 1080),
                observed_at: 0,
            })
        );
        assert_eq!(legacy_remembered(0), None);
        assert_eq!(legacy_remembered(u32::MAX), None);
    }

    #[test]
    fn remembered_modes_are_bounded() {
        assert!(valid_mode(mode(1, 1)));
        assert!(valid_mode(mode(16384, 16384)));
        assert!(!valid_mode(mode(0, 1080)));
        assert!(!valid_mode(mode(1920, 0)));
        assert!(!valid_mode(mode(16_385, 1080)));
    }
}
