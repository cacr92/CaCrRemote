//! Windows screen lock, from `platform/windows/screen_lock.cpp`.
//!
//! The host only needs the lock command; the C++ unlock service and session
//! probing are not part of the desktop host.

use windows_sys::Win32::System::Shutdown::LockWorkStation;

pub fn lock_screen() -> bool {
    // SAFETY: LockWorkStation has no pointer arguments.
    unsafe { LockWorkStation() != 0 }
}
