//! Chord decisions for the controller's Windows keyboard hook. Kept free of
//! Win32 calls so this policy is tested on every host; see
//! [`crate::windows_keyboard_capture`].

pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_F: u32 = 0x46;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;
pub const VK_MENU: u32 = 0x12;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;

/// Whether an edge is swallowed, belongs to the local fullscreen shortcut, or
/// requests one fullscreen toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChordDecision {
    pub intercept: bool,
    pub local_fullscreen: bool,
    pub toggle_fullscreen: bool,
}

/// State the hook keeps across key edges.
#[derive(Default)]
pub struct ChordState {
    win_left: bool,
    win_right: bool,
    alt_left: bool,
    alt_right: bool,
    alt_generic: bool,
    ctrl_left: bool,
    ctrl_right: bool,
    ctrl_generic: bool,
    shift_left: bool,
    shift_right: bool,
    shift_generic: bool,
    /// Ctrl+right Alt with adjacent, same-time edges is AltGr.
    left_ctrl_time: Option<u32>,
    altgr: bool,
    fullscreen_f_owned: bool,
}

impl ChordState {
    /// Returns whether the hook should intercept this edge and if it should
    /// enqueue a local fullscreen toggle.
    pub fn handle(
        &mut self,
        vk: u32,
        down: bool,
        repeat: bool,
        time: u32,
        fullscreen_allowed: bool,
    ) -> ChordDecision {
        let repeat = repeat || (down && self.is_down(vk));
        if vk == VK_RMENU && down && !repeat {
            self.altgr = self.left_ctrl_time == Some(time);
        }
        self.left_ctrl_time = None;
        if vk == VK_LCONTROL && down && !repeat {
            self.left_ctrl_time = Some(time);
        }

        if vk == VK_CONTROL || vk == VK_LCONTROL || vk == VK_RCONTROL {
            match vk {
                VK_LCONTROL => self.ctrl_left = down,
                VK_RCONTROL => self.ctrl_right = down,
                _ => self.ctrl_generic = down,
            }
            return ChordDecision::default();
        }
        if vk == VK_SHIFT || vk == VK_LSHIFT || vk == VK_RSHIFT {
            match vk {
                VK_LSHIFT => self.shift_left = down,
                VK_RSHIFT => self.shift_right = down,
                _ => self.shift_generic = down,
            }
            return ChordDecision::default();
        }

        if vk == VK_F {
            if self.fullscreen_f_owned {
                if !down {
                    self.fullscreen_f_owned = false;
                }
                return ChordDecision {
                    intercept: true,
                    local_fullscreen: true,
                    toggle_fullscreen: false,
                };
            }
            if down
                && !repeat
                && !self.altgr
                && self.ctrl_down()
                && self.alt_down()
                && !self.shift_down()
                && !self.win_down()
                && fullscreen_allowed
            {
                self.fullscreen_f_owned = true;
                return ChordDecision {
                    intercept: true,
                    local_fullscreen: true,
                    toggle_fullscreen: true,
                };
            }
        }

        let intercept = match vk {
            VK_LWIN => {
                self.win_left = down;
                true
            }
            VK_RWIN => {
                self.win_right = down;
                true
            }
            VK_LMENU | VK_MENU => {
                if vk == VK_LMENU {
                    self.alt_left = down;
                } else {
                    self.alt_generic = down;
                }
                true
            }
            VK_RMENU => {
                self.alt_right = down;
                if down {
                    !self.altgr
                } else if self.altgr {
                    self.altgr = false;
                    false
                } else {
                    true
                }
            }
            VK_ESCAPE if self.ctrl_down() && !self.win_down() && !self.alt_down() => true,
            _ => self.win_down() || self.alt_down(),
        };
        ChordDecision {
            intercept,
            local_fullscreen: false,
            toggle_fullscreen: false,
        }
    }

    pub fn cancel_fullscreen(&mut self) {
        self.fullscreen_f_owned = false;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn is_down(&self, vk: u32) -> bool {
        match vk {
            VK_LCONTROL => self.ctrl_left,
            VK_RCONTROL => self.ctrl_right,
            VK_CONTROL => self.ctrl_generic,
            VK_LSHIFT => self.shift_left,
            VK_RSHIFT => self.shift_right,
            VK_SHIFT => self.shift_generic,
            VK_LMENU => self.alt_left,
            VK_RMENU => self.alt_right,
            VK_MENU => self.alt_generic,
            VK_LWIN => self.win_left,
            VK_RWIN => self.win_right,
            _ => false,
        }
    }

    fn ctrl_down(&self) -> bool {
        self.ctrl_left || self.ctrl_right || self.ctrl_generic
    }

    fn shift_down(&self) -> bool {
        self.shift_left || self.shift_right || self.shift_generic
    }

    fn win_down(&self) -> bool {
        self.win_left || self.win_right
    }

    fn alt_down(&self) -> bool {
        self.alt_left || self.alt_generic || (self.alt_right && !self.altgr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(state: &mut ChordState, vk: u32, down: bool, time: u32) -> ChordDecision {
        state.handle(vk, down, false, time, true)
    }

    #[test]
    fn plain_keys_and_modifiers_pass_through() {
        let mut state = ChordState::default();
        assert!(!edge(&mut state, b'A' as u32, true, 1).intercept);
        assert!(!edge(&mut state, 0x09, true, 2).intercept); // Tab
        assert!(!edge(&mut state, VK_LCONTROL, true, 3).intercept);
        assert!(!edge(&mut state, VK_LSHIFT, true, 4).intercept);
    }

    #[test]
    fn left_alt_chords_are_swallowed_until_alt_is_released() {
        let mut state = ChordState::default();
        assert!(edge(&mut state, VK_LMENU, true, 1).intercept);
        assert!(edge(&mut state, 0x09, true, 2).intercept); // Alt+Tab
        assert!(edge(&mut state, 0x09, false, 3).intercept);
        assert!(edge(&mut state, VK_LMENU, false, 4).intercept);
        assert!(!edge(&mut state, 0x09, true, 5).intercept);
    }

    #[test]
    fn win_chords_are_swallowed_until_win_is_released() {
        let mut state = ChordState::default();
        assert!(edge(&mut state, VK_LWIN, true, 1).intercept);
        assert!(edge(&mut state, b'D' as u32, true, 2).intercept);
        assert!(edge(&mut state, b'D' as u32, false, 3).intercept);
        assert!(edge(&mut state, VK_LWIN, false, 4).intercept);
        assert!(!edge(&mut state, b'D' as u32, true, 5).intercept);
    }

    #[test]
    fn ctrl_escape_is_swallowed_but_ctrl_tab_is_not() {
        let mut state = ChordState::default();
        assert!(!edge(&mut state, VK_LCONTROL, true, 1).intercept);
        assert!(edge(&mut state, VK_ESCAPE, true, 2).intercept);
        assert!(!edge(&mut state, 0x09, true, 3).intercept); // Ctrl+Tab
    }

    #[test]
    fn right_alt_is_captured_but_adjacent_ctrl_right_alt_is_altgr() {
        let mut state = ChordState::default();
        assert!(edge(&mut state, VK_RMENU, true, 1).intercept);
        assert!(edge(&mut state, 0x09, true, 2).intercept); // Alt+Tab
        assert!(edge(&mut state, VK_RMENU, false, 3).intercept);

        let mut state = ChordState::default();
        assert!(!edge(&mut state, VK_LCONTROL, true, 10).intercept);
        assert!(!edge(&mut state, VK_RMENU, true, 10).intercept);
        assert!(!edge(&mut state, b'E' as u32, true, 11).intercept);
        assert!(!edge(&mut state, VK_RMENU, false, 12).intercept);
    }

    #[test]
    fn ctrl_alt_f_is_local_and_repeat_edges_only_toggle_once() {
        let mut state = ChordState::default();
        edge(&mut state, VK_LCONTROL, true, 1);
        edge(&mut state, VK_LMENU, true, 2);
        let first = edge(&mut state, VK_F, true, 3);
        assert!(first.local_fullscreen);
        assert!(first.toggle_fullscreen);

        let repeat = state.handle(VK_F, true, true, 4, true);
        assert!(repeat.local_fullscreen);
        assert!(!repeat.toggle_fullscreen);
        let release = edge(&mut state, VK_F, false, 5);
        assert!(release.local_fullscreen);
        assert!(!release.toggle_fullscreen);
    }

    #[test]
    fn fullscreen_shortcut_rejects_altgr_shift_and_unfocused_streams() {
        let mut altgr = ChordState::default();
        edge(&mut altgr, VK_LCONTROL, true, 10);
        edge(&mut altgr, VK_RMENU, true, 10);
        assert!(!edge(&mut altgr, VK_F, true, 11).local_fullscreen);

        let mut shifted = ChordState::default();
        edge(&mut shifted, VK_LCONTROL, true, 20);
        edge(&mut shifted, VK_LSHIFT, true, 21);
        edge(&mut shifted, VK_LMENU, true, 22);
        assert!(!edge(&mut shifted, VK_F, true, 23).local_fullscreen);

        let mut unfocused = ChordState::default();
        edge(&mut unfocused, VK_LCONTROL, true, 30);
        edge(&mut unfocused, VK_LMENU, true, 31);
        assert!(
            !unfocused
                .handle(VK_F, true, false, 32, false)
                .local_fullscreen
        );
    }
}
