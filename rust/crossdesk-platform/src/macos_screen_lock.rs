//! macOS screen lock, from `platform/macos/screen_lock.cpp`.
//!
//! Querying reads the console session dictionary. Locking uses the private
//! `SACLockScreenImmediate` entry point in login.framework, resolved at
//! runtime so a missing entry point just fails.

use std::ffi::CString;
use std::ptr;
use std::sync::OnceLock;

use objc2_core_foundation::{kCFBooleanTrue, CFBoolean, CFRetained, CFString};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenLockState {
    #[default]
    Unknown,
    Unlocked,
    Locked,
}

pub fn query_screen_lock() -> ScreenLockState {
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        return ScreenLockState::Unknown;
    };
    // SAFETY: kCFBooleanTrue is the immortal boolean the framework emits.
    let true_ptr =
        unsafe { kCFBooleanTrue }.map(|value| value as *const CFBoolean as *const std::ffi::c_void);
    let is_true = |key: &str| {
        let key = CFString::from_str(key);
        let mut value: *const std::ffi::c_void = ptr::null();
        // SAFETY: the session and key outlive the call, and `value` is ours.
        let present = unsafe {
            session.value_if_present(CFRetained::as_ptr(&key).as_ptr().cast(), &mut value)
        };
        present && true_ptr.is_some_and(|true_ptr| value == true_ptr)
    };
    // A locked screen leaves the session off the console.
    if is_true("CGSSessionScreenIsLocked") {
        ScreenLockState::Locked
    } else if is_true("kCGSessionOnConsoleKey") {
        ScreenLockState::Unlocked
    } else {
        ScreenLockState::Unknown
    }
}

static LOCK_SCREEN: OnceLock<Option<unsafe extern "C" fn() -> libc::c_int>> = OnceLock::new();

pub fn lock_screen() -> bool {
    let lock = *LOCK_SCREEN.get_or_init(|| {
        let path = CString::new("/System/Library/PrivateFrameworks/login.framework/login").ok()?;
        // SAFETY: dlopen only maps the framework for the dlsym below.
        let framework = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if framework.is_null() {
            return None;
        }
        let name = CString::new("SACLockScreenImmediate").ok()?;
        // SAFETY: reading a symbol from the framework just opened.
        let symbol = unsafe { libc::dlsym(framework, name.as_ptr()) };
        if symbol.is_null() {
            return None;
        }
        // SAFETY: this is the private entry point's documented signature.
        Some(unsafe {
            std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn() -> libc::c_int>(symbol)
        })
    });
    // SAFETY: the pointer came from the framework and is non-null here.
    lock.is_some_and(|lock| unsafe { lock() } == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_reports_a_known_state() {
        assert!(matches!(
            query_screen_lock(),
            ScreenLockState::Unknown | ScreenLockState::Unlocked | ScreenLockState::Locked
        ));
    }
}
