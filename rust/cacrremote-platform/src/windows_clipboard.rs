//! Windows clipboard text, from `platform/windows/clipboard.cpp`.
//!
//! `GetClipboardSequenceNumber` drives the host poll, and text moves through
//! `CF_UNICODETEXT`. The layout helpers compile on every host; the Win32 calls
//! are Windows-only. The v2 file offer (delayed rendering) is not ported, so
//! file-clipboard support stays unadvertised.

/// Cuts a clipboard buffer at its first NUL.
///
/// `None` means the buffer is full (the native code refuses a missing
/// terminator); an empty string before the NUL is a valid empty selection.
pub fn text_from_utf16(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|&unit| unit == 0)?;
    if end == 0 {
        return Some(String::new());
    }
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// Clipboard text with the trailing NUL the native APIs expect.
pub fn text_to_utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(not(target_os = "windows"))]
pub fn change_count() -> u64 {
    0
}

#[cfg(not(target_os = "windows"))]
pub fn read_text() -> Option<String> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn set_text(_text: &str) -> bool {
    false
}

#[cfg(target_os = "windows")]
pub use win32::{change_count, read_text, set_text};

#[cfg(target_os = "windows")]
mod win32 {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    /// Closes the clipboard on every exit path once it was opened.
    struct Open {
        _private: (),
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: only constructed after OpenClipboard succeeded.
            unsafe { CloseClipboard() };
        }
    }

    fn open() -> Option<Open> {
        // SAFETY: a null owner window is the documented foreground-owner form.
        (unsafe { OpenClipboard(null_mut()) } != 0).then_some(Open { _private: () })
    }

    pub fn change_count() -> u64 {
        // SAFETY: no arguments, no retained state.
        u64::from(unsafe { GetClipboardSequenceNumber() })
    }

    /// `None` only when the clipboard is busy; a selection without text is an
    /// empty string, so the poll records it instead of retrying forever.
    pub fn read_text() -> Option<String> {
        let _open = open()?;
        // SAFETY: the clipboard is open and queried read-only.
        if unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) } == 0 {
            return Some(String::new());
        }
        // SAFETY: the handle belongs to the open clipboard until it closes.
        let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT)) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: a successful lock returns a pointer valid until GlobalUnlock.
        let pointer = unsafe { GlobalLock(handle) } as *const u16;
        if pointer.is_null() {
            return None;
        }
        // SAFETY: the allocation holds GlobalSize bytes of UTF-16 units.
        let units = unsafe { GlobalSize(handle) } / std::mem::size_of::<u16>();
        let buffer = unsafe { std::slice::from_raw_parts(pointer, units) };
        let text = super::text_from_utf16(buffer);
        // SAFETY: `pointer` came from GlobalLock on this handle.
        unsafe { GlobalUnlock(handle) };
        text
    }

    pub fn set_text(text: &str) -> bool {
        let Some(_open) = open() else {
            return false;
        };
        // SAFETY: the clipboard is open and owned by this thread.
        if unsafe { EmptyClipboard() } == 0 {
            return false;
        }
        let wide = super::text_to_utf16(text);
        let bytes = wide.len() * std::mem::size_of::<u16>();
        // SAFETY: a moveable block sized for the text.
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
        if memory.is_null() {
            return false;
        }
        // SAFETY: the block is ours and not visible to other processes yet.
        let output = unsafe { GlobalLock(memory) } as *mut u16;
        if output.is_null() {
            // SAFETY: the allocation was not handed to the clipboard.
            unsafe { GlobalFree(memory) };
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), output, wide.len());
            GlobalUnlock(memory);
        }
        // SAFETY: on success the clipboard owns `memory`; on failure it is
        // still ours and must be freed.
        if unsafe { SetClipboardData(u32::from(CF_UNICODETEXT), memory) }.is_null() {
            unsafe { GlobalFree(memory) };
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_stops_at_the_terminator() {
        assert_eq!(
            text_from_utf16(&[b'h' as u16, b'i' as u16, 0]),
            Some("hi".into())
        );
        assert_eq!(text_from_utf16(&[0, b'x' as u16]), Some(String::new()));
    }

    #[test]
    fn a_full_buffer_is_not_a_string() {
        assert_eq!(text_from_utf16(&[]), None);
        assert_eq!(text_from_utf16(&[b'a' as u16, b'b' as u16]), None);
    }

    #[test]
    fn writing_appends_one_terminator() {
        assert_eq!(text_to_utf16(""), vec![0]);
        assert_eq!(text_to_utf16("ab"), vec![b'a' as u16, b'b' as u16, 0]);
    }
}
