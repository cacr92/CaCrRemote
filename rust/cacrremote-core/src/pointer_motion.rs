//! Port of `apps/desktop/src/gui/features/input/pointer_motion.h`.
//!
//! Moves a remote pointer inside the video frame at a sensitivity gain. The
//! part of a move that would leave the frame is retained as overrun so the
//! caller can hand control back to the local cursor at the edge.

use crate::video_geometry::{VideoBounds, VideoEdge, VideoPoint};

#[derive(Default)]
pub struct PointerMotion {
    previous: Option<VideoPoint>,
    bounds: VideoBounds,
    x: f64,
    y: f64,
    overrun_x: f64,
    overrun_y: f64,
}

impl PointerMotion {
    pub fn start(&mut self, local: VideoPoint, bounds: VideoBounds) {
        let point = bounds.clamp(local);
        self.x = f64::from(point.x);
        self.y = f64::from(point.y);
        self.overrun_x = 0.0;
        self.overrun_y = 0.0;
        self.bounds = bounds;
        self.previous = Some(local);
    }

    pub fn update(&mut self, local: VideoPoint, bounds: VideoBounds, percent: i32) -> VideoPoint {
        let Some(previous) = self.previous else {
            self.start(local, bounds);
            return self.position();
        };
        if bounds != self.bounds {
            self.start(local, bounds);
            return self.position();
        }
        self.previous = Some(local);
        self.move_by(
            f64::from(local.x - previous.x),
            f64::from(local.y - previous.y),
            bounds,
            percent,
        )
    }

    pub fn move_by(&mut self, dx: f64, dy: f64, bounds: VideoBounds, percent: i32) -> VideoPoint {
        if bounds != self.bounds {
            self.start(self.position(), bounds);
        }
        let last = bounds.last_point();
        let gain = f64::from(percent) / 100.0;
        Self::move_axis(
            dx * gain,
            bounds.left,
            last.x,
            &mut self.x,
            &mut self.overrun_x,
        );
        Self::move_axis(
            dy * gain,
            bounds.top,
            last.y,
            &mut self.y,
            &mut self.overrun_y,
        );
        self.position()
    }

    pub fn position(&self) -> VideoPoint {
        VideoPoint {
            x: self.x as f32,
            y: self.y as f32,
        }
    }

    pub fn projected_position(&self) -> VideoPoint {
        VideoPoint {
            x: (self.x + self.overrun_x) as f32,
            y: (self.y + self.overrun_y) as f32,
        }
    }

    pub fn exit_edge(&self) -> Option<VideoEdge> {
        const RELEASE_DISTANCE: f64 = 8.0;
        let x = self.overrun_x.abs();
        let y = self.overrun_y.abs();
        if x.max(y) < RELEASE_DISTANCE {
            return None;
        }
        Some(if x >= y {
            if self.overrun_x < 0.0 {
                VideoEdge::Left
            } else {
                VideoEdge::Right
            }
        } else if self.overrun_y < 0.0 {
            VideoEdge::Top
        } else {
            VideoEdge::Bottom
        })
    }

    fn move_axis(delta: f64, first: f32, last: f32, position: &mut f64, overrun: &mut f64) {
        if delta == 0.0 {
            return;
        }
        let target = *position + delta;
        *position = target.clamp(f64::from(first), f64::from(last));
        let residual = target - *position;
        *overrun = if residual * *overrun > 0.0 {
            *overrun + residual
        } else {
            residual
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> VideoBounds {
        VideoBounds {
            left: 0.0,
            top: 0.0,
            right: 100.0,
            bottom: 100.0,
        }
    }

    #[test]
    fn first_update_starts_at_the_clamped_point() {
        let mut motion = PointerMotion::default();
        let point = motion.update(VideoPoint { x: 150.0, y: -5.0 }, bounds(), 100);
        assert_eq!(
            point,
            VideoPoint {
                x: motion.bounds.last_point().x,
                y: 0.0
            }
        );
    }

    #[test]
    fn gain_scales_the_remote_step() {
        let mut motion = PointerMotion::default();
        motion.start(VideoPoint { x: 50.0, y: 50.0 }, bounds());
        let half = motion.update(VideoPoint { x: 60.0, y: 40.0 }, bounds(), 50);
        assert_eq!(half, VideoPoint { x: 55.0, y: 45.0 });
        let double = motion.update(VideoPoint { x: 55.0, y: 40.0 }, bounds(), 200);
        assert_eq!(double, VideoPoint { x: 45.0, y: 45.0 });
    }

    #[test]
    fn inner_points_do_not_overrun_until_the_edge() {
        let mut motion = PointerMotion::default();
        motion.start(VideoPoint { x: 90.0, y: 50.0 }, bounds());
        motion.update(VideoPoint { x: 95.0, y: 50.0 }, bounds(), 100);
        assert_eq!(motion.exit_edge(), None);
        // Overrun builds up at the edge but only releases past 8 pixels.
        let clamped = motion.update(VideoPoint { x: 103.0, y: 50.0 }, bounds(), 100);
        assert_eq!(clamped.x, motion.bounds.last_point().x);
        assert_eq!(motion.exit_edge(), None);
        motion.update(VideoPoint { x: 120.0, y: 50.0 }, bounds(), 100);
        assert_eq!(motion.exit_edge(), Some(VideoEdge::Right));
        assert!(motion.projected_position().x > clamped.x);
    }

    #[test]
    fn overrun_resets_when_the_move_turns_back() {
        let mut motion = PointerMotion::default();
        motion.start(VideoPoint { x: 99.0, y: 50.0 }, bounds());
        motion.update(VideoPoint { x: 120.0, y: 50.0 }, bounds(), 100);
        assert!(motion.projected_position().x > 100.0);
        let back = motion.update(VideoPoint { x: 110.0, y: 50.0 }, bounds(), 100);
        assert!(back.x < 100.0);
        assert_eq!(motion.projected_position().x, back.x);
        assert_eq!(motion.exit_edge(), None);
    }

    #[test]
    fn a_new_frame_restarts_without_jumping() {
        let mut motion = PointerMotion::default();
        motion.start(VideoPoint { x: 50.0, y: 50.0 }, bounds());
        let next = VideoBounds {
            left: 10.0,
            top: 10.0,
            right: 90.0,
            bottom: 90.0,
        };
        assert_eq!(
            motion.update(VideoPoint { x: 80.0, y: 80.0 }, next, 100),
            VideoPoint { x: 80.0, y: 80.0 }
        );
    }
}
