//! Windows GDI screen capture, from
//! `apps/desktop/src/platform/windows/screen_capturer/screen_capturer_gdi.cpp`.
//!
//! One worker thread per display copies the monitor rectangle from the desktop
//! DC into a top-down 32-bit DIB, draws the hardware cursor, converts to NV12
//! and forwards the frame. This is the last backend of the capture order; the
//! DIB helpers are shared with the DXGI backend's cursor compositing.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GdiFlush, GetDC, GetMonitorInfoW, GetObjectW, ReleaseDC, SelectObject, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
    MONITORINFOF_PRIMARY,
};

use crate::windows_capture::{
    bgra_to_nv12, cursor_in_capture, display_label, CaptureFramePacer, CursorInfo, DisplayInfo,
};

/// One tightly packed NV12 frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GdiFrame {
    pub width: usize,
    pub height: usize,
    pub nv12: Vec<u8>,
}

/// `EnumDisplayMonitors`: the primary monitor first, then the rest, with each
/// device label reduced to `DISPLAYn`.
pub fn displays() -> Result<Vec<DisplayInfo>, String> {
    let mut displays: Vec<DisplayInfo> = Vec::new();
    let data = &mut displays as *mut Vec<DisplayInfo> as LPARAM;
    // SAFETY: the callback only touches `displays` through `data` for the
    // duration of this synchronous enumeration.
    let ok = unsafe { EnumDisplayMonitors(null_mut(), null(), Some(enum_monitor), data) };
    if ok == 0 {
        return Err(format!(
            "EnumDisplayMonitors failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(displays)
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `displays()` passes a live `Vec<DisplayInfo>` pointer and the
    // callback runs synchronously on that thread.
    let displays = unsafe { &mut *(data as *mut Vec<DisplayInfo>) };
    let mut info: MONITORINFOEXW = unsafe { zeroed() };
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the structure is initialized and writable.
    if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo as *mut MONITORINFO) } == 0 {
        return 1;
    }
    let name = info
        .szDevice
        .iter()
        .take_while(|unit| **unit != 0)
        .copied()
        .collect::<Vec<u16>>();
    let name = display_label(&String::from_utf16_lossy(&name)).to_string();
    let rect = info.monitorInfo.rcMonitor;
    let display = DisplayInfo::with_primary(
        monitor as usize,
        name,
        info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
    );
    if display.is_primary {
        displays.insert(0, display);
    } else {
        displays.push(display);
    }
    1
}

/// A capture thread for one monitor.
pub struct GdiCapturer {
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl GdiCapturer {
    /// Copies `display` at `fps` and calls `callback` on the capture thread.
    pub fn start(
        display: DisplayInfo,
        fps: u32,
        show_cursor: bool,
        callback: impl Fn(GdiFrame) + Send + 'static,
    ) -> Result<Self, String> {
        if fps == 0 {
            return Err("Capture frame rate must be positive".to_string());
        }
        if display.width < 2 || display.height < 2 {
            return Err(format!("Display {} has no capturable size", display.name));
        }
        let running = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&running);
        let thread = thread::Builder::new()
            .name(format!("gdi-capture-{}", display.name))
            .spawn(move || capture_loop(display, fps, show_cursor, &flag, callback))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            running,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for GdiCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_loop(
    display: DisplayInfo,
    fps: u32,
    show_cursor: bool,
    running: &AtomicBool,
    callback: impl Fn(GdiFrame),
) {
    let width = (display.width & !1) as usize;
    let height = (display.height & !1) as usize;
    let mut screen: HDC = null_mut();
    let mut dib = Dib::new();
    let mut pacer = CaptureFramePacer::default();
    let mut last_sample: Option<Instant> = None;
    while running.load(Ordering::Relaxed) {
        if let Some(previous) = last_sample {
            pacer.wait_for(previous, fps as i32);
        }
        if !running.load(Ordering::Relaxed) {
            break;
        }
        last_sample = Some(Instant::now());
        if screen.is_null() {
            // SAFETY: a null HWND asks for the desktop DC.
            screen = unsafe { GetDC(null_mut()) };
            if screen.is_null() {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        }
        if !dib.ensure(width, height, screen) {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if !copy_desktop(&dib, screen, &display, width, height, show_cursor) {
            // The desktop can switch while the DC is held; reacquire it.
            // SAFETY: `screen` was returned by GetDC.
            unsafe { ReleaseDC(null_mut(), screen) };
            screen = null_mut();
            dib.reset();
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        // SAFETY: `ensure` allocated `width * height * 4` bytes for the DIB.
        let pixels = unsafe { slice::from_raw_parts(dib.bits, width * height * 4) };
        if let Some(nv12) = bgra_to_nv12(pixels, width, height) {
            callback(GdiFrame {
                width,
                height,
                nv12,
            });
        }
    }
    if !screen.is_null() {
        // SAFETY: `screen` was returned by GetDC.
        unsafe { ReleaseDC(null_mut(), screen) };
    }
}

fn copy_desktop(
    dib: &Dib,
    screen: HDC,
    display: &DisplayInfo,
    width: usize,
    height: usize,
    show_cursor: bool,
) -> bool {
    // SAFETY: the DIB is selected into its DC and sized for this rectangle.
    if unsafe {
        BitBlt(
            dib.dc,
            0,
            0,
            width as i32,
            height as i32,
            screen,
            display.left,
            display.top,
            SRCCOPY,
        )
    } == 0
    {
        return false;
    }
    if show_cursor {
        draw_cursor(dib.dc, display, width, height);
    }
    // SAFETY: no pointers are involved.
    unsafe { GdiFlush() != 0 }
}

/// `DrawCursorInCapture`: the cursor bitmap's top-left is its hotspot offset
/// from the screen position, and only icons intersecting the frame are drawn.
pub(crate) fn draw_cursor(dc: HDC, display: &DisplayInfo, width: usize, height: usize) -> bool {
    let mut cursor: CURSORINFO = unsafe { zeroed() };
    cursor.cbSize = size_of::<CURSORINFO>() as u32;
    // SAFETY: the structure is initialized and writable.
    if unsafe { GetCursorInfo(&mut cursor) } == 0
        || cursor.flags & CURSOR_SHOWING == 0
        || cursor.hCursor.is_null()
    {
        return false;
    }
    let mut icon: ICONINFO = unsafe { zeroed() };
    // SAFETY: `hCursor` is a live cursor handle from GetCursorInfo.
    if unsafe { GetIconInfo(cursor.hCursor, &mut icon) } == 0 {
        return false;
    }
    // GetIconInfo allocates both bitmaps; delete them when leaving.
    let _bitmaps = IconBitmaps {
        mask: icon.hbmMask,
        color: icon.hbmColor,
    };
    let bitmap_handle = if icon.hbmColor.is_null() {
        icon.hbmMask
    } else {
        icon.hbmColor
    };
    if bitmap_handle.is_null() {
        return false;
    }
    let mut bitmap: BITMAP = unsafe { zeroed() };
    // SAFETY: the bitmap handle is live and the writable output is sized.
    if unsafe {
        GetObjectW(
            bitmap_handle,
            size_of::<BITMAP>() as i32,
            &mut bitmap as *mut BITMAP as *mut c_void,
        )
    } == 0
    {
        return false;
    }
    let cursor_height = if icon.hbmColor.is_null() {
        bitmap.bmHeight / 2
    } else {
        bitmap.bmHeight
    };
    let info = CursorInfo {
        flags: cursor.flags,
        handle: cursor.hCursor as usize,
        x: cursor.ptScreenPos.x,
        y: cursor.ptScreenPos.y,
    };
    let Some(placement) = cursor_in_capture(
        &info,
        display.left,
        display.top,
        width as i32,
        height as i32,
        (icon.xHotspot as i32, icon.yHotspot as i32),
        (bitmap.bmWidth, cursor_height),
    ) else {
        return false;
    };
    // SAFETY: the destination DC and cursor handle are live for this call.
    unsafe {
        DrawIconEx(
            dc,
            placement.x,
            placement.y,
            cursor.hCursor,
            0,
            0,
            0,
            null_mut(),
            DI_NORMAL,
        );
    }
    true
}

struct IconBitmaps {
    mask: HBITMAP,
    color: HBITMAP,
}

impl Drop for IconBitmaps {
    fn drop(&mut self) {
        // SAFETY: the handles came from GetIconInfo and are released once.
        unsafe {
            if !self.mask.is_null() {
                DeleteObject(self.mask);
            }
            if !self.color.is_null() {
                DeleteObject(self.color);
            }
        }
    }
}

/// A top-down 32-bit DIB selected into its own memory DC.
pub(crate) struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: usize,
    height: usize,
}

// SAFETY: GDI object handles are process-wide and not thread-affine, and the
// DIB is only ever moved to, not shared with, the capture thread that uses it.
unsafe impl Send for Dib {}

impl Dib {
    pub(crate) fn new() -> Self {
        Self {
            dc: null_mut(),
            bitmap: null_mut(),
            previous: null_mut(),
            bits: null_mut(),
            width: 0,
            height: 0,
        }
    }

    pub(crate) fn ensure(&mut self, width: usize, height: usize, screen: HDC) -> bool {
        if !self.bits.is_null() && self.width == width && self.height == height {
            return true;
        }
        self.reset();
        // SAFETY: plain GDI handle creation; failures are checked below.
        unsafe {
            let dc = CreateCompatibleDC(screen);
            if dc.is_null() {
                return false;
            }
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return false;
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return false;
            }
            self.dc = dc;
            self.bitmap = bitmap;
            self.previous = previous;
            self.bits = bits as *mut u8;
            self.width = width;
            self.height = height;
        }
        true
    }

    pub(crate) fn dc(&self) -> HDC {
        self.dc
    }

    /// Copies `source` (rows `source_pitch` apart) into this top-down DIB.
    pub(crate) fn copy_rows(&mut self, source: &[u8], source_pitch: usize) {
        if self.bits.is_null() || source_pitch == 0 {
            return;
        }
        let stride = self.width * 4;
        let needed = stride.saturating_mul(self.height);
        let span = source_pitch
            .saturating_mul(self.height.saturating_sub(1))
            .saturating_add(stride);
        if needed == 0 || source.len() < span {
            return;
        }
        // SAFETY: the DIB owns `stride * height` writable bytes; the source
        // length was checked above and both live for the call.
        let target = unsafe { slice::from_raw_parts_mut(self.bits, needed) };
        for (row, destination) in target.chunks_exact_mut(stride).enumerate() {
            let start = row * source_pitch;
            destination.copy_from_slice(&source[start..start + stride]);
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        if self.bits.is_null() {
            return &[];
        }
        // SAFETY: the DIB owns `stride * height` readable bytes.
        unsafe { slice::from_raw_parts(self.bits, self.width * self.height * 4) }
    }

    fn reset(&mut self) {
        // SAFETY: every non-null handle is owned by this DIB.
        unsafe {
            if !self.dc.is_null() {
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                DeleteDC(self.dc);
            }
        }
        *self = Self::new();
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        self.reset();
    }
}
