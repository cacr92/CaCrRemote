//! Windows login item: an elevated logon task, from
//! `platform/windows/autostart.cpp` and `autostart_task.h`.
//!
//! The task starts the current user's interactive token at logon with the
//! highest available level, so remote input reaches elevated windows without a
//! manual elevated launch. `Run` entries written by older builds are still
//! recognised, and are removed once the task is registered.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows::core::{IUnknown, BSTR, GUID};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND as WIN32_ERROR_FILE_NOT_FOUND,
    ERROR_PATH_NOT_FOUND as WIN32_ERROR_PATH_NOT_FOUND, RPC_E_CHANGED_MODE, WIN32_ERROR,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN,
};
use windows::Win32::System::Variant::VARIANT;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ,
};

use crate::autostart_task::{autostart_task_name, build_task_xml};
use crate::single_instance::current_user_sid;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The argument the login task passes so the app can stay in the tray.
const AUTOSTART_ARGUMENT: &str = "--autostart";
/// `kAutostartRequiresElevation`: a debug build keeps the plain `Run` entry so
/// manually elevating the developer's app does not create an elevated task.
const REQUIRES_ELEVATION: bool = !cfg!(debug_assertions);
const CLSID_TASK_SCHEDULER: GUID = GUID::from_u128(0x0f87369f_a4e5_4cfc_bd3e_73e6154572dd);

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

fn write_run_entry(app_name: &str, executable: &str) -> bool {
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
fn remove_run_entry(app_name: &str) -> bool {
    let key = wide(RUN_KEY);
    let value = wide(app_name);
    // SAFETY: both strings are NUL-terminated.
    let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
    result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND
}

/// COM for the Task Scheduler call; a thread that already has an apartment
/// (a Tauri command worker) keeps it and is not uninitialized here.
struct Apartment {
    owned: bool,
    usable: bool,
}

impl Apartment {
    fn enter() -> Self {
        // SAFETY: no preconditions; the matching CoUninitialize runs in Drop.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Self {
                owned: true,
                usable: true,
            }
        } else if result == RPC_E_CHANGED_MODE {
            Self {
                owned: false,
                usable: true,
            }
        } else {
            Self {
                owned: false,
                usable: false,
            }
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

fn with_task_folder<T>(run: impl FnOnce(&ITaskFolder) -> Result<T, String>) -> Result<T, String> {
    let apartment = Apartment::enter();
    if !apartment.usable {
        return Err("COM is unavailable for Task Scheduler".to_string());
    }
    // SAFETY: in-process creation of the local Task Scheduler server.
    let service: ITaskService = unsafe {
        CoCreateInstance(
            &CLSID_TASK_SCHEDULER,
            None::<&IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
    }
    .map_err(|error| error.to_string())?;
    let empty = VARIANT::default();
    // SAFETY: a local connection takes no credentials; the variants live for
    // the call.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .map_err(|error| error.to_string())?;
    // SAFETY: the root task folder always exists.
    let folder =
        unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|error| error.to_string())?;
    run(&folder)
}

/// Whether the error only means the task was never registered.
fn task_missing(error: &windows::core::Error) -> bool {
    matches!(
        WIN32_ERROR::from_error(error),
        Some(WIN32_ERROR_FILE_NOT_FOUND | WIN32_ERROR_PATH_NOT_FOUND)
    )
}

fn register_logon_task(app_name: &str, executable: &str) -> Result<(), String> {
    let sid = current_user_sid()?;
    let Some(directory) = Path::new(executable).parent() else {
        return Err("The executable has no directory".to_string());
    };
    let name = BSTR::from(autostart_task_name(app_name, &sid));
    let xml = BSTR::from(build_task_xml(
        &sid,
        executable,
        &directory.to_string_lossy(),
        AUTOSTART_ARGUMENT,
    ));
    with_task_folder(|folder| {
        let user: VARIANT = sid.as_str().into();
        let empty = VARIANT::default();
        // SAFETY: name, XML and variants live for the call; the task replaces
        // any definition this app registered before.
        unsafe {
            folder.RegisterTask(
                &name,
                &xml,
                TASK_CREATE_OR_UPDATE.0,
                &user,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
        }
        .map_err(|error| format!("Cannot register the logon task: {error}"))?;
        Ok(())
    })
}

/// A task that was never registered counts as removed.
fn delete_logon_task(app_name: &str) -> bool {
    let Ok(sid) = current_user_sid() else {
        return false;
    };
    let name = BSTR::from(autostart_task_name(app_name, &sid));
    with_task_folder(|folder| {
        // SAFETY: `name` lives for the call.
        match unsafe { folder.DeleteTask(&name, 0) } {
            Ok(()) => Ok(()),
            Err(error) if task_missing(&error) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    })
    .is_ok()
}

fn logon_task_enabled(app_name: &str) -> bool {
    let Ok(sid) = current_user_sid() else {
        return false;
    };
    let name = BSTR::from(autostart_task_name(app_name, &sid));
    with_task_folder(|folder| {
        // SAFETY: the folder and name live for the calls.
        let task = unsafe { folder.GetTask(&name) }.map_err(|error| error.to_string())?;
        let enabled = unsafe { task.Enabled() }.map_err(|error| error.to_string())?;
        Ok(enabled.as_bool())
    })
    .unwrap_or(false)
}

/// True when the logon task or a legacy `Run` entry starts the app. The legacy
/// entry still counts so an install upgraded from an older build keeps its
/// login item until the task is registered.
pub fn is_autostart_enabled(app_name: &str) -> bool {
    if !REQUIRES_ELEVATION {
        return matches!(run_command(app_name), Ok(Some(_)));
    }
    logon_task_enabled(app_name) || matches!(run_command(app_name), Ok(Some(_)))
}

/// Registers the elevated logon task. Fails without touching the existing
/// login item when the task cannot be created.
pub fn enable_autostart(app_name: &str, executable: &str) -> bool {
    if app_name.is_empty() || executable.is_empty() {
        return false;
    }
    let path = Path::new(executable);
    if !path.is_absolute() || !path.is_file() {
        return false;
    }
    if !REQUIRES_ELEVATION {
        return write_run_entry(app_name, executable);
    }
    if register_logon_task(app_name, executable).is_err() {
        return false;
    }
    // The Run entry from older builds is superseded by the task.
    let _ = remove_run_entry(app_name);
    true
}

pub fn disable_autostart(app_name: &str) -> bool {
    // A debug build never owns a task, so it must not touch an installed one.
    if REQUIRES_ELEVATION && !delete_logon_task(app_name) {
        return false;
    }
    remove_run_entry(app_name)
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

    #[test]
    fn an_absent_logon_task_is_off() {
        assert!(!logon_task_enabled("CaCrRemote Test Entry"));
    }

    #[test]
    fn a_legacy_run_entry_still_enables_the_login_item() {
        let name = "CaCrRemote Test Entry";
        assert!(write_run_entry(name, r"C:\CaCrRemote\CaCrRemote.exe"));
        assert!(is_autostart_enabled(name));
        assert!(remove_run_entry(name));
        assert!(!is_autostart_enabled(name));
    }
}
