//! `gui/runtime/received_video_stats.h`: measured decode-delivery frame rate.
//!
//! Independent of the selected window's presentation cadence and FPS setting.

use std::sync::Mutex;
use std::time::{Duration, Instant};

const STALE_RESET: Duration = Duration::from_secs(3);
const STALE_FPS: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub width: i32,
    pub height: i32,
    pub fps: Option<i32>,
}

#[derive(Default)]
struct Inner {
    snapshot: Snapshot,
    frames: u32,
    started: Option<Instant>,
    last_frame: Option<Instant>,
}

#[derive(Default)]
pub struct ReceivedVideoStats {
    inner: Mutex<Inner>,
}

impl ReceivedVideoStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, width: i32, height: i32, now: Instant) {
        if width <= 0 || height <= 0 {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let restart = inner.snapshot.width == 0
            || inner
                .last_frame
                .map_or(true, |last| now.duration_since(last) >= STALE_RESET);
        inner.snapshot.width = width;
        inner.snapshot.height = height;
        inner.last_frame = Some(now);
        if restart {
            inner.started = Some(now);
            inner.frames = 0;
            inner.snapshot.fps = None;
            return;
        }
        inner.frames += 1;
        let elapsed = inner
            .started
            .map(|started| now.duration_since(started).as_secs_f64())
            .unwrap_or(0.0);
        if elapsed >= 1.0 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a short window keeps the rounded rate small"
            )]
            let fps = (f64::from(inner.frames) / elapsed).round() as i32;
            inner.snapshot.fps = Some(fps);
            inner.frames = 0;
            inner.started = Some(now);
        }
    }

    pub fn get(&self, now: Instant) -> Snapshot {
        let Ok(inner) = self.inner.lock() else {
            return Snapshot::default();
        };
        let mut result = inner.snapshot;
        if result.width > 0
            && inner
                .last_frame
                .is_some_and(|last| now.duration_since(last) >= STALE_FPS)
        {
            result.fps = Some(0);
        }
        result
    }

    pub fn reset(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            *inner = Inner {
                snapshot: Snapshot::default(),
                frames: 0,
                started: None,
                last_frame: None,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ReceivedVideoStats;
    use std::time::{Duration, Instant};

    #[test]
    fn measures_delivered_frames_and_reports_zero_when_stale() {
        let stats = ReceivedVideoStats::new();
        let start = Instant::now();
        stats.record(1920, 1080, start);
        assert_eq!(stats.get(start).fps, None);
        for frame in 1..=70 {
            stats.record(1920, 1080, start + Duration::from_millis(frame * 16));
        }
        let snapshot = stats.get(start + Duration::from_millis(1_100));
        assert_eq!(snapshot.width, 1920);
        assert_eq!(snapshot.height, 1080);
        let fps = snapshot.fps.expect("a full window reports a rate");
        assert!((55..=65).contains(&fps), "unexpected rate {fps}");
        assert_eq!(stats.get(start + Duration::from_millis(2_200)).fps, Some(0));
        stats.reset();
        assert_eq!(stats.get(start).width, 0);
    }

    #[test]
    fn ignores_invalid_sizes_and_restarts_after_a_gap() {
        let stats = ReceivedVideoStats::new();
        let start = Instant::now();
        stats.record(0, 0, start);
        assert_eq!(stats.get(start).width, 0);
        stats.record(800, 600, start);
        stats.record(800, 600, start + Duration::from_millis(16));
        // A three second gap restarts the window instead of dividing by it.
        stats.record(800, 600, start + Duration::from_secs(4));
        assert_eq!(stats.get(start + Duration::from_secs(4)).fps, None);
    }
}
