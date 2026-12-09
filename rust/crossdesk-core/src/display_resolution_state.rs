//! Display-resolution request state, from
//! `apps/desktop/src/gui/runtime/display_resolution_state.h`.
//!
//! The host answers a live mode change asynchronously, so each request keeps
//! its id and tick until the status reply arrives or ten seconds pass. The
//! current selection always comes from the host, never from an unacknowledged
//! request.

use crossdesk_wire::display_resolution::{
    supports_display_resolution, DisplayResolutionChange, DisplayResolutionInfo,
    DisplayResolutionPreference,
};

pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
pub const STARTUP_WAIT_MS: u64 = 2_000;

#[derive(Clone, Debug, Default)]
pub struct DisplayResolutionState {
    pub displays: Vec<DisplayResolutionInfo>,
    pub requested: DisplayResolutionChange,
    pub pending: bool,
    pub failed: bool,
    pub request_tick: u64,
}

impl DisplayResolutionState {
    /// Starts a request for `selection`; false when one is already pending, the
    /// selection is not offered, or the display already shows it.
    pub fn begin(&mut self, selection: &DisplayResolutionChange, now: u64) -> bool {
        if self.pending {
            return false;
        }
        for display in &self.displays {
            if !supports_display_resolution(display, selection) {
                continue;
            }
            if display.current == selection.resolution {
                return false;
            }
            let mut next = self.requested.request_id.wrapping_add(1);
            if next == 0 {
                next = 1;
            }
            self.requested = DisplayResolutionChange {
                display_id: display.display_id,
                display_key: display.display_key.clone(),
                resolution: selection.resolution,
                request_id: next,
                accepted: false,
            };
            self.pending = true;
            self.failed = false;
            self.request_tick = now;
            return true;
        }
        false
    }

    /// Consumes the status reply. Returns the new preference only when the
    /// host accepted and the display now reports the requested mode.
    pub fn complete(
        &mut self,
        response: &DisplayResolutionChange,
        actual: Vec<DisplayResolutionInfo>,
    ) -> Option<DisplayResolutionPreference> {
        if response.request_id != self.requested.request_id
            || response.display_id != self.requested.display_id
            || response.display_key != self.requested.display_key
            || response.resolution != self.requested.resolution
        {
            return None;
        }
        self.displays = actual;
        self.pending = false;
        self.failed = !response.accepted;
        if response.accepted {
            let found = self.displays.iter().find(|display| {
                display.display_id == response.display_id
                    && display.display_key == response.display_key
                    && display.current == response.resolution
            });
            if let Some(display) = found {
                return Some(display.current_preference());
            }
            self.failed = true;
        }
        None
    }

    pub fn expire(&mut self, now: u64) {
        if self.pending && now.saturating_sub(self.request_tick) >= REQUEST_TIMEOUT_MS {
            self.pending = false;
            self.failed = true;
        }
    }
}

/// Initial host information can arrive before `Connected`. Consume it only
/// once per connection, and let legacy controllers without metadata start
/// after a bounded wait. Late metadata can still apply the remembered
/// selection.
#[derive(Clone, Debug, Default)]
pub struct DisplayResolutionStartup {
    pub connected: bool,
    pub received: bool,
    pub applied: bool,
    pub deadline: u64,
    pub preferences: Vec<DisplayResolutionPreference>,
}

impl DisplayResolutionStartup {
    pub fn begin(&mut self, now: u64) {
        if self.connected {
            return;
        }
        self.connected = true;
        self.deadline = now + STARTUP_WAIT_MS;
    }

    pub fn receive(&mut self, values: Vec<DisplayResolutionPreference>) {
        if self.received {
            return;
        }
        self.preferences = values;
        self.received = true;
    }

    pub fn needs_apply(&self) -> bool {
        self.connected && self.received && !self.applied
    }

    pub fn ready(&self, now: u64) -> bool {
        !self.connected || self.applied || (!self.received && now >= self.deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdesk_wire::display_resolution::DisplayResolution;

    fn res(width: i32, height: i32) -> DisplayResolution {
        DisplayResolution { width, height }
    }

    fn display(id: i32, key: &str, current: (i32, i32)) -> DisplayResolutionInfo {
        DisplayResolutionInfo {
            display_id: id,
            display_key: key.to_string(),
            current: res(current.0, current.1),
            modes: vec![res(1920, 1080), res(2560, 1440)],
            pixel_size: None,
        }
    }

    fn change(id: i32, key: &str, resolution: (i32, i32)) -> DisplayResolutionChange {
        DisplayResolutionChange {
            display_id: id,
            display_key: key.to_string(),
            resolution: res(resolution.0, resolution.1),
            request_id: 0,
            accepted: false,
        }
    }

    #[test]
    fn begin_rejects_pending_unsupported_and_current_selections() {
        let mut state = DisplayResolutionState {
            displays: vec![display(1, "a", (1920, 1080)), display(2, "b", (1920, 1080))],
            ..Default::default()
        };
        assert!(!state.begin(&change(9, "x", (1920, 1080)), 10));
        assert!(!state.begin(&change(1, "a", (1920, 1080)), 10));
        assert!(!state.begin(&change(1, "a", (800, 600)), 10));

        assert!(state.begin(&change(2, "b", (2560, 1440)), 10));
        assert_eq!(state.requested.request_id, 1);
        assert!(state.pending);
        assert_eq!(state.request_tick, 10);
        assert!(!state.begin(&change(1, "a", (2560, 1440)), 20));
        assert_eq!(state.requested.request_id, 1);
    }

    #[test]
    fn request_ids_skip_zero_after_wrapping() {
        let mut state = DisplayResolutionState {
            displays: vec![display(1, "a", (1920, 1080))],
            requested: DisplayResolutionChange {
                request_id: u32::MAX,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(state.begin(&change(1, "a", (2560, 1440)), 0));
        assert_eq!(state.requested.request_id, 1);
    }

    #[test]
    fn complete_matches_the_pending_request_and_reports_the_new_preference() {
        let mut state = DisplayResolutionState {
            displays: vec![display(1, "a", (1920, 1080))],
            ..Default::default()
        };
        assert!(state.begin(&change(1, "a", (2560, 1440)), 5));

        let mut reply = change(1, "a", (2560, 1440));
        reply.request_id = 2;
        assert!(state.complete(&reply, Vec::new()).is_none());
        reply.request_id = 1;
        reply.accepted = true;

        let actual = vec![display(1, "a", (2560, 1440))];
        let preference = state
            .complete(&reply, actual.clone())
            .expect("accepted preference");
        assert_eq!(preference.display_key, "a");
        assert_eq!(preference.resolution, res(2560, 1440));
        assert!(!state.pending);
        assert!(!state.failed);
        assert_eq!(state.displays, actual);
    }

    #[test]
    fn mismatched_or_unapplied_replies_leave_the_request_failed() {
        let mut state = DisplayResolutionState {
            displays: vec![display(1, "a", (1920, 1080))],
            ..Default::default()
        };
        assert!(state.begin(&change(1, "a", (2560, 1440)), 0));

        let mut other_display = change(2, "a", (2560, 1440));
        other_display.request_id = 1;
        assert!(state.complete(&other_display, Vec::new()).is_none());
        assert!(state.pending);

        let mut rejected = change(1, "a", (2560, 1440));
        rejected.request_id = 1;
        assert!(state.complete(&rejected, Vec::new()).is_none());
        assert!(!state.pending);
        assert!(state.failed);

        // Accepted, but the host still reports the old mode: a failed change.
        let mut accepted = rejected.clone();
        accepted.accepted = true;
        state.failed = false;
        state.pending = true;
        assert!(state
            .complete(&accepted, vec![display(1, "a", (1920, 1080))])
            .is_none());
        assert!(state.failed);
    }

    #[test]
    fn requests_expire_ten_seconds_after_begin() {
        let mut state = DisplayResolutionState {
            displays: vec![display(1, "a", (1920, 1080))],
            ..Default::default()
        };
        assert!(state.begin(&change(1, "a", (2560, 1440)), 100));
        state.expire(10_099);
        assert!(state.pending);
        state.expire(10_100);
        assert!(!state.pending);
        assert!(state.failed);
    }

    #[test]
    fn startup_consumes_metadata_once_and_starts_without_it_after_the_deadline() {
        let mut startup = DisplayResolutionStartup::default();
        assert!(startup.ready(0));
        startup.begin(100);
        startup.begin(200);
        assert_eq!(startup.deadline, 2_100);
        assert!(!startup.needs_apply());
        assert!(!startup.ready(2_099));

        startup.receive(vec![DisplayResolutionPreference {
            display_key: "a".into(),
            resolution: res(1920, 1080),
            pixel_size: None,
        }]);
        startup.receive(Vec::new());
        assert_eq!(startup.preferences.len(), 1);
        assert!(startup.needs_apply());
        assert!(!startup.ready(9_999));

        startup.applied = true;
        assert!(!startup.needs_apply());
        assert!(startup.ready(9_999));

        // Without metadata the bounded wait still lets capture start.
        let mut legacy = DisplayResolutionStartup::default();
        legacy.begin(0);
        assert!(legacy.ready(2_000));
    }
}
