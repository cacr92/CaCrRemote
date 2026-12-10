//! Port of `apps/desktop/src/gui/features/input/macos_modifier_swap.h`.
//!
//! Swaps Ctrl with Command (and Win/Super with Control) when the host runs the
//! opposite OS family. A chord keeps its mapping until every Ctrl and Win/Super
//! key is up, so a preference change or a late host-platform report cannot
//! remap a key that is already down.

use cacrremote_wire::cursor::HostPlatform;
use cacrremote_wire::remote_action::{
    KeyFlag, KeyboardStateKey, Payload, RemoteAction, MAX_KEYBOARD_STATE_KEYS,
};

pub const SUPPORTED: bool = cfg!(target_os = "windows")
    || cfg!(target_os = "macos")
    || (cfg!(target_os = "linux") && !cfg!(target_env = "ohos"));

/// Windows and Linux controllers swap for macOS hosts. A macOS controller
/// swaps for Windows and Linux hosts.
pub fn applies_to(remote: HostPlatform) -> bool {
    if cfg!(target_os = "macos") {
        SUPPORTED && matches!(remote, HostPlatform::Windows | HostPlatform::Linux)
    } else {
        SUPPORTED && remote == HostPlatform::MacOS
    }
}

struct Mapping {
    physical: u64,
    mask: u8,
    remote: KeyboardStateKey,
}

const MAPPINGS: [Mapping; 5] = [
    // Generic Control -> left Command
    Mapping {
        physical: 0x11,
        mask: 1,
        remote: KeyboardStateKey {
            key_value: 0x5B,
            scan_code: 0x5B,
            extended: true,
        },
    },
    // Left Control -> left Command
    Mapping {
        physical: 0xA2,
        mask: 2,
        remote: KeyboardStateKey {
            key_value: 0x5B,
            scan_code: 0x5B,
            extended: true,
        },
    },
    // Right Control -> right Command
    Mapping {
        physical: 0xA3,
        mask: 4,
        remote: KeyboardStateKey {
            key_value: 0x5C,
            scan_code: 0x5C,
            extended: true,
        },
    },
    // Left Win -> left Control
    Mapping {
        physical: 0x5B,
        mask: 8,
        remote: KeyboardStateKey {
            key_value: 0xA2,
            scan_code: 0x1D,
            extended: false,
        },
    },
    // Right Win -> right Control
    Mapping {
        physical: 0x5C,
        mask: 16,
        remote: KeyboardStateKey {
            key_value: 0xA3,
            scan_code: 0x1D,
            extended: true,
        },
    },
];

fn lookup(key: u64) -> Option<&'static Mapping> {
    MAPPINGS.iter().find(|mapping| mapping.physical == key)
}

#[derive(Default)]
pub struct MacosModifierSwap {
    held: u8,
    swap: bool,
}

impl MacosModifierSwap {
    /// Rewrites one keyboard action and returns whether it changed the keys.
    /// `requested` is the preference intersected with [`applies_to`].
    pub fn apply(&mut self, action: &mut RemoteAction, requested: bool) -> bool {
        // Latch per chord: held == 0 starts a new chord.
        if self.held == 0 {
            self.swap = requested;
        }
        match &mut action.payload {
            Payload::Keyboard(key) => {
                let Some(mapping) = lookup(key.key_value) else {
                    return false;
                };
                if key.flag == KeyFlag::KeyDown {
                    self.held |= mapping.mask;
                } else {
                    self.held &= !mapping.mask;
                }
                if !self.swap {
                    return false;
                }
                key.key_value = mapping.remote.key_value;
                key.scan_code = mapping.remote.scan_code;
                key.extended = mapping.remote.extended;
                true
            }
            Payload::KeyboardState(state) => {
                self.held = 0;
                let count = state.pressed_keys.len().min(MAX_KEYBOARD_STATE_KEYS);
                let mut written = 0;
                for index in 0..count {
                    let mut key = state.pressed_keys[index];
                    if let Some(mapping) = lookup(key.key_value) {
                        self.held |= mapping.mask;
                        if self.swap {
                            key = mapping.remote;
                            // Generic and left Ctrl both map to left Command.
                            if state.pressed_keys[..written]
                                .iter()
                                .any(|previous| previous.key_value == key.key_value)
                            {
                                continue;
                            }
                        }
                    }
                    state.pressed_keys[written] = key;
                    written += 1;
                }
                state.pressed_keys.truncate(written);
                self.swap && self.held != 0
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::remote_action::{Key, KeyboardState};

    fn key_action(key_value: u64, flag: KeyFlag) -> RemoteAction {
        RemoteAction {
            payload: Payload::Keyboard(Key {
                key_value,
                flag,
                ..Key::default()
            }),
            ..RemoteAction::default()
        }
    }

    fn state_action(keys: &[(u64, bool)]) -> RemoteAction {
        RemoteAction {
            payload: Payload::KeyboardState(KeyboardState {
                seq: 1,
                pressed_keys: keys
                    .iter()
                    .map(|(key_value, extended)| KeyboardStateKey {
                        key_value: *key_value,
                        scan_code: 0,
                        extended: *extended,
                    })
                    .collect(),
            }),
            ..RemoteAction::default()
        }
    }

    fn pressed(action: &RemoteAction) -> Vec<KeyboardStateKey> {
        match &action.payload {
            Payload::KeyboardState(state) => state.pressed_keys.clone(),
            _ => panic!("expected keyboard state"),
        }
    }

    fn key_of(action: &RemoteAction) -> Key {
        match &action.payload {
            Payload::Keyboard(key) => *key,
            _ => panic!("expected keyboard key"),
        }
    }

    #[test]
    fn ctrl_maps_to_command_while_the_preference_is_on() {
        let mut swap = MacosModifierSwap::default();
        let mut down = key_action(0xA2, KeyFlag::KeyDown);
        assert!(swap.apply(&mut down, true));
        assert_eq!(
            key_of(&down),
            Key {
                key_value: 0x5B,
                scan_code: 0x5B,
                extended: true,
                flag: KeyFlag::KeyDown,
            }
        );
        let mut up = key_action(0xA2, KeyFlag::KeyUp);
        assert!(swap.apply(&mut up, true));
        assert_eq!(key_of(&up).key_value, 0x5B);
        // Once every modifier is up, the next chord re-reads the preference.
        let mut next = key_action(0xA2, KeyFlag::KeyDown);
        assert!(!swap.apply(&mut next, false));
        assert_eq!(key_of(&next).key_value, 0xA2);
    }

    #[test]
    fn a_chord_keeps_its_mapping_until_all_modifiers_release() {
        let mut swap = MacosModifierSwap::default();
        let mut ctrl = key_action(0x11, KeyFlag::KeyDown);
        assert!(swap.apply(&mut ctrl, true));
        // A plain key in the chord passes through, and the mapping survives.
        let mut letter = key_action(0x41, KeyFlag::KeyDown);
        assert!(!swap.apply(&mut letter, false));
        assert_eq!(key_of(&letter).key_value, 0x41);
        let mut release = key_action(0x11, KeyFlag::KeyUp);
        assert!(swap.apply(&mut release, false));
        assert_eq!(key_of(&release).key_value, 0x5B);
        let mut next = key_action(0x11, KeyFlag::KeyDown);
        assert!(!swap.apply(&mut next, false));
        assert_eq!(key_of(&next).key_value, 0x11);
    }

    #[test]
    fn win_and_right_win_map_to_control() {
        let mut swap = MacosModifierSwap::default();
        let mut left = key_action(0x5B, KeyFlag::KeyDown);
        assert!(swap.apply(&mut left, true));
        assert_eq!(
            key_of(&left),
            Key {
                key_value: 0xA2,
                scan_code: 0x1D,
                extended: false,
                flag: KeyFlag::KeyDown,
            }
        );
        let mut right = key_action(0x5C, KeyFlag::KeyDown);
        assert!(swap.apply(&mut right, true));
        assert_eq!(
            key_of(&right),
            Key {
                key_value: 0xA3,
                scan_code: 0x1D,
                extended: true,
                flag: KeyFlag::KeyDown,
            }
        );
    }

    #[test]
    fn unmapped_and_non_keyboard_actions_pass_through() {
        let mut swap = MacosModifierSwap::default();
        let mut mouse = RemoteAction::default();
        assert!(!swap.apply(&mut mouse, true));
        let mut letter = key_action(0x41, KeyFlag::KeyDown);
        assert!(!swap.apply(&mut letter, true));
        assert_eq!(key_of(&letter), key_of(&key_action(0x41, KeyFlag::KeyDown)));
    }

    #[test]
    fn keyboard_state_swaps_and_dedupes_generic_and_left_ctrl() {
        let mut swap = MacosModifierSwap::default();
        let mut state = state_action(&[(0x11, false), (0xA2, false), (0x41, false)]);
        assert!(swap.apply(&mut state, true));
        let keys = pressed(&state);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].key_value, 0x5B);
        assert_eq!(keys[1].key_value, 0x41);
        // With no modifier held the snapshot reports no change and unlatches.
        let mut plain = state_action(&[(0x41, false)]);
        assert!(!swap.apply(&mut plain, false));
        let mut ctrl = state_action(&[(0x11, false)]);
        assert!(!swap.apply(&mut ctrl, false));
        assert_eq!(pressed(&ctrl)[0].key_value, 0x11);
    }

    #[test]
    fn applies_to_follows_the_controller_platform() {
        if cfg!(target_os = "macos") {
            assert!(applies_to(HostPlatform::Windows));
            assert!(applies_to(HostPlatform::Linux));
            assert!(!applies_to(HostPlatform::MacOS));
        } else if SUPPORTED {
            assert!(applies_to(HostPlatform::MacOS));
            assert!(!applies_to(HostPlatform::Windows));
            assert!(!applies_to(HostPlatform::Linux));
        }
    }
}
