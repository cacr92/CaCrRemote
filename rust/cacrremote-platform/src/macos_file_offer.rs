//! macOS clipboard file offers, from
//! `apps/desktop/src/platform/macos/clipboard_file_offer.mm`.
//!
//! Finder asks for file URLs while validating menus, so publishing the real
//! paths would start a network transfer on hover. The original publishes one
//! small marker file with an unguessable token and watches FSEvents for that
//! file to be copied anywhere on disk; the copy is the paste. Only copies
//! containing this offer's token are consumed. The native promise is a trait
//! so this module stays independent of the clipboard engine types.

use std::ffi::{c_char, c_void, CStr, CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use core_foundation::array::CFArray;
use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSArray, NSString, NSURL};

/// Finder may finish several pastes at once; the original bounds the tasks.
const MAX_TASKS: usize = 16;
/// FSEvents: file-level events without the initial deferral.
const STREAM_FLAGS: u32 = 0x0000_0010 | 0x0000_0002;
/// FSEvents: only regular files are marker copies.
const ITEM_IS_FILE: u32 = 0x0001_0000;
/// `RENAME_EXCL` from `<sys/stdio.h>`.
const RENAME_EXCL: libc::c_uint = 0x0000_0004;
const MAX_RENAME_ATTEMPTS: u32 = 10_000;
const TOKEN_BYTES: usize = 16;

/// One materialized batch; the paths stay readable while the batch is alive.
pub trait FileBatch: Send {
    fn paths(&self) -> Vec<String>;
}

/// The native side of one published offer.
pub trait FileOfferTarget: Send + Sync {
    /// Stable identity of the underlying promise, for ownership checks.
    fn fingerprint(&self) -> u64;
    fn valid(&self) -> bool;
    /// Blocks until the paste batch is ready. Native transfer threads only.
    fn wait_files(&self) -> Option<Box<dyn FileBatch>>;
    fn fail(&self);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding this mutex.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

type FSEventStreamRef = *mut c_void;
type FSEventStreamCallback =
    unsafe extern "C" fn(FSEventStreamRef, *mut c_void, usize, *mut c_void, *const u32, *const u64);

#[repr(C)]
struct FSEventStreamContext {
    version: isize,
    info: *mut c_void,
    retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<unsafe extern "C" fn(*const c_void)>,
    copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
}

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: FSEventStreamCallback,
        context: *const FSEventStreamContext,
        paths_to_watch: *const c_void,
        since_when: u64,
        latency: f64,
        flags: u32,
    ) -> FSEventStreamRef;
    fn FSEventStreamSetDispatchQueue(stream: FSEventStreamRef, queue: *mut c_void);
    fn FSEventStreamStart(stream: FSEventStreamRef) -> u8;
    fn FSEventStreamStop(stream: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream: FSEventStreamRef);
    fn FSEventStreamRelease(stream: FSEventStreamRef);
}

struct PasteState {
    offer: Arc<dyn FileOfferTarget>,
    directory: PathBuf,
    marker: String,
    token: String,
    device: u64,
    inode: u64,
    tasks: AtomicUsize,
}

impl Drop for PasteState {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct NativeOffer {
    state: Arc<PasteState>,
    stream: FSEventStreamRef,
    _queue: DispatchRetained<DispatchQueue>,
    change: isize,
    info: *mut c_void,
}

// SAFETY: the raw stream and context pointers are only created and destroyed
// while `CURRENT` is locked, and `state` keeps the callback context alive.
unsafe impl Send for NativeOffer {}

impl Drop for NativeOffer {
    fn drop(&mut self) {
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            // Releases the stream's retained context reference.
            FSEventStreamRelease(self.stream);
            // Releases this module's own reference from `Arc::into_raw`.
            drop(Arc::from_raw(self.info as *const PasteState));
        }
    }
}

static CURRENT: Mutex<Option<NativeOffer>> = Mutex::new(None);

/// Publishes `offer` as a pasteable marker file.
pub fn set_file_offer(offer: Arc<dyn FileOfferTarget>) -> bool {
    clear_file_offer();
    let token = random_token();
    let marker = format!(".cacrremote-paste-{token}");
    let Some(directory) = create_temp_directory() else {
        return false;
    };
    let source = directory.join(&marker);
    let written = File::create(&source)
        .and_then(|mut file| file.write_all(token.as_bytes()))
        .is_ok();
    let Ok(metadata) = fs::symlink_metadata(&source) else {
        let _ = fs::remove_dir_all(&directory);
        return false;
    };
    if !written {
        let _ = fs::remove_dir_all(&directory);
        return false;
    }
    let state = Arc::new(PasteState {
        offer,
        directory: directory.clone(),
        marker,
        token,
        device: metadata.dev(),
        inode: metadata.ino(),
        tasks: AtomicUsize::new(0),
    });

    let paths = CFArray::from_CFTypes(&[CFString::new("/")]);
    // The context retains its own reference; `info` below owns another.
    let info = Arc::into_raw(Arc::clone(&state)) as *mut c_void;
    let context = FSEventStreamContext {
        version: 0,
        info,
        retain: Some(retain_context),
        release: Some(release_context),
        copy_description: None,
    };
    let stream = unsafe {
        FSEventStreamCreate(
            std::ptr::null(),
            on_events,
            &context,
            paths.as_concrete_TypeRef().cast(),
            u64::MAX,
            0.05,
            STREAM_FLAGS,
        )
    };
    if stream.is_null() {
        unsafe { drop(Arc::from_raw(info as *const PasteState)) };
        return false;
    }
    let queue = DispatchQueue::new("com.cacr92.cacrremote.clipboard-paste", None);
    unsafe {
        FSEventStreamSetDispatchQueue(
            stream,
            DispatchRetained::as_ptr(&queue).cast::<c_void>().as_ptr(),
        );
    }
    if unsafe { FSEventStreamStart(stream) } == 0 {
        unsafe {
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
            drop(Arc::from_raw(info as *const PasteState));
        }
        return false;
    }
    let change = autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        let url = NSURL::fileURLWithPath(&NSString::from_str(&source.to_string_lossy()));
        let object = ProtocolObject::from_retained(url);
        if pasteboard.writeObjects(&NSArray::from_retained_slice(&[object])) {
            pasteboard.changeCount()
        } else {
            isize::MIN
        }
    });
    if change == isize::MIN {
        // Dropping the native offer stops the stream and removes the directory.
        drop(NativeOffer {
            state,
            stream,
            _queue: queue,
            change: 0,
            info,
        });
        return false;
    }
    *lock(&CURRENT) = Some(NativeOffer {
        state,
        stream,
        _queue: queue,
        change,
        info,
    });
    true
}

/// Whether `fingerprint` still owns the pasteboard contents it published.
pub fn owns_file_offer(fingerprint: u64) -> bool {
    let current = lock(&CURRENT);
    let Some(offer) = current.as_ref() else {
        return false;
    };
    offer.state.offer.fingerprint() == fingerprint
        && autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount()) == offer.change
}

/// Withdraws the published offer unless another app replaced the contents.
pub fn clear_file_offer() {
    let offer = lock(&CURRENT).take();
    let Some(offer) = offer else {
        return;
    };
    autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        if pasteboard.changeCount() == offer.change {
            pasteboard.clearContents();
        }
    });
    drop(offer);
}

unsafe extern "C" fn retain_context(info: *const c_void) -> *const c_void {
    if !info.is_null() {
        unsafe { Arc::increment_strong_count(info as *const PasteState) };
    }
    info
}

unsafe extern "C" fn release_context(info: *const c_void) {
    if !info.is_null() {
        unsafe { drop(Arc::from_raw(info as *const PasteState)) };
    }
}

unsafe extern "C" fn on_events(
    _stream: FSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const u32,
    _ids: *const u64,
) {
    if info.is_null() || paths.is_null() || flags.is_null() {
        return;
    }
    // SAFETY: `info` is a live `Arc<PasteState>` reference owned by the stream
    // context; the count is raised before a temporary owner is built.
    let state = unsafe {
        Arc::increment_strong_count(info as *const PasteState);
        Arc::from_raw(info as *const PasteState)
    };
    let paths = paths as *const *const c_char;
    for index in 0..count {
        let flag = unsafe { *flags.add(index) };
        if flag & ITEM_IS_FILE == 0 {
            continue;
        }
        let path = unsafe { *paths.add(index) };
        if path.is_null() {
            continue;
        }
        let path = unsafe { CStr::from_ptr(path) };
        observe_paste(&state, Path::new(OsStr::from_bytes(path.to_bytes())));
    }
}

fn observe_paste(state: &Arc<PasteState>, path: &Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    if !name.as_bytes().starts_with(state.marker.as_bytes()) || !state.offer.valid() {
        return;
    }
    let Some(parent) = path.parent() else {
        return;
    };
    if read_marker(state, parent, name).as_deref() != Some(state.token.as_bytes()) {
        return;
    }
    // The copied marker is ours; remove it before downloading so duplicate
    // filesystem events cannot start the same paste twice.
    if fs::remove_file(path).is_err() {
        return;
    }
    let Some(directory) = open_directory(parent) else {
        return;
    };
    if state.tasks.fetch_add(1, Ordering::Relaxed) >= MAX_TASKS {
        state.tasks.fetch_sub(1, Ordering::Relaxed);
        unsafe { libc::close(directory) };
        return;
    }
    let state = Arc::clone(state);
    let token = state.token.clone();
    thread::spawn(move || {
        if let Some(files) = state.offer.wait_files() {
            for (index, path) in files.paths().iter().enumerate() {
                if !write_file(directory, path, &token, index) {
                    state.offer.fail();
                    break;
                }
            }
        }
        unsafe { libc::close(directory) };
        state.tasks.fetch_sub(1, Ordering::Relaxed);
    });
}

fn read_marker(state: &PasteState, directory: &Path, name: &OsStr) -> Option<Vec<u8>> {
    let directory = CString::new(directory.as_os_str().as_bytes()).ok()?;
    let name = CString::new(name.as_bytes()).ok()?;
    unsafe {
        let dir = libc::open(
            directory.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        );
        if dir < 0 {
            return None;
        }
        let file = libc::openat(
            dir,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        );
        libc::close(dir);
        if file < 0 {
            return None;
        }
        let mut info: libc::stat = std::mem::zeroed();
        let expected = state.token.len();
        let ok = libc::fstat(file, &mut info) == 0
            && (info.st_mode & libc::S_IFMT) == libc::S_IFREG
            && info.st_uid == libc::geteuid()
            && !(info.st_dev as u64 == state.device && info.st_ino as u64 == state.inode)
            && info.st_size == expected as libc::off_t;
        let mut buffer = vec![0u8; expected];
        let read = if ok {
            libc::read(file, buffer.as_mut_ptr() as *mut c_void, expected)
        } else {
            -1
        };
        libc::close(file);
        if read != expected as isize {
            return None;
        }
        Some(buffer)
    }
}

fn open_directory(directory: &Path) -> Option<libc::c_int> {
    let directory = CString::new(directory.as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            directory.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    (fd >= 0).then_some(fd)
}

fn write_file(directory: libc::c_int, source: &str, token: &str, index: usize) -> bool {
    let path = Path::new(source);
    let Some(name) = path.file_name() else {
        return false;
    };
    let Ok(source) = CString::new(source.as_bytes()) else {
        return false;
    };
    let Ok(staging) = CString::new(format!(".cacrremote-receiving-{token}-{index}")) else {
        return false;
    };
    unsafe {
        let input = libc::open(
            source.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        );
        if input < 0 {
            return false;
        }
        let output = libc::openat(
            directory,
            staging.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        );
        if output < 0 {
            libc::close(input);
            return false;
        }
        let copied = libc::fcopyfile(input, output, std::ptr::null_mut(), libc::COPYFILE_DATA) == 0;
        libc::close(input);
        libc::close(output);
        if copied {
            for attempt in 0..MAX_RENAME_ATTEMPTS {
                let candidate = candidate_name(path, name, attempt);
                let Ok(candidate) = CString::new(candidate.as_bytes()) else {
                    break;
                };
                if libc::renameatx_np(
                    directory,
                    staging.as_ptr(),
                    directory,
                    candidate.as_ptr(),
                    RENAME_EXCL,
                ) == 0
                {
                    return true;
                }
                if *libc::__error() != libc::EEXIST {
                    break;
                }
            }
        }
        libc::unlinkat(directory, staging.as_ptr(), 0);
        false
    }
}

fn candidate_name(path: &Path, name: &OsStr, attempt: u32) -> OsString {
    if attempt == 0 {
        return name.to_os_string();
    }
    let mut candidate = OsString::from(path.file_stem().unwrap_or(name));
    candidate.push(format!(" ({attempt})"));
    if let Some(extension) = path.extension() {
        candidate.push(".");
        candidate.push(extension);
    }
    candidate
}

fn random_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr() as *mut c_void, bytes.len()) };
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn create_temp_directory() -> Option<PathBuf> {
    let template = std::env::temp_dir().join("cacrremote-paste-XXXXXX");
    let mut buffer = CString::new(template.as_os_str().as_bytes())
        .ok()?
        .into_bytes_with_nul();
    let result = unsafe { libc::mkdtemp(buffer.as_mut_ptr() as *mut c_char) };
    if result.is_null() {
        return None;
    }
    let path = unsafe { CStr::from_ptr(result) };
    Some(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::AtomicBool;

    struct Batch(Vec<String>);

    impl FileBatch for Batch {
        fn paths(&self) -> Vec<String> {
            self.0.clone()
        }
    }

    struct Target {
        valid: AtomicBool,
        batch: Mutex<Option<Box<dyn FileBatch>>>,
    }

    impl Target {
        fn new(paths: Vec<String>) -> Arc<Self> {
            Arc::new(Self {
                valid: AtomicBool::new(true),
                batch: Mutex::new(Some(Box::new(Batch(paths)))),
            })
        }
    }

    impl FileOfferTarget for Target {
        fn fingerprint(&self) -> u64 {
            self as *const Self as u64
        }

        fn valid(&self) -> bool {
            self.valid.load(Ordering::Relaxed)
        }

        fn wait_files(&self) -> Option<Box<dyn FileBatch>> {
            lock(&self.batch).take()
        }

        fn fail(&self) {}
    }

    fn test_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-paste-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn a_copied_marker_materializes_the_batch() {
        let source_dir = test_directory("source");
        let paste_dir = test_directory("paste");
        let source = source_dir.join("report.txt");
        fs::write(&source, b"payload").unwrap();

        let token = random_token();
        let marker = ".cacrremote-paste-".to_string() + &token;
        let offer = Target::new(vec![source.to_string_lossy().into_owned()]);
        let state = Arc::new(PasteState {
            offer: Arc::clone(&offer) as Arc<dyn FileOfferTarget>,
            directory: source_dir.clone(),
            marker: marker.clone(),
            token: token.clone(),
            device: 0,
            inode: 0,
            tasks: AtomicUsize::new(0),
        });

        // Finder copies the marker into the destination directory.
        let copied = paste_dir.join(&marker);
        fs::write(&copied, token.as_bytes()).unwrap();
        observe_paste(&state, &copied);
        assert!(!copied.exists(), "the consumed marker is removed");

        let target = paste_dir.join("report.txt");
        for _ in 0..200 {
            if target.exists() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::read(&target).unwrap(), b"payload");
        let _ = fs::remove_dir_all(&source_dir);
        let _ = fs::remove_dir_all(&paste_dir);
    }

    #[test]
    fn a_marker_without_the_token_is_ignored() {
        let directory = test_directory("forged");
        let state = Arc::new(PasteState {
            offer: Target::new(Vec::new()),
            directory: directory.clone(),
            marker: ".cacrremote-paste-abc".into(),
            token: "abc".into(),
            device: 0,
            inode: 0,
            tasks: AtomicUsize::new(0),
        });
        let marker = directory.join(".cacrremote-paste-abc");
        fs::write(&marker, b"wrong").unwrap();
        observe_paste(&state, &marker);
        assert!(marker.exists(), "unrelated copies are left alone");
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_second_paste_keeps_both_files() {
        let source_dir = test_directory("names");
        let paste_dir = test_directory("names-dest");
        let source = source_dir.join("a.txt");
        fs::write(&source, b"one").unwrap();
        let directory = open_directory(&paste_dir).expect("directory");
        assert!(write_file(directory, &source.to_string_lossy(), "token", 0));
        assert!(write_file(directory, &source.to_string_lossy(), "token", 0));
        unsafe { libc::close(directory) };
        assert_eq!(fs::read(paste_dir.join("a.txt")).unwrap(), b"one");
        assert_eq!(fs::read(paste_dir.join("a (1).txt")).unwrap(), b"one");
        let _ = fs::remove_dir_all(&source_dir);
        let _ = fs::remove_dir_all(&paste_dir);
    }
}
