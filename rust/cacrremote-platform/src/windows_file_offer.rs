//! Windows clipboard file offers, from
//! `apps/desktop/src/platform/windows/clipboard_file_offer.cpp`.
//!
//! The offer is published through OLE on a dedicated single-threaded
//! apartment with its own message loop. `FileGroupDescriptorW` describes the
//! batch synchronously and `FileContents` hands Explorer one virtual
//! `IStream` per file; a stream blocks only when it reads, so the transfer
//! starts with the paste and nothing is written before it. The clipboard
//! owner window recorded at publish time says whether the offer is still ours.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

use windows::core::{implement, Result as WinResult, BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GlobalFree, DV_E_DVASPECT, DV_E_FORMATETC, DV_E_LINDEX, E_ABORT, E_NOTIMPL, E_OUTOFMEMORY,
    E_POINTER, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, OLE_E_ADVISENOTSUPPORTED,
    STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Com::{
    CoTaskMemAlloc, IDataObject, IDataObject_Impl, IEnumFORMATETC, ISequentialStream_Impl, IStream,
    IStream_Impl, DVASPECT_CONTENT, FORMATETC, LOCKTYPE, STATFLAG, STATFLAG_NONAME, STATSTG, STGC,
    STGMEDIUM, STGMEDIUM_0, STGM_READ, STGM_SHARE_DENY_WRITE, STGTY_STREAM, STREAM_SEEK,
    TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardOwner, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    OleInitialize, OleIsCurrentClipboard, OleSetClipboard, OleUninitialize, CF_HDROP,
    DROPEFFECT_COPY,
};
use windows::Win32::UI::Shell::{
    DragQueryFileW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
    SHCreateStdEnumFmtEtc, SHCreateStreamOnFileEx, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI,
    FD_UNICODE, FILEDESCRIPTORW, FILEGROUPDESCRIPTORW, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostQuitMessage,
    RegisterClassW, SendMessageW, TranslateMessage, HCURSOR, HICON, HWND_MESSAGE, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WNDCLASSW,
};

use crate::file_offer::{FileBatch, FileOfferTarget};

/// Another app can hold the clipboard open for a moment while it copies.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);
/// The original reads at most this many clipboard files per poll.
const MAX_CLIPBOARD_FILES: u32 = 128;
const DESCRIPTOR_NAME_LENGTH: usize = 259;

const WM_SET_OFFER: u32 = WM_APP;
const WM_CLEAR_OFFER: u32 = WM_APP + 1;
const WINDOW_CLASS: &str = "CaCrRemoteFileClipboard";
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

struct OfferState {
    target: Arc<dyn FileOfferTarget>,
}

static CURRENT: Mutex<Option<Arc<OfferState>>> = Mutex::new(None);
/// The OLE clipboard owner recorded when our data object was published.
static OWNER: AtomicUsize = AtomicUsize::new(0);
/// The message-only window of the OLE apartment; 0 when it could not start.
static APARTMENT: OnceLock<usize> = OnceLock::new();

thread_local! {
    /// The data object OLE currently holds for us; the apartment thread only.
    static PUBLISHED: RefCell<Option<IDataObject>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct StreamState {
    stream: Option<IStream>,
    /// Keeps the materialized batch (and its temp directory) alive.
    _batch: Option<Box<dyn FileBatch>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Publishes `offer` for the next local paste.
pub fn set_file_offer(target: Arc<dyn FileOfferTarget>) -> bool {
    clear_file_offer();
    let Some(window) = apartment() else {
        target.fail();
        return false;
    };
    let state = Arc::new(OfferState { target });
    *lock(&CURRENT) = Some(Arc::clone(&state));
    // SAFETY: SendMessageW is synchronous, so `state` outlives the call.
    let published = unsafe {
        SendMessageW(
            window,
            WM_SET_OFFER,
            None,
            Some(LPARAM(&state as *const Arc<OfferState> as isize)),
        )
    }
    .0 != 0;
    if !published {
        *lock(&CURRENT) = None;
    }
    published
}

/// Withdraws the published offer unless another app replaced the contents.
pub fn clear_file_offer() {
    let offer = lock(&CURRENT).take();
    let Some(state) = offer else {
        return;
    };
    if let Some(window) = apartment() {
        // SAFETY: the window was created by this module and is still alive.
        unsafe { SendMessageW(window, WM_CLEAR_OFFER, None, None) };
    }
    // Unblock a stream that is still waiting for its files.
    state.target.fail();
}

/// Whether `fingerprint` still owns the clipboard contents it published.
pub fn owns_file_offer(fingerprint: u64) -> bool {
    let current = lock(&CURRENT);
    let Some(state) = current.as_ref() else {
        return false;
    };
    if state.target.fingerprint() != fingerprint || !state.target.valid() {
        return false;
    }
    let owner = OWNER.load(Ordering::Relaxed);
    owner != 0 && unsafe { GetClipboardOwner() }.map_or(0, |window| window.0 as usize) == owner
}

/// Files currently on the clipboard (`CF_HDROP`), as UTF-8 paths.
pub fn get_files() -> Option<Vec<String>> {
    if !open_clipboard() {
        return None;
    }
    // SAFETY: the clipboard is open for reading.
    let handle = unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }.ok();
    let mut paths = Vec::new();
    let mut count = 0;
    if let Some(handle) = handle {
        let drop = HDROP(handle.0);
        // SAFETY: `handle` is the clipboard's CF_HDROP data.
        count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
        if count <= MAX_CLIPBOARD_FILES {
            for index in 0..count {
                // SAFETY: the index is below the count just queried.
                let length = unsafe { DragQueryFileW(drop, index, None) };
                if length == 0 {
                    break;
                }
                let mut buffer = vec![0u16; length as usize + 1];
                // SAFETY: the buffer holds `length + 1` wide characters.
                let copied = unsafe { DragQueryFileW(drop, index, Some(&mut buffer)) };
                if copied == 0 {
                    break;
                }
                paths.push(String::from_utf16_lossy(&buffer[..copied as usize]));
            }
        }
    }
    // SAFETY: matches the successful OpenClipboard above.
    unsafe { CloseClipboard().ok() };
    if count == 0 || paths.len() != count as usize {
        return None;
    }
    Some(paths)
}

fn open_clipboard() -> bool {
    for _ in 0..OPEN_ATTEMPTS {
        // SAFETY: a null owner is allowed for clipboard access.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        thread::sleep(OPEN_RETRY_DELAY);
    }
    false
}

fn register_format(name: &str) -> u16 {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated string.
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) as u16 }
}

/// `DROPFILES`-free descriptor: `FILEGROUPDESCRIPTORW` and its variable-length
/// tail, with each name sanitized and truncated the way Explorer expects.
fn descriptor_bytes(entries: &[(String, u64)]) -> Vec<u8> {
    const DESCRIPTOR: usize = size_of::<FILEDESCRIPTORW>();
    let count = entries.len();
    let mut bytes =
        vec![0u8; size_of::<FILEGROUPDESCRIPTORW>() + count.saturating_sub(1) * DESCRIPTOR];
    bytes[..4].copy_from_slice(&(count as u32).to_le_bytes());
    let flags = FD_ATTRIBUTES.0 as u32
        | FD_FILESIZE.0 as u32
        | FD_UNICODE.0 as u32
        | FD_PROGRESSUI.0 as u32;
    for (index, (name, size)) in entries.iter().enumerate() {
        let name = descriptor_name(name);
        let mut file_name = [0u16; 260];
        file_name[..name.len()].copy_from_slice(&name);
        let descriptor = FILEDESCRIPTORW {
            dwFlags: flags,
            dwFileAttributes: FILE_ATTRIBUTE_NORMAL,
            nFileSizeHigh: (size >> 32) as u32,
            nFileSizeLow: *size as u32,
            cFileName: file_name,
            ..Default::default()
        };
        let offset = size_of::<FILEGROUPDESCRIPTORW>() + index * DESCRIPTOR;
        // SAFETY: the buffer holds room for this descriptor and packed fields
        // cannot be written through a reference.
        unsafe {
            ptr::write_unaligned(
                bytes[offset..].as_mut_ptr().cast::<FILEDESCRIPTORW>(),
                descriptor,
            );
        }
    }
    bytes
}

/// Replaces characters Explorer rejects, trims trailing dots and spaces, and
/// keeps at most 259 UTF-16 units so the NUL always fits in `cFileName`.
fn descriptor_name(name: &str) -> Vec<u16> {
    let mut units: Vec<u16> = name
        .encode_utf16()
        .map(|unit| {
            if unit < 32
                || matches!(
                    unit,
                    0x5c | 0x2f | 0x3a | 0x2a | 0x3f | 0x22 | 0x3c | 0x3e | 0x7c
                )
            {
                u16::from(b'_')
            } else {
                unit
            }
        })
        .collect();
    while units
        .last()
        .is_some_and(|unit| *unit == u16::from(b'.') || *unit == u16::from(b' '))
    {
        units.pop();
    }
    if units.is_empty() {
        return "received_file".encode_utf16().collect();
    }
    units.truncate(DESCRIPTOR_NAME_LENGTH);
    units
}

fn global_block(bytes: &[u8]) -> WinResult<HGLOBAL> {
    // SAFETY: a movable global block of the requested size.
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?;
    // SAFETY: the block was just allocated and is large enough.
    let locked = unsafe { GlobalLock(handle) };
    if locked.is_null() {
        // SAFETY: the block is owned by this call.
        unsafe { GlobalFree(Some(handle)).ok() };
        return Err(E_OUTOFMEMORY.into());
    }
    // SAFETY: both buffers are valid for `bytes.len()`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast::<u8>(), bytes.len());
        GlobalUnlock(handle).ok();
    }
    Ok(handle)
}

fn apartment() -> Option<HWND> {
    let handle = *APARTMENT.get_or_init(|| start_apartment().unwrap_or(0));
    if handle == 0 {
        None
    } else {
        Some(HWND(handle as *mut c_void))
    }
}

/// Runs the OLE apartment and its message loop until the thread ends.
///
/// The thread intentionally lives for the process lifetime; Windows releases
/// the clipboard and the window when the process exits.
fn start_apartment() -> Option<usize> {
    let (ready, started) = mpsc::channel();
    thread::Builder::new()
        .name("windows-file-clipboard".to_string())
        .spawn(move || {
            // SAFETY: a null reserved pointer is required by OleInitialize.
            let initialized = unsafe { OleInitialize(None) }.is_ok();
            let window = initialized.then(create_window).flatten();
            let _ = ready.send(window.map_or(0, |window| window.0 as usize));
            if let Some(window) = window {
                let mut message = MSG::default();
                // SAFETY: the message structure is writable for the call.
                while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                    // SAFETY: the message came from this thread's queue.
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                PUBLISHED.with(|slot| slot.borrow_mut().take());
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(window).ok() };
            }
            if initialized {
                // SAFETY: matches the successful OleInitialize above.
                unsafe { OleUninitialize() };
            }
        })
        .ok()?;
    started.recv().ok()
}

fn create_window() -> Option<HWND> {
    let class: Vec<u16> = WINDOW_CLASS
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: no module name asks for the executable.
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = WNDCLASSW {
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: HINSTANCE(instance.0),
        hIcon: HICON::default(),
        hCursor: HCURSOR::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class.as_ptr()),
    };
    // SAFETY: the class is fully initialized and its name outlives the call.
    unsafe { RegisterClassW(&class) };
    // SAFETY: a message-only window needs no parent, menu or style.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.lpszClassName.as_ptr()),
            PCWSTR(class.lpszClassName.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(HINSTANCE(instance.0)),
            None,
        )
    }
    .ok()
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SET_OFFER => {
            if lparam.0 == 0 {
                return LRESULT(0);
            }
            // SAFETY: SendMessageW is synchronous; the sender keeps the Arc
            // alive for the whole call.
            let state = unsafe { &*(lparam.0 as *const Arc<OfferState>) };
            LRESULT(publish(state) as isize)
        }
        WM_CLEAR_OFFER => {
            clear_published();
            LRESULT(1)
        }
        WM_CLOSE => {
            // SAFETY: ends the apartment's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: unhandled messages go to the default procedure.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn publish(state: &OfferState) -> bool {
    let object: IDataObject = FileDataObject {
        target: Arc::clone(&state.target),
        descriptor: register_format("FileGroupDescriptorW"),
        contents: register_format("FileContents"),
        effect: register_format("Preferred DropEffect"),
        async_mode: AtomicBool::new(true),
        operation: AtomicBool::new(false),
    }
    .into();
    // SAFETY: the object implements IDataObject for the clipboard.
    if unsafe { OleSetClipboard(&object) }.is_err() {
        state.target.fail();
        return false;
    }
    let owner = unsafe { GetClipboardOwner() }.map_or(0, |window| window.0 as usize);
    OWNER.store(owner, Ordering::Relaxed);
    PUBLISHED.with(|slot| *slot.borrow_mut() = Some(object));
    true
}

fn clear_published() {
    let object = PUBLISHED.with(|slot| slot.borrow_mut().take());
    if let Some(object) = object {
        // SAFETY: only clear the clipboard while it still holds our object.
        if unsafe { OleIsCurrentClipboard(&object) }.is_ok() {
            // SAFETY: a null data object empties the OLE clipboard.
            unsafe { OleSetClipboard(None::<&IDataObject>).ok() };
        }
    }
    OWNER.store(0, Ordering::Relaxed);
}

/// The virtual pasteable data object: a file group descriptor plus one lazy
/// stream per file.
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct FileDataObject {
    target: Arc<dyn FileOfferTarget>,
    descriptor: u16,
    contents: u16,
    effect: u16,
    async_mode: AtomicBool,
    operation: AtomicBool,
}

impl IDataObject_Impl for FileDataObject_Impl {
    fn GetData(&self, format: *const FORMATETC) -> WinResult<STGMEDIUM> {
        if format.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the caller guarantees a readable FORMATETC.
        let format = unsafe { &*format };
        let supported = self.QueryGetData(format);
        if supported.is_err() {
            return Err(supported.into());
        }
        if format.cfFormat == self.contents {
            if format.lindex < 0 {
                return Err(DV_E_LINDEX.into());
            }
            if !self.target.request() {
                return Err(E_ABORT.into());
            }
            let stream: IStream = CachedStream {
                target: Arc::clone(&self.target),
                index: format.lindex as usize,
                state: Mutex::new(StreamState::default()),
            }
            .into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        let bytes = if format.cfFormat == self.effect {
            DROPEFFECT_COPY.0.to_le_bytes().to_vec()
        } else {
            let entries = self.target.entries();
            if entries.is_empty() {
                return Err(DV_E_FORMATETC.into());
            }
            descriptor_bytes(&entries)
        };
        let handle = global_block(&bytes)?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _format: *const FORMATETC, _medium: *mut STGMEDIUM) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if format.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller guarantees a readable FORMATETC.
        let format = unsafe { &*format };
        if !self.target.valid() {
            return DV_E_FORMATETC;
        }
        if format.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }
        if format.cfFormat == self.contents {
            let index = format.lindex;
            let in_range =
                index >= -1 && (index == -1 || (index as usize) < self.target.entries().len());
            return if format.tymed & TYMED_ISTREAM.0 as u32 != 0 && in_range {
                S_OK
            } else {
                DV_E_FORMATETC
            };
        }
        if (format.cfFormat == self.descriptor || format.cfFormat == self.effect)
            && format.tymed & TYMED_HGLOBAL.0 as u32 != 0
            && format.lindex == -1
        {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _format: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller guarantees a writable FORMATETC.
        unsafe { *out = FORMATETC::default() };
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _format: *const FORMATETC,
        _medium: *const STGMEDIUM,
        _release: BOOL,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> WinResult<IEnumFORMATETC> {
        if direction != windows::Win32::System::Com::DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let formats = [
            FORMATETC {
                cfFormat: self.descriptor,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
            FORMATETC {
                cfFormat: self.contents,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
            FORMATETC {
                cfFormat: self.effect,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
        ];
        // SAFETY: the formats outlive the returned enumerator, which copies
        // them.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _format: *const FORMATETC,
        _flags: u32,
        _sink: windows::core::Ref<windows::Win32::System::Com::IAdviseSink>,
    ) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _connection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<windows::Win32::System::Com::IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for FileDataObject_Impl {
    fn SetAsyncMode(&self, value: BOOL) -> WinResult<()> {
        self.async_mode.store(value.as_bool(), Ordering::Relaxed);
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(BOOL::from(self.async_mode.load(Ordering::Relaxed)))
    }

    fn StartOperation(
        &self,
        _bind_context: windows::core::Ref<windows::Win32::System::Com::IBindCtx>,
    ) -> WinResult<()> {
        self.operation.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(BOOL::from(self.operation.load(Ordering::Relaxed)))
    }

    fn EndOperation(
        &self,
        _result: HRESULT,
        _bind_context: windows::core::Ref<windows::Win32::System::Com::IBindCtx>,
        _effects: u32,
    ) -> WinResult<()> {
        self.operation.store(false, Ordering::Relaxed);
        Ok(())
    }
}

/// One file of the group; the underlying stream is opened on first use.
#[implement(IStream)]
struct CachedStream {
    target: Arc<dyn FileOfferTarget>,
    index: usize,
    state: Mutex<StreamState>,
}

impl CachedStream {
    fn stream(&self) -> WinResult<IStream> {
        let mut state = lock(&self.state);
        if let Some(stream) = &state.stream {
            return Ok(stream.clone());
        }
        let Some(batch) = self.target.wait_files() else {
            return Err(E_ABORT.into());
        };
        let paths = batch.paths();
        let Some(path) = paths.get(self.index) else {
            return Err(E_ABORT.into());
        };
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the path is NUL-terminated and a null template is allowed.
        let stream = unsafe {
            SHCreateStreamOnFileEx(
                PCWSTR(wide.as_ptr()),
                STGM_READ.0 | STGM_SHARE_DENY_WRITE.0,
                FILE_ATTRIBUTE_NORMAL,
                false,
                None::<&IStream>,
            )
        }?;
        state.stream = Some(stream.clone());
        state._batch = Some(batch);
        Ok(stream)
    }
}

impl ISequentialStream_Impl for CachedStream_Impl {
    fn Read(&self, buffer: *mut c_void, size: u32, read: *mut u32) -> HRESULT {
        if buffer.is_null() && size != 0 {
            return E_POINTER;
        }
        let read = (!read.is_null()).then_some(read);
        match self.stream() {
            // SAFETY: the caller provides a writable buffer of `size` bytes.
            Ok(stream) => unsafe { stream.Read(buffer, size, read) },
            Err(error) => error.code(),
        }
    }

    fn Write(&self, _buffer: *const c_void, _size: u32, _written: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for CachedStream_Impl {
    fn Seek(&self, move_by: i64, origin: STREAM_SEEK, new_position: *mut u64) -> WinResult<()> {
        let stream = self.stream()?;
        let new_position = (!new_position.is_null()).then_some(new_position);
        // SAFETY: the optional out pointer was checked for null.
        unsafe { stream.Seek(move_by, origin, new_position) }
    }

    fn SetSize(&self, _size: u64) -> WinResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        target: windows::core::Ref<IStream>,
        size: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> WinResult<()> {
        let stream = self.stream()?;
        let target = target.ok()?;
        let read = (!read.is_null()).then_some(read);
        let written = (!written.is_null()).then_some(written);
        // SAFETY: the optional out pointers were checked for null.
        unsafe { stream.CopyTo(target, size, read, written) }
    }

    fn Commit(&self, _flags: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _offset: u64, _size: u64, _kind: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _offset: u64, _size: u64, _kind: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, flags: &STATFLAG) -> WinResult<()> {
        if stat.is_null() {
            return Err(E_POINTER.into());
        }
        let state = lock(&self.state);
        if let Some(stream) = &state.stream {
            // SAFETY: the caller guarantees a writable STATSTG.
            return unsafe { stream.Stat(stat, *flags) };
        }
        let entries = self.target.entries();
        let Some((name, size)) = entries.get(self.index) else {
            return Err(E_ABORT.into());
        };
        let mut value = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: *size,
            grfMode: STGM_READ,
            ..Default::default()
        };
        if flags.0 & STATFLAG_NONAME.0 == 0 {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: the allocation is owned by the caller's task allocator.
            let memory = unsafe { CoTaskMemAlloc(wide.len() * size_of::<u16>()) };
            if memory.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            // SAFETY: both buffers hold `wide.len()` wide characters.
            unsafe {
                ptr::copy_nonoverlapping(wide.as_ptr(), memory.cast::<u16>(), wide.len());
            }
            value.pwcsName = PWSTR(memory.cast::<u16>());
        }
        // SAFETY: the caller guarantees a writable STATSTG.
        unsafe { stat.write(value) };
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        Ok(CachedStream {
            target: Arc::clone(&self.target),
            index: self.index,
            state: Mutex::new(StreamState::default()),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(bytes: &[u8], index: usize) -> FILEDESCRIPTORW {
        let offset = size_of::<FILEGROUPDESCRIPTORW>() + index * size_of::<FILEDESCRIPTORW>();
        // SAFETY: the buffer holds this many descriptors.
        unsafe { ptr::read_unaligned(bytes[offset..].as_ptr().cast::<FILEDESCRIPTORW>()) }
    }

    fn name_of(descriptor: &FILEDESCRIPTORW) -> String {
        // Packed fields cannot be borrowed, so copy the fixed name buffer.
        let units = descriptor.cFileName;
        let end = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        String::from_utf16(&units[..end]).expect("wide name")
    }

    #[test]
    fn descriptor_lists_each_file_with_its_size() {
        let entries = vec![
            ("report.txt".to_string(), 5u64),
            ("sub/dir:notes?.txt".to_string(), 1u64 << 40),
        ];
        let bytes = descriptor_bytes(&entries);
        assert_eq!(
            bytes.len(),
            size_of::<FILEGROUPDESCRIPTORW>() + size_of::<FILEDESCRIPTORW>()
        );
        assert_eq!(u32::from_le_bytes(bytes[..4].try_into().expect("count")), 2);
        let first = descriptor(&bytes, 0);
        assert_eq!(name_of(&first), "report.txt");
        let (high, low) = (first.nFileSizeHigh, first.nFileSizeLow);
        assert_eq!((high, low), (0, 5));
        let attributes = first.dwFileAttributes;
        assert_eq!(attributes, FILE_ATTRIBUTE_NORMAL);
        let second = descriptor(&bytes, 1);
        assert_eq!(name_of(&second), "sub_dir_notes_.txt");
        let (high, low) = (second.nFileSizeHigh, second.nFileSizeLow);
        assert_eq!((high, low), (256, 0));
        let flags = first.dwFlags;
        assert_ne!(flags & FD_UNICODE.0 as u32, 0);
        assert_ne!(flags & FD_PROGRESSUI.0 as u32, 0);
    }

    #[test]
    fn names_are_trimmed_fallback_and_truncated() {
        assert_eq!(
            String::from_utf16(&descriptor_name("trail.  ")).expect("name"),
            "trail"
        );
        assert_eq!(
            String::from_utf16(&descriptor_name("")).expect("name"),
            "received_file"
        );
        let long = "a".repeat(400);
        assert_eq!(descriptor_name(&long).len(), DESCRIPTOR_NAME_LENGTH);
    }
}
