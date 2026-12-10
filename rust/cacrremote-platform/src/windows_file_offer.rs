//! Windows clipboard file offers, from
//! `apps/desktop/src/platform/windows/clipboard_file_offer.cpp`.
//!
//! A controller's file offer is materialized by a background thread and
//! published as `CF_HDROP`. The materialized batch stays alive while the
//! offer owns the clipboard, so Explorer can copy from those paths. The
//! clipboard sequence number tells whether the contents are still ours.

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, POINT};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Ole::CF_HDROP;
use windows_sys::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

use crate::file_offer::{FileBatch, FileOfferTarget};

/// Another app can hold the clipboard open for a moment while it copies.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

struct Published {
    sequence: u32,
    /// Keeps the materialized files (and their temp directory) alive.
    _batch: Box<dyn FileBatch>,
}

struct OfferState {
    target: Arc<dyn FileOfferTarget>,
    cancelled: AtomicBool,
    /// Serializes publishing with clearing, so a late publish cannot survive
    /// a cleared offer.
    gate: Mutex<()>,
    published: Mutex<Option<Published>>,
}

static CURRENT: Mutex<Option<Arc<OfferState>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Publishes `offer` for the next local paste. The transfer starts in the
/// background; `owns_file_offer` keeps it alive while it is pending.
pub fn set_file_offer(target: Arc<dyn FileOfferTarget>) -> bool {
    clear_file_offer();
    let state = Arc::new(OfferState {
        target,
        cancelled: AtomicBool::new(false),
        gate: Mutex::new(()),
        published: Mutex::new(None),
    });
    *lock(&CURRENT) = Some(Arc::clone(&state));
    let worker = {
        let state = Arc::clone(&state);
        thread::Builder::new()
            .name("windows-file-offer".to_string())
            .spawn(move || materialize(state))
    };
    if worker.is_err() {
        *lock(&CURRENT) = None;
        return false;
    }
    true
}

fn materialize(state: Arc<OfferState>) {
    let Some(batch) = state.target.wait_files() else {
        state.target.fail();
        return;
    };
    let paths = batch.paths();
    let _gate = lock(&state.gate);
    if state.cancelled.load(Ordering::Relaxed) {
        return;
    }
    if paths.is_empty() || !publish(&paths) {
        state.target.fail();
        return;
    }
    // SAFETY: no preconditions.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    *lock(&state.published) = Some(Published {
        sequence,
        _batch: batch,
    });
}

fn open_clipboard() -> bool {
    for _ in 0..OPEN_ATTEMPTS {
        // SAFETY: a null owner is allowed for clipboard access.
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            return true;
        }
        thread::sleep(OPEN_RETRY_DELAY);
    }
    false
}

fn publish(paths: &[String]) -> bool {
    let Some(bytes) = dropfiles_bytes(paths) else {
        return false;
    };
    // SAFETY: a movable global block of the requested size.
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: the block was just allocated and is large enough.
    let locked = unsafe { GlobalLock(handle) };
    if locked.is_null() {
        // SAFETY: the block is owned by this call.
        unsafe { GlobalFree(handle) };
        return false;
    }
    // SAFETY: both buffers are valid for `bytes.len()`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast::<u8>(), bytes.len());
        GlobalUnlock(handle);
    }
    if !open_clipboard() {
        // SAFETY: the block is still owned by this call.
        unsafe { GlobalFree(handle) };
        return false;
    }
    let mut published = false;
    // SAFETY: the clipboard is open and the block is owned by this call.
    unsafe {
        if EmptyClipboard() != 0 && !SetClipboardData(u32::from(CF_HDROP), handle).is_null() {
            // SetClipboardData took ownership of the block.
            published = true;
        }
        CloseClipboard();
    }
    if !published {
        // SAFETY: SetClipboardData failed, so the block is still ours.
        unsafe { GlobalFree(handle) };
    }
    published
}

/// `DROPFILES` followed by double-NUL-terminated UTF-16 paths.
fn dropfiles_bytes(paths: &[String]) -> Option<Vec<u8>> {
    if paths.is_empty() {
        return None;
    }
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    let mut bytes = vec![0u8; size_of::<DROPFILES>()];
    // SAFETY: the destination is exactly `size_of::<DROPFILES>()` bytes.
    unsafe {
        std::ptr::write_unaligned(bytes.as_mut_ptr().cast::<DROPFILES>(), header);
    }
    for path in paths {
        bytes.extend(path.encode_utf16().flat_map(u16::to_le_bytes));
        bytes.extend_from_slice(&[0, 0]);
    }
    // The list ends with a second NUL; each path already ended with one.
    bytes.extend_from_slice(&[0, 0]);
    Some(bytes)
}

/// Files currently on the clipboard (`CF_HDROP`), as UTF-8 paths.
pub fn get_files() -> Option<Vec<String>> {
    if !open_clipboard() {
        return None;
    }
    // SAFETY: the clipboard is open for reading.
    let handle = unsafe { GetClipboardData(u32::from(CF_HDROP)) };
    let mut paths = Vec::new();
    if !handle.is_null() {
        let drop = handle as HDROP;
        // SAFETY: `handle` is the clipboard's CF_HDROP data.
        let count = unsafe { DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0) };
        for index in 0..count {
            // SAFETY: the index is below the count just queried.
            let length = unsafe { DragQueryFileW(drop, index, std::ptr::null_mut(), 0) };
            let mut buffer = vec![0u16; length as usize + 1];
            // SAFETY: the buffer holds `length + 1` wide characters.
            let copied =
                unsafe { DragQueryFileW(drop, index, buffer.as_mut_ptr(), buffer.len() as u32) };
            if copied != 0 {
                paths.push(String::from_utf16_lossy(
                    &buffer[..copied.min(length) as usize],
                ));
            }
        }
    }
    // SAFETY: matches the successful OpenClipboard above.
    unsafe { CloseClipboard() };
    (!paths.is_empty()).then_some(paths)
}

/// Whether `fingerprint` still owns the clipboard contents it published.
pub fn owns_file_offer(fingerprint: u64) -> bool {
    let current = lock(&CURRENT);
    let Some(state) = current.as_ref() else {
        return false;
    };
    if state.cancelled.load(Ordering::Relaxed)
        || state.target.fingerprint() != fingerprint
        || !state.target.valid()
    {
        return false;
    }
    let published = lock(&state.published);
    match published.as_ref() {
        // Still downloading; the offer is ours but nothing is on the
        // clipboard yet.
        None => true,
        // SAFETY: no preconditions.
        Some(published) => unsafe { GetClipboardSequenceNumber() == published.sequence },
    }
}

/// Withdraws the published offer unless another app replaced the contents.
pub fn clear_file_offer() {
    let offer = lock(&CURRENT).take();
    let Some(state) = offer else {
        return;
    };
    state.cancelled.store(true, Ordering::Relaxed);
    let _gate = lock(&state.gate);
    let published = lock(&state.published).take();
    match published {
        Some(published) => {
            // SAFETY: no preconditions.
            if unsafe { GetClipboardSequenceNumber() } == published.sequence && open_clipboard() {
                // SAFETY: the clipboard is open and still holds our offer.
                unsafe {
                    EmptyClipboard();
                    CloseClipboard();
                }
            }
        }
        // Unblock a transfer that is still waiting for its files.
        None => state.target.fail(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(bytes: &[u8], offset: usize) -> String {
        let mut value = Vec::new();
        for pair in bytes[offset..].chunks_exact(2) {
            let unit = u16::from_le_bytes([pair[0], pair[1]]);
            if unit == 0 {
                break;
            }
            value.push(unit);
        }
        String::from_utf16(&value).expect("wide string")
    }

    #[test]
    fn dropfiles_lists_each_path_wide() {
        let paths = vec!["C:\\one.txt".to_string(), "D:\\two\\b.txt".to_string()];
        let bytes = dropfiles_bytes(&paths).expect("non-empty list");
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().expect("pFiles")),
            size_of::<DROPFILES>() as u32
        );
        assert_eq!(
            i32::from_le_bytes(bytes[16..20].try_into().expect("fWide")),
            1
        );
        let offset = size_of::<DROPFILES>();
        assert_eq!(wide(&bytes[offset..], 0), paths[0]);
        let second = offset + (paths[0].encode_utf16().count() + 1) * 2;
        assert_eq!(wide(&bytes[second..], 0), paths[1]);
        // A path NUL ends each name; the list closes with one more.
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
        assert!(dropfiles_bytes(&[]).is_none());
    }
}
