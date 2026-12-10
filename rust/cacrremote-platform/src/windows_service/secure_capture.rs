//! Secure-desktop capture, ported from `session_helper_main.cpp`
//! (`SecureDesktopCaptureResources`, `CaptureSecureDesktopFrame`,
//! `SecureDesktopSharedCaptureThread`, `SecureInputHelperIpcServerLoop`).
//!
//! The secure input helper lives on Winlogon. It answers one-shot `capture:`
//! frames, publishes `capture-start:` frames into a named shared mapping and
//! injects keyboard, mouse and text. Capture binds the thread to the input
//! desktop; DXGI is preferred, WGC is the middle backend and GDI the fallback.

use super::helper::helper_error_json;

/// The GUI refreshes its owner lease while it is alive; the producer stops
/// four seconds after the last refresh.
pub const SECURE_CAPTURE_OWNER_LEASE_MS: u64 = 4000;
/// A lost GPU capture is retried at this interval, matching the host.
pub const SECURE_CAPTURE_GPU_RETRY_MS: u64 = 5000;
/// Keep an already usable GDI path while the preferred GPU warms up.
pub const SECURE_CAPTURE_GPU_WARMUP_MS: u64 = 250;

/// `BuildErrorJson` as pipe bytes.
pub fn secure_capture_error_bytes(error: &str, code: u32) -> Vec<u8> {
    helper_error_json(error, code).into_bytes()
}

/// `StopSecureDesktopSharedCapture`.
pub fn secure_capture_stop_response() -> Vec<u8> {
    b"{\"ok\":true,\"shared_capture\":\"stopped\"}".to_vec()
}

/// `StartSecureDesktopSharedCapture` success JSON; nlohmann sorts the keys.
pub fn secure_capture_start_response(width: i32, height: i32, fps: i32) -> Vec<u8> {
    format!(
        "{{\"fps\":{fps},\"height\":{height},\"ok\":true,\
         \"shared_capture\":\"started\",\"width\":{width}}}"
    )
    .into_bytes()
}

/// `SecureDesktopDxgiCursorState`: secure desktops can composite the cursor
/// without pointer-plane updates, so the pointer starts out considered
/// embedded until DXGI reports a separate one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecureDesktopDxgiCursorState {
    embedded: bool,
}

impl Default for SecureDesktopDxgiCursorState {
    fn default() -> Self {
        Self { embedded: true }
    }
}

impl SecureDesktopDxgiCursorState {
    /// `PointerPosition` is undefined without a mouse update.
    pub fn update(&mut self, last_mouse_update_time: i64, separate_pointer_visible: bool) {
        if last_mouse_update_time != 0 {
            self.embedded = !separate_pointer_visible;
        }
    }

    pub fn is_embedded(&self, system_cursor_visible: bool, cursor_on_output: bool) -> bool {
        self.embedded && system_cursor_visible && cursor_on_output
    }
}

/// Crop a full-monitor NV12 image to an even-aligned region. The WGC plugin
/// delivers whole monitors; the IPC protocol carries regions.
pub fn crop_nv12(
    source: &[u8],
    source_width: usize,
    source_height: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> Option<Vec<u8>> {
    if source_width < 2
        || source_height < 2
        || source_width % 2 != 0
        || source_height % 2 != 0
        || width == 0
        || height == 0
        || (x | y | width | height) & 1 != 0
        || x.checked_add(width)? > source_width
        || y.checked_add(height)? > source_height
        || source.len() < source_width.checked_mul(source_height)?.checked_mul(3)? / 2
    {
        return None;
    }
    let luma_size = width.checked_mul(height)?;
    let mut out = vec![0u8; luma_size + luma_size / 2];
    for row in 0..height {
        let from = (y + row) * source_width + x;
        out[row * width..(row + 1) * width].copy_from_slice(&source[from..from + width]);
    }
    let source_chroma = source_width * source_height;
    for row in 0..height / 2 {
        let from = source_chroma + (y / 2 + row) * source_width + x;
        let to = luma_size + row * width;
        out[to..to + width].copy_from_slice(&source[from..from + width]);
    }
    Some(out)
}

#[cfg(target_os = "windows")]
mod windows_imp {
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use std::slice;
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Instant;

    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_ROTATE180,
        DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, IDXGIOutputDuplication, IDXGIResource,
        DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, GdiFlush, GetDC, MonitorFromPoint, ReleaseDC, HDC, MONITOR_DEFAULTTONULL, SRCCOPY,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
        MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, OpenProcess, SetEvent, Sleep, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};

    use crate::hdr_tone_map::tone_map_rows;
    use crate::windows_capture::{
        rotate_bgra, rotated_size, windows_capture_backend_order, BgraRotation, CaptureFramePacer,
        DisplayInfo, ScreenCaptureMethod, SecureDesktopCursorSnapshot,
    };
    use crate::windows_dxgi_capture::{
        create_device, duplicate_hdr_output, duplicate_output, pack_rows,
    };
    use crate::windows_gdi_capture::{displays, draw_cursor, Dib};
    use crate::windows_hdr_capture::read_hdr_white_scale;
    use crate::windows_input::{detect_device_absence, sample_cursor, system_cursor_of};
    use crate::windows_wgc_capture::{WgcCapturer, WgcFrame};

    use super::super::helper::{
        secure_desktop_frame_mapping, secure_desktop_frame_ready_event, secure_input_helper_pipe,
        SecureDesktopFrameHeader, SecureDesktopSharedFrameHeader,
        SECURE_INPUT_CAPTURE_STOP_COMMAND,
    };
    use super::super::pipe::{self, PipeClient, PipeListener, PipeSecurity};
    use super::super::secure_input::{
        desktop_name_for_interactive_stage, inject_keyboard, inject_mouse, inject_text,
        parse_secure_input_capture, parse_secure_input_capture_start, parse_secure_input_keyboard,
        parse_secure_input_mouse, secure_input_failure_json, secure_keyboard_response_json,
        secure_mouse_response_json, validate_secure_text_input, ScopedInteractiveDesktop,
        SecureCaptureRequest, SECURE_INPUT_COMMAND_BUFFER_BYTES, SECURE_INPUT_PING_RESPONSE,
        SECURE_TEXT_INPUT_PREFIX, SECURE_TEXT_INPUT_RESPONSE,
    };
    use super::super::shared_capture::{
        prepare_shared_frame, SecureDesktopNv12Cache, SecureDesktopSharedFrameWriter,
        SharedCaptureConfiguration, SharedCaptureLifecycle, StartResult,
    };
    use super::super::{SECURE_DESKTOP_FRAME_MAGIC, SECURE_DESKTOP_FRAME_VERSION};
    use super::{
        crop_nv12, secure_capture_error_bytes, secure_capture_start_response,
        secure_capture_stop_response, SecureDesktopDxgiCursorState, SECURE_CAPTURE_GPU_RETRY_MS,
        SECURE_CAPTURE_GPU_WARMUP_MS, SECURE_CAPTURE_OWNER_LEASE_MS,
    };

    const ERROR_GEN_FAILURE: u32 = 31;
    const ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION: u32 = 1459;
    const CURSOR_SUPPRESSED: u32 = 0x0000_0002;
    const CAPTUREBLT: u32 = 0x4000_0000;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    /// The frame-ready event grants authenticated users SYNCHRONIZE only.
    const FRAME_EVENT_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100000;;;AU)";

    fn last_error() -> u32 {
        // SAFETY: GetLastError has no preconditions.
        let error = unsafe { GetLastError() };
        if error == 0 {
            ERROR_GEN_FAILURE
        } else {
            error
        }
    }

    /// A process handle opened from the kernel-reported pipe owner.
    pub(super) struct OwnedProcess(HANDLE);

    // SAFETY: a process handle is process-wide and owned solely by this value.
    unsafe impl Send for OwnedProcess {}
    unsafe impl Sync for OwnedProcess {}

    impl OwnedProcess {
        fn open(pid: u32) -> Option<Self> {
            // SAFETY: the caller only observes the handle with `alive`.
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }

        /// The process object stays valid even after its PID is reused.
        fn alive(&self) -> bool {
            // SAFETY: the handle is live and owned here.
            !self.0.is_null() && unsafe { WaitForSingleObject(self.0, 0) } == WAIT_TIMEOUT
        }
    }

    impl Drop for OwnedProcess {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle was opened by this owner.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// A captured secure-desktop frame: flight pixels, cursor metadata and the
    /// backend that produced the image.
    struct CaptureResources {
        desktop: ScopedInteractiveDesktop,
        screen_dc: HDC,
        dib: Dib,
        gdi_ready: bool,
        dxgi: Option<SecureDxgiCapture>,
        wgc: Option<SecureWgcCapture>,
        next_gpu_attempt: u64,
        dxgi_started: u64,
        wgc_started: u64,
        wgc_attempted: bool,
        using_dxgi: bool,
        using_wgc: bool,
        using_gdi: bool,
        frame_pending: bool,
        overlay_in_dib: bool,
        error: &'static str,
        error_code: u32,
        bgra: Vec<u8>,
        bgra_stride: usize,
        nv12_ready: bool,
        pixels_updated: bool,
        nv12: SecureDesktopNv12Cache,
        cursor: SecureDesktopCursorSnapshot,
        probe: crate::windows_input::NoPointingDeviceProbe,
    }

    impl Drop for CaptureResources {
        fn drop(&mut self) {
            if !self.screen_dc.is_null() {
                // SAFETY: the DC was acquired by this value.
                unsafe { ReleaseDC(null_mut(), self.screen_dc) };
            }
        }
    }

    impl CaptureResources {
        fn new(request: &SecureCaptureRequest) -> Result<Self, (&'static str, u32)> {
            if request.width <= 0 || request.height <= 0 {
                return Err(("invalid_capture_size", 0));
            }
            let fallback = desktop_name_for_interactive_stage(
                &request.interactive_stage,
                &request.interactive_desktop,
            )
            .unwrap_or("Winlogon");
            let mut desktop = ScopedInteractiveDesktop::new();
            if !desktop.bind(fallback) {
                return Err(("switch_interactive_desktop_failed", last_error()));
            }
            if !desktop.is_receiving_input() {
                return Err((
                    "inactive_capture_desktop",
                    ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION,
                ));
            }
            Ok(Self {
                desktop,
                screen_dc: null_mut(),
                dib: Dib::new(),
                gdi_ready: false,
                dxgi: None,
                wgc: None,
                next_gpu_attempt: 0,
                dxgi_started: 0,
                wgc_started: 0,
                wgc_attempted: false,
                using_dxgi: false,
                using_wgc: false,
                using_gdi: false,
                frame_pending: false,
                overlay_in_dib: false,
                error: "",
                error_code: ERROR_GEN_FAILURE,
                bgra: Vec::new(),
                bgra_stride: 0,
                nv12_ready: false,
                pixels_updated: false,
                nv12: SecureDesktopNv12Cache::default(),
                cursor: SecureDesktopCursorSnapshot::default(),
                probe: Default::default(),
            })
        }

        fn fail_bool(&mut self, error: &'static str, code: u32) -> bool {
            self.error = error;
            self.error_code = if code == 0 { ERROR_GEN_FAILURE } else { code };
            false
        }

        fn initialize_gdi(&mut self, request: &SecureCaptureRequest) -> bool {
            if self.gdi_ready {
                return true;
            }
            // SAFETY: a null window asks for the bound desktop's screen DC.
            self.screen_dc = unsafe { GetDC(null_mut()) };
            if self.screen_dc.is_null() {
                self.error = "get_dc_failed";
                self.error_code = last_error();
                return false;
            }
            if !self.dib.ensure(
                request.width as usize,
                request.height as usize,
                self.screen_dc,
            ) {
                self.error = "create_dib_failed";
                self.error_code = last_error();
                return false;
            }
            self.gdi_ready = true;
            true
        }

        fn capture(&mut self, request: &SecureCaptureRequest, wait_for_first_frame: bool) -> bool {
            self.frame_pending = false;
            // SAFETY: GetTickCount64 has no preconditions.
            let now = unsafe { GetTickCount64() };
            let retry_gpu = now >= self.next_gpu_attempt;
            if retry_gpu {
                self.next_gpu_attempt = now + SECURE_CAPTURE_GPU_RETRY_MS;
                self.wgc_attempted = false;
            }
            self.using_dxgi = false;
            self.using_wgc = false;
            self.using_gdi = false;
            self.overlay_in_dib = false;
            self.nv12_ready = false;
            self.pixels_updated = false;

            for backend in windows_capture_backend_order(false) {
                match backend {
                    ScreenCaptureMethod::Dxgi => {
                        if self.dxgi.is_none() && retry_gpu {
                            if let Ok(capture) = SecureDxgiCapture::new(request) {
                                self.dxgi = Some(capture);
                                // SAFETY: GetTickCount64 has no preconditions.
                                self.dxgi_started = unsafe { GetTickCount64() };
                            }
                        }
                        let Some(dxgi) = self.dxgi.as_mut() else {
                            continue;
                        };
                        match dxgi.capture() {
                            DxgiOutcome::Updated | DxgiOutcome::Unchanged => {
                                self.using_dxgi = true;
                                self.wgc = None;
                                self.wgc_attempted = false;
                                if !self.copy_dxgi(request) {
                                    return false;
                                }
                                break;
                            }
                            DxgiOutcome::Warming => {
                                // Keep an already usable fallback while the
                                // preferred GPU warms up.
                                // SAFETY: GetTickCount64 has no preconditions.
                                let warming = unsafe { GetTickCount64() } - self.wgc_started;
                                if warming < SECURE_CAPTURE_GPU_WARMUP_MS
                                    && wait_for_first_frame
                                    && self.wgc.is_none()
                                    && !self.gdi_ready
                                {
                                    self.frame_pending = true;
                                    return false;
                                }
                            }
                            DxgiOutcome::Lost => {
                                self.dxgi = None;
                                self.next_gpu_attempt = now + SECURE_CAPTURE_GPU_RETRY_MS;
                            }
                        }
                    }
                    ScreenCaptureMethod::Wgc => {
                        if self.wgc.is_none() && !self.wgc_attempted {
                            self.wgc_attempted = true;
                            if let Ok(capture) = SecureWgcCapture::new(request) {
                                self.wgc = Some(capture);
                                // SAFETY: GetTickCount64 has no preconditions.
                                self.wgc_started = unsafe { GetTickCount64() };
                            }
                        }
                        let Some(wgc) = self.wgc.as_mut() else {
                            continue;
                        };
                        match wgc.capture() {
                            WgcOutcome::Updated | WgcOutcome::Unchanged => {
                                self.using_wgc = true;
                                break;
                            }
                            WgcOutcome::Warming => {
                                // SAFETY: GetTickCount64 has no preconditions.
                                let warming = unsafe { GetTickCount64() } - self.wgc_started;
                                if warming < SECURE_CAPTURE_GPU_WARMUP_MS
                                    && wait_for_first_frame
                                    && !self.gdi_ready
                                {
                                    self.frame_pending = true;
                                    return false;
                                }
                            }
                            WgcOutcome::Lost => {
                                self.wgc = None;
                                self.next_gpu_attempt = now + SECURE_CAPTURE_GPU_RETRY_MS;
                            }
                        }
                    }
                    _ => {
                        if !self.initialize_gdi(request) {
                            return false;
                        }
                        // SAFETY: both DCs are live and the region is in bounds.
                        let copied = unsafe {
                            BitBlt(
                                self.dib.dc(),
                                0,
                                0,
                                request.width,
                                request.height,
                                self.screen_dc,
                                request.left,
                                request.top,
                                SRCCOPY | CAPTUREBLT,
                            )
                        };
                        if copied == 0 {
                            self.error = "bitblt_failed";
                            self.error_code = last_error();
                            return false;
                        }
                        self.using_gdi = true;
                        break;
                    }
                }
            }

            if !self.sample_cursor(request) {
                return false;
            }
            // Complete GDI writes before the conversion reads the DIB's memory.
            if self.using_gdi || self.overlay_in_dib {
                // SAFETY: GdiFlush has no preconditions.
                unsafe { GdiFlush() };
            }
            if self.using_wgc {
                if let Some(wgc) = self.wgc.as_ref() {
                    self.pixels_updated = wgc.updated();
                    self.nv12_ready = wgc.has_frame();
                }
                return self.nv12_ready;
            }
            // GDI wrote straight into the DIB; a composited GPU frame is copied
            // there before the cursor is drawn.
            let (source, stride) = if self.using_gdi || self.overlay_in_dib {
                (self.dib.bytes(), request.width as usize * 4)
            } else {
                (&self.bgra[..], self.bgra_stride)
            };
            let pixels_changed = !self.using_dxgi
                || self.dxgi.as_ref().is_some_and(SecureDxgiCapture::updated)
                || request.show_cursor;
            if !self.nv12.convert(
                source,
                stride,
                request.width as usize,
                request.height as usize,
                pixels_changed,
            ) {
                return self.fail_bool("argb_to_nv12_failed", 0);
            }
            self.pixels_updated = self.nv12.updated();
            self.nv12_ready = true;
            true
        }

        /// DXGI keeps uncomposited pixels in its own buffer; copy the requested
        /// region so the cursor can be composited without touching that cache.
        fn copy_dxgi(&mut self, request: &SecureCaptureRequest) -> bool {
            let Some(dxgi) = self.dxgi.as_ref() else {
                return self.fail_bool("dxgi_unavailable", 0);
            };
            let (region, stride) = dxgi.region();
            let row_bytes = request.width as usize * 4;
            let Some(span) = stride
                .checked_mul(request.height as usize - 1)
                .and_then(|span| span.checked_add(row_bytes))
            else {
                return self.fail_bool("dxgi_region_invalid", 0);
            };
            if region.len() < span {
                return self.fail_bool("dxgi_region_invalid", 0);
            }
            self.bgra.clear();
            self.bgra.reserve(row_bytes * request.height as usize);
            for row in 0..request.height as usize {
                let from = row * stride;
                self.bgra.extend_from_slice(&region[from..from + row_bytes]);
            }
            self.bgra_stride = row_bytes;
            true
        }

        /// `WindowsCursorState::Sample` plus `DrawCursorInCapture`.
        fn sample_cursor(&mut self, request: &SecureCaptureRequest) -> bool {
            self.cursor = SecureDesktopCursorSnapshot::default();
            // SAFETY: the structure is initialized and writable.
            let mut cursor: CURSORINFO = unsafe { zeroed() };
            cursor.cbSize = size_of::<CURSORINFO>() as u32;
            // SAFETY: `cursor` is writable and live for the sampling below.
            if unsafe { GetCursorInfo(&mut cursor) } == 0 {
                return true;
            }
            let showing = cursor.flags & CURSOR_SHOWING != 0;
            let embedded = (self.using_dxgi
                && self
                    .dxgi
                    .as_ref()
                    .is_some_and(|capture| capture.cursor_embedded(&cursor)))
                || (self.using_wgc && request.show_cursor);
            let no_pointing_device = if !showing && !embedded {
                // SAFETY: GetSystemMetrics/GetRawInputDeviceList have no
                // preconditions; the probe rate-limits them.
                self.probe.confirmed(Instant::now(), detect_device_absence)
            } else {
                false
            };
            let sample = sample_cursor(
                showing,
                cursor.flags & CURSOR_SUPPRESSED != 0,
                embedded,
                system_cursor_of(cursor.hCursor),
                no_pointing_device,
            );
            self.cursor = SecureDesktopCursorSnapshot {
                valid: 1,
                visible: u32::from(sample.visible),
                shape: sample.shape.wire() as u32,
                x: cursor.ptScreenPos.x,
                y: cursor.ptScreenPos.y,
                render_mode: sample.render_mode as u32,
                hidden_reason: sample.hidden_reason as u32,
            };
            // Never draw into DXGI's cached desktop: start from clean pixels.
            if request.show_cursor && !embedded && (self.using_dxgi || self.using_wgc) && showing {
                if !self.initialize_gdi(request) {
                    return false;
                }
                self.dib.copy_rows(&self.bgra, self.bgra_stride);
                self.overlay_in_dib = true;
            }
            if request.show_cursor && !embedded && self.gdi_ready {
                let display = DisplayInfo::new(
                    "",
                    request.left,
                    request.top,
                    request.left + request.width,
                    request.top + request.height,
                );
                if draw_cursor(
                    self.dib.dc(),
                    &display,
                    request.width as usize,
                    request.height as usize,
                ) {
                    self.cursor.visible = 0;
                    // `CursorRenderMode::Embedded`.
                    self.cursor.render_mode = 2;
                }
            }
            true
        }

        fn captured_nv12(&self) -> Option<&[u8]> {
            if self.using_wgc {
                self.wgc.as_ref().map(SecureWgcCapture::pixels)
            } else if self.nv12_ready {
                Some(self.nv12.pixels())
            } else {
                None
            }
        }
    }

    enum DxgiOutcome {
        Updated,
        Unchanged,
        Warming,
        Lost,
    }

    enum WgcOutcome {
        Updated,
        Unchanged,
        Warming,
        Lost,
    }

    /// `SecureDesktopDxgiCapture`: one duplication of the output containing the
    /// requested region. Pointer-only updates and timeouts retain the last
    /// image, so a static lock screen keeps its cadence.
    struct SecureDxgiCapture {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging: Option<ID3D11Texture2D>,
        staging_size: (u32, u32),
        output_width: u32,
        output_height: u32,
        offset_x: i32,
        offset_y: i32,
        rotation: BgraRotation,
        hdr: f32,
        packed: Vec<u8>,
        pixels: Vec<u8>,
        stride: usize,
        updated: bool,
        cursor_state: SecureDesktopDxgiCursorState,
        output_monitor: usize,
    }

    impl SecureDxgiCapture {
        fn new(request: &SecureCaptureRequest) -> Result<Self, ()> {
            if request.width <= 0 || request.height <= 0 {
                return Err(());
            }
            // SAFETY: factory creation has no preconditions.
            let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(|_| ())?;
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
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let bounds = desc.DesktopCoordinates;
                    let right = i64::from(request.left) + i64::from(request.width);
                    let bottom = i64::from(request.top) + i64::from(request.height);
                    if request.left < bounds.left
                        || request.top < bounds.top
                        || right > i64::from(bounds.right)
                        || bottom > i64::from(bounds.bottom)
                    {
                        continue;
                    }
                    let monitor = desc.Monitor.0 as usize;
                    let (device, context) = create_device(&adapter).map_err(|_| ())?;
                    let hdr = read_hdr_white_scale(monitor);
                    let duplication = if hdr > 0.0 {
                        duplicate_hdr_output(&device, monitor)
                    } else {
                        duplicate_output(&device, monitor)
                    }
                    .map_err(|_| ())?;
                    // SAFETY: the duplication is live and the descriptor is
                    // writable.
                    let dup_desc = unsafe { duplication.GetDesc() };
                    let rotation = match dup_desc.Rotation {
                        DXGI_MODE_ROTATION_ROTATE90 => BgraRotation::Clockwise90,
                        DXGI_MODE_ROTATION_ROTATE180 => BgraRotation::Clockwise180,
                        DXGI_MODE_ROTATION_ROTATE270 => BgraRotation::Clockwise270,
                        _ => BgraRotation::None,
                    };
                    return Ok(Self {
                        device,
                        context,
                        duplication,
                        staging: None,
                        staging_size: (0, 0),
                        output_width: (bounds.right - bounds.left) as u32,
                        output_height: (bounds.bottom - bounds.top) as u32,
                        offset_x: request.left - bounds.left,
                        offset_y: request.top - bounds.top,
                        rotation,
                        hdr,
                        packed: Vec::new(),
                        pixels: Vec::new(),
                        stride: 0,
                        updated: false,
                        cursor_state: SecureDesktopDxgiCursorState::default(),
                        output_monitor: monitor,
                    });
                }
            }
            // Includes headless desktops and regions spanning more than one
            // output.
            Err(())
        }

        fn capture(&mut self) -> DxgiOutcome {
            self.updated = false;
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            // SAFETY: the frame info and resource slots are writable and the
            // duplication is live.
            match unsafe {
                self.duplication
                    .AcquireNextFrame(0, &mut info, &mut resource)
            } {
                Ok(()) => {}
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return if self.pixels.is_empty() {
                        DxgiOutcome::Warming
                    } else {
                        DxgiOutcome::Unchanged
                    };
                }
                Err(_) => return DxgiOutcome::Lost,
            }
            let outcome = self.consume(&info, resource);
            // SAFETY: the frame acquired just above is released exactly once.
            let _ = unsafe { self.duplication.ReleaseFrame() };
            outcome
        }

        fn consume(
            &mut self,
            info: &DXGI_OUTDUPL_FRAME_INFO,
            resource: Option<IDXGIResource>,
        ) -> DxgiOutcome {
            self.cursor_state.update(
                info.LastMouseUpdateTime,
                info.PointerPosition.Visible.as_bool(),
            );
            // Pointer-only updates leave the desktop image unchanged.
            if info.LastPresentTime == 0 && !self.pixels.is_empty() {
                return DxgiOutcome::Unchanged;
            }
            let Some(resource) = resource else {
                return DxgiOutcome::Lost;
            };
            let Ok(texture) = resource.cast::<ID3D11Texture2D>() else {
                return DxgiOutcome::Lost;
            };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: `texture` is live and `desc` is writable.
            unsafe { texture.GetDesc(&mut desc) };
            let expected = if self.hdr > 0.0 {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            };
            if desc.Format != expected {
                return DxgiOutcome::Lost;
            }
            if !self.ensure_staging(&desc) {
                return DxgiOutcome::Lost;
            }
            let Some(staging) = self.staging.as_ref() else {
                return DxgiOutcome::Lost;
            };
            // SAFETY: both textures are live 2D textures of the same size.
            unsafe { self.context.CopyResource(staging, &texture) };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: the staging texture has CPU read access.
            if unsafe {
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            }
            .is_err()
                || mapped.pData.is_null()
            {
                return DxgiOutcome::Lost;
            }
            let pitch = mapped.RowPitch as usize;
            let width = desc.Width as usize;
            let height = desc.Height as usize;
            // SAFETY: Map filled `pData` with row-pitch * height bytes.
            let bytes = unsafe { slice::from_raw_parts(mapped.pData as *const u8, pitch * height) };
            let packed = if self.hdr > 0.0 {
                tone_map_rows(
                    bytes,
                    pitch,
                    width,
                    height,
                    1.0 / self.hdr,
                    &mut self.packed,
                )
            } else {
                self.packed.clear();
                pack_rows(bytes, pitch, width * 4, height, &mut self.packed);
                true
            };
            // SAFETY: the texture was mapped just above and is unmapped once.
            unsafe { self.context.Unmap(staging, 0) };
            if !packed {
                return DxgiOutcome::Lost;
            }
            let swap_axes = matches!(
                self.rotation,
                BgraRotation::Clockwise90 | BgraRotation::Clockwise270
            );
            let logical_width = if swap_axes { height } else { width };
            let logical_height = if swap_axes { width } else { height };
            if logical_width as u32 != self.output_width
                || logical_height as u32 != self.output_height
            {
                return DxgiOutcome::Lost;
            }
            if self.rotation == BgraRotation::None {
                std::mem::swap(&mut self.packed, &mut self.pixels);
            } else {
                let (rotated_width, rotated_height) = rotated_size(width, height, self.rotation);
                self.pixels.resize(rotated_width * rotated_height * 4, 0);
                if !rotate_bgra(&self.packed, width, height, self.rotation, &mut self.pixels) {
                    return DxgiOutcome::Lost;
                }
            }
            self.stride = logical_width * 4;
            self.updated = true;
            DxgiOutcome::Updated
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
            // SAFETY: no initial data is supplied.
            if unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }.is_err() {
                return false;
            }
            let Some(staging) = staging else {
                return false;
            };
            self.staging = Some(staging);
            self.staging_size = (texture.Width, texture.Height);
            true
        }

        /// The requested region inside the rotated logical frame, plus stride.
        fn region(&self) -> (&[u8], usize) {
            let start = self.offset_y as usize * self.stride + self.offset_x as usize * 4;
            (self.pixels.get(start..).unwrap_or_default(), self.stride)
        }

        fn updated(&self) -> bool {
            self.updated
        }

        fn cursor_embedded(&self, cursor: &CURSORINFO) -> bool {
            let showing = cursor.flags & CURSOR_SHOWING != 0;
            // SAFETY: point conversion has no preconditions.
            let monitor = unsafe { MonitorFromPoint(cursor.ptScreenPos, MONITOR_DEFAULTTONULL) };
            self.cursor_state
                .is_embedded(showing, monitor as usize == self.output_monitor)
        }
    }

    /// `SecureDesktopWgcCapture`: the whole monitor is captured and the region
    /// is cropped; the plugin remains responsible for cursor inclusion.
    struct SecureWgcCapture {
        _capturer: WgcCapturer,
        pending: Arc<Mutex<Option<WgcFrame>>>,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        pixels: Vec<u8>,
        has_frame: bool,
        updated: bool,
    }

    impl SecureWgcCapture {
        fn new(request: &SecureCaptureRequest) -> Result<Self, ()> {
            let all = displays().map_err(|_| ())?;
            let display = all
                .into_iter()
                .find(|display| {
                    request.left >= display.left
                        && request.top >= display.top
                        && i64::from(request.left) + i64::from(request.width)
                            <= i64::from(display.right)
                        && i64::from(request.top) + i64::from(request.height)
                            <= i64::from(display.bottom)
                })
                .ok_or(())?;
            let x = (request.left - display.left) as usize;
            let y = (request.top - display.top) as usize;
            let width = request.width as usize;
            let height = request.height as usize;
            // An odd chroma offset or region cannot be cropped safely.
            if (x | y | width | height) & 1 != 0 {
                return Err(());
            }
            let pending: Arc<Mutex<Option<WgcFrame>>> = Arc::new(Mutex::new(None));
            let slot = Arc::clone(&pending);
            let fps = request.fps.max(1) as u32;
            let capturer = WgcCapturer::start(display, fps, request.show_cursor, move |frame| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(frame);
                }
            })
            .map_err(|_| ())?;
            Ok(Self {
                _capturer: capturer,
                pending,
                x,
                y,
                width,
                height,
                pixels: Vec::new(),
                has_frame: false,
                updated: false,
            })
        }

        fn lock(&self) -> MutexGuard<'_, Option<WgcFrame>> {
            // INFALLIBLE: the callback only stores a frame.
            self.pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        fn capture(&mut self) -> WgcOutcome {
            self.updated = false;
            let Some(frame) = self.lock().take() else {
                return if self.has_frame {
                    WgcOutcome::Unchanged
                } else {
                    WgcOutcome::Warming
                };
            };
            let Some(cropped) = crop_nv12(
                &frame.nv12,
                frame.width,
                frame.height,
                self.x,
                self.y,
                self.width,
                self.height,
            ) else {
                return WgcOutcome::Lost;
            };
            self.pixels = cropped;
            self.has_frame = true;
            self.updated = true;
            WgcOutcome::Updated
        }

        fn updated(&self) -> bool {
            self.updated
        }

        fn has_frame(&self) -> bool {
            self.has_frame
        }

        fn pixels(&self) -> &[u8] {
            &self.pixels
        }
    }

    pub fn capture_secure_desktop_frame(request: &SecureCaptureRequest) -> Vec<u8> {
        let mut capture = match CaptureResources::new(request) {
            Ok(capture) => capture,
            Err((error, code)) => return secure_capture_error_bytes(error, code),
        };
        if !capture.capture(request, false) {
            // The one-shot conversion failure has no Win32 code, as in
            // `CaptureSecureDesktopFrame`.
            let code = if capture.error == "argb_to_nv12_failed" {
                0
            } else {
                capture.error_code
            };
            return secure_capture_error_bytes(capture.error, code);
        }
        let Some(nv12) = capture.captured_nv12() else {
            return secure_capture_error_bytes("argb_to_nv12_failed", 0);
        };
        let expected = (request.width as usize)
            .saturating_mul(request.height as usize)
            .saturating_mul(3)
            / 2;
        if nv12.len() < expected {
            return secure_capture_error_bytes("argb_to_nv12_failed", 0);
        }
        let header = SecureDesktopFrameHeader {
            magic: SECURE_DESKTOP_FRAME_MAGIC,
            version: SECURE_DESKTOP_FRAME_VERSION,
            left: request.left,
            top: request.top,
            width: request.width as u32,
            height: request.height as u32,
            payload_size: expected as u32,
            cursor: capture.cursor,
        };
        let mut response = vec![0u8; size_of::<SecureDesktopFrameHeader>() + expected];
        // SAFETY: the header is `repr(C)`, `Copy` and fully initialized.
        let header_bytes = unsafe {
            slice::from_raw_parts(
                (&header as *const SecureDesktopFrameHeader).cast::<u8>(),
                size_of::<SecureDesktopFrameHeader>(),
            )
        };
        response[..header_bytes.len()].copy_from_slice(header_bytes);
        response[header_bytes.len()..].copy_from_slice(&nv12[..expected]);
        response
    }

    struct PreparedCapture {
        view: usize,
        view_len: usize,
        event: HANDLE,
        mapping: HANDLE,
        request: SecureCaptureRequest,
        owner: Option<OwnedProcess>,
        owner_pid: u32,
    }

    // SAFETY: the mapping address and kernel handles are owned by this value;
    // cleanup runs only after the producer thread joins.
    unsafe impl Send for PreparedCapture {}
    unsafe impl Sync for PreparedCapture {}

    struct SharedCaptureState {
        session_id: u32,
        lifecycle: SharedCaptureLifecycle,
        prepared: Mutex<Option<PreparedCapture>>,
        frame_rate: AtomicI32,
        last_owner_refresh: AtomicU64,
        writer: Mutex<SecureDesktopSharedFrameWriter>,
    }

    impl SharedCaptureState {
        fn new(session_id: u32) -> Self {
            Self {
                session_id,
                lifecycle: SharedCaptureLifecycle::default(),
                prepared: Mutex::new(None),
                frame_rate: AtomicI32::new(30),
                last_owner_refresh: AtomicU64::new(0),
                writer: Mutex::new(SecureDesktopSharedFrameWriter::default()),
            }
        }

        fn prepared(&self) -> MutexGuard<'_, Option<PreparedCapture>> {
            // INFALLIBLE: no code panics while holding this lock.
            self.prepared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        fn owner_alive(&self) -> bool {
            self.prepared()
                .as_ref()
                .and_then(|prepared| prepared.owner.as_ref())
                .map_or(true, OwnedProcess::alive)
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn attributes(security: &Option<PipeSecurity>) -> *const SECURITY_ATTRIBUTES {
        security
            .as_ref()
            .map(|security| &security.attributes as *const SECURITY_ATTRIBUTES)
            .unwrap_or(std::ptr::null())
    }

    fn prepare_shared_capture(
        state: &SharedCaptureState,
        request: &SecureCaptureRequest,
        owner: Option<OwnedProcess>,
        owner_pid: u32,
    ) -> Result<(), Vec<u8>> {
        let (header, mapping_size) =
            prepare_shared_frame(request.left, request.top, request.width, request.height)
                .map_err(|error| secure_capture_error_bytes(error, 0))?;
        let mapping_security = PipeSecurity::new();
        let event_security = PipeSecurity::with_sddl(FRAME_EVENT_SDDL).ok_or_else(|| {
            secure_capture_error_bytes("create_frame_event_security_failed", last_error())
        })?;
        let mapping_name = wide(&secure_desktop_frame_mapping(state.session_id));
        // SAFETY: the name is NUL-terminated; the returned handle is owned below.
        let mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                attributes(&mapping_security),
                PAGE_READWRITE,
                0,
                mapping_size as u32,
                mapping_name.as_ptr(),
            )
        };
        if mapping.is_null() {
            return Err(secure_capture_error_bytes(
                "create_frame_mapping_failed",
                last_error(),
            ));
        }
        // SAFETY: the mapping is live; the view is owned below.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, mapping_size) };
        if view.Value.is_null() {
            let error = last_error();
            // SAFETY: the mapping was created by this call.
            unsafe { CloseHandle(mapping) };
            return Err(secure_capture_error_bytes("map_frame_view_failed", error));
        }
        let event_name = wide(&secure_desktop_frame_ready_event(state.session_id));
        let event_attributes = Some(event_security);
        // SAFETY: auto-reset event with the restricted descriptor.
        let event =
            unsafe { CreateEventW(attributes(&event_attributes), 0, 0, event_name.as_ptr()) };
        if event.is_null() {
            let error = last_error();
            // SAFETY: both were created by this call.
            unsafe {
                UnmapViewOfFile(view);
                CloseHandle(mapping);
            }
            return Err(secure_capture_error_bytes(
                "create_frame_event_failed",
                error,
            ));
        }
        let view_ptr = view.Value as *mut u8;
        // SAFETY: the view is mapped for `mapping_size` writable bytes.
        unsafe { std::ptr::write_bytes(view_ptr, 0, mapping_size) };
        // SAFETY: the header is `repr(C)`, `Copy` and fully initialized.
        let header_bytes = unsafe {
            slice::from_raw_parts(
                (&header as *const SecureDesktopSharedFrameHeader).cast::<u8>(),
                size_of::<SecureDesktopSharedFrameHeader>(),
            )
        };
        // SAFETY: the view starts with the mapped header.
        unsafe {
            std::ptr::copy_nonoverlapping(header_bytes.as_ptr(), view_ptr, header_bytes.len())
        };
        *state
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            SecureDesktopSharedFrameWriter::default();
        *state.prepared() = Some(PreparedCapture {
            view: view_ptr as usize,
            view_len: mapping_size,
            event,
            mapping,
            request: request.clone(),
            owner,
            owner_pid,
        });
        state.frame_rate.store(request.fps, Ordering::Relaxed);
        // SAFETY: GetTickCount64 has no preconditions.
        state
            .last_owner_refresh
            .store(unsafe { GetTickCount64() }, Ordering::Relaxed);
        Ok(())
    }

    fn close_shared_capture(state: &SharedCaptureState) {
        if let Some(prepared) = state.prepared().take() {
            // SAFETY: every handle and view is owned by this request.
            unsafe {
                if prepared.view != 0 {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: prepared.view as *mut _,
                    });
                }
                if !prepared.event.is_null() {
                    CloseHandle(prepared.event);
                }
                if !prepared.mapping.is_null() {
                    CloseHandle(prepared.mapping);
                }
            }
        }
        state.last_owner_refresh.store(0, Ordering::Relaxed);
    }

    fn reuse_shared_capture(
        state: &SharedCaptureState,
        request: &SecureCaptureRequest,
        owner_pid: u32,
    ) -> bool {
        let mut prepared = state.prepared();
        let Some(prepared) = prepared.as_mut() else {
            return false;
        };
        let current = SharedCaptureConfiguration {
            left: prepared.request.left,
            top: prepared.request.top,
            width: prepared.request.width,
            height: prepared.request.height,
            show_cursor: prepared.request.show_cursor,
            fps: prepared.request.fps,
        };
        let requested = SharedCaptureConfiguration {
            left: request.left,
            top: request.top,
            width: request.width,
            height: request.height,
            show_cursor: request.show_cursor,
            fps: request.fps,
        };
        // A timed-out caller may retry a start that already succeeded.
        let reuse = current.same_surface(&requested)
            && prepared.owner_pid == owner_pid
            && prepared.owner.as_ref().is_some_and(OwnedProcess::alive);
        if reuse {
            state.frame_rate.store(request.fps, Ordering::Relaxed);
            // SAFETY: GetTickCount64 has no preconditions.
            state
                .last_owner_refresh
                .store(unsafe { GetTickCount64() }, Ordering::Relaxed);
        }
        reuse
    }

    fn start_shared_capture(
        state: &Arc<SharedCaptureState>,
        request: &SecureCaptureRequest,
        owner: Option<OwnedProcess>,
        owner_pid: u32,
    ) -> Vec<u8> {
        let mut error = Vec::new();
        let result = state.lifecycle.start(
            || {
                error = match prepare_shared_capture(state, request, owner, owner_pid) {
                    Ok(()) => Vec::new(),
                    Err(error) => error,
                };
                error.is_empty()
            },
            {
                let state = Arc::clone(state);
                move || producer_loop(state)
            },
            {
                let state = Arc::clone(state);
                move || close_shared_capture(&state)
            },
            Some({
                let state = Arc::clone(state);
                move || reuse_shared_capture(&state, request, owner_pid)
            }),
        );
        match result {
            StartResult::Started => {
                secure_capture_start_response(request.width, request.height, request.fps)
            }
            StartResult::ShuttingDown => secure_capture_error_bytes("capture_shutting_down", 0),
            StartResult::Failed => {
                if error.is_empty() {
                    secure_capture_error_bytes("capture_start_failed", 0)
                } else {
                    error
                }
            }
        }
    }

    fn producer_loop(state: Arc<SharedCaptureState>) {
        let snapshot = {
            let prepared = state.prepared();
            prepared.as_ref().map(|prepared| {
                (
                    prepared.view,
                    prepared.view_len,
                    prepared.event,
                    prepared.request.clone(),
                )
            })
        };
        let Some((view_addr, view_len, event, request)) = snapshot else {
            return;
        };
        let view = view_addr as *mut u8;
        let lifecycle = &state.lifecycle;
        let mut capture: Option<CaptureResources> = None;
        let mut pacer = CaptureFramePacer::default();
        while !lifecycle.stop_requested() {
            if !state.owner_alive() {
                break;
            }
            // SAFETY: GetTickCount64 has no preconditions.
            let now = unsafe { GetTickCount64() };
            if now.saturating_sub(state.last_owner_refresh.load(Ordering::Relaxed))
                >= SECURE_CAPTURE_OWNER_LEASE_MS
            {
                break;
            }
            let frame_started = Instant::now();
            // A lock/credential/UAC transition can change the desktop before
            // the service's next status poll; release DCs before rebinding.
            if capture
                .as_ref()
                .is_some_and(|capture| !capture.desktop.is_input_desktop())
            {
                capture = None;
            }
            if capture.is_none() {
                match CaptureResources::new(&request) {
                    Ok(resources) => capture = Some(resources),
                    Err(_) => {
                        // SAFETY: Sleep only waits on this thread.
                        unsafe { Sleep(100) };
                        continue;
                    }
                }
            }
            let Some(current) = capture.as_mut() else {
                // SAFETY: Sleep only waits on this thread.
                unsafe { Sleep(100) };
                continue;
            };
            if current.capture(&request, true) {
                if lifecycle.stop_requested() {
                    break;
                }
                let Some(nv12) = current.captured_nv12() else {
                    capture = None;
                    continue;
                };
                let header = SecureDesktopSharedFrameHeader {
                    magic: SECURE_DESKTOP_FRAME_MAGIC,
                    version: SECURE_DESKTOP_FRAME_VERSION,
                    writing: 0,
                    sequence: 0,
                    left: request.left,
                    top: request.top,
                    width: request.width as u32,
                    height: request.height as u32,
                    payload_size: nv12.len() as u32,
                    buffer_size: view_len
                        .saturating_sub(size_of::<SecureDesktopSharedFrameHeader>())
                        as u32,
                    cursor: current.cursor,
                };
                // SAFETY: the view is mapped for `view_len` bytes and stays
                // alive until cleanup runs after this thread joins.
                let target = unsafe { slice::from_raw_parts_mut(view, view_len) };
                let mut writer = state
                    .writer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if current.pixels_updated {
                    writer.publish(target, &header, nv12);
                } else {
                    writer.publish_meta(target, &header);
                }
                drop(writer);
                // SAFETY: the event is live and owned by the prepared state.
                unsafe { SetEvent(event) };
            } else if !current.frame_pending {
                capture = None;
            }
            if capture.is_some() {
                pacer.wait_for(frame_started, state.frame_rate.load(Ordering::Relaxed));
            } else {
                // SAFETY: Sleep only waits on this thread.
                unsafe { Sleep(100) };
            }
        }
    }

    fn handle_secure_input_helper_command(
        command: &[u8],
        state: &Arc<SharedCaptureState>,
        owner: Option<OwnedProcess>,
        owner_pid: u32,
    ) -> Vec<u8> {
        // Text carries a JSON payload; only it needs UTF-8. Prefixing on the
        // bytes keeps an unparsable text command reporting `invalid_text_input`.
        if command.starts_with(SECURE_TEXT_INPUT_PREFIX.as_bytes()) {
            if command.len() > SECURE_INPUT_COMMAND_BUFFER_BYTES {
                return secure_capture_error_bytes("invalid_text_input", 0);
            }
            let Ok(body) = std::str::from_utf8(&command[SECURE_TEXT_INPUT_PREFIX.len()..]) else {
                return secure_capture_error_bytes("invalid_text_input", 0);
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
                return secure_capture_error_bytes("invalid_text_input", 0);
            };
            let (Some(text), Some(stage), Some(desktop)) = (
                value.get("text").and_then(|value| value.as_str()),
                value.get("stage").and_then(|value| value.as_str()),
                value.get("desktop").and_then(|value| value.as_str()),
            ) else {
                return secure_capture_error_bytes("invalid_text_input", 0);
            };
            let Some(request) = validate_secure_text_input(text, stage, desktop) else {
                return secure_capture_error_bytes("invalid_text_input", 0);
            };
            let result = inject_text(&request);
            if !result.ok {
                return secure_input_failure_json(&result).into_bytes();
            }
            return SECURE_TEXT_INPUT_RESPONSE.as_bytes().to_vec();
        }
        let Ok(command) = std::str::from_utf8(command) else {
            return secure_capture_error_bytes("unknown_command", 0);
        };
        if command == "ping" {
            return SECURE_INPUT_PING_RESPONSE.as_bytes().to_vec();
        }
        if command == SECURE_INPUT_CAPTURE_STOP_COMMAND {
            state.lifecycle.stop();
            return secure_capture_stop_response();
        }
        if let Some(request) = parse_secure_input_capture_start(command) {
            if !owner.as_ref().is_some_and(OwnedProcess::alive) {
                return secure_capture_error_bytes("capture_owner_unavailable", 0);
            }
            return start_shared_capture(state, &request, owner, owner_pid);
        }
        if let Some(keyboard) = parse_secure_input_keyboard(command) {
            let result = inject_keyboard(&keyboard);
            if !result.ok {
                return secure_input_failure_json(&result).into_bytes();
            }
            return secure_keyboard_response_json(&keyboard, &result.desktop.current_desktop)
                .into_bytes();
        }
        if let Some(mouse) = parse_secure_input_mouse(command) {
            let result = inject_mouse(&mouse);
            if !result.ok {
                return secure_input_failure_json(&result).into_bytes();
            }
            return secure_mouse_response_json(&mouse, &result.desktop.current_desktop)
                .into_bytes();
        }
        if let Some(request) = parse_secure_input_capture(command) {
            return capture_secure_desktop_frame(&request);
        }
        secure_capture_error_bytes("unknown_command", 0)
    }

    fn handle_pipe_client(client: PipeClient, state: Arc<SharedCaptureState>) {
        let mut buffer = vec![0u8; SECURE_INPUT_COMMAND_BUFFER_BYTES - 1];
        // SAFETY: GetTickCount64 has no preconditions.
        let deadline = unsafe { GetTickCount64() } + 1000;
        let read = pipe::transfer(
            client.pipe,
            client.event,
            false,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            deadline,
        );
        if let Ok(done) = read {
            if done.complete && done.transferred > 0 {
                // Bind the producer/cursor watchdog to the Windows-identified
                // caller, never a PID supplied in a capture command.
                let mut owner_pid = 0u32;
                // SAFETY: the pipe is connected; identity comes from the kernel.
                let identified =
                    unsafe { GetNamedPipeClientProcessId(client.pipe, &mut owner_pid) } != 0;
                let owner = if identified {
                    OwnedProcess::open(owner_pid)
                } else {
                    None
                };
                let response = handle_secure_input_helper_command(
                    &buffer[..done.transferred as usize],
                    &state,
                    owner,
                    owner_pid,
                );
                // SAFETY: GetTickCount64 has no preconditions.
                let write_deadline = unsafe { GetTickCount64() } + 1000;
                if pipe::transfer(
                    client.pipe,
                    client.event,
                    true,
                    response.as_ptr() as *mut u8,
                    response.len() as u32,
                    write_deadline,
                )
                .is_ok()
                {
                    // SAFETY: the pipe is connected.
                    unsafe {
                        windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(client.pipe)
                    };
                }
            }
        }
        // `PipeClient` disconnects and closes both handles on drop.
    }

    /// `SecureInputHelperIpcServerLoop`: one instance per client, each served by
    /// a detached thread; stopping the server stops the shared producer.
    pub fn secure_input_helper_ipc_server_loop(stop_event: HANDLE, session_id: u32) {
        let state = Arc::new(SharedCaptureState::new(session_id));
        let Some(listener) = PipeListener::new(
            &secure_input_helper_pipe(session_id),
            stop_event,
            PIPE_UNLIMITED_INSTANCES,
            SECURE_INPUT_COMMAND_BUFFER_BYTES as u32,
            4096,
        ) else {
            state.lifecycle.shutdown();
            return;
        };
        while let Some(client) = listener.accept() {
            let state = Arc::clone(&state);
            let _ = std::thread::Builder::new()
                .name("secure-input-client".to_string())
                .spawn(move || handle_pipe_client(client, state));
        }
        state.lifecycle.shutdown();
    }
}

#[cfg(target_os = "windows")]
pub use windows_imp::{capture_secure_desktop_frame, secure_input_helper_ipc_server_loop};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dxgi_cursor_stays_embedded_until_a_separate_pointer_is_reported() {
        let mut state = SecureDesktopDxgiCursorState::default();
        assert!(state.is_embedded(true, true));
        assert!(!state.is_embedded(false, true));
        assert!(!state.is_embedded(true, false));
        state.update(0, true);
        assert!(state.is_embedded(true, true));
        state.update(10, true);
        assert!(!state.is_embedded(true, true));
        state.update(11, false);
        assert!(state.is_embedded(true, true));
    }

    #[test]
    fn nv12_regions_crop_both_planes() {
        // 4x2 luma followed by 4x1 interleaved chroma.
        let source = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let cropped = crop_nv12(&source, 4, 2, 0, 0, 4, 2).unwrap();
        assert_eq!(cropped, source);
        let cropped = crop_nv12(&source, 4, 2, 2, 0, 2, 2).unwrap();
        assert_eq!(cropped, vec![3, 4, 7, 8, 11, 12]);
        assert!(crop_nv12(&source, 4, 2, 1, 0, 2, 2).is_none());
        assert!(crop_nv12(&source, 4, 2, 0, 0, 4, 4).is_none());
        assert!(crop_nv12(&source[..8], 4, 2, 0, 0, 4, 2).is_none());
    }

    #[test]
    fn capture_responses_match_the_service_contract() {
        assert_eq!(
            secure_capture_start_response(1280, 720, 30),
            b"{\"fps\":30,\"height\":720,\"ok\":true,\"shared_capture\":\"started\",\
              \"width\":1280}"
                .to_vec()
        );
        assert_eq!(
            secure_capture_stop_response(),
            b"{\"ok\":true,\"shared_capture\":\"stopped\"}".to_vec()
        );
        assert_eq!(
            secure_capture_error_bytes("capture_shutting_down", 0),
            b"{\"error\":\"capture_shutting_down\",\"ok\":false}".to_vec()
        );
        assert_eq!(
            secure_capture_error_bytes("create_frame_mapping_failed", 5),
            b"{\"code\":5,\"error\":\"create_frame_mapping_failed\",\"ok\":false}".to_vec()
        );
    }
}
