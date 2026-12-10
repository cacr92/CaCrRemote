//! macOS display-off privacy, from `macos/privacy/privacy_display_off.mm`
//! and `macos/virtual_display/headless_display.mm` (virtual display creation).
//!
//! The guard runs in a child process started with `--mac-privacy-display-guard`
//! so physical outputs are restored even if the GUI crashes: the child creates
//! a virtual display, disables every other output app-scoped, reports the
//! target over an inherited socket and restores the outputs when the socket
//! closes (or the owner dies).

use std::ffi::{c_void, CString};
use std::ptr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::CGSize;
use objc2_core_graphics::{
    CGBeginDisplayConfiguration, CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureOption, CGDirectDisplayID, CGDisplayIsActive, CGDisplayIsAsleep,
    CGDisplayIsInMirrorSet, CGDisplayIsOnline, CGError, CGGetActiveDisplayList,
    CGGetOnlineDisplayList,
};
use objc2_foundation::NSString;

pub const VIRTUAL_DISPLAY_NAME: &str = "CaCrRemote Virtual Display";
pub const GUARD_ARGUMENT: &str = "--mac-privacy-display-guard";

const GUARD_SOCKET: libc::c_int = 3;
const VENDOR: u64 = 0x4352;
const PRODUCT: u64 = 1;
const MAX_DISPLAY_WIDTH: u64 = 3840;
const DISPLAY_WAIT: Duration = Duration::from_secs(2);
const START_TIMEOUT: Duration = Duration::from_millis(6000);
const STOP_TIMEOUT: Duration = Duration::from_secs(6);

/// Online displays, or `None` when enumeration is inconclusive.
pub fn online_displays() -> Option<Vec<CGDirectDisplayID>> {
    // One call prevents a newly connected mirror from being truncated between
    // count and enumeration. A full buffer is inconclusive.
    let mut displays = vec![0u32; 128];
    let mut count = displays.len() as u32;
    if unsafe { CGGetOnlineDisplayList(count, displays.as_mut_ptr(), &mut count) }
        != CGError::Success
        || count == 0
        || count as usize == displays.len()
    {
        return None;
    }
    displays.truncate(count as usize);
    Some(displays)
}

pub fn active_displays() -> Option<Vec<CGDirectDisplayID>> {
    let mut count = 0u32;
    if unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) } != CGError::Success {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    let mut displays = vec![0u32; count as usize];
    let mut written = count;
    if unsafe { CGGetActiveDisplayList(count, displays.as_mut_ptr(), &mut written) }
        != CGError::Success
    {
        return None;
    }
    displays.truncate(written as usize);
    Some(displays)
}

/// Whether an online display is usable by the desktop.
pub fn display_enabled(id: CGDirectDisplayID) -> bool {
    CGDisplayIsOnline(id)
        && (CGDisplayIsActive(id) || CGDisplayIsInMirrorSet(id) || CGDisplayIsAsleep(id))
}

/// Enabled displays other than `exclude`; `None` when enumeration failed.
pub fn enabled_displays(exclude: CGDirectDisplayID) -> Option<Vec<CGDirectDisplayID>> {
    let mut displays = online_displays()?;
    displays.retain(|id| *id != exclude && display_enabled(*id));
    Some(displays)
}

/// The console session is the only place a physical display can be isolated.
pub fn session_on_console() -> bool {
    use objc2_core_foundation::{kCFBooleanTrue, CFBoolean, CFRetained, CFString};
    use objc2_core_graphics::CGSessionCopyCurrentDictionary;
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        return false;
    };
    // SAFETY: kCFBooleanTrue is the immortal boolean the framework emits.
    let true_ptr =
        unsafe { kCFBooleanTrue }.map(|value| value as *const CFBoolean as *const c_void);
    let key = CFString::from_str("kCGSessionOnConsoleKey");
    let mut value: *const c_void = ptr::null();
    // SAFETY: the session and key outlive the call, and `value` is ours.
    let present =
        unsafe { session.value_if_present(CFRetained::as_ptr(&key).as_ptr().cast(), &mut value) };
    present && true_ptr.is_some_and(|true_ptr| value == true_ptr)
}

/// Whether `target` is the only active output on the console session.
pub fn isolated(target: CGDirectDisplayID, displays: Option<Vec<CGDirectDisplayID>>) -> bool {
    if target == 0 {
        return false;
    }
    if !CGDisplayIsActive(target) || CGDisplayIsInMirrorSet(target) {
        return false;
    }
    if !session_on_console() {
        return false;
    }
    let Some(displays) = displays else {
        return false;
    };
    displays
        .iter()
        .all(|id| *id == target || (!CGDisplayIsActive(*id) && !CGDisplayIsInMirrorSet(*id)))
}

type SetDisplayEnabled = unsafe extern "C" fn(*mut c_void, CGDirectDisplayID, bool) -> CGError;

fn set_display_enabled_symbol() -> Option<SetDisplayEnabled> {
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGSConfigureDisplayEnabled".as_ptr()) };
    if symbol.is_null() {
        return None;
    }
    Some(unsafe { std::mem::transmute::<*mut c_void, SetDisplayEnabled>(symbol) })
}

fn set_displays_enabled(
    displays: &[CGDirectDisplayID],
    enabled: bool,
    scope: CGConfigureOption,
) -> CGError {
    if displays.is_empty() {
        return CGError::Success;
    }
    let Some(set_enabled) = set_display_enabled_symbol() else {
        return CGError::NotImplemented;
    };
    let mut config = ptr::null_mut();
    let mut result = unsafe { CGBeginDisplayConfiguration(&mut config) };
    if result != CGError::Success {
        return result;
    }
    for id in displays {
        result = unsafe { set_enabled(config.cast(), *id, enabled) };
        if result != CGError::Success {
            unsafe { CGCancelDisplayConfiguration(config) };
            return result;
        }
    }
    unsafe { CGCompleteDisplayConfiguration(config, scope) }
}

/// Re-enables previously disabled outputs, retrying one by one after unplugs.
pub fn restore_displays(displays: &[CGDirectDisplayID]) {
    if set_displays_enabled(displays, true, CGConfigureOption::ForSession) == CGError::Success {
        return;
    }
    for id in displays {
        let _ = set_displays_enabled(&[*id], true, CGConfigureOption::ForSession);
    }
}

/// Creates the isolated privacy desktop; the returned object owns the display.
pub fn create_virtual_display(serial: u64) -> Option<(CGDirectDisplayID, Retained<AnyObject>)> {
    unsafe {
        let descriptor_class = AnyClass::get(c"CGVirtualDisplayDescriptor")?;
        let mode_class = AnyClass::get(c"CGVirtualDisplayMode")?;
        let settings_class = AnyClass::get(c"CGVirtualDisplaySettings")?;
        let display_class = AnyClass::get(c"CGVirtualDisplay")?;

        // Runtime-only classes are allocated through raw pointers: they have
        // no static Rust type for objc2's retained-return conversion.
        let descriptor: *mut AnyObject = msg_send![descriptor_class, alloc];
        let descriptor: *mut AnyObject = msg_send![descriptor, init];
        let descriptor = Retained::from_raw(descriptor)?;
        let name = NSString::from_str(VIRTUAL_DISPLAY_NAME);
        let _: () = msg_send![&descriptor, setName: &*name];
        let _: () = msg_send![&descriptor, setMaxPixelsWide: MAX_DISPLAY_WIDTH];
        let _: () = msg_send![&descriptor, setMaxPixelsHigh: MAX_DISPLAY_WIDTH * 9 / 16];
        let _: () = msg_send![&descriptor, setSizeInMillimeters: CGSize::new(509.0, 286.0)];
        let _: () = msg_send![&descriptor, setVendorID: VENDOR];
        let _: () = msg_send![&descriptor, setProductID: PRODUCT];
        let _: () = msg_send![&descriptor, setSerialNum: serial];

        let screen: *mut AnyObject = msg_send![display_class, alloc];
        let screen: *mut AnyObject = msg_send![screen, initWithDescriptor: &*descriptor];
        let screen = Retained::from_raw(screen)?;

        let settings: *mut AnyObject = msg_send![settings_class, alloc];
        let settings: *mut AnyObject = msg_send![settings, init];
        let settings = Retained::from_raw(settings)?;
        let _: () = msg_send![&settings, setHiDPI: false];
        let modes = objc2_foundation::NSMutableArray::<AnyObject>::new();
        let standard_modes = objc2_foundation::NSMutableArray::<AnyObject>::new();
        // Keep 1080p60 first as the preferred mode.
        for width in [1920u64, MAX_DISPLAY_WIDTH, 2560, 1600, 1280] {
            for refresh in [60.0f64, 120.0, 144.0] {
                let mode: *mut AnyObject = msg_send![mode_class, alloc];
                let mode: *mut AnyObject = msg_send![
                    mode,
                    initWithWidth: width,
                    height: width * 9 / 16,
                    refreshRate: refresh
                ];
                let Some(mode) = Retained::from_raw(mode) else {
                    continue;
                };
                modes.addObject(&mode);
                if refresh == 60.0 {
                    standard_modes.addObject(&mode);
                }
            }
        }
        let _: () = msg_send![&settings, setModes: &*modes];
        let applied: bool = msg_send![&screen, applySettings: &*settings];
        if applied {
            let id: CGDirectDisplayID = msg_send![&screen, displayID];
            return Some((id, screen));
        }
        let _: () = msg_send![&settings, setModes: &*standard_modes];
        let applied: bool = msg_send![&screen, applySettings: &*settings];
        if applied {
            let id: CGDirectDisplayID = msg_send![&screen, displayID];
            return Some((id, screen));
        }
        None
    }
}

fn watch_guard_owner() -> Option<libc::c_int> {
    let owner = unsafe { libc::getppid() };
    if owner <= 1 {
        return None;
    }
    let events = unsafe { libc::kqueue() };
    if events < 0 {
        return None;
    }
    let mut changes = [
        libc::kevent {
            ident: owner as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: ptr::null_mut(),
        },
        libc::kevent {
            ident: GUARD_SOCKET as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD,
            fflags: 0,
            data: 0,
            udata: ptr::null_mut(),
        },
    ];
    let registered = unsafe {
        libc::kevent(
            events,
            changes.as_mut_ptr(),
            changes.len() as libc::c_int,
            ptr::null_mut(),
            0,
            ptr::null(),
        )
    };
    if registered < 0 || unsafe { libc::getppid() } != owner {
        unsafe { libc::close(events) };
        return None;
    }
    Some(events)
}

fn guard_released(events: libc::c_int, timeout: Option<Duration>) -> bool {
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    let timespec = timeout.map(|timeout| libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    });
    let timeout_ptr = timespec
        .as_ref()
        .map_or(ptr::null(), |timespec| timespec as *const libc::timespec);
    loop {
        let count = unsafe { libc::kevent(events, ptr::null(), 0, &mut event, 1, timeout_ptr) };
        if count < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return count != 0;
    }
}

#[cfg(target_os = "macos")]
pub fn guard_pid_path() -> Option<CString> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let written = unsafe {
        libc::proc_pidpath(
            libc::getpid(),
            buffer.as_mut_ptr() as *mut c_void,
            buffer.len() as u32,
        )
    };
    if written <= 0 {
        return None;
    }
    path_from_pidpath(&buffer[..written as usize])
}

fn path_from_pidpath(bytes: &[u8]) -> Option<CString> {
    // proc_pidpath returns the length without the terminator; a path can hold
    // no interior NUL, so a length that includes one just ends there.
    let bytes = &bytes[..bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len())];
    CString::new(bytes).ok()
}

/// The guard child's body. Returns the process exit code.
pub fn run_mac_privacy_display_guard() -> i32 {
    unsafe {
        let mut kind: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if libc::getsockopt(
            GUARD_SOCKET,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            &mut kind as *mut _ as *mut c_void,
            &mut size,
        ) != 0
            || kind != libc::SOCK_STREAM
        {
            return 1;
        }
        let no_sigpipe: libc::c_int = 1;
        if libc::setsockopt(
            GUARD_SOCKET,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            &no_sigpipe as *const _ as *const c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) != 0
        {
            return 1;
        }
    }
    let Some(events) = watch_guard_owner() else {
        return 1;
    };
    let Some((target, _owned)) = create_virtual_display(2) else {
        unsafe { libc::close(events) };
        return 1;
    };
    let await_ready = |ready: &dyn Fn() -> bool| -> bool {
        let deadline = Instant::now() + DISPLAY_WAIT;
        while !guard_released(events, Some(Duration::ZERO)) {
            if ready() {
                return true;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    };
    // WindowServer publishes the virtual target and applies topology
    // asynchronously, so the enabled set is read only once it is online.
    if await_ready(&|| CGDisplayIsOnline(target)) {
        if let Some(displays) = enabled_displays(target) {
            if set_displays_enabled(&displays, false, CGConfigureOption::ForAppOnly)
                == CGError::Success
            {
                let isolated_now = await_ready(&|| isolated(target, online_displays()));
                if isolated_now {
                    let written = unsafe {
                        libc::write(
                            GUARD_SOCKET,
                            &target as *const _ as *const c_void,
                            std::mem::size_of::<CGDirectDisplayID>(),
                        )
                    };
                    if written == std::mem::size_of::<CGDirectDisplayID>() as isize {
                        guard_released(events, None);
                    }
                }
                restore_displays(&displays);
            }
        }
    }
    unsafe { libc::close(events) };
    0
}

/// Parent-side display isolation: owns the guard process and its socket.
#[derive(Default)]
pub struct MacPrivacyDisplayOff {
    socket: Mutex<Option<libc::c_int>>,
    child: Mutex<libc::pid_t>,
    previous_displays: Mutex<Vec<CGDirectDisplayID>>,
    target: Mutex<CGDirectDisplayID>,
}

impl MacPrivacyDisplayOff {
    pub fn target(&self) -> CGDirectDisplayID {
        *self
            .target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn start(&self) -> Result<(), String> {
        // The parent can repair the outputs even if the guard dies during setup.
        let Some(displays) = enabled_displays(0) else {
            return Err("Cannot enumerate macOS displays before privacy".into());
        };
        let Some(executable) = guard_pid_path() else {
            return Err("Cannot prepare macOS display guard".into());
        };
        let mut sockets = [0 as libc::c_int; 2];
        if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sockets.as_mut_ptr()) }
            != 0
        {
            return Err("Cannot prepare macOS display guard".into());
        }
        if unsafe { libc::fcntl(sockets[0], libc::F_SETFD, libc::FD_CLOEXEC) } < 0
            || unsafe { libc::fcntl(sockets[1], libc::F_SETFD, libc::FD_CLOEXEC) } < 0
        {
            unsafe {
                libc::close(sockets[0]);
                libc::close(sockets[1]);
            }
            return Err("Cannot isolate the macOS display guard socket".into());
        }
        let Ok(argument) = CString::new(GUARD_ARGUMENT) else {
            unsafe {
                libc::close(sockets[0]);
                libc::close(sockets[1]);
            }
            return Err("Cannot prepare macOS display guard".into());
        };
        let mut actions: libc::posix_spawn_file_actions_t = unsafe { std::mem::zeroed() };
        let mut attributes: libc::posix_spawnattr_t = unsafe { std::mem::zeroed() };
        let mut result = unsafe { libc::posix_spawn_file_actions_init(&mut actions) };
        if result == 0 {
            result = unsafe { libc::posix_spawnattr_init(&mut attributes) };
            if result == 0 {
                result = unsafe { libc::posix_spawnattr_setpgroup(&mut attributes, 0) };
                if result == 0 {
                    result = unsafe {
                        libc::posix_spawnattr_setflags(
                            &mut attributes,
                            (libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETPGROUP)
                                as libc::c_short,
                        )
                    };
                }
                if result == 0 {
                    result = unsafe {
                        libc::posix_spawn_file_actions_adddup2(
                            &mut actions,
                            sockets[1],
                            GUARD_SOCKET,
                        )
                    };
                }
                let mut pid: libc::pid_t = 0;
                if result == 0 {
                    let arguments = [
                        executable.as_ptr() as *mut libc::c_char,
                        argument.as_ptr() as *mut libc::c_char,
                        ptr::null_mut(),
                    ];
                    let environment = unsafe { *libc::_NSGetEnviron() };
                    result = unsafe {
                        libc::posix_spawn(
                            &mut pid,
                            executable.as_ptr(),
                            &actions,
                            &attributes,
                            arguments.as_ptr(),
                            environment,
                        )
                    };
                    if result == 0 {
                        *self
                            .child
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = pid;
                    }
                }
                unsafe { libc::posix_spawnattr_destroy(&mut attributes) };
            }
            unsafe { libc::posix_spawn_file_actions_destroy(&mut actions) };
        }
        unsafe { libc::close(sockets[1]) };
        if result == 0 {
            *self
                .previous_displays
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = displays;
        }
        *self
            .socket
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sockets[0]);
        let mut target: CGDirectDisplayID = 0;
        let mut channel = libc::pollfd {
            fd: sockets[0],
            events: libc::POLLIN,
            revents: 0,
        };
        let ready =
            unsafe { libc::poll(&mut channel, 1, START_TIMEOUT.as_millis() as libc::c_int) };
        let received = if ready > 0 {
            unsafe {
                libc::recv(
                    sockets[0],
                    &mut target as *mut _ as *mut c_void,
                    std::mem::size_of::<CGDirectDisplayID>(),
                    libc::MSG_WAITALL,
                )
            }
        } else {
            -1
        };
        *self
            .target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = target;
        let healthy = self.healthy();
        if result != 0
            || ready <= 0
            || received != std::mem::size_of::<CGDirectDisplayID>() as isize
            || !healthy
        {
            self.stop();
            return Err("macOS could not isolate the desktop on a virtual display".into());
        }
        Ok(())
    }

    pub fn healthy(&self) -> bool {
        let socket = *self
            .socket
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(socket) = socket else {
            return false;
        };
        let mut channel = libc::pollfd {
            fd: socket,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut channel, 1, 0) };
        ready == 0 && isolated(self.target(), online_displays())
    }

    pub fn stop(&self) {
        if let Some(socket) = self
            .socket
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            unsafe {
                libc::shutdown(socket, libc::SHUT_RDWR);
                libc::close(socket);
            }
        }
        let mut child = self
            .child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *child > 0 {
            let deadline = Instant::now() + STOP_TIMEOUT;
            loop {
                let mut status = 0;
                let result = unsafe { libc::waitpid(*child, &mut status, libc::WNOHANG) };
                if result == *child
                    || (result < 0
                        && std::io::Error::last_os_error().kind()
                            != std::io::ErrorKind::Interrupted)
                {
                    break;
                }
                if Instant::now() >= deadline {
                    unsafe {
                        libc::kill(*child, libc::SIGKILL);
                        while libc::waitpid(*child, &mut status, 0) < 0
                            && std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                        {}
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            *child = -1;
        }
        drop(child);
        let displays = std::mem::take(
            &mut *self
                .previous_displays
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let displays: Vec<CGDirectDisplayID> = displays
            .into_iter()
            .filter(|id| display_enabled(*id))
            .collect();
        restore_displays(&displays);
        *self
            .target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = 0;
    }
}

impl Drop for MacPrivacyDisplayOff {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pidpath_stops_at_the_terminator() {
        assert_eq!(
            path_from_pidpath(b"/usr/bin/cacrremote\0trailing"),
            Some(CString::new("/usr/bin/cacrremote").expect("path has no NUL"))
        );
        assert_eq!(
            path_from_pidpath(b"/usr/bin/cacrremote"),
            Some(CString::new("/usr/bin/cacrremote").expect("path has no NUL"))
        );
    }

    #[test]
    fn isolation_requires_a_target() {
        assert!(!isolated(0, Some(vec![1, 2])));
    }
}
