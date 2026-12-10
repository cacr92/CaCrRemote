//! Privacy capture revision, from `macos/privacy/privacy_capture_state.h`.
//!
//! The AppKit backend publishes the windows the capture must exclude; the
//! ScreenCaptureKit side only streams once the matching revision is applied.

use std::time::{Duration, Instant};

pub const FILTER_DEADLINE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacPrivacyCaptureState {
    pub revision: u64,
    pub applied_revision: u64,
    pub filter_deadline: Option<Instant>,
    pub excluded_windows: Vec<u32>,
    pub cursor_window: u32,
    pub display_off_target: u32,
}

#[derive(Debug, Default)]
pub struct MacPrivacyCapture {
    state: MacPrivacyCaptureState,
}

impl MacPrivacyCapture {
    pub fn snapshot(&self) -> MacPrivacyCaptureState {
        self.state.clone()
    }

    /// New cover list; every change requires a fresh filter.
    pub fn publish_covers(
        &mut self,
        windows: Vec<u32>,
        cursor_window: u32,
        target: u32,
        now: Instant,
    ) {
        self.state.excluded_windows = windows;
        self.state.cursor_window = cursor_window;
        self.state.display_off_target = target;
        self.invalidate(now);
    }

    pub fn invalidate(&mut self, now: Instant) {
        self.state.revision += 1;
        self.state.filter_deadline = Some(now + FILTER_DEADLINE);
    }

    /// Display-off exposes only the isolated desktop; otherwise the main cover
    /// filter must be applied before physical display streams may continue.
    pub fn display_window_revision(&self, privacy_engaged: bool) -> Option<u64> {
        if self.state.display_off_target != 0
            || (privacy_engaged
                && (self.state.excluded_windows.is_empty()
                    || self.state.applied_revision != self.state.revision))
        {
            return None;
        }
        Some(self.state.revision)
    }

    pub fn acknowledge(&mut self, revision: u64) -> bool {
        if revision != self.state.revision {
            return false;
        }
        self.state.applied_revision = revision;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_requires_a_matching_acknowledgement() {
        let now = Instant::now();
        let mut capture = MacPrivacyCapture::default();
        assert_eq!(capture.display_window_revision(false), Some(0));
        capture.publish_covers(vec![7, 9], 3, 0, now);
        let state = capture.snapshot();
        assert_eq!(state.revision, 1);
        assert_eq!(state.excluded_windows, vec![7, 9]);
        assert_eq!(state.cursor_window, 3);
        assert_eq!(state.filter_deadline, Some(now + FILTER_DEADLINE));
        // Privacy engaged: the new filter is not applied yet.
        assert_eq!(capture.display_window_revision(true), None);
        assert!(!capture.acknowledge(0));
        assert!(capture.acknowledge(1));
        assert_eq!(capture.display_window_revision(true), Some(1));
    }

    #[test]
    fn display_off_blocks_every_stream() {
        let now = Instant::now();
        let mut capture = MacPrivacyCapture::default();
        capture.publish_covers(vec![1], 0, 42, now);
        assert!(capture.acknowledge(1));
        assert_eq!(capture.display_window_revision(false), None);
        assert_eq!(capture.display_window_revision(true), None);
        capture.publish_covers(vec![2], 0, 0, now);
        assert_eq!(capture.display_window_revision(true), None);
    }

    #[test]
    fn empty_covers_keep_privacy_closed_but_allow_normal_capture() {
        let now = Instant::now();
        let mut capture = MacPrivacyCapture::default();
        capture.publish_covers(Vec::new(), 0, 0, now);
        assert!(capture.acknowledge(1));
        assert_eq!(capture.display_window_revision(false), Some(1));
        assert_eq!(capture.display_window_revision(true), None);
        capture.invalidate(now);
        assert_eq!(capture.snapshot().revision, 2);
        assert_eq!(capture.display_window_revision(true), None);
        assert!(capture.acknowledge(2));
        assert!(!capture.acknowledge(1));
    }
}
