//! Windows Graphics Capture (WGC) screen capture, the middle backend of
//! `WindowsCaptureBackendOrder` (`DXGI, WGC, GDI`).
//!
//! One `Direct3D11CaptureFramePool` per monitor delivers BGRA8 frames, or
//! FP16 on an HDR output (tone-mapped to BGRA8); each accepted frame is copied
//! into a staging texture, read back and converted to tightly packed NV12. The
//! frame-pool event runs on WGC's own thread, so the D3D context, staging
//! texture and pacing live behind a mutex and the host's callback runs there.

use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{factory, IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::hdr_tone_map::tone_map_rows;
use crate::windows_capture::{bgra_to_nv12, bgra_to_nv12_strided, DisplayInfo};
use crate::windows_hdr_capture::read_hdr_white_scale;

/// Two buffers: a third would only add latency for a converting consumer.
const FRAME_POOL_BUFFERS: i32 = 2;

/// One tightly packed NV12 frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgcFrame {
    pub width: usize,
    pub height: usize,
    pub nv12: Vec<u8>,
}

/// A WGC capture session for one monitor.
pub struct WgcCapturer {
    running: Arc<AtomicBool>,
    session: Option<GraphicsCaptureSession>,
    pool: Option<Direct3D11CaptureFramePool>,
}

impl WgcCapturer {
    /// Starts monitor capture at `fps` and calls `callback` with NV12 frames.
    /// Fails where WGC is unavailable (older Windows, secure desktop, DRM),
    /// so the host can fall back to GDI.
    pub fn start(
        display: DisplayInfo,
        fps: u32,
        show_cursor: bool,
        callback: impl Fn(WgcFrame) + Send + 'static,
    ) -> Result<Self, String> {
        if fps == 0 {
            return Err("Capture frame rate must be positive".to_string());
        }
        // WinRT activation needs a COM apartment on this thread. An existing
        // STA (the GUI thread) is used as-is; the guard only uninitializes
        // when this call initialized the apartment.
        let _apartment = ComApartment::enter();
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("Windows Graphics Capture is not supported".to_string());
        }
        let (device, context) = create_device()?;
        let winrt_device = winrt_device(&device)?;
        let item = capture_item(display.handle)?;
        let size = item.Size().map_err(|error| error.to_string())?;
        if size.Width < 2 || size.Height < 2 {
            return Err(format!("Display {} has no capturable size", display.name));
        }
        // A zero white scale means SDR; a positive one means the monitor is
        // HDR and only FP16 keeps its highlights.
        // shortcut: HDR is only detected at start, so toggling HDR mid-session
        // keeps the old mapping until capture restarts; upgrade by polling the
        // white scale once per second and recreating the frame pool.
        let hdr = read_hdr_white_scale(display.handle);
        let pixel_format = if hdr > 0.0 {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            pixel_format,
            FRAME_POOL_BUFFERS,
            size,
        )
        .map_err(|error| error.to_string())?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|error| error.to_string())?;
        // The border is a Windows 11 preference; older builds just ignore it.
        let _ = session.SetIsBorderRequired(false);
        session
            .SetIsCursorCaptureEnabled(show_cursor)
            .map_err(|error| error.to_string())?;

        let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
        let state = Arc::new(Mutex::new(CaptureState {
            device,
            context,
            staging: None,
            staging_size: (0, 0),
            hdr,
            clean: Vec::new(),
            callback: Box::new(callback),
            interval,
            next_delivery: None,
        }));
        let running = Arc::new(AtomicBool::new(true));
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new({
            let state = Arc::clone(&state);
            let running = Arc::clone(&running);
            let pool = pool.clone();
            move |_, _| {
                if let Ok(frame) = pool.TryGetNextFrame() {
                    if running.load(Ordering::Relaxed) {
                        if let Ok(mut state) = state.lock() {
                            state.consume(&frame);
                        }
                    }
                    let _ = frame.Close();
                }
                Ok(())
            }
        });
        pool.FrameArrived(&handler)
            .map_err(|error| error.to_string())?;
        session.StartCapture().map_err(|error| error.to_string())?;
        Ok(Self {
            running,
            session: Some(session),
            pool: Some(pool),
        })
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(session) = self.session.take() {
            let _ = session.Close();
        }
        if let Some(pool) = self.pool.take() {
            let _ = pool.Close();
        }
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Initializes the calling thread for WinRT; `false` means it was already
/// initialized, so this guard must not uninitialize it.
struct ComApartment(bool);

impl ComApartment {
    fn enter() -> Self {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        // SAFETY: no reserved arguments; a failed HRESULT leaves the thread
        // as it was, and the apartment is only used on this thread.
        let result = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
        Self(result >= 0)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            use windows_sys::Win32::System::Com::CoUninitialize;
            // SAFETY: this thread initialized the apartment just above.
            unsafe { CoUninitialize() };
        }
    }
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: the feature-level slice outlives the call and both outputs are
    // writable; a null adapter selects the default display adapter.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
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

fn winrt_device(device: &ID3D11Device) -> Result<IDirect3DDevice, String> {
    let dxgi: IDXGIDevice = device.cast().map_err(|error| error.to_string())?;
    // SAFETY: `dxgi` is a live DXGI device owned by `device`.
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|error| error.to_string())?;
    inspectable.cast().map_err(|error| error.to_string())
}

fn capture_item(monitor: usize) -> Result<GraphicsCaptureItem, String> {
    let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()
        .map_err(|error| format!("Windows Graphics Capture unavailable: {error}"))?;
    // SAFETY: the monitor handle comes from `EnumDisplayMonitors`.
    unsafe { interop.CreateForMonitor(HMONITOR(monitor as *mut _)) }
        .map_err(|error| error.to_string())
}

struct CaptureState {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
    /// SDR white scale of an HDR output; 0 means frames are already BGRA8.
    hdr: f32,
    /// Tone-mapped BGRA8 rows of an FP16 frame.
    clean: Vec<u8>,
    callback: Box<dyn Fn(WgcFrame) + Send>,
    interval: Duration,
    next_delivery: Option<Instant>,
}

impl CaptureState {
    fn consume(&mut self, frame: &Direct3D11CaptureFrame) {
        // Frames arrive at the monitor refresh rate; slower streams drop the
        // ones between deadlines so the wire sees at most `fps` frames.
        let now = Instant::now();
        if self.next_delivery.is_some_and(|deadline| now < deadline) {
            return;
        }
        let Some((texture, width, height)) = texture_of(frame, self.hdr > 0.0) else {
            return;
        };
        if !self.ensure_staging(&texture, width, height) {
            return;
        }
        let Some(staging) = self.staging.as_ref() else {
            return;
        };
        // SAFETY: both textures are live 2D textures of the same size.
        unsafe { self.context.CopyResource(staging, &texture) };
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
        let pitch = mapped.RowPitch as usize;
        let nv12 = if mapped.pData.is_null() {
            None
        } else {
            // SAFETY: Map filled `pData` with row-pitch * height readable bytes.
            let bytes = unsafe {
                slice::from_raw_parts(
                    mapped.pData as *const u8,
                    pitch.saturating_mul(height as usize),
                )
            };
            if self.hdr > 0.0 {
                // FP16 rows go through the same tone mapping as the DXGI
                // backend; a short readback yields no frame.
                if tone_map_rows(
                    bytes,
                    pitch,
                    width as usize,
                    height as usize,
                    1.0 / self.hdr,
                    &mut self.clean,
                ) {
                    bgra_to_nv12(&self.clean, width as usize, height as usize)
                } else {
                    None
                }
            } else {
                bgra_to_nv12_strided(bytes, width as usize, height as usize, pitch)
            }
        };
        // SAFETY: the resource was mapped just above and is unmapped once.
        unsafe { self.context.Unmap(staging, 0) };
        if let Some(nv12) = nv12 {
            (self.callback)(WgcFrame {
                width: width as usize,
                height: height as usize,
                nv12,
            });
            self.next_delivery = Some(now + self.interval);
        }
    }

    /// Recreates the readback texture when the frame size changes; the pool
    /// keeps its own size, so a mode change only shifts the destination.
    fn ensure_staging(&mut self, texture: &ID3D11Texture2D, width: u32, height: u32) -> bool {
        if self.staging.is_some() && self.staging_size == (width, height) {
            return true;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` is a live texture and `desc` is writable.
        unsafe { texture.GetDesc(&mut desc) };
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
        self.staging_size = (width, height);
        true
    }
}

/// The texture behind a frame, requiring the pool's pixel format (FP16 on an
/// HDR output, BGRA8 otherwise) so a mismatched surface is never misread.
fn texture_of(frame: &Direct3D11CaptureFrame, hdr: bool) -> Option<(ID3D11Texture2D, u32, u32)> {
    let surface: IDirect3DSurface = frame.Surface().ok()?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().ok()?;
    // SAFETY: WGC surface objects expose their DXGI texture this way.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.ok()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `texture` is live and `desc` is writable.
    unsafe { texture.GetDesc(&mut desc) };
    let expected = if hdr {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_B8G8R8A8_UNORM
    };
    if desc.Format != expected || desc.Width < 2 || desc.Height < 2 {
        return None;
    }
    Some((texture, desc.Width, desc.Height))
}
