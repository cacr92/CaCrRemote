//! `gui/runtime/preview_subscriptions.h`: per-peer preview cadence.
//!
//! Network callbacks and the capture callback share one table. Legacy peers
//! have no entry and keep receiving the normal interactive stream.
//!
//! shortcut: the mutex stays inside the type like the C++ original because
//! both callbacks reach it; a Tauri state wrapper does not need its own.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cacrremote_wire::preview_subscription::PreviewSubscription;

const DEFAULT_CAPTURE_RATE: i32 = 30;
const INTERACTIVE_CAPTURE_RATE: i32 = 60;

#[derive(Default)]
struct State {
    request: PreviewSubscription,
    /// Per-stream deadline; `None` means this stream has not sent a frame yet.
    next: BTreeMap<String, Instant>,
}

#[derive(Default)]
struct Inner {
    legacy_audio: BTreeMap<String, bool>,
    states: BTreeMap<String, State>,
    frame_rates: BTreeMap<String, i32>,
}

#[derive(Default)]
pub struct PreviewSubscriptions {
    inner: Mutex<Inner>,
}

impl PreviewSubscriptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, id: &str) -> Option<PreviewSubscription> {
        let inner = self.inner.lock().ok()?;
        inner.states.get(id).map(|state| state.request.clone())
    }

    /// Accept a request only when its id is newer; `false` keeps the old one.
    pub fn set(&self, id: &str, request: &PreviewSubscription) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        if let Some(state) = inner.states.get(id) {
            if !request.is_newer_than(&state.request) {
                return false;
            }
        }
        let state = inner.states.entry(id.to_string()).or_default();
        if state.request.fps != request.fps {
            state.next.clear();
        }
        state.request = request.clone();
        if request.fps > 0 {
            inner.frame_rates.insert(id.to_string(), request.frame_rate);
        }
        true
    }

    pub fn set_video_frame_rate(&self, id: &str, fps: i32) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.frame_rates.insert(id.to_string(), fps);
        }
    }

    /// Share the highest interactive request. Legacy controllers expect 60 FPS.
    pub fn capture_frame_rate(&self, connected: &[String]) -> i32 {
        let Ok(inner) = self.inner.lock() else {
            return DEFAULT_CAPTURE_RATE;
        };
        let mut highest = DEFAULT_CAPTURE_RATE;
        for id in connected {
            match inner.states.get(id) {
                Some(state) if state.request.fps < 60 => continue,
                _ => {}
            }
            let rate = inner
                .frame_rates
                .get(id)
                .copied()
                .unwrap_or(INTERACTIVE_CAPTURE_RATE);
            highest = highest.max(rate);
        }
        highest
    }

    pub fn set_legacy_audio(&self, id: &str, enabled: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.legacy_audio.insert(id.to_string(), enabled);
        }
    }

    /// A live command, including an explicit mute, can precede the host snapshot.
    pub fn restore_legacy_audio(&self, id: &str, enabled: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.legacy_audio.entry(id.to_string()).or_insert(enabled);
        }
    }

    pub fn wants_audio(&self, connected: &[String]) -> bool {
        let Ok(inner) = self.inner.lock() else {
            return false;
        };
        connected.iter().any(|id| match inner.states.get(id) {
            Some(state) => state.request.audio,
            None => inner.legacy_audio.get(id).copied().unwrap_or(false),
        })
    }

    pub fn wants_video(&self, connected: &[String]) -> bool {
        let Ok(inner) = self.inner.lock() else {
            return false;
        };
        connected.iter().any(|id| {
            inner
                .states
                .get(id)
                .map_or(true, |state| state.request.fps > 0)
        })
    }

    /// Limits preview cadence only; MiniRTC owns pause/resume.
    pub fn should_send(&self, id: &str, now: Instant, stream: &str) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return true;
        };
        let Some(state) = inner.states.get_mut(id) else {
            return true;
        };
        if state.request.fps == 0 {
            return true;
        }
        // Interactive streams use the encoder's own cadence.
        if state.request.fps == 60 {
            return true;
        }
        let next = state.next.get(stream).copied();
        if state.request.fps == 15 {
            // Keep a stable 15 FPS deadline across capture jitter.
            let interval = Duration::from_nanos(1_000_000_000 / 15);
            if let Some(next) = next {
                if now + Duration::from_millis(1) < next {
                    return false;
                }
            }
            let deadline = match next {
                None => now + interval,
                Some(next) if now.duration_since(next) > interval => now + interval,
                Some(next) => next + interval,
            };
            state.next.insert(stream.to_string(), deadline);
            return true;
        }
        if let Some(next) = next {
            if now < next {
                return false;
            }
        }
        state.next.insert(
            stream.to_string(),
            now + Duration::from_millis(1000 / state.request.fps as u64),
        );
        true
    }

    pub fn remove(&self, id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.states.remove(id);
            inner.frame_rates.remove(id);
            inner.legacy_audio.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PreviewSubscriptions;
    use cacrremote_wire::preview_subscription::PreviewSubscription;
    use std::time::{Duration, Instant};

    fn subscription(request_id: u32, fps: i32, audio: bool) -> PreviewSubscription {
        PreviewSubscription {
            request_id,
            fps,
            frame_rate: 30,
            audio,
            version: 1,
            ..PreviewSubscription::default()
        }
    }

    #[test]
    fn only_newer_requests_replace_the_subscription() {
        let subscriptions = PreviewSubscriptions::new();
        assert!(subscriptions.set("peer", &subscription(2, 15, true)));
        assert!(!subscriptions.set("peer", &subscription(2, 60, false)));
        assert!(!subscriptions.set("peer", &subscription(1, 60, false)));
        let current = subscriptions.get("peer").unwrap();
        assert_eq!(current.fps, 15);
        assert!(current.audio);
        // Wrapping comparison still accepts a genuinely newer id.
        assert!(subscriptions.set("peer", &subscription(3, 60, false)));
        assert_eq!(subscriptions.get("peer").unwrap().fps, 60);
        assert_eq!(subscriptions.get("absent"), None);
    }

    #[test]
    fn capture_rate_defaults_to_interactive_and_ignores_previews() {
        let subscriptions = PreviewSubscriptions::new();
        assert_eq!(
            subscriptions.capture_frame_rate(&["legacy".to_string()]),
            60
        );
        subscriptions.set("preview", &subscription(1, 15, false));
        assert_eq!(
            subscriptions.capture_frame_rate(&["preview".to_string()]),
            30
        );
        subscriptions.set_video_frame_rate("preview", 120);
        // The preview is sparse, so its rate is not shared with capture.
        assert_eq!(
            subscriptions.capture_frame_rate(&["preview".to_string()]),
            30
        );
        subscriptions.set("interactive", &subscription(1, 60, false));
        subscriptions.set_video_frame_rate("interactive", 90);
        assert_eq!(
            subscriptions.capture_frame_rate(&["preview".to_string(), "interactive".to_string()]),
            90
        );
    }

    #[test]
    fn audio_and_video_requests_cover_preview_and_legacy_peers() {
        let subscriptions = PreviewSubscriptions::new();
        assert!(!subscriptions.wants_audio(&["legacy".to_string()]));
        assert!(subscriptions.wants_video(&["legacy".to_string()]));
        subscriptions.set_legacy_audio("legacy", true);
        assert!(subscriptions.wants_audio(&["legacy".to_string()]));
        subscriptions.set("preview", &subscription(1, 15, false));
        assert!(!subscriptions.wants_audio(&["preview".to_string()]));
        assert!(subscriptions.wants_video(&["preview".to_string()]));
        subscriptions.set("paused", &subscription(1, 0, false));
        assert!(!subscriptions.wants_video(&["paused".to_string()]));
        // A restored snapshot never overrides a live command.
        subscriptions.restore_legacy_audio("legacy", false);
        assert!(subscriptions.wants_audio(&["legacy".to_string()]));
        subscriptions.remove("legacy");
        assert!(!subscriptions.wants_audio(&["legacy".to_string()]));
    }

    #[test]
    fn preview_cadence_gates_sparse_streams_per_display() {
        let subscriptions = PreviewSubscriptions::new();
        let start = Instant::now();
        // Unknown and interactive peers are never gated.
        assert!(subscriptions.should_send("missing", start, "display-1"));
        subscriptions.set("interactive", &subscription(1, 60, false));
        assert!(subscriptions.should_send("interactive", start, "display-1"));

        subscriptions.set("preview", &subscription(1, 15, false));
        assert!(subscriptions.should_send("preview", start, "display-1"));
        assert!(!subscriptions.should_send(
            "preview",
            start + Duration::from_millis(10),
            "display-1"
        ));
        assert!(subscriptions.should_send(
            "preview",
            start + Duration::from_millis(67),
            "display-1"
        ));
        // Another display has its own budget.
        assert!(subscriptions.should_send("preview", start, "display-2"));

        // Paused streams fall through to MiniRTC's cheap send gate.
        subscriptions.set("preview", &subscription(2, 0, false));
        assert!(subscriptions.should_send(
            "preview",
            start + Duration::from_millis(10),
            "display-1"
        ));
    }

    #[test]
    fn other_preview_rates_use_their_own_interval() {
        let subscriptions = PreviewSubscriptions::new();
        let start = Instant::now();
        subscriptions.set("preview", &subscription(1, 8, false));
        assert!(subscriptions.should_send("preview", start, "display"));
        assert!(!subscriptions.should_send(
            "preview",
            start + Duration::from_millis(100),
            "display"
        ));
        assert!(subscriptions.should_send(
            "preview",
            start + Duration::from_millis(125),
            "display"
        ));
    }
}
