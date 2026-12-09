//! ScreenCaptureKit CVPixelBuffer handling, from
//! `apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm`.
//!
//! Only the platform-free part lives here: the error classification and the
//! bi-planar YUV copy. The SCStream session itself needs ScreenCaptureKit and
//! screen-recording permission.

use crate::sdr_color::SdrColor;

pub const SC_STREAM_ERROR_DOMAIN: &str = "com.apple.ScreenCaptureKit.SCStreamErrorDomain";
pub const SC_STREAM_ERROR_NO_DISPLAY_LIST: i64 = -3814;
pub const SC_STREAM_ERROR_NO_CAPTURE_SOURCE: i64 = -3815;
pub const SC_STREAM_ERROR_USER_STOPPED: i64 = -3817;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureInterruption {
    Failure,
    DisplayLoss,
    UserStop,
}

/// `ClassifyCaptureError`: lost displays are recoverable, a user stop is not.
pub fn classify_capture_error(domain: &str, code: i64) -> CaptureInterruption {
    if domain == SC_STREAM_ERROR_DOMAIN {
        if code == SC_STREAM_ERROR_USER_STOPPED {
            return CaptureInterruption::UserStop;
        }
        if code == SC_STREAM_ERROR_NO_CAPTURE_SOURCE || code == SC_STREAM_ERROR_NO_DISPLAY_LIST {
            return CaptureInterruption::DisplayLoss;
        }
    }
    CaptureInterruption::Failure
}

/// `NSErrorToString`: `domain:code description`.
pub fn format_ns_error(domain: &str, code: i64, description: &str) -> String {
    format!("{domain}:{code} {description}")
}

/// A locked NV12 `CVPixelBuffer`: two planes with their own row strides.
#[derive(Clone, Copy)]
pub struct BiplanarFrame<'a> {
    pub y: &'a [u8],
    pub uv: &'a [u8],
    pub y_stride: usize,
    pub uv_stride: usize,
    pub width: usize,
    pub height: usize,
}

/// `CopyCapturedPixelBufferToNv12`: copies each row's visible bytes into a
/// tightly packed buffer, then applies the color-range normalization.
pub fn copy_biplanar_to_nv12(
    destination: &mut [u8],
    frame: &BiplanarFrame<'_>,
    color: SdrColor,
) -> bool {
    let BiplanarFrame {
        y: y_plane,
        uv: uv_plane,
        y_stride,
        uv_stride,
        width,
        height,
    } = *frame;
    if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize {
        return false;
    }
    let Some(required) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .map(|bytes| bytes / 2)
    else {
        return false;
    };
    if destination.len() < required
        || y_stride < width
        || uv_stride < width
        || y_plane.len() < y_stride * height
        || uv_plane.len() < uv_stride * (height / 2)
    {
        return false;
    }

    for row in 0..height {
        let source = row * y_stride;
        let target = row * width;
        destination[target..target + width].copy_from_slice(&y_plane[source..source + width]);
    }
    let uv_destination = width * height;
    for row in 0..height / 2 {
        let source = row * uv_stride;
        let target = uv_destination + row * width;
        destination[target..target + width].copy_from_slice(&uv_plane[source..source + width]);
    }
    color.normalize(destination, width as i32, height as i32);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_stream_errors() {
        assert_eq!(
            classify_capture_error(SC_STREAM_ERROR_DOMAIN, SC_STREAM_ERROR_USER_STOPPED),
            CaptureInterruption::UserStop
        );
        assert_eq!(
            classify_capture_error(SC_STREAM_ERROR_DOMAIN, SC_STREAM_ERROR_NO_DISPLAY_LIST),
            CaptureInterruption::DisplayLoss
        );
        assert_eq!(
            classify_capture_error(SC_STREAM_ERROR_DOMAIN, SC_STREAM_ERROR_NO_CAPTURE_SOURCE),
            CaptureInterruption::DisplayLoss
        );
        assert_eq!(
            classify_capture_error(SC_STREAM_ERROR_DOMAIN, -3811),
            CaptureInterruption::Failure
        );
        // The same code under another domain is not a stream error.
        assert_eq!(
            classify_capture_error("NSCocoaErrorDomain", SC_STREAM_ERROR_USER_STOPPED),
            CaptureInterruption::Failure
        );
        assert_eq!(
            format_ns_error(SC_STREAM_ERROR_DOMAIN, -3802, "The stream failed to start"),
            "com.apple.ScreenCaptureKit.SCStreamErrorDomain:-3802 The stream failed to start"
        );
    }

    #[test]
    fn copies_padded_planes_into_a_packed_buffer() {
        // 4x2: six bytes per row with two padding bytes.
        let y_plane = [1u8, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
        let uv_plane = [10u8, 11, 12, 13, 0, 0];
        let mut destination = [0u8; 4 * 2 * 3 / 2];
        assert!(copy_biplanar_to_nv12(
            &mut destination,
            &BiplanarFrame {
                y: &y_plane,
                uv: &uv_plane,
                y_stride: 6,
                uv_stride: 6,
                width: 4,
                height: 2,
            },
            SdrColor::default()
        ));
        assert_eq!(destination, [1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13]);
    }

    #[test]
    fn normalizes_full_range_pixels_in_place() {
        let y_plane = [0u8; 8];
        let uv_plane = [128u8; 4];
        let mut destination = [0u8; 4 * 2 * 3 / 2];
        assert!(copy_biplanar_to_nv12(
            &mut destination,
            &BiplanarFrame {
                y: &y_plane,
                uv: &uv_plane,
                y_stride: 4,
                uv_stride: 4,
                width: 4,
                height: 2,
            },
            SdrColor {
                full_range: true,
                bt709: false
            }
        ));
        // Full-range black maps to limited-range 16; neutral chroma is 128.
        assert_eq!(&destination[..8], &[16, 16, 16, 16, 16, 16, 16, 16]);
        assert_eq!(&destination[8..], &[128, 128, 128, 128]);
    }

    #[test]
    fn rejects_short_buffers_and_bad_strides() {
        let y_plane = [0u8; 8];
        let uv_plane = [0u8; 4];
        let frame = BiplanarFrame {
            y: &y_plane,
            uv: &uv_plane,
            y_stride: 4,
            uv_stride: 4,
            width: 4,
            height: 2,
        };
        let mut too_small = [0u8; 11];
        assert!(!copy_biplanar_to_nv12(
            &mut too_small,
            &frame,
            SdrColor::default()
        ));
        let mut destination = [0u8; 12];
        assert!(!copy_biplanar_to_nv12(
            &mut destination,
            &BiplanarFrame {
                y_stride: 3,
                ..frame
            },
            SdrColor::default()
        ));
        assert!(!copy_biplanar_to_nv12(
            &mut destination,
            &BiplanarFrame {
                y: &y_plane[..7],
                ..frame
            },
            SdrColor::default()
        ));
        assert!(!copy_biplanar_to_nv12(
            &mut destination,
            &BiplanarFrame { width: 0, ..frame },
            SdrColor::default()
        ));
    }
}
