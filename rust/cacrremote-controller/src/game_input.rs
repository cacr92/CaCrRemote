//! Port of `libs/controller/include/mobile_game_input.h`.
//!
//! Local UI controls shared by the three mobile bridges. Only ordinary mouse
//! and keyboard events leave the controller. Callers serialize `update` on the
//! session's RTC queue, as in C++.

use cacrremote_wire::remote_action::{Mouse, MouseFlag, Payload, RemoteAction};

use crate::game_layout::GAME_BUTTON_LIMIT;
use crate::protocol::key_message;
use crate::relative_mouse::RelativeMouseMotion;

/// Control ids: 0 reset, 1 stick, 2 look, 3..=14 game buttons. Ids 7..=14 are
/// extra buttons created by the layout editor and have no named variant.
pub const CONTROL_RESET: i32 = 0;
pub const CONTROL_STICK: i32 = 1;
pub const CONTROL_LOOK: i32 = 2;
pub const CONTROL_FIRE: i32 = 3;

const BINDING_SLOTS: usize = 4 + GAME_BUTTON_LIMIT;

/// Legacy hosts accept positioned button events. Hosts advertising relative
/// input also accept position-free buttons and camera motion.
#[derive(Clone, Copy, Debug)]
pub struct GamePointer {
    pub relative: bool,
    pub x: f32,
    pub y: f32,
}

impl Default for GamePointer {
    fn default() -> Self {
        Self {
            relative: false,
            x: 0.5,
            y: 0.5,
        }
    }
}

/// Positive entries are keyboard VKs. Negative entries own mouse buttons.
pub struct GameInput {
    bindings: [i32; BINDING_SLOTS],
    motion: RelativeMouseMotion,
}

impl Default for GameInput {
    fn default() -> Self {
        Self::new()
    }
}

impl GameInput {
    pub fn new() -> Self {
        Self {
            bindings: [0; BINDING_SLOTS],
            motion: RelativeMouseMotion::new(),
        }
    }

    pub fn held_bindings(&self) -> &[i32; BINDING_SLOTS] {
        &self.bindings
    }

    pub fn update<F: FnMut(RemoteAction)>(
        &mut self,
        control: i32,
        x: f32,
        y: f32,
        binding: i32,
        pointer: GamePointer,
        send: &mut F,
    ) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if (CONTROL_FIRE..CONTROL_FIRE + GAME_BUTTON_LIMIT as i32).contains(&control) {
            let slot = (control - CONTROL_FIRE) as usize;
            // Older overlays sent zero for the two dedicated mouse buttons.
            let mut binding = binding;
            if x != 0.0 && binding == 0 && slot < 2 {
                binding = -1 - slot as i32;
            }
            if x == 0.0 || (-3..=255).contains(&binding) && binding != 0 {
                self.set_binding(4 + slot, if x == 0.0 { 0 } else { binding }, pointer, send);
            }
            return;
        }
        match control {
            CONTROL_RESET => {
                for slot in 0..BINDING_SLOTS {
                    self.set_binding(slot, 0, pointer, send);
                }
                self.motion = RelativeMouseMotion::new();
            }
            CONTROL_STICK => {
                let threshold = 0.25f32.max(0.42 * x.abs().max(y.abs()));
                let engaged = [y < -threshold, x < -threshold, y > threshold, x > threshold];
                let directions = if binding != 0 {
                    binding as u32
                } else {
                    0x4453_4157
                };
                // Acquire before releasing so crossing between two directions
                // mapped to the same key preserves a continuous hold.
                for (index, engaged) in engaged.iter().enumerate() {
                    if *engaged {
                        self.set_binding(
                            index,
                            ((directions >> (8 * index)) & 255) as i32,
                            pointer,
                            send,
                        );
                    }
                }
                for (index, engaged) in engaged.iter().enumerate() {
                    if !*engaged {
                        self.set_binding(index, 0, pointer, send);
                    }
                }
            }
            CONTROL_LOOK => {
                if !pointer.relative {
                    return;
                }
                let mouse = self.motion.move_by(x, y);
                if mouse.dx != 0.0 || mouse.dy != 0.0 {
                    send(RemoteAction {
                        payload: Payload::Mouse(mouse),
                        ..RemoteAction::default()
                    });
                }
            }
            _ => {}
        }
    }

    fn set_binding<F: FnMut(RemoteAction)>(
        &mut self,
        slot: usize,
        binding: i32,
        pointer: GamePointer,
        send: &mut F,
    ) {
        let old = self.bindings[slot];
        if old == binding {
            return;
        }
        self.bindings[slot] = 0;
        self.edge(old, false, pointer, send);
        self.edge(binding, true, pointer, send);
        self.bindings[slot] = binding;
    }

    fn edge<F: FnMut(RemoteAction)>(
        &self,
        code: i32,
        down: bool,
        pointer: GamePointer,
        send: &mut F,
    ) {
        if code == 0 || self.bindings.contains(&code) {
            return;
        }
        let action = if code > 0 {
            key_message(code, down)
        } else {
            let index = (-code - 1) as usize;
            let flags = if down {
                [
                    MouseFlag::LeftDown,
                    MouseFlag::RightDown,
                    MouseFlag::MiddleDown,
                ]
            } else {
                [MouseFlag::LeftUp, MouseFlag::RightUp, MouseFlag::MiddleUp]
            };
            // Callers only pass -1..=-3; a code outside that range has no
            // defined button and is ignored rather than panicking.
            let Some(flag) = flags.get(index).copied() else {
                return;
            };
            RemoteAction {
                payload: Payload::Mouse(Mouse {
                    x: if pointer.relative { 0.0 } else { pointer.x },
                    y: if pointer.relative { 0.0 } else { pointer.y },
                    s: 0,
                    flag,
                    relative: pointer.relative,
                    dx: 0.0,
                    dy: 0.0,
                    wheel_delta: 0,
                }),
                ..RemoteAction::default()
            }
        };
        send(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        input: &mut GameInput,
        control: i32,
        x: f32,
        y: f32,
        binding: i32,
    ) -> Vec<serde_json::Value> {
        let mut actions = Vec::new();
        input.update(
            control,
            x,
            y,
            binding,
            GamePointer::default(),
            &mut |action| actions.push(serde_json::from_str(&action.to_json()).expect("json")),
        );
        actions
    }

    #[test]
    fn stick_presses_and_releases_wasd() {
        let mut input = GameInput::new();
        let pressed = run(&mut input, CONTROL_STICK, 1.0, 0.0, 0);
        assert_eq!(pressed.len(), 1);
        assert_eq!(pressed[0]["type"], 1);
        assert_eq!(pressed[0]["keyboard"]["key_value"], 'D' as u32);
        assert_eq!(pressed[0]["keyboard"]["flag"], 0);

        let released = run(&mut input, CONTROL_STICK, 0.0, 0.0, 0);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0]["keyboard"]["flag"], 1);
        assert_eq!(released[0]["keyboard"]["key_value"], 'D' as u32);
    }

    #[test]
    fn crossing_directions_that_share_a_key_keeps_the_hold() {
        let mut input = GameInput::new();
        // All four bytes are 'W'.
        let directions = i32::from_le_bytes(*b"WWWW");
        let right = run(&mut input, CONTROL_STICK, 1.0, 0.0, directions);
        assert_eq!(right.len(), 1);
        assert_eq!(right[0]["keyboard"]["flag"], 0);
        let up = run(&mut input, CONTROL_STICK, 0.0, -1.0, directions);
        assert!(up.is_empty(), "shared key must stay held: {up:?}");
        let idle = run(&mut input, CONTROL_STICK, 0.0, 0.0, directions);
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0]["keyboard"]["flag"], 1);
    }

    #[test]
    fn game_buttons_default_to_mouse_buttons_and_release() {
        let mut input = GameInput::new();
        let down = run(&mut input, CONTROL_FIRE, 1.0, 0.0, 0);
        assert_eq!(down.len(), 1);
        assert_eq!(down[0]["type"], 0);
        assert_eq!(down[0]["mouse"]["flag"], 1);
        let up = run(&mut input, CONTROL_FIRE, 0.0, 0.0, 0);
        assert_eq!(up.len(), 1);
        assert_eq!(up[0]["mouse"]["flag"], 2);

        let aim = run(&mut input, 4, 1.0, 0.0, 0);
        assert_eq!(aim.len(), 1);
        assert_eq!(aim[0]["mouse"]["flag"], 3);
    }

    #[test]
    fn reset_releases_every_binding() {
        let mut input = GameInput::new();
        run(&mut input, CONTROL_STICK, 0.0, 1.0, 0);
        assert_ne!(input.held_bindings(), &[0; BINDING_SLOTS]);
        let released = run(&mut input, CONTROL_RESET, 0.0, 0.0, 0);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0]["keyboard"]["flag"], 1);
        assert_eq!(input.held_bindings(), &[0; BINDING_SLOTS]);
    }

    #[test]
    fn look_only_moves_relative_pointers() {
        let mut input = GameInput::new();
        let mut absolute = Vec::new();
        input.update(
            CONTROL_LOOK,
            3.0,
            3.0,
            0,
            GamePointer::default(),
            &mut |action| absolute.push(action),
        );
        assert!(absolute.is_empty());

        let relative = GamePointer {
            relative: true,
            x: 0.0,
            y: 0.0,
        };
        let mut actions = Vec::new();
        input.update(CONTROL_LOOK, 1.5, -1.5, 0, relative, &mut |action| {
            actions
                .push(serde_json::from_str::<serde_json::Value>(&action.to_json()).expect("json"))
        });
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["mouse"]["relative"], true);
        assert_eq!(actions[0]["mouse"]["dx"], 1.0);
        assert_eq!(actions[0]["mouse"]["dy"], -1.0);
    }

    #[test]
    fn ignores_non_finite_axes() {
        let mut input = GameInput::new();
        let actions = run(&mut input, CONTROL_STICK, f32::NAN, 0.0, 0);
        assert!(actions.is_empty());
        assert_eq!(input.held_bindings(), &[0; BINDING_SLOTS]);
    }
}
