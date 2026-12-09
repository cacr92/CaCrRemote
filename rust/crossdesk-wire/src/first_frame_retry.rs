//! First-frame retry schedule, from `first_frame_retry.h`.
//!
//! Poll on the session owner thread. Give the initial keyframe one second to
//! arrive, then request at 2, 4 and at most 8 second intervals.

use std::time::{Duration, Instant};

/// Requests a keyframe on a doubling schedule capped at 8 seconds.
#[derive(Debug, Default)]
pub struct FirstFrameRetry {
    next: Option<Instant>,
    delay: Duration,
}

impl FirstFrameRetry {
    /// Builds a retry schedule starting at a 1-second delay.
    pub fn new() -> Self {
        Self {
            next: None,
            delay: Duration::from_secs(1),
        }
    }

    /// Returns true when a keyframe request is due, and schedules the next one.
    ///
    /// While `waiting` is false the schedule resets. The first call while
    /// waiting arms the timer; later calls return true once each deadline passes.
    pub fn due(&mut self, waiting: bool, now: Instant) -> bool {
        if !waiting {
            *self = Self::new();
        } else if self.next.is_none() {
            self.next = Some(now + self.delay);
        } else if let Some(next) = self.next {
            if now >= next {
                self.delay = std::cmp::min(self.delay * 2, Duration::from_secs(8));
                self.next = Some(now + self.delay);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubling_schedule_caps_at_eight_seconds() {
        let mut retry = FirstFrameRetry::new();
        let t0 = Instant::now();

        // Arming does not fire.
        assert!(!retry.due(true, t0));
        // Just before 1s: nothing.
        assert!(!retry.due(true, t0 + Duration::from_millis(999)));
        // At 1s: fires, next delay is 2s.
        assert!(retry.due(true, t0 + Duration::from_secs(1)));
        // 1s + 2s = 3s fires.
        assert!(retry.due(true, t0 + Duration::from_secs(3)));
        // next delay 4s -> 7s.
        assert!(retry.due(true, t0 + Duration::from_secs(7)));
        // next delay 8s -> 15s.
        assert!(retry.due(true, t0 + Duration::from_secs(15)));
        // next delay capped 8s -> 23s.
        assert!(retry.due(true, t0 + Duration::from_secs(23)));
    }

    #[test]
    fn not_waiting_resets() {
        let mut retry = FirstFrameRetry::new();
        let t0 = Instant::now();
        assert!(!retry.due(true, t0));
        assert!(!retry.due(false, t0 + Duration::from_secs(5)));
        // Re-arming after reset waits a fresh second.
        assert!(!retry.due(true, t0 + Duration::from_secs(5)));
        assert!(retry.due(true, t0 + Duration::from_secs(6)));
    }
}
