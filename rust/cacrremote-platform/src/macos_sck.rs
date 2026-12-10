//! ScreenCaptureKit capture, from
//! `apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm`.
//!
//! Builds one SCStream for a display, receives NV12 sample buffers on a
//! background queue and forwards tightly packed frames. Privacy cover
//! exclusions are published by the privacy backend and applied here; display
//! switching and idle refresh stay in the caller.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_graphics::{kCGColorSpaceSRGB, kCGDisplayStreamYCbCrMatrix_ITU_R_601_4};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth,
    CVPixelBufferIsPlanar, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType, SCWindow,
};

use crate::macos_capture::{classify_capture_error, copy_biplanar_to_nv12, CaptureInterruption};
use crate::macos_privacy_capture::{MacPrivacyCapture, MacPrivacyCaptureState};
use crate::sdr_color::SdrColor;
use crate::video_resolution::{fit_video_resolution, VideoResolutionLimits, MAX_VIDEO_PIXELS};

const CAPTURE_START_TIMEOUT: Duration = Duration::from_secs(5);
const CONTENT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SckDisplay {
    pub id: u32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SckFrame {
    pub width: usize,
    pub height: usize,
    pub nv12: Vec<u8>,
    pub color: SdrColor,
}

/// Whether this process may capture the screen; requesting shows the
/// system prompt once.
pub fn screen_recording_allowed() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

pub fn request_screen_recording() -> bool {
    objc2_core_graphics::CGRequestScreenCaptureAccess()
}

fn ns_error_string(error: &NSError) -> String {
    crate::macos_capture::format_ns_error(
        &error.domain().to_string(),
        error.code() as i64,
        &error.localizedDescription().to_string(),
    )
}

pub(crate) fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
    let (sender, receiver) = mpsc::channel();
    let completion = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = unsafe {
                match error.as_ref() {
                    Some(error) => Err(ns_error_string(error)),
                    None => Retained::retain(content)
                        .ok_or_else(|| "ScreenCaptureKit returned no content".to_string()),
                }
            };
            let _ = sender.send(result);
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            false,
            &completion,
        );
    }
    match receiver.recv_timeout(CONTENT_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            Err("Timed out enumerating shareable content".to_string())
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err("Shareable content enumeration was cancelled".to_string())
        }
    }
}

pub fn displays() -> Result<Vec<SckDisplay>, String> {
    let content = shareable_content()?;
    let displays = unsafe { content.displays() };
    Ok(unsafe {
        displays
            .iter()
            .map(|display| SckDisplay {
                id: display.displayID(),
                width: display.width() as i32,
                height: display.height() as i32,
            })
            .collect()
    })
}

type FrameCallback = Box<dyn Fn(SckFrame) + Send + 'static>;

struct SinkIvars {
    callback: Mutex<Option<FrameCallback>>,
    interruption: Mutex<Option<CaptureInterruption>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "CaCrRemoteSckSink"]
    #[ivars = SinkIvars]
    struct SinkObject;

    unsafe impl NSObjectProtocol for SinkObject {}

    unsafe impl SCStreamOutput for SinkObject {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            if output_type != SCStreamOutputType::Screen {
                return;
            }
            let Some(image) = (unsafe { sample_buffer.image_buffer() }) else {
                return;
            };
            let pixel_buffer: &CVPixelBuffer = &image;
            let Some(frame) = copy_frame(pixel_buffer) else {
                return;
            };
            let callback = self
                .ivars()
                .callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(callback) = callback {
                callback(frame);
            }
        }
    }

    unsafe impl SCStreamDelegate for SinkObject {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            let domain = error.domain().to_string();
            let mut interruption = self
                .ivars()
                .interruption
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *interruption = Some(classify_capture_error(&domain, error.code() as i64));
        }
    }
);

impl SinkObject {
    fn new(callback: FrameCallback) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SinkIvars {
            callback: Mutex::new(Some(callback)),
            interruption: Mutex::new(None),
        });
        unsafe { msg_send![super(this), init] }
    }
}

fn copy_frame(pixel_buffer: &CVPixelBuffer) -> Option<SckFrame> {
    let format = CVPixelBufferGetPixelFormatType(pixel_buffer);
    if format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        && format != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    {
        return None;
    }
    if !CVPixelBufferIsPlanar(pixel_buffer) || CVPixelBufferGetPlaneCount(pixel_buffer) < 2 {
        return None;
    }
    let width = CVPixelBufferGetWidth(pixel_buffer);
    let height = CVPixelBufferGetHeight(pixel_buffer);
    if width == 0 || height == 0 {
        return None;
    }
    let uv_height = height / 2;
    let required = width.checked_mul(height)?.checked_mul(3)? / 2;
    let lock =
        unsafe { CVPixelBufferLockBaseAddress(pixel_buffer, CVPixelBufferLockFlags::ReadOnly) };
    if lock != 0 {
        return None;
    }
    let result = (|| {
        let y_pointer = CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, 0) as *const u8;
        let uv_pointer = CVPixelBufferGetBaseAddressOfPlane(pixel_buffer, 1) as *const u8;
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, 0);
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pixel_buffer, 1);
        if y_pointer.is_null() || uv_pointer.is_null() || y_stride < width {
            return None;
        }
        let y_len = y_stride.checked_mul(height)?;
        let uv_len = uv_stride.checked_mul(uv_height)?;
        let mut nv12 = vec![0u8; required];
        // SAFETY: both plane pointers are backed by the locked pixel buffer
        // for at least one stride per row, as CoreVideo guarantees.
        let copied = unsafe {
            copy_biplanar_to_nv12(
                &mut nv12,
                &crate::macos_capture::BiplanarFrame {
                    y: std::slice::from_raw_parts(y_pointer, y_len),
                    uv: std::slice::from_raw_parts(uv_pointer, uv_len),
                    y_stride,
                    uv_stride,
                    width,
                    height,
                },
                SdrColor {
                    full_range: format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    bt709: false,
                },
            )
        };
        copied.then_some(SckFrame {
            width,
            height,
            nv12,
            color: SdrColor {
                full_range: format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                bt709: false,
            },
        })
    })();
    unsafe { CVPixelBufferUnlockBaseAddress(pixel_buffer, CVPixelBufferLockFlags::ReadOnly) };
    result
}

pub(crate) fn wait_start(start: impl FnOnce(&RcBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    let completion: RcBlock<dyn Fn(*mut NSError)> = RcBlock::new(move |error: *mut NSError| {
        let result = unsafe {
            error
                .as_ref()
                .map(|error| Err(ns_error_string(error)))
                .unwrap_or(Ok(()))
        };
        let _ = sender.send(result);
    });
    start(&completion);
    match receiver.recv_timeout(CAPTURE_START_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            Err("Timed out starting ScreenCaptureKit capture".to_string())
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err("ScreenCaptureKit start was cancelled".to_string())
        }
    }
}

/// An SCStream receiving one display's frames.
pub struct SckCapturer {
    stream: Retained<SCStream>,
    sink: Retained<SinkObject>,
    display_id: u32,
    fps: u32,
    show_cursor: bool,
    privacy_revision: u64,
}

impl SckCapturer {
    /// Captures `display_id` (or the first display) at `fps`. Frames arrive on
    /// a ScreenCaptureKit queue, never on the calling thread.
    pub fn start(
        display_id: Option<u32>,
        fps: u32,
        show_cursor: bool,
        callback: impl Fn(SckFrame) + Send + 'static,
    ) -> Result<Self, String> {
        if fps == 0 {
            return Err("Capture frame rate must be positive".to_string());
        }
        let content = shareable_content()?;
        let displays = unsafe { content.displays() };
        let display = unsafe {
            match display_id {
                Some(id) => displays
                    .iter()
                    .find(|display| display.displayID() == id)
                    .ok_or_else(|| format!("Display {id} is not capturable"))?,
                None => displays
                    .iter()
                    .next()
                    .ok_or_else(|| "No capturable display".to_string())?,
            }
        };
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            )
        };
        let points = unsafe { filter.contentRect() };
        let scale = unsafe { filter.pointPixelScale() } as f64;
        let display_id = unsafe { display.displayID() };
        let physical_width = points.size.width * scale;
        let physical_height = points.size.height * scale;
        let (width, height) = fit_video_resolution(
            physical_width as i32,
            physical_height as i32,
            0,
            0,
            VideoResolutionLimits::default(),
            MAX_VIDEO_PIXELS,
        );
        if width < 2 || height < 2 {
            return Err("Invalid ScreenCaptureKit display dimensions".to_string());
        }

        let configuration = unsafe { SCStreamConfiguration::new() };
        unsafe {
            configuration.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            configuration.setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_601_4);
            configuration.setColorSpaceName(kCGColorSpaceSRGB);
            configuration.setShowsCursor(show_cursor);
            configuration.setWidth(width as usize);
            configuration.setHeight(height as usize);
            configuration
                .setCaptureResolution(objc2_screen_capture_kit::SCCaptureResolutionType::Automatic);
            configuration.setMinimumFrameInterval(CMTime::new(1, fps as i32));
        }

        let sink = SinkObject::new(Box::new(callback));
        let delegate = ProtocolObject::from_ref(&*sink);
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration,
                Some(delegate),
            )
        };
        let output = ProtocolObject::from_ref(&*sink);
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::Default,
        ));
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    output,
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|error| ns_error_string(&error))?;
        }
        wait_start(|completion| unsafe {
            stream.startCaptureWithCompletionHandler(Some(completion as &_));
        })?;
        Ok(Self {
            stream,
            sink,
            display_id,
            fps,
            show_cursor,
            privacy_revision: 0,
        })
    }

    pub fn display_id(&self) -> u32 {
        self.display_id
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn shows_cursor(&self) -> bool {
        self.show_cursor
    }

    /// Applies a new minimum frame interval to the running stream.
    pub fn set_frame_rate(&mut self, fps: u32) -> Result<(), String> {
        if fps == 0 {
            return Err("Capture frame rate must be positive".to_string());
        }
        let configuration = unsafe { SCStreamConfiguration::new() };
        unsafe {
            configuration.setMinimumFrameInterval(CMTime::new(1, fps as i32));
        }
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |error: *mut NSError| {
            let result = unsafe {
                error
                    .as_ref()
                    .map(|error| Err(ns_error_string(error)))
                    .unwrap_or(Ok(()))
            };
            let _ = sender.send(result);
        });
        unsafe {
            self.stream
                .updateConfiguration_completionHandler(&configuration, Some(&completion));
        }
        match receiver.recv_timeout(CAPTURE_START_TIMEOUT) {
            Ok(result) => {
                if result.is_ok() {
                    self.fps = fps;
                }
                result
            }
            Err(_) => Err("Timed out updating the capture configuration".to_string()),
        }
    }

    /// Applies published privacy exclusions to the running stream. Returns
    /// `Ok(false)` while an excluded window is not enumerable yet, so the
    /// caller retries without acknowledging the revision.
    pub fn sync_privacy_filter(
        &mut self,
        privacy: &Mutex<MacPrivacyCapture>,
    ) -> Result<bool, String> {
        let snapshot = privacy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot();
        if snapshot.revision == self.privacy_revision {
            return Ok(true);
        }
        let content = shareable_content()?;
        let excluded_ids = privacy_exclusions(&snapshot, self.show_cursor);
        let displays = unsafe { content.displays() };
        let display = unsafe {
            displays
                .iter()
                .find(|display| display.displayID() == self.display_id)
        }
        .ok_or_else(|| format!("Display {} is not capturable", self.display_id))?;
        let windows = unsafe { content.windows() };
        let excluded: Vec<Retained<SCWindow>> = windows
            .iter()
            .filter(|window| {
                // SAFETY: SCWindow exposes its window id as a plain property.
                excluded_ids.contains(&unsafe { window.windowID() })
            })
            .collect();
        let complete = excluded.len() == excluded_ids.len();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&excluded),
            )
        };
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |error: *mut NSError| {
            let result = unsafe {
                error
                    .as_ref()
                    .map(|error| Err(ns_error_string(error)))
                    .unwrap_or(Ok(()))
            };
            let _ = sender.send(result);
        });
        unsafe {
            self.stream
                .updateContentFilter_completionHandler(&filter, Some(&completion));
        }
        match receiver.recv_timeout(CAPTURE_START_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err("Timed out updating the privacy capture filter".to_string()),
        }
        if complete {
            self.privacy_revision = snapshot.revision;
            privacy
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .acknowledge(snapshot.revision);
        }
        Ok(complete)
    }

    /// The reason the stream stopped, if ScreenCaptureKit reported one.
    pub fn take_interruption(&self) -> Option<CaptureInterruption> {
        self.sink
            .ivars()
            .interruption
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub fn stop(&self) {
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |_error: *mut NSError| {
            let _ = sender.send(());
        });
        unsafe {
            self.stream
                .stopCaptureWithCompletionHandler(Some(&completion));
        }
        let _ = receiver.recv_timeout(CAPTURE_START_TIMEOUT);
        self.sink
            .ivars()
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

/// Window ids the capture must not include; the local cursor sprite is hidden
/// from the stream unless this stream embeds the cursor.
fn privacy_exclusions(snapshot: &MacPrivacyCaptureState, show_cursor: bool) -> Vec<u32> {
    let mut ids = snapshot.excluded_windows.clone();
    if !show_cursor && snapshot.cursor_window != 0 {
        ids.push(snapshot.cursor_window);
    }
    ids
}

impl Drop for SckCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_zero_frame_rate_before_touching_screencapturekit() {
        let result = SckCapturer::start(None, 0, false, |_| {});
        assert_eq!(
            result.err().as_deref(),
            Some("Capture frame rate must be positive")
        );
    }

    #[test]
    fn the_cursor_sprite_is_excluded_only_without_an_embedded_cursor() {
        let state = MacPrivacyCaptureState {
            excluded_windows: vec![7, 9],
            cursor_window: 3,
            ..MacPrivacyCaptureState::default()
        };
        assert_eq!(privacy_exclusions(&state, true), vec![7, 9]);
        assert_eq!(privacy_exclusions(&state, false), vec![7, 9, 3]);
    }
}
