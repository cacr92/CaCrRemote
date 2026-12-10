//! macOS mouse and keyboard injection, from
//! `apps/desktop/src/platform/macos/input/{mouse,keyboard}/*`.
//!
//! Events are posted to the HID tap with the same marker, click-state and
//! modifier rules as the original. Accessibility permission is required.

use std::time::{Duration, Instant};

use cacrremote_wire::remote_action::{Key, KeyFlag, Mouse, MouseFlag};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventType, CGMouseButton, CGScrollEventUnit,
};

pub const INJECTED_EVENT_MARKER: i64 = 0x4352_4f53_5344_4553;
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_MAX_DISTANCE: i32 = 8;
const MAX_CLICK_STATE: i32 = 3;
pub const MAX_RELATIVE_MOUSE_DELTA: f32 = 10_000.0;
const KEYPAD_ENTER: u16 = 0x4C;
const FUNCTION_KEY: u16 = 0x3F;

/// Windows virtual key to macOS `CGKeyCode`, 104 keys.
pub const VK_TO_CG_KEYCODE: &[(u32, u16)] = &[
    (0x41, 0x00),
    (0x42, 0x0b),
    (0x43, 0x08),
    (0x44, 0x02),
    (0x45, 0x0e),
    (0x46, 0x03),
    (0x47, 0x05),
    (0x48, 0x04),
    (0x49, 0x22),
    (0x4a, 0x26),
    (0x4b, 0x28),
    (0x4c, 0x25),
    (0x4d, 0x2e),
    (0x4e, 0x2d),
    (0x4f, 0x1f),
    (0x50, 0x23),
    (0x51, 0x0c),
    (0x52, 0x0f),
    (0x53, 0x01),
    (0x54, 0x11),
    (0x55, 0x20),
    (0x56, 0x09),
    (0x57, 0x0d),
    (0x58, 0x07),
    (0x59, 0x10),
    (0x5a, 0x06),
    (0x30, 0x1d),
    (0x31, 0x12),
    (0x32, 0x13),
    (0x33, 0x14),
    (0x34, 0x15),
    (0x35, 0x17),
    (0x36, 0x16),
    (0x37, 0x1a),
    (0x38, 0x1c),
    (0x39, 0x19),
    (0x70, 0x7a),
    (0x71, 0x78),
    (0x72, 0x63),
    (0x73, 0x76),
    (0x74, 0x60),
    (0x75, 0x61),
    (0x76, 0x62),
    (0x77, 0x64),
    (0x78, 0x65),
    (0x79, 0x6d),
    (0x7a, 0x67),
    (0x7b, 0x6f),
    (0x1b, 0x35),
    (0x0d, 0x24),
    (0x20, 0x31),
    (0x08, 0x33),
    (0x09, 0x30),
    (0x2c, 0x69),
    (0x2d, 0x72),
    (0x2e, 0x75),
    (0x24, 0x73),
    (0x23, 0x77),
    (0x21, 0x74),
    (0x22, 0x79),
    (0x25, 0x7b),
    (0x27, 0x7c),
    (0x26, 0x7e),
    (0x28, 0x7d),
    (0x60, 0x52),
    (0x61, 0x53),
    (0x62, 0x54),
    (0x63, 0x55),
    (0x64, 0x56),
    (0x65, 0x57),
    (0x66, 0x58),
    (0x67, 0x59),
    (0x68, 0x5b),
    (0x69, 0x5c),
    (0x90, 0x47),
    (0x6e, 0x41),
    (0x6f, 0x4b),
    (0x6a, 0x43),
    (0x6d, 0x4e),
    (0x6b, 0x45),
    (0xba, 0x29),
    (0xde, 0x27),
    (0xc0, 0x32),
    (0xbc, 0x2b),
    (0xbe, 0x2f),
    (0xbf, 0x2c),
    (0xdc, 0x2a),
    (0xe2, 0x0a),
    (0xdb, 0x21),
    (0xdd, 0x1e),
    (0xbd, 0x1b),
    (0xbb, 0x18),
    (0x10, 0x38),
    (0x11, 0x3b),
    (0x12, 0x3a),
    (0x14, 0x39),
    (0xa0, 0x38),
    (0xa1, 0x3c),
    (0xa2, 0x3b),
    (0xa3, 0x3e),
    (0xa4, 0x3a),
    (0xa5, 0x3d),
    (0x5b, 0x37),
    (0x5c, 0x36),
];

/// Screen bounds in points, as returned by `CGDisplayBounds`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The display's bounds in points, matching `CGDisplayBounds`.
pub fn display_bounds(display_id: u32) -> DisplayBounds {
    let rect = CGDisplayBounds(display_id);
    DisplayBounds {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    }
}

/// `AbsoluteMouseLocation`: normalized coordinates limited to the display,
/// with the last logical point kept off the adjacent display.
pub fn absolute_point(bounds: DisplayBounds, x: f32, y: f32) -> Option<CGPoint> {
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return None;
    }
    let normalized_x = (x as f64).clamp(0.0, 1.0);
    let normalized_y = (y as f64).clamp(0.0, 1.0);
    let max_x = (bounds.x + bounds.width - 1.0).max(bounds.x);
    let max_y = (bounds.y + bounds.height - 1.0).max(bounds.y);
    Some(CGPoint {
        x: (bounds.x + normalized_x * bounds.width).clamp(bounds.x, max_x),
        y: (bounds.y + normalized_y * bounds.height).clamp(bounds.y, max_y),
    })
}

#[derive(Clone, Copy, Debug, Default)]
struct ClickTracker {
    has_last_down: bool,
    click_state: i32,
    active_click_state: i32,
    last_down: Option<Instant>,
    last_x: i32,
    last_y: i32,
}

impl ClickTracker {
    fn begin(&mut self, x: i32, y: i32, now: Instant) -> i32 {
        let continues = self.has_last_down
            && self
                .last_down
                .is_some_and(|last| now.duration_since(last) <= DOUBLE_CLICK_INTERVAL)
            && (x - self.last_x).abs() <= DOUBLE_CLICK_MAX_DISTANCE
            && (y - self.last_y).abs() <= DOUBLE_CLICK_MAX_DISTANCE;
        self.click_state = if continues {
            (self.click_state + 1).min(MAX_CLICK_STATE)
        } else {
            1
        };
        self.active_click_state = self.click_state;
        self.has_last_down = true;
        self.last_down = Some(now);
        self.last_x = x;
        self.last_y = y;
        self.active_click_state
    }

    fn end(&mut self, x: i32, y: i32) -> i32 {
        let click_state = self.active_click_state;
        if (x - self.last_x).abs() > DOUBLE_CLICK_MAX_DISTANCE
            || (y - self.last_y).abs() > DOUBLE_CLICK_MAX_DISTANCE
        {
            self.has_last_down = false;
            self.click_state = 0;
            self.active_click_state = 1;
        }
        click_state
    }
}

/// Modifier key state, in Windows virtual-key codes.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModifierState {
    shift: bool,
    control: bool,
    alternate: bool,
    command: bool,
    caps: bool,
}

impl ModifierState {
    pub fn update(&mut self, key_value: u32, down: bool) {
        let target = match key_value {
            0x10 | 0xA0 | 0xA1 => &mut self.shift,
            0x11 | 0xA2 | 0xA3 => &mut self.control,
            0x12 | 0xA4 | 0xA5 => &mut self.alternate,
            0x5B | 0x5C => &mut self.command,
            0x14 => &mut self.caps,
            _ => return,
        };
        *target = down;
    }

    pub fn flags(&self) -> CGEventFlags {
        let mut flags = CGEventFlags(0);
        if self.shift {
            flags |= CGEventFlags::MaskShift;
        }
        if self.control {
            flags |= CGEventFlags::MaskControl;
        }
        if self.alternate {
            flags |= CGEventFlags::MaskAlternate;
        }
        if self.command {
            flags |= CGEventFlags::MaskCommand;
        }
        if self.caps {
            flags |= CGEventFlags::MaskAlphaShift;
        }
        flags
    }
}

/// `vkCodeToCGKeyCode` lookup with the keypad-Enter exception.
pub fn cg_keycode(key_value: u32, extended: bool, scan_code: u32) -> Option<u16> {
    if key_value == 0x0D && extended && scan_code & 0xFF == 0x1C {
        return Some(KEYPAD_ENTER);
    }
    VK_TO_CG_KEYCODE
        .iter()
        .find_map(|(vk, code)| (*vk == key_value).then_some(*code))
}

pub fn is_function_key(keycode: u16) -> bool {
    matches!(
        keycode,
        0x7A | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6D | 0x67 | 0x6F
    )
}

fn is_arrow(keycode: u16) -> bool {
    matches!(keycode, 0x7B..=0x7E)
}

fn post(event: Option<&CGEvent>) {
    CGEvent::post(CGEventTapLocation::HIDEventTap, event);
}

fn mark(event: Option<&CGEvent>) {
    CGEvent::set_integer_value_field(
        event,
        CGEventField::EventSourceUserData,
        INJECTED_EVENT_MARKER,
    );
}

/// Injects remote mouse and keyboard events into the local session.
pub struct MacInputInjector {
    displays: Vec<DisplayBounds>,
    pressed_buttons: u8,
    left_tracker: ClickTracker,
    right_tracker: ClickTracker,
    middle_tracker: ClickTracker,
    modifiers: ModifierState,
}

impl MacInputInjector {
    pub fn new(displays: Vec<DisplayBounds>) -> Self {
        Self {
            displays,
            pressed_buttons: 0,
            left_tracker: ClickTracker::default(),
            right_tracker: ClickTracker::default(),
            middle_tracker: ClickTracker::default(),
            modifiers: ModifierState::default(),
        }
    }

    pub fn set_displays(&mut self, displays: Vec<DisplayBounds>) {
        if !displays.is_empty() {
            self.displays = displays;
        }
    }

    pub fn modifiers(&self) -> &ModifierState {
        &self.modifiers
    }

    /// `SendMouseCommand`; returns false when the event could not be built.
    pub fn send_mouse(&mut self, mouse: &Mouse, display_index: i32) -> bool {
        self.send_mouse_at(mouse, display_index, Instant::now())
    }

    fn send_mouse_at(&mut self, mouse: &Mouse, display_index: i32, now: Instant) -> bool {
        let mut point: CGPoint;
        let mut delta = (0i64, 0i64);
        if mouse.relative {
            let Some(cursor) = CGEvent::new(None) else {
                return false;
            };
            point = CGEvent::location(Some(&cursor));
            if mouse.flag == MouseFlag::Move {
                if !mouse.dx.is_finite() || !mouse.dy.is_finite() {
                    return false;
                }
                let dx = mouse
                    .dx
                    .clamp(-MAX_RELATIVE_MOUSE_DELTA, MAX_RELATIVE_MOUSE_DELTA);
                let dy = mouse
                    .dy
                    .clamp(-MAX_RELATIVE_MOUSE_DELTA, MAX_RELATIVE_MOUSE_DELTA);
                delta = (dx.round() as i64, dy.round() as i64);
                point.x += delta.0 as f64;
                point.y += delta.1 as f64;
            }
        } else {
            let Some(bounds) = usize::try_from(display_index)
                .ok()
                .and_then(|index| self.displays.get(index))
            else {
                return false;
            };
            let Some(absolute) = absolute_point(*bounds, mouse.x, mouse.y) else {
                return false;
            };
            point = absolute;
        }
        let tracked_x = point.x.round() as i32;
        let tracked_y = point.y.round() as i32;

        let left = CGMouseButton::Left;
        let right = CGMouseButton::Right;
        let center = CGMouseButton::Center;
        let mut click_state = 1;
        let event = match mouse.flag {
            MouseFlag::LeftDown => {
                click_state = self.left_tracker.begin(tracked_x, tracked_y, now);
                CGEvent::new_mouse_event(None, CGEventType::LeftMouseDown, point, left)
            }
            MouseFlag::LeftUp => {
                click_state = self.left_tracker.end(tracked_x, tracked_y);
                CGEvent::new_mouse_event(None, CGEventType::LeftMouseUp, point, left)
            }
            MouseFlag::RightDown => {
                click_state = self.right_tracker.begin(tracked_x, tracked_y, now);
                CGEvent::new_mouse_event(None, CGEventType::RightMouseDown, point, right)
            }
            MouseFlag::RightUp => {
                click_state = self.right_tracker.end(tracked_x, tracked_y);
                CGEvent::new_mouse_event(None, CGEventType::RightMouseUp, point, right)
            }
            MouseFlag::MiddleDown => {
                click_state = self.middle_tracker.begin(tracked_x, tracked_y, now);
                CGEvent::new_mouse_event(None, CGEventType::OtherMouseDown, point, center)
            }
            MouseFlag::MiddleUp => {
                click_state = self.middle_tracker.end(tracked_x, tracked_y);
                CGEvent::new_mouse_event(None, CGEventType::OtherMouseUp, point, center)
            }
            MouseFlag::WheelVertical | MouseFlag::WheelHorizontal => {
                let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
                    return false;
                };
                // CALLERS: keep the marker on the source so scroll smoothers
                // can retag copies of this event.
                CGEventSource::set_user_data(Some(&source), INJECTED_EVENT_MARKER);
                let vertical = mouse.flag == MouseFlag::WheelVertical;
                let event = CGEvent::new_scroll_wheel_event2(
                    Some(&source),
                    CGScrollEventUnit::Line,
                    2,
                    if vertical { mouse.s } else { 0 },
                    if vertical { 0 } else { mouse.s },
                    0,
                );
                if let Some(event) = event.as_deref() {
                    if display_index >= 0 {
                        CGEvent::set_location(Some(event), point);
                    }
                    post(Some(event));
                }
                return event.is_some();
            }
            MouseFlag::Move => {
                let (event_type, button) = if self.pressed_buttons & 1 != 0 {
                    (CGEventType::LeftMouseDragged, left)
                } else if self.pressed_buttons & 2 != 0 {
                    (CGEventType::RightMouseDragged, right)
                } else if self.pressed_buttons & 4 != 0 {
                    (CGEventType::OtherMouseDragged, center)
                } else {
                    (CGEventType::MouseMoved, left)
                };
                CGEvent::new_mouse_event(None, event_type, point, button)
            }
        };
        let Some(event) = event else {
            return false;
        };
        let event_ref = Some(event.as_ref());
        CGEvent::set_flags(event_ref, self.modifiers.flags());
        if mouse.relative && mouse.flag == MouseFlag::Move {
            CGEvent::set_integer_value_field(event_ref, CGEventField::MouseEventDeltaX, delta.0);
            CGEvent::set_integer_value_field(event_ref, CGEventField::MouseEventDeltaY, delta.1);
        }
        if matches!(
            mouse.flag,
            MouseFlag::LeftDown
                | MouseFlag::LeftUp
                | MouseFlag::RightDown
                | MouseFlag::RightUp
                | MouseFlag::MiddleDown
                | MouseFlag::MiddleUp
        ) {
            CGEvent::set_integer_value_field(
                event_ref,
                CGEventField::MouseEventClickState,
                i64::from(click_state.clamp(1, MAX_CLICK_STATE)),
            );
        }
        mark(event_ref);
        post(event_ref);

        let bit = match mouse.flag {
            MouseFlag::LeftDown | MouseFlag::LeftUp => 1u8,
            MouseFlag::RightDown | MouseFlag::RightUp => 2,
            MouseFlag::MiddleDown | MouseFlag::MiddleUp => 4,
            _ => 0,
        };
        if bit != 0 {
            if matches!(
                mouse.flag,
                MouseFlag::LeftDown | MouseFlag::RightDown | MouseFlag::MiddleDown
            ) {
                self.pressed_buttons |= bit;
            } else {
                self.pressed_buttons &= !bit;
            }
        }
        true
    }

    /// `SendKeyboardCommand`; extended keypad Enter and arrow flags are kept.
    pub fn send_key(&mut self, key: &Key) -> bool {
        let down = key.flag == KeyFlag::KeyDown;
        self.modifiers.update(key.key_value as u32, down);
        let Some(keycode) = cg_keycode(key.key_value as u32, key.extended, key.scan_code) else {
            return true;
        };
        let Some(event) = CGEvent::new_keyboard_event(None, keycode, down) else {
            return false;
        };
        let event_ref = Some(event.as_ref());
        let mut flags = self.modifiers.flags();
        if keycode == KEYPAD_ENTER {
            flags |= CGEventFlags::MaskNumericPad;
        }
        if is_arrow(keycode) {
            flags |= CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn;
        }
        CGEvent::set_flags(event_ref, flags);
        mark(event_ref);
        post(event_ref);

        if is_function_key(keycode) && !down {
            let Some(release) = CGEvent::new_keyboard_event(None, FUNCTION_KEY, false) else {
                return false;
            };
            mark(Some(release.as_ref()));
            post(Some(release.as_ref()));
        }
        true
    }

    /// `SendTextCommand`: newlines and tabs become key presses, everything
    /// else is a Unicode keyboard event pair.
    pub fn send_text(&mut self, text: &str) -> bool {
        if text.is_empty() || text.len() > 4096 {
            return false;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut index = 0;
        while index < units.len() {
            let unit = units[index];
            if unit == u16::from(b'\n') || unit == u16::from(b'\r') || unit == u16::from(b'\t') {
                let key_value = if unit == u16::from(b'\t') { 0x09 } else { 0x0D };
                for flag in [KeyFlag::KeyDown, KeyFlag::KeyUp] {
                    if !self.send_key(&Key {
                        key_value,
                        flag,
                        ..Key::default()
                    }) {
                        return false;
                    }
                }
                index += 1;
                // A CRLF pair is one newline.
                if unit == u16::from(b'\r')
                    && index < units.len()
                    && units[index] == u16::from(b'\n')
                {
                    index += 1;
                }
                continue;
            }
            let count = if (0xD800..=0xDBFF).contains(&unit) && index + 1 < units.len() {
                2
            } else {
                1
            };
            for down in [true, false] {
                let Some(event) = CGEvent::new_keyboard_event(None, 0, down) else {
                    return false;
                };
                let event_ref = Some(event.as_ref());
                CGEvent::set_flags(event_ref, CGEventFlags(0));
                // SAFETY: the slice holds at least `count` UTF-16 units.
                unsafe {
                    CGEvent::keyboard_set_unicode_string(
                        event_ref,
                        count as _,
                        units[index..].as_ptr(),
                    );
                }
                mark(event_ref);
                post(event_ref);
            }
            index += count;
        }
        true
    }

    /// Releases every button and modifier still held by a remote peer.
    pub fn release_all(&mut self) -> bool {
        let Some(cursor) = CGEvent::new(None) else {
            return false;
        };
        let point = CGEvent::location(Some(&cursor));
        let events = [
            (1u8, CGEventType::LeftMouseUp, CGMouseButton::Left),
            (2, CGEventType::RightMouseUp, CGMouseButton::Right),
            (4, CGEventType::OtherMouseUp, CGMouseButton::Center),
        ];
        let mut ok = true;
        for (bit, event_type, button) in events {
            if self.pressed_buttons & bit == 0 {
                continue;
            }
            let Some(event) = CGEvent::new_mouse_event(None, event_type, point, button) else {
                ok = false;
                continue;
            };
            CGEvent::set_flags(Some(event.as_ref()), CGEventFlags(0));
            mark(Some(event.as_ref()));
            post(Some(event.as_ref()));
            self.pressed_buttons &= !bit;
        }
        self.left_tracker = ClickTracker::default();
        self.right_tracker = ClickTracker::default();
        self.middle_tracker = ClickTracker::default();
        self.modifiers = ModifierState::default();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> DisplayBounds {
        DisplayBounds {
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 600.0,
        }
    }

    #[test]
    fn absolute_positions_clamp_to_the_display() {
        let point = absolute_point(bounds(), 0.5, 0.5).unwrap();
        assert_eq!((point.x, point.y), (500.0, 350.0));
        let point = absolute_point(bounds(), -1.0, 2.0).unwrap();
        assert_eq!((point.x, point.y), (100.0, 649.0));
        assert!(absolute_point(
            DisplayBounds {
                width: 0.0,
                ..bounds()
            },
            0.5,
            0.5
        )
        .is_none());
    }

    #[test]
    fn clicks_chain_inside_the_interval_and_distance() {
        let mut tracker = ClickTracker::default();
        let start = Instant::now();
        assert_eq!(tracker.begin(10, 10, start), 1);
        tracker.end(10, 10);
        assert_eq!(tracker.begin(12, 13, start + Duration::from_millis(400)), 2);
        tracker.end(13, 13);
        assert_eq!(tracker.begin(14, 14, start + Duration::from_millis(700)), 3);
        // Leaving the distance resets the chain.
        assert_eq!(tracker.end(40, 40), 3);
        assert_eq!(tracker.begin(40, 40, start + Duration::from_millis(800)), 1);
        // Too slow also restarts.
        let mut slow = ClickTracker::default();
        slow.begin(0, 0, start);
        assert_eq!(slow.end(0, 0), 1);
        assert_eq!(slow.begin(0, 0, start + Duration::from_millis(600)), 1);
    }

    #[test]
    fn keycodes_and_modifier_flags_match_the_original() {
        assert_eq!(cg_keycode(0x41, false, 0), Some(0x00));
        assert_eq!(cg_keycode(0x0D, false, 0), Some(0x24));
        assert_eq!(cg_keycode(0x0D, true, 0x1C), Some(KEYPAD_ENTER));
        assert_eq!(cg_keycode(0x0D, true, 0x9C), Some(0x24));
        assert_eq!(cg_keycode(0xFF, false, 0), None);
        assert!(is_function_key(0x7A));
        assert!(!is_function_key(0x24));

        let mut modifiers = ModifierState::default();
        modifiers.update(0xA2, true);
        modifiers.update(0xA1, true);
        assert_eq!(
            modifiers.flags(),
            CGEventFlags::MaskControl | CGEventFlags::MaskShift
        );
        modifiers.update(0xA2, false);
        assert_eq!(modifiers.flags(), CGEventFlags::MaskShift);
        modifiers.update(0x5B, true);
        modifiers.update(0x14, true);
        assert_eq!(
            modifiers.flags(),
            CGEventFlags::MaskShift | CGEventFlags::MaskCommand | CGEventFlags::MaskAlphaShift
        );
    }

    #[test]
    fn every_mapped_key_is_unique_per_virtual_key() {
        assert_eq!(VK_TO_CG_KEYCODE.len(), 104);
        for (index, (vk, code)) in VK_TO_CG_KEYCODE.iter().enumerate() {
            assert!(
                VK_TO_CG_KEYCODE[index + 1..]
                    .iter()
                    .all(|(other, _)| other != vk),
                "duplicate vk {vk:#x}"
            );
            assert!(
                *code <= 0x7F || *code == 0x0A,
                "unexpected keycode {code:#x}"
            );
        }
    }
}
