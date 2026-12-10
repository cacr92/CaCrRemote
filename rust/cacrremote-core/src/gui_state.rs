//! Small runtime state machines from `apps/desktop/src/gui/runtime/`.
//!
//! These are presentation and coordination states with no platform calls:
//! host IP policy, disconnect locking, latency smoothing, device presence,
//! preview frame-rate acknowledgement, cursor feedback and resolution changes.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use cacrremote_wire::cursor::CursorState;
use cacrremote_wire::display_resolution::{
    supports_display_resolution, DisplayResolutionChange, DisplayResolutionInfo,
    DisplayResolutionPreference, MAX_RESOLUTION_DISPLAYS,
};
use cacrremote_wire::preview_subscription::PreviewSubscription;

/// Frontend state for the authenticated Windows host IPC. A request does not
/// change the confirmed policy; after an interrupted request, the detached ID
/// viewer fallback is suppressed until the actual host state is reported.
#[derive(Debug, Default)]
pub struct HostIpPolicy {
    state: HostIpState,
    target: Option<bool>,
    target_ip_enabled: bool,
    uncertain: bool,
    request: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum HostIpState {
    #[default]
    Detached,
    IdAllowed,
    Draining,
    IpOnly,
    Failed,
}

impl HostIpPolicy {
    pub fn ready(&self) -> bool {
        !matches!(self.state, HostIpState::Detached | HostIpState::Draining) && !self.pending()
    }

    pub fn pending(&self) -> bool {
        self.target.is_some()
    }

    pub fn has_report(&self) -> bool {
        self.state != HostIpState::Detached
    }

    pub fn confirmed_only(&self) -> bool {
        self.state == HostIpState::IpOnly && !self.pending()
    }

    pub fn blocks_id_viewer(&self, committed_only: bool) -> bool {
        (self.pending() && (self.target == Some(true) || self.state != HostIpState::IdAllowed))
            || self.uncertain
            || committed_only
    }

    pub fn begin(&mut self, only: bool, enable_ip: bool) -> Option<u64> {
        if !self.ready() {
            return None;
        }
        self.target = Some(only);
        self.target_ip_enabled = enable_ip;
        self.request = self.request.wrapping_add(1);
        Some(self.request)
    }

    pub fn report(&mut self, stopped: Option<bool>, cleanup_failed: bool, enable_ip: Option<bool>) {
        self.state = match (stopped, cleanup_failed) {
            (Some(true), _) => HostIpState::IpOnly,
            (Some(false), _) => HostIpState::IdAllowed,
            (None, true) => HostIpState::Failed,
            (None, false) => HostIpState::Draining,
        };
        // A failed drain still has a durable IP-only policy. Allow an explicit
        // restore once the reported target matches the pending request.
        if self.state != HostIpState::Draining
            && self.target == Some(stopped.unwrap_or(true))
            && enable_ip == Some(self.target_ip_enabled)
        {
            self.target = None;
        }
        self.uncertain = false;
    }

    pub fn reject(&mut self, request: u64) -> bool {
        if self.target.is_none() || request != self.request {
            return false;
        }
        self.target = None;
        true
    }

    pub fn detach(&mut self) -> bool {
        let interrupted = self.pending();
        self.uncertain |=
            interrupted && (self.target == Some(true) || self.state != HostIpState::IdAllowed);
        self.target = None;
        self.state = HostIpState::Detached;
        interrupted
    }
}

/// Only incoming sessions that reached Connected can request a lock; terminal
/// callbacks may repeat.
#[derive(Debug, Default)]
pub struct DisconnectLockPolicy {
    controllers: std::collections::HashSet<String>,
    pending: bool,
}

impl DisconnectLockPolicy {
    pub fn connected(&mut self, remote_id: &str) {
        self.controllers.insert(remote_id.to_string());
        self.pending = false;
    }

    pub fn disconnected(&mut self, remote_id: &str, enabled: bool) {
        if self.controllers.remove(remote_id) && self.controllers.is_empty() && enabled {
            self.pending = true;
        }
    }

    pub fn take_request(&mut self, enabled: bool) -> bool {
        std::mem::take(&mut self.pending) && enabled && self.controllers.is_empty()
    }
}

/// Presentation-only smoothing. The transport's raw RTT remains available for
/// recovery, congestion control and diagnostics. A missing one-second report
/// does not flicker, but a disconnected/stalled peer cannot leave a stale value.
#[derive(Debug, Default)]
pub struct ConnectionLatencyStats {
    average_ms: Option<f64>,
    updated: Option<Instant>,
}

impl ConnectionLatencyStats {
    pub fn update(&mut self, rtt_ms: f64, now: Instant) {
        if !rtt_ms.is_finite() || !(0.0..=2000.0).contains(&rtt_ms) {
            return;
        }
        if let (Some(average), Some(updated)) = (self.average_ms, self.updated) {
            // A newer valid report must not cause a one-frame unavailable flicker.
            if now < updated {
                return;
            }
            self.average_ms = Some(if self.fresh(now) {
                average + 0.25 * (rtt_ms - average)
            } else {
                rtt_ms
            });
        } else {
            self.average_ms = Some(rtt_ms);
        }
        self.updated = Some(now);
    }

    pub fn get(&self, now: Instant) -> Option<f64> {
        if self.fresh(now) {
            self.average_ms
        } else {
            None
        }
    }

    pub fn reset(&mut self) {
        self.average_ms = None;
    }

    fn fresh(&self, now: Instant) -> bool {
        matches!((self.average_ms, self.updated), (Some(_), Some(updated))
            if now.saturating_duration_since(updated) < Duration::from_secs(3))
    }
}

/// Per-device online presence learned from the signal server; entries expire
/// after 60 seconds and are dropped when the signal connection changes.
#[derive(Debug, Default)]
pub struct DevicePresenceCache {
    signal_connected: bool,
    entries: HashMap<String, (bool, Instant)>,
}

impl DevicePresenceCache {
    pub const MAX_AGE: Duration = Duration::from_secs(60);

    pub fn set_signal_connected(&mut self, connected: bool) {
        // Managed-host heartbeats repeat the current state every 250 ms; they
        // must not discard server presence or refresh its age.
        if self.signal_connected == connected {
            return;
        }
        self.signal_connected = connected;
        self.entries.clear();
    }

    pub fn set_online(&mut self, device_id: &str, online: bool, now: Instant) {
        if self.signal_connected {
            self.entries.insert(device_id.to_string(), (online, now));
        }
    }

    pub fn get_online(&self, device_id: &str, now: Instant) -> Option<bool> {
        let (online, updated_at) = self.entries.get(device_id)?;
        if !self.signal_connected || now.saturating_duration_since(*updated_at) >= Self::MAX_AGE {
            return None;
        }
        Some(*online)
    }

    pub fn is_online(&self, device_id: &str, now: Instant) -> bool {
        self.get_online(device_id, now).unwrap_or(false)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Both settings messages use the same reliable control stream. Either can
/// update the encoder target; only a preview subscription changes the send gate.
#[derive(Debug, Default)]
pub struct ConfirmedVideoFrameRate {
    pending: VecDeque<PendingPreview>,
    last_reply: u32,
    last_accepted: bool,
    encoder_rate: Option<i32>,
    preview_limit: Option<i32>,
}

#[derive(Debug, Clone, Copy)]
struct PendingPreview {
    id: u32,
    fps: i32,
    encoder_rate: i32,
}

impl ConfirmedVideoFrameRate {
    pub fn set_encoder_rate(&mut self, fps: i32) {
        self.encoder_rate = Some(fps);
    }

    pub fn get(&self) -> Option<i32> {
        self.preview_limit.or(self.encoder_rate)
    }

    pub fn preview_sent(&mut self, request: &PreviewSubscription) {
        // A peer may stop replying while resolution and bandwidth requests continue.
        const MAX_PENDING_REPLIES: usize = 64;
        if self.pending.len() == MAX_PENDING_REPLIES {
            self.pending.pop_front();
        }
        self.pending.push_back(PendingPreview {
            id: request.request_id,
            fps: request.fps,
            encoder_rate: request.frame_rate,
        });
    }

    pub fn preview_reply(&mut self, id: u32, accepted: bool) {
        if self.pending.is_empty() {
            return;
        }
        if (id.wrapping_sub(self.pending.back().unwrap().id) as i32) > 0 {
            return;
        }
        if self.last_reply != 0 && (id.wrapping_sub(self.last_reply) as i32) <= 0 {
            return;
        }
        self.last_reply = id;
        self.last_accepted = accepted;
        while !self.pending.is_empty()
            && (id.wrapping_sub(self.pending.front().unwrap().id) as i32) > 0
        {
            self.pending.pop_front();
        }
        if self.pending.front().map(|entry| entry.id) != Some(id) {
            // An accepted request older than the retained history has an unknown rate.
            if accepted {
                self.preview_limit = None;
                self.encoder_rate = None;
            }
            return;
        }
        let request = self.pending.pop_front().unwrap();
        if accepted {
            if request.fps > 0 {
                self.set_encoder_rate(request.encoder_rate);
            }
            // 60 selects interactive mode, including 120/144 FPS. Zero pauses video.
            self.preview_limit = if request.fps == 60 {
                None
            } else {
                Some(request.fps)
            };
        }
    }

    pub fn preview_acknowledged(&self, id: u32) -> bool {
        self.last_accepted && self.last_reply == id
    }
}

/// Screen bounds as the desktop reports them; `width`/`height` are derived.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    pub name: String,
    pub is_primary: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
}

impl DisplayInfo {
    pub fn new(name: &str, is_primary: bool, left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            name: name.to_string(),
            is_primary,
            left,
            top,
            right,
            bottom,
            width: right - left,
            height: bottom - top,
        }
    }
}

pub fn reset_cursor_position(state: &mut CursorState) {
    state.position_update = true;
    state.position_valid = false;
    state.x = 0.5;
    state.y = 0.5;
    state.visual_offset_x = 0.0;
    state.visual_offset_y = 0.0;
    state.display_id = -1;
}

/// Map a screen coordinate to normalized feedback on the display that contains
/// it, preferring `preferred_display`.
pub fn normalize_cursor_position(
    screen_x: f64,
    screen_y: f64,
    displays: &[DisplayInfo],
    preferred_display: i32,
    state: &mut CursorState,
) -> bool {
    reset_cursor_position(state);

    let contains = |display: &DisplayInfo| {
        display.width > 0
            && display.height > 0
            && screen_x >= f64::from(display.left)
            && screen_x < f64::from(display.right)
            && screen_y >= f64::from(display.top)
            && screen_y < f64::from(display.bottom)
    };
    let in_range = |index: i32| {
        usize::try_from(index)
            .ok()
            .and_then(|index| displays.get(index))
            .is_some_and(contains)
    };

    let display_id = if in_range(preferred_display) {
        preferred_display
    } else {
        match displays.iter().position(contains) {
            Some(index) => index as i32,
            None => return false,
        }
    };

    let display = &displays[display_id as usize];
    // Screen coordinates describe a continuous rectangle with an exclusive
    // right/bottom edge; using the full extent keeps feedback the exact inverse
    // of normalized input instead of accumulating a one-pixel edge convention.
    let horizontal_extent = f64::from(display.width.max(1));
    let vertical_extent = f64::from(display.height.max(1));
    state.position_valid = true;
    state.x = ((screen_x - f64::from(display.left)) / horizontal_extent).clamp(0.0, 1.0) as f32;
    state.y = ((screen_y - f64::from(display.top)) / vertical_extent).clamp(0.0, 1.0) as f32;
    state.display_id = display_id;
    true
}

/// The current selection always comes from the host, never from an
/// unacknowledged request.
#[derive(Debug, Default)]
pub struct DisplayResolutionState {
    pub displays: Vec<DisplayResolutionInfo>,
    pub requested: DisplayResolutionChange,
    pub pending: bool,
    pub failed: bool,
    pub request_tick: u64,
}

impl DisplayResolutionState {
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
            let next = self.requested.request_id.wrapping_add(1);
            self.requested = DisplayResolutionChange {
                display_id: display.display_id,
                display_key: display.display_key.clone(),
                resolution: selection.resolution,
                request_id: if next == 0 { 1 } else { next },
                accepted: false,
            };
            self.pending = true;
            self.failed = false;
            self.request_tick = now;
            return true;
        }
        false
    }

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
        if self.pending && now - self.request_tick >= 10_000 {
            self.pending = false;
            self.failed = true;
        }
    }
}

/// Application-thread restoration state. Each callback owns the original
/// native display mode, so restoration does not depend on capture still running
/// or on slot order.
#[derive(Default)]
pub struct DisplayResolutionRestoration {
    originals: BTreeMap<String, Box<dyn FnMut() -> bool>>,
}

impl DisplayResolutionRestoration {
    /// Capture the original mode before changing anything; a failed change
    /// rolls back. Subsequent requests for the same key never replace the
    /// baseline.
    pub fn apply(
        &mut self,
        key: &str,
        capture: impl FnOnce() -> Option<Box<dyn FnMut() -> bool>>,
        change: impl FnOnce() -> bool,
    ) -> bool {
        if self.originals.contains_key(key) {
            return change();
        }
        if self.originals.len() >= MAX_RESOLUTION_DISPLAYS {
            return false;
        }
        let Some(restore) = capture() else {
            return false;
        };
        self.originals.insert(key.to_string(), restore);
        let accepted = change();
        if !accepted {
            let restored = self.originals.get_mut(key).is_some_and(|restore| restore());
            if restored {
                self.originals.remove(key);
            }
        }
        accepted
    }

    pub fn restore_all(&mut self) -> bool {
        self.originals.retain(|_, restore| !restore());
        self.originals.is_empty()
    }

    pub fn empty(&self) -> bool {
        self.originals.is_empty()
    }
}

/// Initial host information can arrive before Connected. Consume it only once
/// per connection, and let legacy controllers without metadata start after a
/// bounded wait. Late metadata can still apply the remembered selection.
#[derive(Debug, Default)]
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
        self.deadline = now + 2000;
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
    use super::{
        normalize_cursor_position, ConfirmedVideoFrameRate, ConnectionLatencyStats,
        DevicePresenceCache, DisconnectLockPolicy, DisplayInfo, DisplayResolutionStartup,
        DisplayResolutionState, HostIpPolicy,
    };
    use cacrremote_wire::cursor::CursorState;
    use cacrremote_wire::display_resolution::{
        DisplayResolution, DisplayResolutionChange, DisplayResolutionInfo,
    };
    use cacrremote_wire::preview_subscription::PreviewSubscription;
    use std::time::{Duration, Instant};

    #[test]
    fn host_ip_policy_tracks_the_confirmed_host_state() {
        let mut policy = HostIpPolicy::default();
        assert!(!policy.ready());
        assert!(!policy.has_report());
        // Nothing is known yet, so neither an uncertain nor a committed block.
        assert!(!policy.blocks_id_viewer(false));
        assert!(policy.blocks_id_viewer(true));

        // A detached policy has no confirmed state, so it cannot start a request.
        assert_eq!(policy.begin(true, false), None);
        policy.report(Some(false), false, Some(true));
        assert!(policy.ready());
        assert!(policy.has_report());

        let request = policy.begin(true, false).unwrap();
        assert!(policy.pending());
        assert!(policy.blocks_id_viewer(false));
        assert_eq!(policy.begin(false, true), None);

        policy.report(Some(true), false, Some(false));
        assert!(!policy.pending());
        assert!(policy.confirmed_only());
        assert!(policy.ready());
        assert_eq!(request, 1);

        assert!(policy.begin(false, true).is_some());
        assert_eq!(policy.begin(false, true), None);
        // The failed drain keeps the unmatched target, so a retry is still pending.
        policy.report(None, true, None);
        assert!(!policy.ready());
        assert!(policy.pending());
        assert!(policy.has_report());
    }

    #[test]
    fn host_ip_policy_rejects_and_detaches_safely() {
        let mut policy = HostIpPolicy::default();
        policy.report(Some(false), false, Some(true));
        let request = policy.begin(true, true).unwrap();
        assert!(!policy.reject(request + 1));
        assert!(policy.reject(request));
        assert!(!policy.pending());

        let request = policy.begin(true, true).unwrap();
        assert!(policy.detach());
        assert!(!policy.reject(request));
        assert!(!policy.ready());
        assert!(policy.blocks_id_viewer(false));
    }

    #[test]
    fn disconnect_lock_requests_once_after_the_last_session() {
        let mut policy = DisconnectLockPolicy::default();
        policy.connected("a");
        policy.connected("b");
        policy.disconnected("a", true);
        assert!(!policy.take_request(true));
        policy.disconnected("b", false);
        assert!(!policy.take_request(true));
        policy.connected("c");
        policy.disconnected("c", true);
        assert!(policy.take_request(true));
        assert!(!policy.take_request(true));
        policy.connected("d");
        policy.disconnected("d", true);
        assert!(!policy.take_request(false));
        assert!(!policy.take_request(true));
    }

    #[test]
    fn latency_smooths_and_expires() {
        let mut stats = ConnectionLatencyStats::default();
        let start = Instant::now();
        assert_eq!(stats.get(start), None);
        stats.update(100.0, start);
        assert_eq!(stats.get(start), Some(100.0));
        stats.update(200.0, start + Duration::from_secs(1));
        assert_eq!(stats.get(start + Duration::from_secs(1)), Some(125.0));
        // Out-of-order reports are ignored.
        stats.update(400.0, start);
        assert_eq!(stats.get(start + Duration::from_secs(2)), Some(125.0));
        // Invalid values are ignored.
        stats.update(f64::NAN, start + Duration::from_secs(2));
        stats.update(-1.0, start + Duration::from_secs(2));
        assert_eq!(stats.get(start + Duration::from_secs(2)), Some(125.0));
        // A stale value disappears, and the next report starts over.
        let later = start + Duration::from_secs(4);
        assert_eq!(stats.get(later), None);
        stats.update(300.0, later);
        assert_eq!(stats.get(later), Some(300.0));
        stats.reset();
        assert_eq!(stats.get(later), None);
    }

    #[test]
    fn presence_cache_expires_and_clears_on_signal_changes() {
        let mut cache = DevicePresenceCache::default();
        let start = Instant::now();
        cache.set_online("laptop", true, start);
        assert_eq!(cache.get_online("laptop", start), None);

        cache.set_signal_connected(true);
        cache.set_online("laptop", true, start);
        cache.set_online("phone", false, start);
        assert_eq!(cache.get_online("laptop", start), Some(true));
        assert!(!cache.is_online("phone", start));
        assert!(!cache.is_online("unknown", start));

        let almost = start + DevicePresenceCache::MAX_AGE - Duration::from_millis(1);
        assert_eq!(cache.get_online("laptop", almost), Some(true));
        let expired = start + DevicePresenceCache::MAX_AGE;
        assert_eq!(cache.get_online("laptop", expired), None);

        // Repeated heartbeats keep entries; an actual transition clears them.
        cache.set_online("laptop", true, start + Duration::from_secs(10));
        cache.set_signal_connected(true);
        assert!(cache.is_online("laptop", start + Duration::from_secs(10)));
        cache.set_signal_connected(false);
        assert!(!cache.is_online("laptop", start + Duration::from_secs(10)));
        cache.clear();
    }

    fn preview(id: u32, fps: i32, frame_rate: i32) -> PreviewSubscription {
        PreviewSubscription {
            request_id: id,
            fps,
            frame_rate,
            ..PreviewSubscription::default()
        }
    }

    #[test]
    fn preview_replies_confirm_the_encoder_rate() {
        let mut rate = ConfirmedVideoFrameRate::default();
        rate.set_encoder_rate(30);
        assert_eq!(rate.get(), Some(30));

        rate.preview_sent(&preview(1, 15, 15));
        rate.preview_reply(1, true);
        assert_eq!(rate.get(), Some(15));
        assert!(rate.preview_acknowledged(1));

        // Interactive preview (60) keeps the encoder target.
        rate.preview_sent(&preview(2, 60, 60));
        rate.preview_reply(2, true);
        assert_eq!(rate.get(), Some(60));

        // Rejected preview leaves the previous limit.
        rate.preview_sent(&preview(3, 8, 8));
        rate.preview_reply(3, false);
        assert_eq!(rate.get(), Some(60));
        assert!(!rate.preview_acknowledged(3));

        // Zero pauses the preview.
        rate.preview_sent(&preview(4, 0, 30));
        rate.preview_reply(4, true);
        assert_eq!(rate.get(), Some(0));
    }

    #[test]
    fn preview_replies_ignore_stale_and_unknown_requests() {
        let mut rate = ConfirmedVideoFrameRate::default();
        rate.set_encoder_rate(30);
        rate.preview_sent(&preview(5, 15, 15));
        rate.preview_sent(&preview(6, 20, 20));
        rate.preview_reply(6, true);
        assert_eq!(rate.get(), Some(20));
        // Older replies are ignored.
        rate.preview_reply(5, true);
        assert_eq!(rate.get(), Some(20));
        // Duplicate reply is ignored.
        rate.preview_reply(6, false);
        assert_eq!(rate.get(), Some(20));
        // Reply with no pending request at all.
        rate.preview_reply(99, true);
        assert_eq!(rate.get(), Some(20));
    }

    #[test]
    fn preview_history_is_bounded() {
        let mut rate = ConfirmedVideoFrameRate::default();
        for id in 1..=70 {
            rate.preview_sent(&preview(id, 15, 15));
        }
        // The oldest request is gone, so an accepted reply cannot invent a rate.
        rate.preview_reply(1, true);
        assert_eq!(rate.get(), None);
        rate.preview_sent(&preview(71, 15, 25));
        rate.preview_reply(71, true);
        assert_eq!(rate.get(), Some(15));
    }

    fn display(name: &str, left: i32, top: i32, right: i32, bottom: i32) -> DisplayInfo {
        DisplayInfo::new(name, false, left, top, right, bottom)
    }

    #[test]
    fn cursor_position_prefers_and_falls_back_to_the_containing_display() {
        let displays = [
            display("left", 0, 0, 1920, 1080),
            display("right", 1920, 0, 3840, 1080),
        ];
        let mut state = CursorState::default();
        assert!(normalize_cursor_position(
            2880.0, 540.0, &displays, 1, &mut state
        ));
        assert!(state.position_valid);
        assert_eq!(state.display_id, 1);
        assert!((state.x - 0.5).abs() < f32::EPSILON);
        assert!((state.y - 0.5).abs() < f32::EPSILON);

        // A stale preferred display falls back to whichever display contains it.
        assert!(normalize_cursor_position(
            960.0, 540.0, &displays, 7, &mut state
        ));
        assert_eq!(state.display_id, 0);
        assert_eq!(state.x, 0.5);

        // Exclusive right/bottom edge belongs to the next display.
        assert!(normalize_cursor_position(
            1920.0, 0.0, &displays, 0, &mut state
        ));
        assert_eq!(state.display_id, 1);
        assert_eq!(state.x, 0.0);
    }

    #[test]
    fn cursor_position_resets_when_nothing_contains_the_point() {
        let displays = [display("left", 0, 0, 1920, 1080)];
        let mut state = CursorState {
            visible: true,
            x: 0.8,
            y: 0.8,
            display_id: 3,
            ..CursorState::default()
        };
        assert!(!normalize_cursor_position(
            2000.0, 100.0, &displays, 0, &mut state
        ));
        assert!(!state.position_valid);
        assert_eq!((state.x, state.y), (0.5, 0.5));
        assert_eq!(state.display_id, -1);
        assert!(state.position_update);
        assert!(state.visible);
    }

    fn resolution_info(id: i32, key: &str, width: i32, height: i32) -> DisplayResolutionInfo {
        DisplayResolutionInfo {
            display_id: id,
            display_key: key.to_string(),
            current: DisplayResolution { width, height },
            modes: vec![
                DisplayResolution { width, height },
                DisplayResolution {
                    width: 2560,
                    height: 1440,
                },
            ],
            pixel_size: None,
        }
    }

    fn selection(id: i32, key: &str, width: i32, height: i32) -> DisplayResolutionChange {
        DisplayResolutionChange {
            display_id: id,
            display_key: key.to_string(),
            resolution: DisplayResolution { width, height },
            request_id: 0,
            accepted: false,
        }
    }

    #[test]
    fn resolution_state_waits_for_a_matching_acknowledgement() {
        let mut state = DisplayResolutionState {
            displays: vec![resolution_info(1, "screen-a", 1920, 1080)],
            ..DisplayResolutionState::default()
        };
        assert!(!state.begin(&selection(1, "screen-a", 1920, 1080), 0));
        assert!(!state.begin(&selection(2, "screen-a", 2560, 1440), 0));
        assert!(!state.begin(&selection(1, "other", 2560, 1440), 0));
        assert!(state.begin(&selection(1, "screen-a", 2560, 1440), 100));
        assert!(state.pending);
        assert_eq!(state.requested.request_id, 1);
        assert!(!state.begin(&selection(1, "screen-a", 2560, 1440), 100));

        let actual = vec![resolution_info(1, "screen-a", 2560, 1440)];
        let mut wrong = state.requested.clone();
        wrong.request_id = 9;
        assert_eq!(state.complete(&wrong, actual.clone()), None);
        assert!(state.pending);

        let mut reply = state.requested.clone();
        reply.accepted = true;
        let preference = state.complete(&reply, actual).unwrap();
        assert_eq!(preference.display_key, "screen-a");
        assert!(!state.pending);
        assert!(!state.failed);
    }

    #[test]
    fn resolution_state_fails_when_the_host_did_not_apply_it() {
        let mut state = DisplayResolutionState {
            displays: vec![resolution_info(1, "screen-a", 1920, 1080)],
            ..DisplayResolutionState::default()
        };
        assert!(state.begin(&selection(1, "screen-a", 2560, 1440), 0));
        let mut reply = state.requested.clone();
        reply.accepted = false;
        assert_eq!(
            state.complete(&reply, vec![resolution_info(1, "screen-a", 1920, 1080)]),
            None
        );
        assert!(state.failed);

        assert!(state.begin(&selection(1, "screen-a", 2560, 1440), 1));
        state.expire(10_001);
        assert!(!state.pending);
        assert!(state.failed);
    }

    #[test]
    fn resolution_startup_allows_legacy_controllers_after_the_deadline() {
        let mut startup = DisplayResolutionStartup::default();
        startup.begin(100);
        assert!(!startup.ready(100));
        assert!(startup.ready(2100));
        startup.begin(5000);
        assert_eq!(startup.deadline, 2100);

        startup.receive(vec![
            cacrremote_wire::display_resolution::DisplayResolutionPreference {
                display_key: "screen-a".to_string(),
                resolution: DisplayResolution {
                    width: 1920,
                    height: 1080,
                },
                pixel_size: None,
            },
        ]);
        assert!(startup.needs_apply());
        startup.receive(Vec::new());
        assert_eq!(startup.preferences.len(), 1);
        startup.applied = true;
        assert!(!startup.needs_apply());
        assert!(startup.ready(0));
    }

    #[test]
    fn restoration_captures_once_and_restores_every_display() {
        use super::DisplayResolutionRestoration;
        use std::cell::Cell;
        use std::rc::Rc;

        let captures = Rc::new(Cell::new(0));
        let restores = Rc::new(Cell::new(0));
        let mut restoration = DisplayResolutionRestoration::default();
        for key in ["a", "b"] {
            let captures = Rc::clone(&captures);
            let restores = Rc::clone(&restores);
            assert!(restoration.apply(
                key,
                || {
                    captures.set(captures.get() + 1);
                    Some(Box::new(move || {
                        restores.set(restores.get() + 1);
                        true
                    }) as Box<dyn FnMut() -> bool>)
                },
                || true,
            ));
        }
        assert_eq!(captures.get(), 2);
        // A second change for a live key reuses the saved baseline.
        assert!(restoration.apply("a", || unreachable!(), || true));
        assert_eq!(captures.get(), 2);
        assert!(!restoration.empty());
        assert!(restoration.restore_all());
        assert_eq!(restores.get(), 2);
        assert!(restoration.empty());
    }

    #[test]
    fn restoration_rolls_back_a_failed_change() {
        use super::DisplayResolutionRestoration;
        use std::cell::Cell;
        use std::rc::Rc;

        let restores = Rc::new(Cell::new(0));
        let mut restoration = DisplayResolutionRestoration::default();
        let restores_for_restore = Rc::clone(&restores);
        assert!(!restoration.apply(
            "a",
            || Some(Box::new(move || {
                restores_for_restore.set(restores_for_restore.get() + 1);
                true
            }) as Box<dyn FnMut() -> bool>),
            || false,
        ));
        assert_eq!(restores.get(), 1);
        assert!(restoration.empty());

        // When the native rollback itself fails, keep the baseline for retry.
        let mut restoration = DisplayResolutionRestoration::default();
        assert!(!restoration.apply(
            "a",
            || Some(Box::new(|| false) as Box<dyn FnMut() -> bool>),
            || false,
        ));
        assert!(!restoration.empty());
        // A restore that keeps failing stays queued for the next attempt.
        assert!(!restoration.restore_all());
        assert!(!restoration.empty());
    }

    #[test]
    fn restoration_respects_the_display_limit() {
        use super::DisplayResolutionRestoration;
        let mut restoration = DisplayResolutionRestoration::default();
        for index in 0..super::MAX_RESOLUTION_DISPLAYS {
            assert!(restoration.apply(
                &index.to_string(),
                || Some(Box::new(|| true) as Box<dyn FnMut() -> bool>),
                || true,
            ));
        }
        assert!(!restoration.apply(
            "overflow",
            || Some(Box::new(|| true) as Box<dyn FnMut() -> bool>),
            || true,
        ));
        assert!(restoration.restore_all());
    }
}
