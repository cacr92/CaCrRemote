//! Windows DXGI Desktop Duplication capture, the first backend of
//! `WindowsCaptureBackendOrder` (`DXGI, WGC, GDI`).
//!
//! One duplication per monitor delivers BGRA8 frames, or FP16 on an HDR
//! output (tone-mapped to BGRA8); each frame is copied into a staging texture,
//! read back and converted to tightly packed NV12. Duplication never contains
//! the pointer, so a visible cursor is composited with GDI onto the read-back
//! image, as the GDI backend does. A rotated output is read back in its
//! physical orientation and rotated clockwise to the logical one.
//!
//! A lost duplication (UAC prompt, lock screen, fullscreen toggle) is rebuilt
//! in place, as the native capturer does; a replaced backend still needs a
//! host restart, so repeated failures retry at the topology cadence.

use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};

use crate::hdr_tone_map::tone_map_rows;
use crate::windows_capture::{
    bgra_to_nv12, rotate_bgra, rotated_size, BgraRotation, DisplayInfo, DXGI_MAX_ACQUIRE_TIMEOUT_MS,
};
use crate::windows_gdi_capture::{draw_cursor, Dib};
use crate::windows_hdr_capture::read_hdr_white_scale;

/// Short polls keep stop and idle refresh prompt.
const ACQUIRE_TIMEOUT_MS: u32 = DXGI_MAX_ACQUIRE_TIMEOUT_MS;
/// Retry cadence after a lost or broken duplication, matching the native
/// implementation's topology check interval.
const REBUILD_INTERVAL: Duration = Duration::from_millis(500);
/// Re-offer the last frame to viewers that joined after the desktop stopped.
const IDLE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// Cursors are smaller than this; the composite path is used near the display.
const CURSOR_MARGIN: i32 = 64;

/// One tightly packed NV12 frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DxgiFrame {
    pub width: usize,
    pub height: usize,
    pub nv12: Vec<u8>,
}

/// A DXGI Desktop Duplication session for one monitor.
pub struct DxgiCapturer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DxgiCapturer {
    /// Starts monitor capture at `fps` and calls `callback` with NV12 frames.
    /// Fails where duplication is unavailable or the output is rotated/HDR, so
    /// the host can fall back to WGC.
    pub fn start(
        display: DisplayInfo,
        fps: u32,
        show_cursor: bool,
        callback: impl Fn(DxgiFrame) + Send + 'static,
    ) -> Result<Self, String> {
        if fps == 0 {
            return Err("Capture frame rate must be positive".to_string());
        }
        let (adapter, _) = output_for_monitor(display.handle)?;
        let (device, context) = create_device(&adapter)?;
        // A zero white scale means SDR; a positive one means the output is
        // HDR and the duplication must keep FP16.
        // shortcut: HDR is only detected at start, so toggling HDR mid-session
        // keeps the old mapping until capture restarts; upgrade by polling the
        // white scale once per second and rebuilding the duplication.
        let hdr = read_hdr_white_scale(display.handle);
        let duplication = if hdr > 0.0 {
            duplicate_hdr_output(&device, display.handle)?
        } else {
            duplicate_output(&device, display.handle)?
        };
        // SAFETY: the duplication is live; `GetDesc` returns an owned struct.
        let desc = unsafe { duplication.GetDesc() };
        let expected = if hdr > 0.0 {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        if desc.ModeDesc.Format != expected {
            return Err(if hdr > 0.0 {
                "DXGI HDR output is not FP16".to_string()
            } else {
                "DXGI output is not BGRA8".to_string()
            });
        }
        // A rotated output is delivered in its physical orientation; the frame is
        // rotated after readback, as the native capturer does.
        let rotation = match desc.Rotation {
            DXGI_MODE_ROTATION_ROTATE90 => BgraRotation::Clockwise90,
            DXGI_MODE_ROTATION_ROTATE180 => BgraRotation::Clockwise180,
            DXGI_MODE_ROTATION_ROTATE270 => BgraRotation::Clockwise270,
            _ => BgraRotation::None,
        };
        let mut session = Session {
            duplication,
            device,
            context,
            staging: None,
            staging_size: (0, 0),
            display,
            show_cursor,
            hdr,
            rotation,
            rotated: Vec::new(),
            callback: Box::new(callback),
            interval: Duration::from_nanos(1_000_000_000 / u64::from(fps)),
            next_delivery: None,
            clean: Vec::new(),
            dib: Dib::new(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::spawn(move || session.run(&flag));
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DxgiCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The adapter and attached output that drive `monitor`; outputs may move
/// between adapters, so the pair is looked up together.
pub(crate) fn output_for_monitor(monitor: usize) -> Result<(IDXGIAdapter, IDXGIOutput), String> {
    // SAFETY: factory creation has no preconditions.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|error| error.to_string())?;
    for adapter_index in 0.. {
        // SAFETY: enumeration returns an error at the end of the list.
        let Ok(adapter) = (unsafe { factory.EnumAdapters(adapter_index) }) else {
            break;
        };
        for output_index in 0.. {
            // SAFETY: enumeration returns an error at the end of the list.
            let Ok(output) = (unsafe { adapter.EnumOutputs(output_index) }) else {
                break;
            };
            // SAFETY: the output is live and the descriptor is writable.
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if desc.AttachedToDesktop.as_bool() && desc.Monitor == HMONITOR(monitor as *mut _) {
                return Ok((adapter, output));
            }
        }
    }
    Err("DXGI output for display not found".to_string())
}

/// The duplication of the output that drives `monitor`. The device must belong
/// to that output's adapter; DXGI returns an error otherwise.
pub(crate) fn duplicate_output(
    device: &ID3D11Device,
    monitor: usize,
) -> Result<IDXGIOutputDuplication, String> {
    let (_, output) = output_for_monitor(monitor)?;
    let output: IDXGIOutput1 = output.cast().map_err(|error| error.to_string())?;
    // SAFETY: the output and device are live and share an adapter.
    unsafe { output.DuplicateOutput(device) }
        .map_err(|error| format!("DXGI DuplicateOutput failed: {error}"))
}

/// An HDR duplication that keeps FP16; DXGI may still negotiate BGRA8, whose
/// highlights are already clipped, so that output is left to WGC.
pub(crate) fn duplicate_hdr_output(
    device: &ID3D11Device,
    monitor: usize,
) -> Result<IDXGIOutputDuplication, String> {
    let (_, output) = output_for_monitor(monitor)?;
    let output: IDXGIOutput5 = output.cast().map_err(|error| error.to_string())?;
    let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
    // SAFETY: the output and device are live and the format slice outlives
    // the call.
    let duplication = unsafe { output.DuplicateOutput1(device, 0, &formats) }
        .map_err(|error| format!("DXGI DuplicateOutput1 failed: {error}"))?;
    // SAFETY: the duplication is live and the descriptor is writable.
    let desc = unsafe { duplication.GetDesc() };
    if desc.ModeDesc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
        return Err("DXGI negotiated an SDR duplication for an HDR output".to_string());
    }
    Ok(duplication)
}

pub(crate) fn create_device(
    adapter: &IDXGIAdapter,
) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: the feature-level slice outlives the call and both outputs are
    // writable; an explicit adapter requires the UNKNOWN driver type.
    unsafe {
        D3D11CreateDevice(
            Some(adapter),
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|error| format!("D3D11CreateDevice failed: {error}"))?;
    match (device, context) {
        (Some(device), Some(context)) => Ok((device, context)),
        _ => Err("D3D11CreateDevice returned no device".to_string()),
    }
}

struct Session {
    duplication: IDXGIOutputDuplication,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
    display: DisplayInfo,
    show_cursor: bool,
    /// SDR white scale of an HDR output; 0 means the frames are already BGRA8.
    hdr: f32,
    /// `DXGI_OUTDUPL_DESC::Rotation`: the readback is in physical orientation.
    rotation: BgraRotation,
    /// The rotated desktop for `present`; only used when `rotation` is not
    /// `None`.
    rotated: Vec<u8>,
    callback: Box<dyn Fn(DxgiFrame) + Send>,
    interval: Duration,
    next_delivery: Option<Instant>,
    /// The last presented desktop without a cursor; idle and pointer-only
    /// frames are re-composited from it instead of a readback.
    clean: Vec<u8>,
    dib: Dib,
}

impl Session {
    fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            // SAFETY: the frame info and resource slots are writable and the
            // duplication is live for the whole loop.
            match unsafe {
                self.duplication
                    .AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut resource)
            } {
                Ok(()) => {}
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    self.redeliver_when_idle();
                    continue;
                }
                // Access lost (another application, a UAC prompt, a lock) or a
                // broken output: rebuild the duplication and keep serving.
                Err(_) => {
                    self.rebuild(stop);
                    continue;
                }
            }
            self.consume(&info, resource);
            // SAFETY: the frame acquired just above is released exactly once.
            let _ = unsafe { self.duplication.ReleaseFrame() };
        }
    }

    /// Re-creates the duplication after access loss and waits until it works,
    /// so the thread survives a secure desktop or a mode switch.
    fn rebuild(&mut self, stop: &AtomicBool) {
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            thread::sleep(REBUILD_INTERVAL);
            if let Ok(duplication) = duplicate_output(&self.device, self.display.handle) {
                // Never replay the pre-rebuild image.
                self.duplication = duplication;
                self.clean.clear();
                return;
            }
        }
    }

    /// A still desktop never presents, so re-offer the last frame once per
    /// second to let a viewer that joined later draw anything.
    fn redeliver_when_idle(&mut self) {
        let now = Instant::now();
        if self
            .next_delivery
            .is_some_and(|deadline| now < deadline + IDLE_REFRESH_INTERVAL)
        {
            return;
        }
        if !self.clean.is_empty() {
            let frame = self.present();
            self.deliver(frame);
        }
    }

    fn consume(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, resource: Option<IDXGIResource>) {
        if self
            .next_delivery
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        let Some(resource) = resource else {
            return;
        };
        let Ok(texture) = resource.cast::<ID3D11Texture2D>() else {
            return;
        };
        // A pointer-only update keeps the previous desktop image; reuse the
        // cached copy instead of reading back an unchanged texture.
        if info.LastPresentTime == 0 {
            self.compose_cached();
            return;
        }
        let Some((width, height)) = self.copy_to_staging(&texture) else {
            return;
        };
        let row_bytes = width as usize * 4;
        let size = row_bytes * height as usize;
        let mut valid = self.clean.len() >= size;
        {
            let Some(staging) = self.staging.as_ref() else {
                return;
            };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: the staging texture was created with CPU read access.
            if unsafe {
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            }
            .is_err()
            {
                return;
            }
            if !mapped.pData.is_null() {
                let pitch = mapped.RowPitch as usize;
                // SAFETY: Map filled `pData` with row-pitch * height bytes.
                let bytes = unsafe {
                    slice::from_raw_parts(
                        mapped.pData as *const u8,
                        pitch.saturating_mul(height as usize),
                    )
                };
                if self.hdr > 0.0 {
                    valid = tone_map_rows(
                        bytes,
                        pitch,
                        width as usize,
                        height as usize,
                        1.0 / self.hdr,
                        &mut self.clean,
                    );
                } else {
                    pack_rows(bytes, pitch, row_bytes, height as usize, &mut self.clean);
                }
            } else {
                valid = false;
            }
            // SAFETY: the resource was mapped just above and is unmapped once.
            unsafe { self.context.Unmap(staging, 0) };
        }
        let nv12 = if valid { self.present() } else { None };
        self.deliver(nv12);
    }

    /// Pointer-only frame: redraw the cursor over the cached desktop.
    fn compose_cached(&mut self) {
        if self.clean.is_empty() {
            return;
        }
        let frame = self.present();
        self.deliver(frame);
    }

    /// Rotates the cached desktop when the output is rotated, composites the
    /// cursor and converts to NV12. The frame carries the logical size.
    fn present(&mut self) -> Option<(usize, usize, Vec<u8>)> {
        let width = self.staging_size.0 as usize;
        let height = self.staging_size.1 as usize;
        if width == 0
            || height == 0
            || self.clean.len() < width.checked_mul(height)?.checked_mul(4)?
        {
            return None;
        }
        let (width, height, source) = if self.rotation == BgraRotation::None {
            (width, height, &self.clean)
        } else if rotate_bgra(&self.clean, width, height, self.rotation, &mut self.rotated) {
            let (width, height) = rotated_size(width, height, self.rotation);
            (width, height, &self.rotated)
        } else {
            return None;
        };
        let nv12 = composite(
            self.show_cursor,
            &self.display,
            &mut self.dib,
            source,
            width,
            height,
        )?;
        Some((width, height, nv12))
    }

    fn copy_to_staging(&mut self, texture: &ID3D11Texture2D) -> Option<(u32, u32)> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` is live and `desc` is writable.
        unsafe { texture.GetDesc(&mut desc) };
        let expected = if self.hdr > 0.0 {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        if desc.Format != expected
            || desc.Width < 2
            || desc.Height < 2
            || desc.Width % 2 != 0
            || desc.Height % 2 != 0
        {
            return None;
        }
        if !self.ensure_staging(&desc) {
            return None;
        }
        let staging = self.staging.as_ref()?;
        // SAFETY: both textures are live 2D textures of the same size.
        unsafe { self.context.CopyResource(staging, texture) };
        Some((desc.Width, desc.Height))
    }

    fn ensure_staging(&mut self, texture: &D3D11_TEXTURE2D_DESC) -> bool {
        if self.staging.is_some() && self.staging_size == (texture.Width, texture.Height) {
            return true;
        }
        let mut desc = *texture;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.SampleDesc = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: no initial data is supplied, so the texture starts undefined.
        if unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }.is_err() {
            return false;
        }
        let Some(staging) = staging else {
            return false;
        };
        self.staging = Some(staging);
        self.staging_size = (texture.Width, texture.Height);
        self.clean.clear();
        true
    }

    fn deliver(&mut self, frame: Option<(usize, usize, Vec<u8>)>) {
        let Some((width, height, nv12)) = frame else {
            return;
        };
        self.next_delivery = Some(Instant::now() + self.interval);
        (self.callback)(DxgiFrame {
            width,
            height,
            nv12,
        });
    }
}

/// Draws the cursor when it is on this display and converts the desktop to
/// NV12. A failed DIB still delivers the frame, just without the cursor.
fn composite(
    show_cursor: bool,
    display: &DisplayInfo,
    dib: &mut Dib,
    source: &[u8],
    width: usize,
    height: usize,
) -> Option<Vec<u8>> {
    if show_cursor && cursor_on_display(display) {
        let stride = width.checked_mul(4)?;
        if dib.ensure(width, height, std::ptr::null_mut()) {
            dib.copy_rows(source, stride);
            draw_cursor(dib.dc(), display, width, height);
            return bgra_to_nv12(dib.bytes(), width, height);
        }
    }
    bgra_to_nv12(source, width, height)
}

/// Copies `height` rows of `row_bytes` from a source whose rows are `pitch`
/// bytes apart, dropping the padding, into a tightly packed buffer.
pub(crate) fn pack_rows(
    source: &[u8],
    pitch: usize,
    row_bytes: usize,
    height: usize,
    out: &mut Vec<u8>,
) {
    out.clear();
    if pitch == 0 {
        return;
    }
    for row in source.chunks(pitch).take(height) {
        out.extend_from_slice(&row[..row_bytes.min(row.len())]);
    }
}

/// Whether the cursor hotspot is near this display, so composing is worth it.
/// `draw_cursor` still computes the exact placement.
fn cursor_on_display(display: &DisplayInfo) -> bool {
    // SAFETY: the structure is initialized and writable.
    let mut cursor: CURSORINFO = unsafe { std::mem::zeroed() };
    cursor.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
    // SAFETY: `cursor` is writable and the call reads the global cursor state.
    if unsafe { GetCursorInfo(&mut cursor) } == 0
        || cursor.flags & CURSOR_SHOWING == 0
        || cursor.hCursor.is_null()
    {
        return false;
    }
    pointer_near_display(display, cursor.ptScreenPos.x, cursor.ptScreenPos.y)
}

/// A margin of slack keeps a cursor just outside the frame from being skipped
/// while its hotspot crosses the border.
fn pointer_near_display(display: &DisplayInfo, x: i32, y: i32) -> bool {
    x >= display.left - CURSOR_MARGIN
        && x < display.right + CURSOR_MARGIN
        && y >= display.top - CURSOR_MARGIN
        && y < display.bottom + CURSOR_MARGIN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_drop_the_pitch_padding() {
        let source = [1, 2, 3, 4, 5, 6, 9, 9, 7, 8, 9, 10, 11, 12, 9, 9];
        let mut out = Vec::new();
        pack_rows(&source, 8, 6, 2, &mut out);
        assert_eq!(out, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn a_short_row_is_truncated_instead_of_overread() {
        let source = [1, 2, 3, 4, 5, 6, 9, 9, 7, 8];
        let mut out = Vec::new();
        pack_rows(&source, 8, 6, 2, &mut out);
        assert_eq!(out, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        pack_rows(&source, 0, 6, 2, &mut out);
        assert!(out.is_empty());
    }

    fn display() -> DisplayInfo {
        DisplayInfo::with_primary(1, "Display 1", true, 100, 200, 900, 800)
    }

    #[test]
    fn pointers_inside_and_just_outside_the_margin_are_accepted() {
        let display = display();
        assert!(pointer_near_display(&display, 500, 500));
        assert!(pointer_near_display(&display, 100 - CURSOR_MARGIN, 200));
        assert!(pointer_near_display(&display, 900 + CURSOR_MARGIN - 1, 800));
        assert!(!pointer_near_display(
            &display,
            100 - CURSOR_MARGIN - 1,
            500
        ));
        assert!(!pointer_near_display(&display, 500, 800 + CURSOR_MARGIN));
    }
}
