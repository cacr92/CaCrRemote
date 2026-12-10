//! Terminal plumbing, from `apps/cli/terminal_io_posix.cpp`.
//!
//! Only the POSIX side is ported: Windows console and named-memory handling
//! live in the platform unit (8), like the rest of the desktop platform layer.
//!
//! shortcut: the console-specific Windows paths are absent, so this module is
//! compiled for Unix targets only.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

/// Set by SIGINT/SIGTERM/SIGHUP; the loops poll it instead of unwinding.
pub static INTERRUPTED: AtomicI32 = AtomicI32::new(0);

extern "C" fn handle_signal(value: c_int) {
    INTERRUPTED.store(value, Ordering::Relaxed);
}

pub fn initialize_io() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn is_tty(fd: c_int) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

pub fn read(fd: c_int, buffer: &mut [u8]) -> isize {
    unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) }
}

pub fn write(fd: c_int, buffer: &[u8]) -> isize {
    unsafe { libc::write(fd, buffer.as_ptr().cast(), buffer.len()) }
}

pub fn close(fd: c_int) {
    unsafe {
        libc::close(fd);
    }
}

pub fn duplicate(fd: c_int) -> c_int {
    unsafe { libc::dup(fd) }
}

pub fn redirect(from: c_int, to: c_int) -> c_int {
    unsafe { libc::dup2(from, to) }
}

pub fn open_log(path: &str) -> c_int {
    let Ok(path) = CString::new(path) else {
        return -1;
    };
    unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_APPEND,
            0o600,
        )
    }
}

/// Waits for input, recovering from Darwin's `/dev/tty` rejecting `poll`.
pub fn wait_readable(fd: c_int, timeout_ms: c_int) -> Result<bool, String> {
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
    if result < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
        return Err("cannot poll input descriptor".to_string());
    }
    if descriptor.revents & libc::POLLNVAL != 0 {
        // Darwin's /dev/tty may reject poll even though the descriptor is valid.
        // select supports that controlling-terminal device without a blocking read.
        if fd < 0
            || fd as usize >= libc::FD_SETSIZE
            || unsafe { libc::fcntl(fd, libc::F_GETFL) } < 0
        {
            return Err("input descriptor unavailable".to_string());
        }
        let mut readers: libc::fd_set = unsafe { std::mem::zeroed() };
        unsafe {
            libc::FD_ZERO(&mut readers);
            libc::FD_SET(fd, &mut readers);
        }
        let mut timeout = libc::timeval {
            tv_sec: (timeout_ms / 1000) as libc::time_t,
            tv_usec: ((timeout_ms % 1000) * 1000) as libc::suseconds_t,
        };
        let result = unsafe {
            libc::select(
                fd + 1,
                &mut readers,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut timeout,
            )
        };
        if result < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err("cannot wait for terminal input".to_string());
        }
        return Ok(result > 0);
    }
    Ok(result > 0 && descriptor.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0)
}

pub fn wait_io(input_fd: c_int, output_fd: c_int, timeout_ms: c_int) {
    let mut descriptors = [
        libc::pollfd {
            fd: input_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: output_fd,
            events: libc::POLLOUT,
            revents: 0,
        },
    ];
    unsafe {
        libc::poll(descriptors.as_mut_ptr(), 2, timeout_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: i32,
    pub rows: i32,
    pub pixel_width: i32,
    pub pixel_height: i32,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 25,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

pub fn get_terminal_size(fd: c_int) -> TerminalSize {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let mut result = TerminalSize::default();
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col != 0
        && size.ws_row != 0
    {
        result.columns = i32::from(size.ws_col);
        result.rows = i32::from(size.ws_row);
        result.pixel_width = i32::from(size.ws_xpixel);
        result.pixel_height = i32::from(size.ws_ypixel);
    }
    result
}

static IMAGE_SEQUENCE: AtomicUsize = AtomicUsize::new(0);
const MAX_IMAGE_BYTES: usize = 1920 * 1080 * 3;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

/// One private, uniquely named pixel buffer. The terminal reads it by name;
/// `reset` also unlinks objects the terminal left behind.
pub struct SharedImage {
    name: String,
    data: *mut c_void,
    size: usize,
}

impl Default for SharedImage {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedImage {
    pub fn new() -> Self {
        Self {
            name: String::new(),
            data: MAP_FAILED,
            size: 0,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn assign(&mut self, data: &[u8]) -> bool {
        self.reset();
        if data.is_empty() || data.len() > MAX_IMAGE_BYTES {
            return false;
        }
        let mut fd = -1;
        for _ in 0..16 {
            // Fits Darwin's 31-byte name limit. O_EXCL prevents opening another
            // process's object, including a stale name from a recycled process ID.
            let name = format!(
                "/cdx-{}-{}",
                std::process::id(),
                IMAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1
            );
            let Ok(raw) = CString::new(name.as_str()) else {
                return false;
            };
            fd = unsafe {
                libc::shm_open(
                    raw.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                    0o600,
                )
            };
            if fd >= 0 {
                self.name = name;
                break;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
                return false;
            }
        }
        if fd < 0 {
            return false;
        }
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        #[cfg(target_os = "linux")]
        {
            // Reserve tmpfs space before touching the mapping; a successful
            // ftruncate alone can still SIGBUS later when /dev/shm is full.
            if unsafe { libc::posix_fallocate(fd, 0, data.len() as libc::off_t) } != 0 {
                unsafe {
                    libc::close(fd);
                }
                self.reset();
                return false;
            }
        }
        if unsafe { libc::ftruncate(fd, data.len() as libc::off_t) } == 0 {
            self.data = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    data.len(),
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            self.size = data.len();
        }
        unsafe {
            libc::close(fd);
        }
        if self.data == MAP_FAILED {
            self.reset();
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.data.cast(), data.len());
        }
        true
    }

    pub fn reset(&mut self) {
        if self.data != MAP_FAILED {
            unsafe {
                libc::munmap(self.data, self.size);
            }
        }
        if !self.name.is_empty() {
            if let Ok(name) = CString::new(self.name.as_str()) {
                unsafe {
                    libc::shm_unlink(name.as_ptr());
                }
            }
        }
        self.data = MAP_FAILED;
        self.size = 0;
        self.name.clear();
    }
}

impl Drop for SharedImage {
    fn drop(&mut self) {
        self.reset();
    }
}

/// Non-blocking descriptor restored on drop.
pub struct NonBlocking {
    fd: c_int,
    flags: c_int,
}

impl NonBlocking {
    pub fn new(fd: c_int) -> Result<Self, String> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err("cannot configure nonblocking descriptor".to_string());
        }
        Ok(Self { fd, flags })
    }
}

impl Drop for NonBlocking {
    fn drop(&mut self) {
        unsafe {
            libc::fcntl(self.fd, libc::F_SETFL, self.flags);
        }
    }
}

/// Raw input mode with non-blocking reads, restored on drop.
pub struct RawTerminal {
    fd: c_int,
    flags: c_int,
    saved: libc::termios,
}

impl RawTerminal {
    pub fn new(input: c_int) -> Result<Self, String> {
        let flags = unsafe { libc::fcntl(input, libc::F_GETFL) };
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if flags < 0 || unsafe { libc::tcgetattr(input, &mut saved) } != 0 {
            return Err("cannot read terminal attributes".to_string());
        }
        let mut mode = saved;
        unsafe {
            libc::cfmakeraw(&mut mode);
        }
        if unsafe { libc::tcsetattr(input, libc::TCSAFLUSH, &mode) } != 0 {
            return Err("cannot enter terminal raw mode".to_string());
        }
        if unsafe { libc::fcntl(input, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            unsafe {
                libc::tcsetattr(input, libc::TCSAFLUSH, &saved);
            }
            return Err("cannot configure terminal input".to_string());
        }
        Ok(Self {
            fd: input,
            flags,
            saved,
        })
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        // TCSAFLUSH waits for queued output, which can hang exit when the terminal
        // stops consuming a partially written image. Restore immediately and flush
        // only pending input so protocol replies do not reach the next shell prompt.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
            libc::tcflush(self.fd, libc::TCIFLUSH);
            libc::fcntl(self.fd, libc::F_SETFL, self.flags);
        }
    }
}

/// Reads one line from the controlling terminal with echo disabled.
pub fn read_password() -> Result<String, String> {
    let path = CString::new("/dev/tty").expect("static path");
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
    if fd < 0 {
        return Err("password requires an interactive TTY".to_string());
    }
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
        unsafe {
            libc::close(fd);
        }
        return Err("cannot read password TTY".to_string());
    }
    let mut mode = saved;
    mode.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &mode) } != 0 {
        unsafe {
            libc::close(fd);
        }
        return Err("cannot disable password echo".to_string());
    }
    let prompt = b"Remote password: ";
    unsafe {
        libc::write(fd, prompt.as_ptr().cast(), prompt.len());
    }
    let mut result = String::new();
    let outcome = loop {
        if INTERRUPTED.load(Ordering::Relaxed) != 0 {
            break Err("password entry cancelled or too long".to_string());
        }
        match wait_readable(fd, 100) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(error) => break Err(error),
        }
        let mut byte = 0u8;
        let count = unsafe { libc::read(fd, (&mut byte as *mut u8).cast(), 1) };
        if count < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if count <= 0 || result.len() > 256 {
            break Err("password entry cancelled or too long".to_string());
        }
        if byte == b'\n' || byte == b'\r' {
            break Ok(result);
        }
        result.push(char::from(byte));
    };
    unsafe {
        libc::tcsetattr(fd, libc::TCSAFLUSH, &saved);
        libc::write(fd, b"\n".as_ptr().cast(), 1);
        libc::close(fd);
    }
    outcome
}

/// Creates a private 0700 directory for CLI logs.
pub fn logs() -> Result<String, String> {
    let mut template = *b"/tmp/cacrremote-cli-XXXXXX\0";
    let created = unsafe { libc::mkdtemp(template.as_mut_ptr().cast::<c_char>()) };
    if created.is_null() {
        return Err("cannot create private log directory".to_string());
    }
    Ok(String::from_utf8_lossy(&template[..template.len() - 1]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_images_are_named_and_unlinked() {
        let mut image = SharedImage::new();
        assert!(image.name().is_empty());
        assert!(image.assign(&[1, 2, 3, 4]));
        assert!(image.name().starts_with("/cdx-"));
        let name = CString::new(image.name()).unwrap();
        assert!(unsafe { libc::shm_open(name.as_ptr(), libc::O_RDWR, 0) } >= 0);
        assert!(!image.assign(&[]));
        assert!(image.name().is_empty());
        assert_eq!(
            unsafe { libc::shm_open(name.as_ptr(), libc::O_RDWR, 0) },
            -1
        );
        assert!(!image.assign(&vec![0u8; MAX_IMAGE_BYTES + 1]));
    }

    #[test]
    fn nonblocking_reads_report_eagain_until_data_arrives() {
        let mut descriptors = [0; 2];
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
        let (reader, writer) = (descriptors[0], descriptors[1]);
        let guard = NonBlocking::new(reader).expect("nonblocking");
        let mut buffer = [0u8; 4];
        assert_eq!(read(reader, &mut buffer), -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EAGAIN)
        );
        assert_eq!(write(writer, b"ok"), 2);
        assert!(wait_readable(reader, 1000).unwrap());
        assert_eq!(read(reader, &mut buffer), 2);
        assert_eq!(&buffer[..2], b"ok");
        drop(guard);
        close(reader);
        close(writer);
    }

    #[test]
    fn waiting_without_data_times_out() {
        let mut descriptors = [0; 2];
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
        assert!(!wait_readable(descriptors[0], 1).unwrap());
        // poll ignores negative descriptors, matching the C++ helper.
        assert!(!wait_readable(-1, 1).unwrap());
        close(descriptors[0]);
        close(descriptors[1]);
    }

    #[test]
    fn logs_creates_a_directory() {
        let directory = logs().expect("directory");
        assert!(std::path::Path::new(&directory).is_dir());
        let _ = std::fs::remove_dir(&directory);
    }
}
