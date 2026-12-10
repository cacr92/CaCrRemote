//! Portable Windows input policy, from `platform/windows/input`.
//!
//! Cursor shape mapping, hidden-reason classification, absolute coordinate
//! math and locked-pointer motion compile and are tested on every host; the
//! Win32 sampling and injection stay in the Windows backend.

use std::time::{Duration, Instant};

use cacrremote_wire::cursor::{CursorHiddenReason, CursorRenderMode, RemoteCursorShape};

/// The system cursors `ShapeFromWindowsCursor` compares against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SystemCursor {
    Help,
    Hand,
    AppStarting,
    Wait,
    Cross,
    IBeam,
    No,
    SizeAll,
    SizeWe,
    SizeNs,
    SizeNeSw,
    SizeNwSe,
    UpArrow,
    #[default]
    Other,
}

/// `ShapeFromWindowsCursor`: the backend maps the handle to `SystemCursor`.
pub fn shape_from_system_cursor(cursor: SystemCursor) -> RemoteCursorShape {
    use RemoteCursorShape as Shape;
    match cursor {
        SystemCursor::Help => Shape::Help,
        SystemCursor::Hand => Shape::Pointer,
        SystemCursor::AppStarting => Shape::Progress,
        SystemCursor::Wait => Shape::Wait,
        SystemCursor::Cross => Shape::Crosshair,
        SystemCursor::IBeam => Shape::Text,
        SystemCursor::No => Shape::NotAllowed,
        SystemCursor::SizeAll => Shape::Move,
        SystemCursor::SizeWe => Shape::EwResize,
        SystemCursor::SizeNs => Shape::NsResize,
        SystemCursor::SizeNeSw => Shape::NeswResize,
        SystemCursor::SizeNwSe => Shape::NwseResize,
        SystemCursor::UpArrow => Shape::NResize,
        SystemCursor::Other => Shape::Default,
    }
}

/// The cursor fields a sample publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorSample {
    pub render_mode: CursorRenderMode,
    pub visible: bool,
    pub shape: RemoteCursorShape,
    pub hidden_reason: CursorHiddenReason,
}

/// `WindowsCursorState::Sample`.
pub fn sample_cursor(
    showing: bool,
    suppressed: bool,
    embedded: bool,
    shape: SystemCursor,
    no_pointing_device: bool,
) -> CursorSample {
    let render_mode = if embedded {
        CursorRenderMode::Embedded
    } else if showing {
        CursorRenderMode::Separate
    } else {
        CursorRenderMode::Hidden
    };
    let visible = render_mode == CursorRenderMode::Separate;
    let hidden_reason = if !showing && !embedded {
        if suppressed {
            CursorHiddenReason::SystemSuppressed
        } else if no_pointing_device {
            CursorHiddenReason::NoPointingDevice
        } else {
            CursorHiddenReason::SystemHidden
        }
    } else {
        CursorHiddenReason::Unspecified
    };
    CursorSample {
        render_mode,
        visible,
        shape: if visible {
            shape_from_system_cursor(shape)
        } else {
            RemoteCursorShape::None
        },
        hidden_reason,
    }
}

/// `WindowsCursorState::NoPointingDevice`: at most one probe per second and
/// two consecutive absent observations.
#[derive(Debug, Default)]
pub struct NoPointingDeviceProbe {
    absent_before: bool,
    absence_confirmed: bool,
    next_check: Option<Instant>,
}

impl NoPointingDeviceProbe {
    pub fn confirmed(&mut self, now: Instant, mut detect_absence: impl FnMut() -> bool) -> bool {
        if self.next_check.is_some_and(|next| now < next) {
            return self.absence_confirmed;
        }
        self.next_check = Some(now + Duration::from_secs(1));
        let absent = detect_absence();
        self.absence_confirmed = absent && self.absent_before;
        self.absent_before = absent;
        self.absence_confirmed
    }
}

/// `MouseDisplayCoordinate`: the upper endpoint stays on the last pixel.
pub fn mouse_display_coordinate(value: f32, origin: i32, size: i32) -> i32 {
    let offset = (value.clamp(0.0, 1.0) * size as f32) as i32;
    origin + offset.min(size - 1)
}

/// `NormalizeAbsoluteMouseCoordinate`: the first 16-bit value that lands on
/// this virtual-desktop pixel.
pub fn normalize_absolute_mouse_coordinate(value: i32, origin: i32, size: i32) -> i32 {
    if size <= 1 {
        return 0;
    }
    let pixel = (i64::from(value) - i64::from(origin)).clamp(0, i64::from(size) - 1);
    (65_535i64.min((pixel * 65_536 + i64::from(size) - 1) / i64::from(size))) as i32
}

/// `LockedMouseMotion`: a hidden pointer confined to one pixel converts the
/// absolute position into displacement for the same window and monitor.
#[derive(Debug, Default)]
pub struct LockedMouseMotion {
    window: Option<usize>,
    bounds: Option<(i32, i32, i32, i32)>,
    previous: (i32, i32),
}

impl LockedMouseMotion {
    #[expect(clippy::too_many_arguments, reason = "mirrors the C++ signature")]
    pub fn translate(
        &mut self,
        x: f32,
        y: f32,
        moving: bool,
        foreground: Option<usize>,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> (f32, f32) {
        let bounds = (left, top, left + width, top + height);
        let point = (
            (x.clamp(0.0, 1.0) * (width - 1) as f32).round() as i32,
            (y.clamp(0.0, 1.0) * (height - 1) as f32).round() as i32,
        );
        let delta = if moving && self.window == foreground && self.bounds == Some(bounds) {
            (
                (point.0 - self.previous.0) as f32,
                (point.1 - self.previous.1) as f32,
            )
        } else {
            (0.0, 0.0)
        };
        self.window = foreground;
        self.bounds = Some(bounds);
        self.previous = point;
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_cursor_maps_to_a_wire_shape() {
        assert_eq!(
            shape_from_system_cursor(SystemCursor::Hand),
            RemoteCursorShape::Pointer
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::SizeWe),
            RemoteCursorShape::EwResize
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::SizeNeSw),
            RemoteCursorShape::NeswResize
        );
        assert_eq!(
            shape_from_system_cursor(SystemCursor::Other),
            RemoteCursorShape::Default
        );
    }

    #[test]
    fn cursor_samples_explain_why_a_cursor_is_missing() {
        let visible = sample_cursor(true, false, false, SystemCursor::Hand, false);
        assert_eq!(visible.render_mode, CursorRenderMode::Separate);
        assert!(visible.visible);
        assert_eq!(visible.shape, RemoteCursorShape::Pointer);
        assert_eq!(visible.hidden_reason, CursorHiddenReason::Unspecified);

        let suppressed = sample_cursor(false, true, false, SystemCursor::Hand, true);
        assert_eq!(suppressed.render_mode, CursorRenderMode::Hidden);
        assert!(!suppressed.visible);
        assert_eq!(suppressed.shape, RemoteCursorShape::None);
        assert_eq!(
            suppressed.hidden_reason,
            CursorHiddenReason::SystemSuppressed
        );

        let absent = sample_cursor(false, false, false, SystemCursor::Other, true);
        assert_eq!(absent.hidden_reason, CursorHiddenReason::NoPointingDevice);
        let hidden = sample_cursor(false, false, false, SystemCursor::Other, false);
        assert_eq!(hidden.hidden_reason, CursorHiddenReason::SystemHidden);

        // An embedded cursor is part of the frame and never a hidden reason.
        let embedded = sample_cursor(false, true, true, SystemCursor::Wait, true);
        assert_eq!(embedded.render_mode, CursorRenderMode::Embedded);
        assert_eq!(embedded.hidden_reason, CursorHiddenReason::Unspecified);
    }

    #[test]
    fn absent_devices_need_two_probes_a_second_apart() {
        let start = Instant::now();
        let mut probe = NoPointingDeviceProbe::default();
        let calls = std::cell::Cell::new(0);
        let mut detect = || {
            calls.set(calls.get() + 1);
            true
        };
        assert!(!probe.confirmed(start, &mut detect));
        // The throttle reuses the answer without probing again.
        assert!(!probe.confirmed(start + Duration::from_millis(500), &mut detect));
        assert_eq!(calls.get(), 1);
        assert!(probe.confirmed(start + Duration::from_secs(1), &mut detect));
        assert_eq!(calls.get(), 2);
        // One present observation breaks the streak.
        assert!(!probe.confirmed(start + Duration::from_secs(2), || false));
        assert!(!probe.confirmed(start + Duration::from_secs(3), || true));
        assert!(probe.confirmed(start + Duration::from_secs(4), || true));
    }

    #[test]
    fn absolute_coordinates_stay_inside_the_monitor() {
        assert_eq!(mouse_display_coordinate(0.0, 100, 200), 100);
        assert_eq!(mouse_display_coordinate(1.0, 100, 200), 299);
        assert_eq!(mouse_display_coordinate(-1.0, 0, 200), 0);
        assert_eq!(mouse_display_coordinate(2.0, 0, 200), 199);

        assert_eq!(normalize_absolute_mouse_coordinate(0, 0, 1), 0);
        assert_eq!(normalize_absolute_mouse_coordinate(0, 0, 1920), 0);
        // The last pixel needs the first coordinate that maps back to it.
        assert_eq!(normalize_absolute_mouse_coordinate(1919, 0, 1920), 65_502);
        let middle = 960;
        let encoded = normalize_absolute_mouse_coordinate(middle, 0, 1920);
        assert_eq!((encoded * 1920) / 65_536, middle);
        assert_eq!(
            normalize_absolute_mouse_coordinate(0, 100, 200),
            0,
            "coordinates before the origin clamp to its first pixel"
        );
    }

    #[test]
    fn locked_motion_only_reports_deltas_for_the_same_window_and_monitor() {
        let mut motion = LockedMouseMotion::default();
        assert_eq!(
            motion.translate(0.0, 0.0, true, Some(7), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        assert_eq!(
            motion.translate(0.5, 0.5, true, Some(7), 0, 0, 100, 50),
            (50.0, 25.0)
        );
        // Another window resets the anchor.
        assert_eq!(
            motion.translate(0.6, 0.5, true, Some(8), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        assert_eq!(
            motion.translate(0.7, 0.5, true, Some(8), 0, 0, 100, 50),
            (10.0, 0.0)
        );
        // A non-move sample keeps the anchor but sends no delta.
        assert_eq!(
            motion.translate(0.8, 0.5, false, Some(8), 0, 0, 100, 50),
            (0.0, 0.0)
        );
        // Moving to another monitor also resets.
        assert_eq!(
            motion.translate(0.8, 0.5, true, Some(8), 100, 0, 100, 50),
            (0.0, 0.0)
        );
    }
}
