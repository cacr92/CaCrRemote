//! macOS crash-recovery daemon, from `platform/macos/runtime_daemon.mm`.
//!
//! The GUI spawns this same executable as `--mac-daemon` with a control socket
//! on fd 3. The child watches the GUI process through kqueue; when the GUI
//! exits without sending `S`, it execs the GUI again one second later. Sign-out
//! and power-off disarm the restart, because AppKit posts
//! `NSWorkspaceWillPowerOffNotification` inside the login session.

use std::ffi::{CString, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::io::RawFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopRunResult};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSWorkspace, NSWorkspaceWillPowerOffNotification};
use objc2_foundation::{NSNotification, NSObjectProtocol};
use std::ptr::NonNull;

use crate::runtime_daemon::MAC_DAEMON_ARGUMENT;

/// The fixed descriptor the watcher reads commands from.
const CONTROL_FD: RawFd = 3;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const RESTART_DELAY: Duration = Duration::from_secs(1);

// macOS-only libSystem entry point the `libc` crate does not export.
extern "C" {
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
    ) -> libc::c_int;
}

struct State {
    initialized: bool,
    executable: PathBuf,
    /// The watcher's own arguments: `--mac-daemon` and the GUI's arguments.
    arguments: Vec<OsString>,
    socket: RawFd,
    child: libc::pid_t,
}

impl State {
    fn new() -> Self {
        Self {
            initialized: false,
            executable: PathBuf::new(),
            arguments: Vec::new(),
            socket: -1,
            child: -1,
        }
    }

    fn stop(&mut self) {
        if self.socket >= 0 {
            send(self.socket, b'S');
            // SAFETY: the descriptor is owned by this state.
            unsafe { libc::close(self.socket) };
            self.socket = -1;
        }
        reap(self.child);
        self.child = -1;
    }
}

fn instance() -> &'static Mutex<State> {
    static DAEMON: OnceLock<Mutex<State>> = OnceLock::new();
    DAEMON.get_or_init(|| Mutex::new(State::new()))
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    instance()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn initialize(arguments: Vec<OsString>) {
    let mut state = lock();
    if state.initialized {
        state.stop();
    }
    state.initialized = true;
    state.arguments.clear();
    let Ok(executable) = std::env::current_exe().and_then(|path| path.canonicalize()) else {
        return;
    };
    state.executable = executable;
    state.arguments.push(OsString::from(MAC_DAEMON_ARGUMENT));
    state.arguments.extend(arguments);
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let mut state = lock();
    // Configuration-only callers do not own a GUI watcher.
    if !state.initialized {
        return Ok(());
    }
    if !enabled {
        state.stop();
        return Ok(());
    }
    if state.child >= 0 {
        let mut descriptor = poll_descriptor(state.socket);
        // SAFETY: the descriptor belongs to this state and is polled read-only.
        if unsafe { libc::poll(&mut descriptor, 1, 0) } == 0 {
            return Ok(());
        }
        state.stop();
    }
    if state.executable.as_os_str().is_empty() {
        return Err("Cannot resolve the executable for the daemon".into());
    }

    // SAFETY: all-zeroes is a valid `sigset_t` before it is filled.
    let mut empty: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: the sets are plain bitmaps owned by this frame.
    unsafe {
        libc::sigemptyset(&mut empty);
    }
    let mut defaults: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: same as above.
    unsafe {
        libc::sigfillset(&mut defaults);
    }

    let mut sockets = [0; 2];
    // SAFETY: `sockets` holds two writable descriptors.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sockets.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // Keep IPC away from stdio and the fixed child descriptor, including when
    // the application was launched with one or more standard streams closed.
    // SAFETY: both descriptors are open and belong to this frame.
    let parent = unsafe { libc::fcntl(sockets[0], libc::F_DUPFD_CLOEXEC, CONTROL_FD + 1) };
    let child_socket = unsafe { libc::fcntl(sockets[1], libc::F_DUPFD_CLOEXEC, CONTROL_FD + 1) };
    let duplicate_error = io::Error::last_os_error();
    // SAFETY: the original descriptors are no longer needed.
    unsafe {
        libc::close(sockets[0]);
        libc::close(sockets[1]);
    }
    if parent < 0 || child_socket < 0 {
        return Err(duplicate_error.to_string());
    }
    if !configure_socket(parent) || !configure_socket(child_socket) {
        // SAFETY: both duplicates belong to this frame.
        unsafe {
            libc::close(parent);
            libc::close(child_socket);
        }
        return Err(io::Error::last_os_error().to_string());
    }

    let pid = spawn_watcher(&state, child_socket, &empty, &defaults);
    // SAFETY: the parent keeps only its end of the socket.
    unsafe { libc::close(child_socket) };
    let pid = match pid {
        Ok(pid) => pid,
        Err(error) => {
            unsafe { libc::close(parent) };
            return Err(error);
        }
    };
    state.socket = parent;
    state.child = pid;
    if !receive(state.socket, b'R') || !send(state.socket, b'A') || !receive(state.socket, b'A') {
        state.stop();
        return Err("Daemon did not acknowledge startup".into());
    }
    Ok(())
}

pub fn shutdown(restart: bool) {
    let mut state = lock();
    if restart {
        // Leave the helper armed until this process exits and its socket closes.
        state.socket = -1;
        state.child = -1;
    } else {
        state.stop();
    }
}

/// Spawns the watcher with only stdio and the control socket, like
/// `POSIX_SPAWN_CLOEXEC_DEFAULT` in the original.
fn spawn_watcher(
    state: &State,
    child_socket: RawFd,
    empty: &libc::sigset_t,
    defaults: &libc::sigset_t,
) -> Result<libc::pid_t, String> {
    let mut actions: libc::posix_spawn_file_actions_t = unsafe { std::mem::zeroed() };
    let mut attributes: libc::posix_spawnattr_t = unsafe { std::mem::zeroed() };
    // SAFETY: the objects are zeroed and only used while initialized.
    let initialized = unsafe { libc::posix_spawn_file_actions_init(&mut actions) } == 0;
    if !initialized {
        return Err(io::Error::last_os_error().to_string());
    }
    let attributes_ready = unsafe { libc::posix_spawnattr_init(&mut attributes) } == 0;
    let mut result = if attributes_ready { 0 } else { -1 };
    if result == 0 {
        // SAFETY: all handles are initialized and the calls only touch them.
        result = unsafe {
            libc::posix_spawn_file_actions_adddup2(&mut actions, child_socket, CONTROL_FD)
        };
    }
    for fd in 0..=libc::STDERR_FILENO {
        if result != 0 {
            break;
        }
        // SAFETY: fcntl only inspects the descriptor.
        result = if unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0 {
            unsafe { posix_spawn_file_actions_addinherit_np(&mut actions, fd) }
        } else {
            let null = b"/dev/null\0";
            unsafe {
                libc::posix_spawn_file_actions_addopen(
                    &mut actions,
                    fd,
                    null.as_ptr().cast(),
                    libc::O_RDWR,
                    0,
                )
            }
        };
    }
    if result == 0 {
        // SAFETY: the set is initialized by the caller.
        result = unsafe { libc::posix_spawnattr_setsigmask(&mut attributes, empty) };
    }
    if result == 0 {
        // SAFETY: the set is initialized by the caller.
        result = unsafe { libc::posix_spawnattr_setsigdefault(&mut attributes, defaults) };
    }
    if result == 0 {
        // SAFETY: the attribute object is initialized.
        result = unsafe { libc::posix_spawnattr_setpgroup(&mut attributes, 0) };
    }
    if result == 0 {
        // SAFETY: the attribute object is initialized.
        result = unsafe {
            libc::posix_spawnattr_setflags(
                &mut attributes,
                (libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                    | libc::POSIX_SPAWN_SETPGROUP
                    | libc::POSIX_SPAWN_SETSIGMASK
                    | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short,
            )
        };
    }

    let mut strings = Vec::with_capacity(state.arguments.len() + 2);
    if result == 0 {
        strings.push(c_string(state.executable.as_os_str())?);
        for argument in &state.arguments {
            strings.push(c_string(argument)?);
        }
    }
    let mut argv: Vec<*mut libc::c_char> = strings
        .iter()
        .map(|argument| argument.as_ptr() as *mut libc::c_char)
        .collect();
    argv.push(ptr::null_mut());
    let environment: Vec<CString> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let mut entry = key.into_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            CString::new(entry).ok()
        })
        .collect();
    let mut envp: Vec<*mut libc::c_char> = environment
        .iter()
        .map(|entry| entry.as_ptr() as *mut libc::c_char)
        .collect();
    envp.push(ptr::null_mut());

    let executable = strings.first().map(|path| path.as_ptr());
    let mut pid: libc::pid_t = -1;
    // SAFETY: every pointer stays valid for the call; the objects are dropped
    // only after `posix_spawn` returns.
    let spawned = match (executable, result) {
        (Some(path), 0) => unsafe {
            libc::posix_spawn(
                &mut pid,
                path,
                &actions,
                &attributes,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        },
        _ => result,
    };
    // SAFETY: both objects were initialized above.
    unsafe {
        if attributes_ready {
            libc::posix_spawnattr_destroy(&mut attributes);
        }
        libc::posix_spawn_file_actions_destroy(&mut actions);
    }
    if spawned != 0 {
        return Err(format!(
            "Cannot start daemon: {}",
            io::Error::from_raw_os_error(spawned)
        ));
    }
    Ok(pid)
}

fn c_string(value: &std::ffi::OsStr) -> Result<CString, String> {
    CString::new(value.as_bytes()).map_err(|_| "Cannot start daemon: invalid argument".to_string())
}

fn configure_socket(fd: RawFd) -> bool {
    let enabled: libc::c_int = 1;
    // SAFETY: both calls only configure the own descriptor.
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0
            && libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&enabled as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ) == 0
    }
}

fn send(fd: RawFd, command: u8) -> bool {
    // SAFETY: the byte lives in this frame for the whole call.
    unsafe { libc::send(fd, (&command as *const u8).cast(), 1, 0) == 1 }
}

fn receive(fd: RawFd, expected: u8) -> bool {
    let mut descriptor = poll_descriptor(fd);
    // SAFETY: `descriptor` is writable and polled without a timeout budget.
    let ready = unsafe {
        libc::poll(
            &mut descriptor,
            1,
            STARTUP_TIMEOUT.as_millis().min(i32::MAX as u128) as libc::c_int,
        )
    };
    if ready <= 0 {
        return false;
    }
    let mut reply = 0u8;
    // SAFETY: `reply` is writable and one byte fits in it.
    unsafe { libc::recv(fd, (&mut reply as *mut u8).cast(), 1, 0) == 1 && reply == expected }
}

fn poll_descriptor(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn reap(child: libc::pid_t) {
    if child < 0 {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        // SAFETY: `child` is our direct child or already reaped.
        let result = unsafe { libc::waitpid(child, ptr::null_mut(), libc::WNOHANG) };
        if result == child
            || (result < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR))
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: still an unreaped direct child, so the PID cannot be reused.
    unsafe {
        libc::kill(child, libc::SIGKILL);
        while libc::waitpid(child, ptr::null_mut(), 0) < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
        {}
    }
}

/// Runs the watcher when this process is the daemon child.
pub fn run(arguments: &[OsString]) -> i32 {
    if arguments.len() < 2
        || arguments[0].as_bytes().first() != Some(&b'/')
        || arguments[1] != MAC_DAEMON_ARGUMENT
    {
        return 1;
    }
    watch(arguments)
}

struct LoginSession {
    ending: Arc<AtomicBool>,
    observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    // The block must outlive the observer.
    subscription: RcBlock<dyn Fn(NonNull<NSNotification>)>,
}

impl LoginSession {
    fn new() -> Self {
        let ending = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ending);
        let subscription = RcBlock::new(move |_notification: NonNull<NSNotification>| {
            flag.store(true, Ordering::SeqCst);
        });
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the notification name and the block are valid for the call,
        // and the returned observer is retained for the session's life.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceWillPowerOffNotification),
                None,
                None,
                &subscription,
            )
        };
        Self {
            ending,
            observer: Some(observer),
            subscription,
        }
    }

    /// Delivers workspace notifications while the watcher waits; only
    /// sign-out or power-off ends the login session.
    fn alive(&self) -> bool {
        while CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, true)
            == CFRunLoopRunResult::HandledSource
        {}
        let _ = &self.subscription;
        self.observer.is_some() && !self.ending.load(Ordering::SeqCst)
    }
}

fn watch(arguments: &[OsString]) -> i32 {
    let control = CONTROL_FD;
    let mut kind: libc::c_int = 0;
    let mut kind_size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let mut user: libc::uid_t = 0;
    let mut group: libc::gid_t = 0;
    let owner = unsafe { libc::getppid() };
    // SAFETY: each call only reads the inherited descriptor or this process.
    if owner <= 1
        || unsafe {
            libc::getsockopt(
                control,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut libc::c_int).cast(),
                &mut kind_size,
            )
        } != 0
        || kind != libc::SOCK_STREAM
        || unsafe { libc::getpeereid(control, &mut user, &mut group) } != 0
        || user != unsafe { libc::geteuid() }
        || !configure_socket(control)
    {
        return 1;
    }

    // SAFETY: the queue is created for this process.
    let events = unsafe { libc::kqueue() };
    if events < 0 {
        return 1;
    }
    let change = libc::kevent {
        ident: owner as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: ptr::null_mut(),
    };
    // SAFETY: one initialized change and a writable descriptor.
    if unsafe { libc::fcntl(events, libc::F_SETFD, libc::FD_CLOEXEC) } != 0
        || unsafe { libc::kevent(events, &change, 1, ptr::null_mut(), 0, ptr::null()) } != 0
    {
        unsafe { libc::close(events) };
        return 1;
    }

    let session = LoginSession::new();
    if !session.alive() || !send(control, b'R') {
        unsafe { libc::close(events) };
        return 1;
    }
    let mut armed = false;
    loop {
        if !session.alive() {
            unsafe { libc::close(events) };
            return 0;
        }
        let mut descriptor = poll_descriptor(control);
        // SAFETY: one writable poll descriptor with a bounded timeout.
        let ready = unsafe {
            libc::poll(
                &mut descriptor,
                1,
                POLL_INTERVAL.as_millis().min(i32::MAX as u128) as libc::c_int,
            )
        };
        if ready < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe { libc::close(events) };
            return 1;
        }
        if ready == 0 {
            continue;
        }
        let mut command = 0u8;
        // SAFETY: one byte is written into this frame.
        let count = unsafe { libc::recv(control, (&mut command as *mut u8).cast(), 1, 0) };
        if count < 0 {
            let error = io::Error::last_os_error().raw_os_error();
            if error == Some(libc::EINTR) {
                continue;
            }
            if error == Some(libc::ECONNRESET) {
                break;
            }
            unsafe { libc::close(events) };
            return 1;
        }
        if count == 0 {
            break;
        }
        match command {
            b'S' => {
                unsafe { libc::close(events) };
                return 0;
            }
            b'A' if !armed => {
                armed = true;
                // Drain a queued stop even if the GUI disappears before
                // receiving this acknowledgement.
                send(control, b'A');
            }
            _ => {
                unsafe { libc::close(events) };
                return 1;
            }
        }
    }
    // Closing the control socket can precede the GUI's destructors. kqueue
    // watches the original process instance, so PID reuse cannot fool this.
    if !armed {
        unsafe { libc::close(events) };
        return 0;
    }
    loop {
        if !session.alive() {
            unsafe { libc::close(events) };
            return 0;
        }
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: POLL_INTERVAL.as_nanos() as i64,
        };
        // SAFETY: one writable event slot and a read-only timeout.
        let count = unsafe { libc::kevent(events, ptr::null(), 0, &mut event, 1, &timeout) };
        if count < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe { libc::close(events) };
            return 1;
        }
        if count > 0 && (event.fflags & libc::NOTE_EXIT) != 0 {
            break;
        }
    }
    unsafe { libc::close(events) };
    let deadline = Instant::now() + RESTART_DELAY;
    while Instant::now() < deadline {
        if !session.alive() {
            return 0;
        }
        std::thread::sleep(
            Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    if !session.alive() {
        return 0;
    }
    // `execv` keeps the original working directory, environment and arguments.
    let error = Command::new(&arguments[0]).args(&arguments[2..]).exec();
    let _ = error;
    1
}
