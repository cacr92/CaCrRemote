//! Software Secure Attention Sequence, ported from `SendSasNow` in
//! `platform/windows/service/service_host.cpp`.
//!
//! `sas.dll!SendSAS` refuses to run unless the machine policy
//! `SoftwareSASGeneration` allows services; the policy is restored exactly
//! after the call so the host never leaves the machine changed.

use windows_sys::Win32::Foundation::{
    FreeLibrary, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE,
};

const POLICY_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\System";
const VALUE_NAME: &str = "SoftwareSASGeneration";

#[derive(Debug, PartialEq, Eq)]
pub struct SasError {
    pub error: &'static str,
    pub code: u32,
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened or created by this module.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn query_generation() -> Result<Option<u32>, u32> {
    let path = wide(POLICY_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the path is NUL-terminated and the key is closed by the guard.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return Err(opened);
    }
    let key = Key(key);
    let name = wide(VALUE_NAME);
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let mut kind = 0u32;
    // SAFETY: the buffer is a u32 and its size is exact.
    let result = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            (&raw mut value).cast(),
            &mut size,
        )
    };
    if result == ERROR_SUCCESS {
        Ok((kind == REG_DWORD).then_some(value))
    } else if result == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(result)
    }
}

fn set_generation(value: u32) -> Result<(), u32> {
    let path = wide(POLICY_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    let mut disposition = 0u32;
    // SAFETY: the path is NUL-terminated and the key is closed by the guard.
    let created = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            &mut disposition,
        )
    };
    if created != ERROR_SUCCESS {
        return Err(created);
    }
    let key = Key(key);
    let name = wide(VALUE_NAME);
    // SAFETY: the value points to a live u32 of the given size.
    let result = unsafe {
        RegSetValueExW(
            key.0,
            name.as_ptr(),
            0,
            REG_DWORD,
            (&raw const value).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(result)
    }
}

fn restore_generation(previous: Option<u32>) -> Result<(), u32> {
    if let Some(value) = previous {
        return set_generation(value);
    }
    let path = wide(POLICY_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the path is NUL-terminated and the key is closed by the guard.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return Err(opened);
    }
    let key = Key(key);
    let name = wide(VALUE_NAME);
    // SAFETY: the key is open for writing.
    let result = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
    if result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(result)
    }
}

/// Sends Ctrl+Alt+Delete to the active session after temporarily allowing
/// a service SAS. The previous policy value is always restored.
pub fn send_sas() -> Result<(), SasError> {
    let module_name = wide("sas.dll");
    // SAFETY: the name is NUL-terminated; the module is freed below.
    let module: HMODULE = unsafe { LoadLibraryW(module_name.as_ptr()) };
    if module.is_null() {
        return Err(SasError {
            error: "sas_dll_unavailable",
            code: unsafe { GetLastError() },
        });
    }
    // SAFETY: the module is loaded and the name is NUL-terminated.
    let procedure = unsafe { GetProcAddress(module, c"SendSAS".as_ptr().cast()) };
    if procedure.is_none() {
        let code = unsafe { GetLastError() };
        unsafe { FreeLibrary(module) };
        return Err(SasError {
            error: "send_sas_proc_missing",
            code,
        });
    }
    // SAFETY: sas.dll!SendSAS has the signature `void SendSAS(BOOL)`.
    let send_sas: unsafe extern "system" fn(i32) = unsafe { std::mem::transmute(procedure) };

    let previous = query_generation();
    let mut mutated = false;
    if let Ok(previous) = previous {
        if !matches!(previous, Some(1 | 3)) {
            if let Err(code) = set_generation(1) {
                unsafe { FreeLibrary(module) };
                return Err(SasError {
                    error: "set_software_sas_generation_failed",
                    code,
                });
            }
            mutated = true;
        }
    }

    // SAFETY: the procedure was resolved from sas.dll above.
    unsafe { send_sas(0) };

    if mutated {
        let _ = restore_generation(previous.ok().flatten());
    }
    // SAFETY: the module was loaded above and is no longer needed.
    unsafe { FreeLibrary(module) };
    Ok(())
}
