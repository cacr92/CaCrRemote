//! Crash-recovery daemon, from `platform/{macos,windows}/runtime_daemon.*`.
//!
//! With the setting enabled the GUI starts a small copy of itself that only
//! watches the original process. If the GUI dies without releasing its control
//! channel, the watcher starts it again one second later; a normal quit or a
//! sign-out disarms it. The watcher lives in its own process so enabling or
//! disabling the setting never replaces or interrupts a running session.

use std::ffi::OsString;

/// The watcher argument, also the marker that keeps a restart from opening a
/// second GUI before the first one has really exited.
pub const MAC_DAEMON_ARGUMENT: &str = "--mac-daemon";
pub const WINDOWS_DAEMON_ARGUMENT: &str = "--windows-daemon";

/// True when this process was started as the crash-recovery watcher.
pub fn is_daemon_invocation(arguments: &[OsString]) -> bool {
    arguments.get(1).is_some_and(|argument| {
        argument == MAC_DAEMON_ARGUMENT || argument == WINDOWS_DAEMON_ARGUMENT
    })
}

/// Runs the watcher when `arguments` ask for it; `None` means a normal launch.
pub fn run(arguments: &[OsString]) -> Option<i32> {
    match arguments.get(1).and_then(|argument| argument.to_str()) {
        Some(MAC_DAEMON_ARGUMENT) => Some({
            #[cfg(target_os = "macos")]
            {
                crate::runtime_daemon_macos::run(arguments)
            }
            #[cfg(not(target_os = "macos"))]
            {
                1
            }
        }),
        Some(WINDOWS_DAEMON_ARGUMENT) => Some({
            #[cfg(target_os = "windows")]
            {
                crate::runtime_daemon_windows::run(arguments)
            }
            #[cfg(not(target_os = "windows"))]
            {
                1
            }
        }),
        _ => None,
    }
}

/// Records the executable and GUI arguments a restart must reuse.
pub fn initialize(arguments: Vec<OsString>) {
    #[cfg(target_os = "macos")]
    crate::runtime_daemon_macos::initialize(arguments);
    #[cfg(target_os = "windows")]
    crate::runtime_daemon_windows::initialize(arguments);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = arguments;
}

/// Starts or stops the watcher. A configuration-only caller is a no-op.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return crate::runtime_daemon_macos::set_enabled(enabled);
    #[cfg(target_os = "windows")]
    return crate::runtime_daemon_windows::set_enabled(enabled);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// Stops the watcher on a normal exit. `restart` leaves it armed until this
/// process exits, as the original does while unwinding a failed startup.
pub fn shutdown(restart: bool) {
    #[cfg(target_os = "macos")]
    crate::runtime_daemon_macos::shutdown(restart);
    #[cfg(target_os = "windows")]
    crate::runtime_daemon_windows::shutdown(restart);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = restart;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_second_argument_starts_the_watcher() {
        let argument = |value: &str| OsString::from(value);
        assert!(is_daemon_invocation(&[
            argument("/Applications/CaCrRemote"),
            argument(MAC_DAEMON_ARGUMENT),
        ]));
        assert!(is_daemon_invocation(&[
            argument("C:\\CaCrRemote.exe"),
            argument(WINDOWS_DAEMON_ARGUMENT),
        ]));
        assert!(!is_daemon_invocation(&[argument(MAC_DAEMON_ARGUMENT)]));
        assert!(!is_daemon_invocation(&[
            argument("/Applications/CaCrRemote"),
            argument("--autostart"),
        ]));
        assert_eq!(run(&[argument("/Applications/CaCrRemote")]), None);
    }
}
