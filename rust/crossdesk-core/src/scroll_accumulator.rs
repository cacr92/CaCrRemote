//! Port of `apps/desktop/src/gui/features/input/scroll_accumulator.h`.
//!
//! Converts wheel pixels into whole host wheel steps at a sensitivity gain.
//! One notch is 60 Slint/winit logical pixels and 120 Windows wheel units; a
//! precise device keeps fractional Windows units between events.

use std::time::{Duration, Instant};

const PIXELS_PER_NOTCH: f32 = 60.0;
const UNITS_PER_NOTCH: f64 = 6000.0;
const GESTURE_GAP: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Axis {
    remainder: f64,
    last_event: Option<Instant>,
    last_whole_notch: bool,
    precise: bool,
}

pub struct ScrollAccumulator {
    horizontal: Axis,
    vertical: Axis,
    sensitivity_percent: i32,
}

impl Default for ScrollAccumulator {
    fn default() -> Self {
        Self {
            horizontal: Axis::default(),
            vertical: Axis::default(),
            sensitivity_percent: 100,
        }
    }
}

impl ScrollAccumulator {
    /// Returns the wheel steps to send; `delta` is in logical pixels, positive
    /// away from the user.
    pub fn consume(
        &mut self,
        vertical: bool,
        delta: f32,
        percent: i32,
        now: Instant,
        precise: bool,
    ) -> i32 {
        if !delta.is_finite() || delta == 0.0 {
            return 0;
        }
        if percent != self.sensitivity_percent {
            self.horizontal = Axis::default();
            self.vertical = Axis::default();
            self.sensitivity_percent = percent;
        }
        let axis = if vertical {
            &mut self.vertical
        } else {
            &mut self.horizontal
        };
        if precise != axis.precise {
            *axis = Axis {
                precise,
                ..Axis::default()
            };
        }
        let new_gesture = match axis.last_event {
            None => true,
            Some(last) => now.duration_since(last) >= GESTURE_GAP,
        };
        axis.last_event = Some(now);
        if precise {
            // One notch is 60 logical pixels and 120 Windows wheel units.
            if new_gesture || axis.remainder * f64::from(delta) < 0.0 {
                axis.remainder = 0.0;
            }
            let units = axis.remainder
                + f64::from(delta) * (120.0 / f64::from(PIXELS_PER_NOTCH)) * f64::from(percent)
                    / 100.0;
            let bounded = units.clamp(f64::from(i16::MIN), f64::from(i16::MAX));
            let whole_units = bounded as i32;
            axis.remainder = bounded - f64::from(whole_units);
            return whole_units;
        }
        // Slint's winit backend represents a wheel notch as 60 logical pixels.
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let (value, whole_notch) = {
            let whole_notch = delta.abs() >= PIXELS_PER_NOTCH;
            let mut value = delta.clamp(-PIXELS_PER_NOTCH, PIXELS_PER_NOTCH);
            // Trackpads start a gesture with a small delta; scroll a full notch.
            #[cfg(target_os = "macos")]
            if new_gesture {
                value = PIXELS_PER_NOTCH.copysign(delta);
            }
            (value, whole_notch)
        };
        // These controllers historically send one notch per scroll event.
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let (value, whole_notch) = (PIXELS_PER_NOTCH.copysign(delta), true);
        // Retain fractional output between isolated physical clicks at low
        // gain. Pixel gestures still start fresh after a pause.
        let carry_notches = percent != 100 && whole_notch && axis.last_whole_notch;
        if axis.remainder * f64::from(value) < 0.0 || (new_gesture && !carry_notches) {
            axis.remainder = 0.0;
        }
        axis.last_whole_notch = whole_notch;
        axis.remainder += f64::from(value) * f64::from(percent);
        let steps = (axis.remainder / UNITS_PER_NOTCH) as i32;
        axis.remainder -= f64::from(steps) * UNITS_PER_NOTCH;
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notch_at_full_gain_is_one_step() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        assert_eq!(scroll.consume(true, 60.0, 100, now, false), 1);
        assert_eq!(
            scroll.consume(true, 60.0, 100, now + Duration::from_millis(50), false),
            1
        );
        assert_eq!(
            scroll.consume(true, -60.0, 100, now + Duration::from_millis(100), false),
            -1
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_first_event_of_a_gesture_snaps_to_a_notch() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        // A trackpad's first small delta still scrolls one notch.
        assert_eq!(scroll.consume(true, 12.0, 100, now, false), 1);
        // Later small deltas accumulate instead of scrolling every event.
        assert_eq!(
            scroll.consume(true, 30.0, 100, now + Duration::from_millis(30), false),
            0
        );
        assert_eq!(
            scroll.consume(true, 30.0, 100, now + Duration::from_millis(40), false),
            1
        );
        // A pause starts a new gesture.
        assert_eq!(
            scroll.consume(true, 30.0, 100, now + Duration::from_millis(500), false),
            1
        );
    }

    #[test]
    fn low_gain_accumulates_notches() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        let mut steps = 0;
        // Four notches at 50% yield two steps total.
        for step in 0..4 {
            steps += scroll.consume(
                true,
                60.0,
                50,
                now + Duration::from_millis(step * 10),
                false,
            );
        }
        assert_eq!(steps, 2);
    }

    #[test]
    fn low_gain_keeps_fractional_output_between_notches() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        // Two isolated notches at 50% yield one step total, not two.
        assert_eq!(scroll.consume(true, 60.0, 50, now, false), 0);
        assert_eq!(
            scroll.consume(true, 60.0, 50, now + Duration::from_millis(400), false),
            1
        );
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn reversing_direction_drops_the_pending_remainder() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        assert_eq!(scroll.consume(true, 60.0, 100, now, false), 1);
        assert_eq!(
            scroll.consume(true, 30.0, 100, now + Duration::from_millis(10), false),
            0
        );
        // The pending +3000 units do not cancel the reversed movement.
        assert_eq!(
            scroll.consume(true, -30.0, 100, now + Duration::from_millis(20), false),
            0
        );
        assert_eq!(
            scroll.consume(true, -30.0, 100, now + Duration::from_millis(30), false),
            -1
        );
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn a_sensitivity_change_resets_both_axes() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        scroll.consume(false, 30.0, 100, now, false);
        scroll.consume(true, 30.0, 100, now, false);
        // The reset discards the pending remainder, so this notch restarts.
        assert_eq!(
            scroll.consume(true, 60.0, 200, now + Duration::from_millis(10), false),
            2
        );
    }

    #[test]
    fn precise_devices_return_windows_units_and_clamp() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        assert_eq!(scroll.consume(true, 60.0, 100, now, true), 120);
        assert_eq!(
            scroll.consume(true, 30.0, 100, now + Duration::from_millis(10), true),
            60
        );
        assert_eq!(
            scroll.consume(true, 1.0e9, 100, now + Duration::from_millis(20), true),
            i32::from(i16::MAX)
        );
        // Switching back to a non-precise device starts clean.
        assert_eq!(
            scroll.consume(true, 60.0, 100, now + Duration::from_millis(30), false),
            1
        );
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn horizontal_and_vertical_axes_accumulate_separately() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        assert_eq!(scroll.consume(false, 60.0, 100, now, false), 1);
        assert_eq!(
            scroll.consume(true, 60.0, 100, now + Duration::from_millis(10), false),
            1
        );
        // Half a horizontal notch stays pending while vertical scrolling runs.
        assert_eq!(
            scroll.consume(false, 30.0, 100, now + Duration::from_millis(20), false),
            0
        );
        assert_eq!(
            scroll.consume(true, -60.0, 100, now + Duration::from_millis(30), false),
            -1
        );
        assert_eq!(
            scroll.consume(false, 30.0, 100, now + Duration::from_millis(40), false),
            1
        );
    }

    #[test]
    fn zero_and_non_finite_deltas_are_ignored() {
        let mut scroll = ScrollAccumulator::default();
        let now = Instant::now();
        assert_eq!(scroll.consume(true, 0.0, 100, now, false), 0);
        assert_eq!(scroll.consume(true, f32::NAN, 100, now, false), 0);
        assert_eq!(scroll.consume(true, f32::INFINITY, 100, now, false), 0);
    }
}
