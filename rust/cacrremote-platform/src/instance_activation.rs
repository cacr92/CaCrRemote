//! Brings the running instance's window forward when the app is launched
//! again, from `platform/posix_instance_activation.cpp` and
//! `platform/windows/gui/instance_activation.cpp`.
//!
//! Only the interactive GUI starts a receiver. A second launch sends a
//! payload-free activation (a datagram on macOS, a registered window message on
//! Windows) and the running instance shows its window on the next poll. The
//! sender retries for five seconds so a launch that races startup still lands.

#[cfg(target_os = "macos")]
mod macos {
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixDatagram;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crate::single_instance::valid_instance_application;

    const REQUEST: &[u8] = b"CaCrRemote.Activate.v1";
    const STARTUP_WAIT: Duration = Duration::from_secs(5);
    /// Bound each poll's work, as the desktop does, so duplicate launches
    /// cannot starve the rest of the event loop.
    const MAX_REQUESTS_PER_POLL: usize = 32;

    fn user_id() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn activation_directory() -> PathBuf {
        PathBuf::from(format!("/tmp/cacrremote-activation-{}", user_id()))
    }

    /// `false` means the directory does not exist yet.
    fn private_directory(create: bool) -> Result<bool, String> {
        let directory = activation_directory();
        if create {
            match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(format!("Cannot create activation directory: {error}"));
                }
            }
        }
        let metadata = match std::fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(format!("Cannot inspect activation directory: {error}"));
            }
        };
        // A local path shared by every TMPDIR setting, private to this user.
        if !metadata.is_dir() || metadata.uid() != user_id() || metadata.mode() & 0o777 != 0o700 {
            return Err("Activation directory must be private and owned by this user".to_string());
        }
        Ok(true)
    }

    /// A stable bounded name fits the Darwin `sockaddr_un` limit.
    fn socket_path(application: &str) -> Result<PathBuf, String> {
        if !valid_instance_application(application) {
            return Err("Invalid activation application name".to_string());
        }
        let mut hash: u64 = 14_695_981_039_346_656_037;
        for byte in application
            .bytes()
            .chain(std::iter::once(0))
            .chain(b"macos".iter().copied())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(1_099_511_628_211);
        }
        Ok(activation_directory().join(format!("{hash}.sock")))
    }

    /// The running GUI's datagram endpoint. Only the process holding the
    /// client single-instance lease starts one.
    pub struct InstanceActivationReceiver {
        socket: UnixDatagram,
        path: PathBuf,
        device: u64,
        inode: u64,
    }

    impl InstanceActivationReceiver {
        pub fn start(application: &str) -> Result<Self, String> {
            let path = socket_path(application)?;
            private_directory(true)?;
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    // This process holds the client lease, so the socket is
                    // from a crashed GUI and may be replaced.
                    if !metadata.file_type().is_socket() || metadata.uid() != user_id() {
                        return Err(
                            "Activation endpoint is not a socket owned by this user".to_string()
                        );
                    }
                    std::fs::remove_file(&path).map_err(|error| {
                        format!("Cannot remove stale activation socket: {error}")
                    })?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!("Cannot inspect activation socket: {error}"));
                }
            }
            let socket = UnixDatagram::bind(&path)
                .map_err(|error| format!("Cannot bind activation socket: {error}"))?;
            socket
                .set_nonblocking(true)
                .map_err(|error| format!("Cannot configure activation socket: {error}"))?;
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|error| format!("Cannot inspect bound activation socket: {error}"))?;
            Ok(Self {
                socket,
                path,
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        }

        /// Drains pending notifications; `true` when the window was asked for
        /// at least once.
        pub fn take_request(&self) -> bool {
            let mut requested = false;
            let mut buffer = [0u8; 512];
            for _ in 0..MAX_REQUESTS_PER_POLL {
                match self.socket.recv(&mut buffer) {
                    Ok(size) if size == REQUEST.len() && &buffer[..size] == REQUEST => {
                        requested = true;
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            requested
        }
    }

    impl Drop for InstanceActivationReceiver {
        fn drop(&mut self) {
            // Remove only the socket this receiver bound, never a successor's.
            if let Ok(metadata) = std::fs::symlink_metadata(&self.path) {
                if metadata.dev() == self.device && metadata.ino() == self.inode {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
    }

    /// Notifies the running GUI, retrying while it finishes starting or
    /// restarts.
    pub fn request_activation(application: &str) -> Result<(), String> {
        let path = socket_path(application)?;
        let socket = UnixDatagram::unbound()
            .map_err(|error| format!("Cannot create activation socket: {error}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|error| format!("Cannot configure activation socket: {error}"))?;
        let deadline = Instant::now() + STARTUP_WAIT;
        let mut last_error = io::Error::from_raw_os_error(libc::ENOENT);
        loop {
            match private_directory(false) {
                Ok(true) => match socket.send_to(REQUEST, &path) {
                    Ok(size) if size == REQUEST.len() => return Ok(()),
                    Ok(_) => {}
                    Err(error) => {
                        last_error = error;
                        if !matches!(
                            last_error.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) {
                            break;
                        }
                    }
                },
                Ok(false) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!(
            "Cannot notify the existing CaCrRemote window in this graphical session: {last_error}"
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn application() -> String {
            format!(
                "CaCrRemoteActivationTest{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after the epoch")
                    .as_nanos()
            )
        }

        #[test]
        fn a_sent_activation_reaches_the_receiver() {
            let name = application();
            let receiver = InstanceActivationReceiver::start(&name).expect("receiver");
            assert!(!receiver.take_request());
            request_activation(&name).expect("activation");
            let mut seen = false;
            for _ in 0..40 {
                if receiver.take_request() {
                    seen = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(seen, "the activation was never observed");
            // The notification is consumed once, not replayed.
            assert!(!receiver.take_request());
        }

        #[test]
        fn the_socket_is_private_and_removed_with_the_receiver() {
            let name = application();
            let path = socket_path(&name).expect("path");
            let receiver = InstanceActivationReceiver::start(&name).expect("receiver");
            let metadata = std::fs::symlink_metadata(&path).expect("socket exists");
            assert!(metadata.file_type().is_socket());
            assert_eq!(metadata.uid(), user_id());
            let directory = std::fs::symlink_metadata(activation_directory()).expect("directory");
            assert_eq!(directory.mode() & 0o777, 0o700);
            drop(receiver);
            assert!(!path.exists());
        }

        #[test]
        fn an_invalid_name_is_refused() {
            assert!(InstanceActivationReceiver::start("../escape").is_err());
            assert!(request_activation("").is_err());
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_CLASS_ALREADY_EXISTS, ERROR_NOT_FOUND, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
        DestroyWindow, DispatchMessageW, FindWindowExW, GetMessageW, GetWindowLongPtrW,
        GetWindowThreadProcessId, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA,
        HWND_MESSAGE, MSG, MSGFLT_ALLOW, WM_CLOSE, WM_DESTROY, WM_NCCREATE, WNDCLASSW,
    };

    use crate::single_instance::{current_user_sid, valid_instance_application};

    const WINDOW_CLASS: &str = "CaCrRemote.InstanceActivationWindow";
    const ACTIVATION_MESSAGE: &str = "CaCrRemote.ActivateMainWindow.v1";
    const STARTUP_WAIT: Duration = Duration::from_secs(5);
    /// `RegisterWindowMessageW` has no payload, so the procedure compares the
    /// id registered before the window was created.
    static MESSAGE_ID: AtomicU32 = AtomicU32::new(0);

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// One message-only window per user, so two user sessions on one desktop
    /// never signal each other.
    fn window_name(application: &str) -> Result<Vec<u16>, String> {
        if !valid_instance_application(application) {
            return Err("Invalid activation application name".to_string());
        }
        Ok(wide(&format!(
            "{application}.Activation.{}",
            current_user_sid()?
        )))
    }

    /// The running GUI's message-only window. It owns a thread that pumps its
    /// messages, so the receiver may be dropped from any thread.
    pub struct InstanceActivationReceiver {
        window: usize,
        requested: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl InstanceActivationReceiver {
        pub fn start(application: &str) -> Result<Self, String> {
            let name = window_name(application)?;
            let requested = Arc::new(AtomicBool::new(false));
            let window_requested = Arc::clone(&requested);
            let (ready, ready_rx) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("instance-activation".to_string())
                .spawn(move || run_window(name, window_requested, ready))
                .map_err(|error| format!("Cannot start activation window: {error}"))?;
            match ready_rx.recv() {
                Ok(Ok(window)) => Ok(Self {
                    window,
                    requested,
                    thread: Some(thread),
                }),
                Ok(Err(error)) => {
                    let _ = thread.join();
                    Err(error)
                }
                Err(_) => Err("Activation window thread stopped".to_string()),
            }
        }

        /// Clears the flag; `true` when the window was asked for since the
        /// last poll.
        pub fn take_request(&self) -> bool {
            self.requested.swap(false, Ordering::Relaxed)
        }
    }

    impl Drop for InstanceActivationReceiver {
        fn drop(&mut self) {
            if let Some(thread) = self.thread.take() {
                // SAFETY: the window lives on that thread, and WM_CLOSE makes
                // its procedure quit the pump.
                unsafe { PostMessageW(self.window as HWND, WM_CLOSE, 0, 0) };
                let _ = thread.join();
            }
        }
    }

    fn run_window(
        name: Vec<u16>,
        requested: Arc<AtomicBool>,
        ready: Sender<Result<usize, String>>,
    ) {
        let class = wide(WINDOW_CLASS);
        let message = wide(ACTIVATION_MESSAGE);
        // SAFETY: the module handle of this executable is always available.
        let instance = unsafe { GetModuleHandleW(null()) };
        // SAFETY: a plain, zero-initialized window class with this procedure.
        let mut window_class: WNDCLASSW = unsafe { std::mem::zeroed() };
        window_class.lpfnWndProc = Some(window_proc);
        window_class.hInstance = instance;
        window_class.lpszClassName = class.as_ptr();
        // SAFETY: the class name outlives the registration; a second receiver
        // keeps the already registered class.
        if unsafe { RegisterClassW(&window_class) } == 0
            && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
        {
            let error = unsafe { GetLastError() };
            let _ = ready.send(Err(format!("Cannot register activation window: {error}")));
            return;
        }
        // SAFETY: the message text is NUL-terminated and lives for the call.
        let id = unsafe { RegisterWindowMessageW(message.as_ptr()) };
        if id == 0 {
            let error = unsafe { GetLastError() };
            let _ = ready.send(Err(format!("Cannot register activation message: {error}")));
            return;
        }
        MESSAGE_ID.store(id, Ordering::Relaxed);
        let flag = Arc::as_ptr(&requested) as *const AtomicBool as *const c_void;
        // SAFETY: a message-only window carries the user-scoped name; the
        // pointer stays valid for the window's whole life.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                instance,
                flag,
            )
        };
        if window.is_null() {
            let error = unsafe { GetLastError() };
            let _ = ready.send(Err(format!("Cannot create activation window: {error}")));
            return;
        }
        // An unelevated launch may activate an elevated instance; allow only
        // this payload-free notification through UIPI.
        // SAFETY: the window and message are live.
        if unsafe { ChangeWindowMessageFilterEx(window, id, MSGFLT_ALLOW, null_mut()) } == 0 {
            let error = unsafe { GetLastError() };
            // SAFETY: the window came from CreateWindowExW on this thread.
            unsafe { DestroyWindow(window) };
            let _ = ready.send(Err(format!("Cannot allow activation message: {error}")));
            return;
        }
        let _ = ready.send(Ok(window as usize));
        // SAFETY: the message loop for the window thread; WM_CLOSE ends it.
        let mut message: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
            // SAFETY: the structures come from GetMessageW.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// SAFETY: Windows calls this on the thread that created the window.
    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NCCREATE {
            // SAFETY: WM_NCCREATE carries the CREATESTRUCTW given to
            // CreateWindowExW.
            let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
            // SAFETY: the window is being created on this thread.
            unsafe {
                SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
            }
        }
        // SAFETY: the pointer was stored above for this window.
        let requested = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const AtomicBool;
        if message == MESSAGE_ID.load(Ordering::Relaxed) && !requested.is_null() {
            // Only flag it: the UI thread shows the window on its next poll,
            // never from inside a native message callback.
            // SAFETY: the pointer targets the receiver's Arc for the window's
            // whole life.
            unsafe { &*requested }.store(true, Ordering::Relaxed);
            return 0;
        }
        if message == WM_DESTROY {
            // SAFETY: ends the pump in `run_window`.
            unsafe { PostQuitMessage(0) };
            return 0;
        }
        // SAFETY: unhandled messages take the default procedure.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// Notifies the running GUI, retrying while it finishes starting or
    /// restarts.
    pub fn request_activation(application: &str) -> Result<(), String> {
        let name = window_name(application)?;
        let class = wide(WINDOW_CLASS);
        let message = wide(ACTIVATION_MESSAGE);
        // SAFETY: the message text is NUL-terminated and lives for the call.
        let id = unsafe { RegisterWindowMessageW(message.as_ptr()) };
        if id == 0 {
            let error = unsafe { GetLastError() };
            return Err(format!("Cannot register activation message: {error}"));
        }
        let deadline = Instant::now() + STARTUP_WAIT;
        let mut last_error = ERROR_NOT_FOUND;
        loop {
            // SAFETY: message-only windows are found by class and title.
            let window =
                unsafe { FindWindowExW(HWND_MESSAGE, null_mut(), class.as_ptr(), name.as_ptr()) };
            if !window.is_null() {
                let mut process = 0u32;
                // SAFETY: `process` is writable.
                if unsafe { GetWindowThreadProcessId(window, &mut process) } != 0 && process != 0 {
                    // The new launch hands its foreground permission to the
                    // GUI process before posting, as the desktop does.
                    // SAFETY: a valid process id; failure only loses the hint.
                    unsafe { AllowSetForegroundWindow(process) };
                    // SAFETY: the window is alive and the message has no
                    // payload.
                    if unsafe { PostMessageW(window, id, 0, 0) } != 0 {
                        return Ok(());
                    }
                    last_error = unsafe { GetLastError() };
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!(
            "Cannot notify the existing CaCrRemote window on this desktop: {last_error}"
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn application() -> String {
            format!("CaCrRemoteActivationTest{}", std::process::id())
        }

        #[test]
        fn window_names_carry_the_user_sid() {
            let name =
                String::from_utf16(&window_name("CaCrRemote").expect("name")).expect("wide name");
            assert!(name.starts_with("CaCrRemote.Activation.S-1-5-"));
        }

        #[test]
        fn an_invalid_name_is_refused() {
            assert!(window_name("bad/name").is_err());
            assert!(window_name("").is_err());
        }

        #[test]
        fn a_sent_activation_reaches_the_receiver() {
            let name = application();
            let receiver = InstanceActivationReceiver::start(&name).expect("receiver");
            assert!(!receiver.take_request());
            request_activation(&name).expect("activation");
            let mut seen = false;
            for _ in 0..40 {
                if receiver.take_request() {
                    seen = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(seen, "the activation was never observed");
            assert!(!receiver.take_request());
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{request_activation, InstanceActivationReceiver};
#[cfg(target_os = "windows")]
pub use windows::{request_activation, InstanceActivationReceiver};
