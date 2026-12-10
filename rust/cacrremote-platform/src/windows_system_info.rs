//! Windows machine identity, from `platform/windows/system_info.cpp`.
//!
//! Only the DNS hostname is needed by the host announcement. The MAC helper
//! in the C++ file is a machine hint with no caller in the desktop host.

use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};

pub fn host_name() -> String {
    let mut size = 0u32;
    // SAFETY: the first call may fail with ERROR_MORE_DATA to report the size;
    // a null buffer is accepted for that query.
    unsafe {
        GetComputerNameExW(ComputerNameDnsHostname, std::ptr::null_mut(), &mut size);
    }
    if size == 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; size as usize];
    // SAFETY: the buffer holds exactly the reported number of UTF-16 units.
    if unsafe { GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut size) } == 0 {
        return String::new();
    }
    buffer.truncate(size as usize);
    String::from_utf16_lossy(&buffer)
}
