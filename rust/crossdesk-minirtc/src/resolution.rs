//! NV12 resolution fitting from `deps/submodules/minirtc/src/media/resolution_adapter/video_resolution_limit.h`.
//!
//! Encoder and NV12 dimensions must be even; the aspect ratio is preserved and
//! the source is never enlarged.

use std::time::{Duration, Instant};

pub const MAX_VIDEO_PIXELS: i32 = 3840 * 2160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoResolutionLimits {
    pub max_width: i32,
    pub max_height: i32,
}

impl Default for VideoResolutionLimits {
    fn default() -> Self {
        Self {
            max_width: i32::MAX,
            max_height: i32::MAX,
        }
    }
}

const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// `FitVideoResolution`; `(0, 0)` means the requested geometry is unusable.
pub fn fit_video_resolution(
    source_width: i32,
    source_height: i32,
    width: i32,
    height: i32,
    mut limits: VideoResolutionLimits,
    max_pixels: i32,
) -> (i32, i32) {
    if source_width < 2
        || source_height < 2
        || limits.max_width < 2
        || limits.max_height < 2
        || max_pixels < 4
    {
        return (0, 0);
    }
    if width > 0 && height > 0 {
        limits.max_width = limits.max_width.min(width);
        limits.max_height = limits.max_height.min(height);
    }
    let max_width = limits.max_width.min(max_pixels / 2);
    let max_height = limits.max_height.min(max_pixels / 2);
    let mut scale = 1.0f64
        .min(max_width as f64 / source_width as f64)
        .min(max_height as f64 / source_height as f64);
    let pixels = source_width as f64 * source_height as f64;
    if pixels > max_pixels as f64 {
        scale = scale.min((max_pixels as f64 / pixels).sqrt());
    }
    let even = |value: i32| (value & !1).max(2);
    (
        even((source_width as f64 * scale) as i32),
        even((source_height as f64 * scale) as i32),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderSizeSupport {
    Supported,
    Unsupported,
    Unavailable,
}

/// `EncoderResolutionSelector`: remembers the last accepted size and searches
/// the aspect-ratio ladder when the encoder rejects the first request.
#[derive(Debug, Default)]
pub struct EncoderResolutionSelector {
    requested: (i32, i32),
    selected: (i32, i32),
    retry_after: Option<Instant>,
}

impl EncoderResolutionSelector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn select<F>(
        &mut self,
        width: i32,
        height: i32,
        limits: VideoResolutionLimits,
        mut configure: F,
    ) -> (i32, i32)
    where
        F: FnMut(i32, i32) -> EncoderSizeSupport,
    {
        self.select_at(Instant::now(), width, height, limits, &mut configure)
    }

    /// Clock-injected form used by tests and by callers with their own timer.
    pub fn select_at<F>(
        &mut self,
        now: Instant,
        width: i32,
        height: i32,
        limits: VideoResolutionLimits,
        configure: &mut F,
    ) -> (i32, i32)
    where
        F: FnMut(i32, i32) -> EncoderSizeSupport,
    {
        let request = fit_video_resolution(width, height, 0, 0, limits, MAX_VIDEO_PIXELS);
        if request.0 == 0 {
            return (0, 0);
        }
        if request == self.requested
            && (self.selected.0 != 0 || self.retry_after.is_some_and(|retry| now < retry))
        {
            return self.selected;
        }
        self.requested = request;
        self.selected = (0, 0);
        let status = configure(request.0, request.1);
        if status == EncoderSizeSupport::Supported {
            self.selected = request;
            return request;
        }

        struct Search {
            status: EncoderSizeSupport,
            best: (i32, i32),
            low: i32,
            high: i32,
            last: (i32, i32),
        }

        impl Search {
            fn probe<F>(&mut self, request: (i32, i32), mid: i32, configure: &mut F)
            where
                F: FnMut(i32, i32) -> EncoderSizeSupport,
            {
                self.last = fit_video_resolution(
                    request.0,
                    request.1,
                    mid * 2,
                    mid * 2,
                    VideoResolutionLimits::default(),
                    MAX_VIDEO_PIXELS,
                );
                self.status = configure(self.last.0, self.last.1);
                if self.status == EncoderSizeSupport::Supported {
                    self.best = self.last;
                    self.low = mid;
                } else {
                    self.high = mid;
                }
            }
        }

        let mut search = Search {
            status,
            best: (0, 0),
            low: 0,
            high: request.0.max(request.1) / 2,
            last: (0, 0),
        };
        let mut edge = 1;
        while edge * 2 < search.high {
            edge *= 2;
        }
        if search.status == EncoderSizeSupport::Unsupported && edge + 1 < search.high {
            search.probe(request, edge + 1, configure);
        }
        if search.status == EncoderSizeSupport::Unsupported && edge < search.high {
            search.probe(request, edge, configure);
        }
        while search.status != EncoderSizeSupport::Unavailable && search.high - search.low > 1 {
            let mid = search.low + (search.high - search.low) / 2;
            search.probe(request, mid, configure);
        }
        if search.best.0 != 0
            && ((search.last == search.best && search.status == EncoderSizeSupport::Supported)
                || configure(search.best.0, search.best.1) == EncoderSizeSupport::Supported)
        {
            self.selected = search.best;
            return search.best;
        }
        self.retry_after = Some(now + RETRY_INTERVAL);
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(width: i32, height: i32, limits: VideoResolutionLimits, max_pixels: i32) -> (i32, i32) {
        fit_video_resolution(width, height, 0, 0, limits, max_pixels)
    }

    #[test]
    fn fitting_keeps_the_source_within_limits() {
        let defaults = VideoResolutionLimits::default();
        assert_eq!(fit(1920, 1080, defaults, MAX_VIDEO_PIXELS), (1920, 1080));
        assert_eq!(fit(1080, 1920, defaults, MAX_VIDEO_PIXELS), (1080, 1920));
        assert_eq!(
            fit(
                1920,
                1080,
                VideoResolutionLimits {
                    max_width: 1280,
                    max_height: 720
                },
                MAX_VIDEO_PIXELS
            ),
            (1280, 720)
        );
        assert_eq!(
            fit(
                1920,
                1080,
                VideoResolutionLimits {
                    max_width: 1000,
                    max_height: 1000
                },
                MAX_VIDEO_PIXELS
            ),
            (1000, 562)
        );
        // A 4K source fits the default pixel budget exactly.
        assert_eq!(fit(3840, 2160, defaults, MAX_VIDEO_PIXELS), (3840, 2160));
        // Larger sources scale down to the budget.
        assert_eq!(fit(7680, 4320, defaults, MAX_VIDEO_PIXELS), (3840, 2160));
        // Odd source dimensions become even.
        assert_eq!(fit(1919, 1079, defaults, MAX_VIDEO_PIXELS), (1918, 1078));
    }

    #[test]
    fn invalid_geometry_returns_zero() {
        let defaults = VideoResolutionLimits::default();
        assert_eq!(fit(0, 1080, defaults, MAX_VIDEO_PIXELS), (0, 0));
        assert_eq!(fit(1920, 1, defaults, MAX_VIDEO_PIXELS), (0, 0));
        assert_eq!(fit(1920, 1080, defaults, 3), (0, 0));
        assert_eq!(
            fit(
                1920,
                1080,
                VideoResolutionLimits {
                    max_width: 1,
                    max_height: 720
                },
                MAX_VIDEO_PIXELS
            ),
            (0, 0)
        );
        assert_eq!(
            fit(
                1920,
                1080,
                VideoResolutionLimits {
                    max_width: 0,
                    max_height: 0
                },
                MAX_VIDEO_PIXELS
            ),
            (0, 0)
        );
        // A tight pixel budget still yields the two-row/column minimum.
        assert_eq!(fit(10, 10, defaults, 4), (2, 2));
    }

    #[test]
    fn explicit_request_bounds_apply_to_the_source_aspect_ratio() {
        assert_eq!(
            fit_video_resolution(
                1920,
                1080,
                1280,
                1280,
                VideoResolutionLimits::default(),
                MAX_VIDEO_PIXELS
            ),
            (1280, 720)
        );
    }

    #[test]
    fn selector_returns_the_first_supported_size_and_caches_it() {
        let mut selector = EncoderResolutionSelector::new();
        let calls = std::cell::Cell::new(0u32);
        let size = selector.select(1920, 1080, VideoResolutionLimits::default(), |w, h| {
            calls.set(calls.get() + 1);
            assert_eq!((w, h), (1920, 1080));
            EncoderSizeSupport::Supported
        });
        assert_eq!(size, (1920, 1080));
        assert_eq!(calls.get(), 1);
        let size = selector.select(1920, 1080, VideoResolutionLimits::default(), |_, _| {
            calls.set(calls.get() + 1);
            EncoderSizeSupport::Unsupported
        });
        assert_eq!(size, (1920, 1080));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn selector_brackets_an_encoder_axis_limit() {
        let mut selector = EncoderResolutionSelector::new();
        let calls = std::cell::Cell::new(0u32);
        let size = selector.select(1920, 1080, VideoResolutionLimits::default(), |w, _| {
            calls.set(calls.get() + 1);
            if w <= 1000 {
                EncoderSizeSupport::Supported
            } else {
                EncoderSizeSupport::Unsupported
            }
        });
        assert_eq!(size, (1000, 562));
        assert!(calls.get() > 3);
        // The accepted size is replayed without another probe.
        let size = selector.select(1920, 1080, VideoResolutionLimits::default(), |_, _| {
            calls.set(calls.get() + 1);
            EncoderSizeSupport::Supported
        });
        assert_eq!(size, (1000, 562));
    }

    #[test]
    fn selector_reports_unavailable_and_throttles_retries() {
        let mut selector = EncoderResolutionSelector::new();
        let now = Instant::now();
        let calls = std::cell::Cell::new(0);
        let mut configure = |_: i32, _: i32| {
            calls.set(calls.get() + 1);
            EncoderSizeSupport::Unavailable
        };
        assert_eq!(
            selector.select_at(
                now,
                1920,
                1080,
                VideoResolutionLimits::default(),
                &mut configure
            ),
            (0, 0)
        );
        assert_eq!(calls.get(), 1);
        // Inside the one-second backoff the selector answers without probing.
        assert_eq!(
            selector.select_at(
                now + Duration::from_millis(500),
                1920,
                1080,
                VideoResolutionLimits::default(),
                &mut configure
            ),
            (0, 0)
        );
        assert_eq!(calls.get(), 1);
        // After the backoff it tries again.
        assert_eq!(
            selector.select_at(
                now + Duration::from_secs(1),
                1920,
                1080,
                VideoResolutionLimits::default(),
                &mut configure
            ),
            (0, 0)
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn selector_falls_back_to_a_supported_half_size() {
        let mut selector = EncoderResolutionSelector::new();
        let size = selector.select(1920, 1080, VideoResolutionLimits::default(), |w, _| {
            if w <= 960 {
                EncoderSizeSupport::Supported
            } else {
                EncoderSizeSupport::Unsupported
            }
        });
        assert_eq!(size, (960, 540));
    }
}
