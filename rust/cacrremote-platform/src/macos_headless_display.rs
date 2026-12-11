//! macOS headless virtual display, from
//! `apps/desktop/src/platform/macos/virtual_display/headless_display.mm`.
//!
//! A monitorless Mac can report a synthetic 1080p output instead of an empty
//! list. While no real output is online the host creates its own
//! `CGVirtualDisplay` so controllers still see a capturable desktop. Creation
//! is shared with the privacy desktop (`macos_privacy_display`).

use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMode,
    CGDisplayModelNumber, CGDisplayVendorNumber,
};

use crate::macos_privacy_display::{create_virtual_display, online_displays};
use crate::macos_resolution::set_display_refresh_rate;

/// The system's synthetic output on a monitorless Mac (`'unkn'`/`'virt'`).
const PLACEHOLDER_VENDOR: u64 = 0x756e_6b6e;
const PLACEHOLDER_MODEL: u64 = 0x7669_7274;
/// `create_virtual_display` identity: serial 1 is the headless display, serial
/// 2 belongs to the privacy desktop.
const HEADLESS_SERIAL: u64 = 1;

const CHECK_INTERVAL: Duration = Duration::from_secs(2);
const FAILED_ATTEMPT_INTERVAL: Duration = Duration::from_secs(8);
const RETIRE_DELAY: Duration = Duration::from_millis(2500);
const DEFAULT_REFRESH: u32 = 60;

/// Ownership of the `CGVirtualDisplay`; it is never messaged after creation.
struct OwnedDisplay(
    #[expect(dead_code, reason = "held only for its Release on drop")] Retained<AnyObject>,
);

// SAFETY: the display is only retained and released through this handle, and
// Objective-C reference counting is thread-safe; the host keeps it in a mutex.
unsafe impl Send for OwnedDisplay {}

/// The display CaCrRemote owns while the Mac has no real output.
#[derive(Default)]
pub struct HeadlessDisplay {
    owned: Option<(CGDirectDisplayID, OwnedDisplay)>,
    /// Recently created displays wait out `RETIRE_DELAY` before release so a
    /// rapid settings toggle cannot tear one down mid-registration.
    retiring: Vec<(Instant, OwnedDisplay)>,
    next_check: Option<Instant>,
    release_after: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Keep,
    Retire,
    Create,
}

/// The C++ `Update` policy, separated from the CoreGraphics calls.
fn plan(
    enabled: bool,
    capturing: bool,
    has_owned: bool,
    owned_online: bool,
    other_online: bool,
) -> Plan {
    if !enabled {
        return if capturing && has_owned {
            Plan::Keep
        } else {
            Plan::Retire
        };
    }
    if other_online {
        // Retain the negotiated stream until capture ends.
        return if has_owned && !capturing {
            Plan::Retire
        } else {
            Plan::Keep
        };
    }
    if owned_online {
        Plan::Keep
    } else {
        Plan::Create
    }
}

impl HeadlessDisplay {
    /// A monitorless host creates a display; a real one retires it. The caller
    /// passes `capturing` so a live session keeps its stream.
    pub fn update(&mut self, enabled: bool, capturing: bool, frame_rate: u32, now: Instant) {
        self.drain_retired(now);
        if !enabled {
            if !capturing {
                self.retire(now);
            }
            return;
        }
        if self.next_check.is_some_and(|next| now < next) {
            return;
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        let Some(displays) = online_displays() else {
            return;
        };
        let owned_id = self.owned.as_ref().map(|(id, _)| *id);
        let owned_online = owned_id.is_some_and(|id| displays.contains(&id));
        let other_online = displays
            .iter()
            .any(|id| Some(*id) != owned_id && !is_system_placeholder(*id));
        match plan(
            enabled,
            capturing,
            owned_id.is_some(),
            owned_online,
            other_online,
        ) {
            Plan::Keep => {
                if let Some(id) = owned_id.filter(|_| owned_online) {
                    let target = refresh_target(frame_rate);
                    let current = current_refresh(id);
                    if current.is_some_and(|current| needs_refresh_change(current, target)) {
                        // A mode change is best effort; the display stays.
                        let _ = set_display_refresh_rate(id, target);
                    }
                }
            }
            Plan::Retire => self.retire(now),
            Plan::Create => {
                if owned_id.is_some() {
                    self.retire(now);
                }
                self.create(now);
            }
        }
    }

    /// Host shutdown: retire now, honouring the registration delay if recent.
    pub fn release(&mut self, now: Instant) {
        self.retire(now);
        self.drain_retired(now);
    }

    fn create(&mut self, now: Instant) {
        match create_virtual_display(HEADLESS_SERIAL) {
            Some((id, display)) => {
                self.owned = Some((id, OwnedDisplay(display)));
                self.release_after = Some(now + RETIRE_DELAY);
            }
            None => {
                // Keep the system output; rate-limit retries.
            }
        }
        // Allow WindowServer to publish the new screen.
        self.next_check = Some(now + FAILED_ATTEMPT_INTERVAL);
    }

    fn retire(&mut self, now: Instant) {
        if let Some((_, display)) = self.owned.take() {
            self.retiring
                .push((self.release_after.unwrap_or(now).max(now), display));
        }
        self.release_after = None;
        self.next_check = None;
    }

    fn drain_retired(&mut self, now: Instant) {
        self.retiring.retain(|(at, _)| *at > now);
    }
}

/// The system's synthetic output is not a capturable desktop; sleeping panels
/// and Snug screens are real outputs and stay untouched.
pub fn is_system_placeholder(id: CGDirectDisplayID) -> bool {
    is_placeholder(
        CGDisplayVendorNumber(id).into(),
        CGDisplayModelNumber(id).into(),
        CGDisplayIsBuiltin(id),
    )
}

fn is_placeholder(vendor: u64, model: u64, builtin: bool) -> bool {
    !builtin && vendor == PLACEHOLDER_VENDOR && model == PLACEHOLDER_MODEL
}

fn refresh_target(frame_rate: u32) -> u32 {
    frame_rate.max(DEFAULT_REFRESH)
}

fn needs_refresh_change(current: f64, target: u32) -> bool {
    (current - f64::from(target)).abs() >= 0.5
}

fn current_refresh(id: CGDirectDisplayID) -> Option<f64> {
    CGDisplayCopyDisplayMode(id).map(|mode| CGDisplayMode::refresh_rate(Some(&mode)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_synthetic_output_is_a_placeholder() {
        assert!(is_placeholder(PLACEHOLDER_VENDOR, PLACEHOLDER_MODEL, false));
        assert!(!is_placeholder(PLACEHOLDER_VENDOR, PLACEHOLDER_MODEL, true));
        assert!(!is_placeholder(0x0610, 0xa032, false));
    }

    #[test]
    fn the_refresh_target_never_goes_below_60() {
        assert_eq!(refresh_target(30), 60);
        assert_eq!(refresh_target(60), 60);
        assert_eq!(refresh_target(120), 120);
        assert!(!needs_refresh_change(60.0, 60));
        assert!(needs_refresh_change(59.4, 60));
        assert!(needs_refresh_change(119.5, 120));
    }

    #[test]
    fn the_update_policy_keeps_a_live_stream_and_retires_when_idle() {
        // Enabled, no real output, no display yet: create one.
        assert_eq!(plan(true, false, false, false, false), Plan::Create);
        // The owned display is online: keep it.
        assert_eq!(plan(true, true, true, true, false), Plan::Keep);
        // A physical output appeared mid-session: keep the negotiated stream.
        assert_eq!(plan(true, true, true, false, true), Plan::Keep);
        // A physical output appeared while idle: release the owned display.
        assert_eq!(plan(true, false, true, false, true), Plan::Retire);
        // Turning the setting off mid-session also keeps the stream.
        assert_eq!(plan(false, true, true, true, false), Plan::Keep);
        assert_eq!(plan(false, false, true, true, false), Plan::Retire);
        // A stale owned display that went offline is replaced.
        assert_eq!(plan(true, false, true, false, false), Plan::Create);
    }
}
