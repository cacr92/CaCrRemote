//! Installer maintenance commands on Windows.
//!
//! The NSIS installer runs the application executable with these arguments so
//! driver setup happens with the installer's administrator token, exactly as
//! the previous desktop build did. The GUI never starts for these modes.

use std::path::{Path, PathBuf};
use std::process::Command;

const DISPLAY_DRIVER_MARKER: &str = r"HKLM\SOFTWARE\CaCrRemote";
const DISPLAY_DRIVER_MARKER_VALUE: &str = "UsbmmiddDriverInstalled";
const ERROR_SUCCESS_REBOOT_REQUIRED: i32 = 3010;

/// Runs `--install-display-driver` or `--install-audio-driver`; other
/// arguments return `None`.
pub fn run_helper(arguments: &[String]) -> Option<i32> {
    match arguments.get(1).map(String::as_str) {
        Some("--install-display-driver") => Some(install_display_driver()),
        Some("--install-audio-driver") => Some(install_audio_driver()),
        _ => None,
    }
}

fn executable_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn usbmmidd_package() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let directory = executable_directory();
    for name in ["usbmmidd_v2", "usbmmidd", "drivers\\usbmmidd_v2"] {
        let root = directory.join(name);
        let inf = root.join("usbmmIdd.inf");
        for installer in ["deviceinstaller64.exe", "deviceinstaller.exe"] {
            let installer = root.join(installer);
            if installer.is_file() && inf.is_file() {
                return Some((root.clone(), installer, inf));
            }
        }
    }
    None
}

fn install_display_driver() -> i32 {
    let Some((directory, installer, inf)) = usbmmidd_package() else {
        return 2;
    };
    let status = Command::new(&installer)
        .arg("install")
        .arg(&inf)
        .arg("usbmmidd")
        .current_dir(&directory)
        .status();
    match status {
        Ok(status) => match status.code() {
            // DevCon reports 1 when the driver is installed but needs a reboot.
            Some(1) => {
                record_display_driver();
                ERROR_SUCCESS_REBOOT_REQUIRED
            }
            Some(0) => {
                record_display_driver();
                0
            }
            Some(code) => code,
            None => 1603,
        },
        Err(_) => 1603,
    }
}

/// Remembers that CaCrRemote installed the driver so the uninstaller removes
/// only a driver it owns.
fn record_display_driver() {
    let _ = Command::new("reg")
        .args([
            "add",
            DISPLAY_DRIVER_MARKER,
            "/v",
            DISPLAY_DRIVER_MARKER_VALUE,
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ])
        .status();
}

fn install_audio_driver() -> i32 {
    let directory = executable_directory();
    let archive = directory.join("VBCABLE_Driver_Pack46.zip");
    let script = directory.join("install_vb_cable.ps1");
    let (Ok(script_text), true) = (std::fs::read_to_string(&script), archive.is_file()) else {
        return 2;
    };
    let command = format!(
        "$archive='{}'\n{}",
        archive.to_string_lossy().replace('\'', "''"),
        script_text
    );
    let encoded: String = {
        use base64::Engine as _;
        let bytes: Vec<u8> = command.encode_utf16().flat_map(u16::to_le_bytes).collect();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    };
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .status();
    status.ok().and_then(|status| status.code()).unwrap_or(1603)
}
