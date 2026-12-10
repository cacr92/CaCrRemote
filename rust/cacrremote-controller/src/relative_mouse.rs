//! Port of `libs/controller/include/relative_mouse_motion.h`.
//!
//! Turns camera-motion deltas into position-free mouse packets, clamping each
//! packet and carrying the fractional remainder to the next one.

use cacrremote_wire::remote_action::{Mouse, MouseFlag, MAX_RELATIVE_MOUSE_DELTA};

#[derive(Default)]
pub struct RelativeMouseMotion {
    remainder_x: f32,
    remainder_y: f32,
}

impl RelativeMouseMotion {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn move_by(&mut self, dx: f32, dy: f32) -> Mouse {
        Mouse {
            x: 0.0,
            y: 0.0,
            s: 0,
            flag: MouseFlag::Move,
            relative: true,
            dx: Self::quantize(dx, &mut self.remainder_x),
            dy: Self::quantize(dy, &mut self.remainder_y),
            wheel_delta: 0,
        }
    }

    fn quantize(delta: f32, remainder: &mut f32) -> f32 {
        let value = (delta + *remainder).clamp(-MAX_RELATIVE_MOUSE_DELTA, MAX_RELATIVE_MOUSE_DELTA);
        // Truncating keeps a stationary axis quiet even at half a pixel.
        let whole = value.trunc();
        *remainder = value - whole;
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_the_fraction_into_the_next_packet() {
        let mut motion = RelativeMouseMotion::new();
        assert_eq!(motion.move_by(0.6, -0.6).dx, 0.0);
        let second = motion.move_by(0.6, -0.6);
        assert_eq!((second.dx, second.dy), (1.0, -1.0));
        assert!(second.relative, "relative flag must be set");
    }

    #[test]
    fn clamps_each_axis() {
        let mut motion = RelativeMouseMotion::new();
        let packet = motion.move_by(1e9, -1e9);
        assert_eq!(packet.dx, MAX_RELATIVE_MOUSE_DELTA);
        assert_eq!(packet.dy, -MAX_RELATIVE_MOUSE_DELTA);
    }

    #[test]
    fn packets_are_position_free_moves() {
        let packet = RelativeMouseMotion::new().move_by(3.0, 4.0);
        assert_eq!(packet.flag, MouseFlag::Move);
        assert!(packet.relative);
        assert_eq!(
            (packet.x, packet.y, packet.s, packet.wheel_delta),
            (0.0, 0.0, 0, 0)
        );
    }
}
