//! Windows login item, from `platform/windows/autostart.cpp`.
//!
//! The native build registered an elevated logon task through the Task
//! Scheduler COM API, which `windows-sys` does not expose. This uses the
//! per-user `Run` entry instead: the host starts at logon without the
//! highest-available token, so input into elevated windows still needs a
//! manually elevated start.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// The running executable, resolved through symlinks when possible.
pub fn autostart_executable_path() -> String {
    let Ok(executable) = std::env::current_exe() else {
        return String::new();
    };
    std::fs::canonicalize(&executable)
        .unwrap_or(executable)
        .to_string_lossy()
        .into_owned()
}

/// `Ok(None)` means the entry does not exist; `Err` is a registry failure.
fn run_command(app_name: &str) -> Result<Option<String>, u32> {
    let key = wide(RUN_KEY);
    let value = wide(app_name);
    let mut size = 0u32;
    // SAFETY: a null buffer asks `RegGetValueW` for the required byte size.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if result != ERROR_SUCCESS {
        return Err(result);
    }
    // The size includes the terminating NUL.
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    // SAFETY: the buffer holds at least `size` bytes.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(result);
    }
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
    Ok(Some(String::from_utf16_lossy(&buffer[..end])))
}

pub fn is_autostart_enabled(app_name: &str) -> bool {
    matches!(run_command(app_name), Ok(Some(_)))
}

pub fn enable_autostart(app_name: &str, executable: &str) -> bool {
    if app_name.is_empty() || executable.is_empty() {
        return false;
    }
    let path = Path::new(executable);
    if !path.is_absolute() || !path.is_file() {
        return false;
    }
    let key_path = wide(RUN_KEY);
    let mut key = null_mut();
    // SAFETY: the returned handle is closed below on the success path only;
    // failure leaves it untouched and closes nothing.
    let opened = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        )
    };
    if opened != ERROR_SUCCESS {
        return false;
    }
    let name = wide(app_name);
    let command = format!("\"{executable}\"");
    let data = wide(&command);
    // SAFETY: the key is open for writing and `data` ends with a NUL.
    let result = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            u32::try_from(data.len() * std::mem::size_of::<u16>()).unwrap_or(0),
        )
    };
    // SAFETY: `key` came from RegCreateKeyExW and is no longer used.
    unsafe { RegCloseKey(key) };
    result == ERROR_SUCCESS
}

/// An already absent entry counts as removed.
pub fn disable_autostart(app_name: &str) -> bool {
    let key = wide(RUN_KEY);
    let value = wide(app_name);
    // SAFETY: both strings are NUL-terminated.
    let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
    result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_missing_executable_is_refused() {
        assert!(!enable_autostart("CaCrRemote", ""));
        assert!(!enable_autostart("", "C:\\CaCrRemote\\cacrremote.exe"));
        assert!(!enable_autostart("CaCrRemote", "cacrremote.exe"));
    }

    #[test]
    fn an_absent_run_entry_is_off() {
        // A value name no installer writes; reads must not create anything.
        assert!(!is_autostart_enabled("CaCrRemote Test Entry"));
    }
}
