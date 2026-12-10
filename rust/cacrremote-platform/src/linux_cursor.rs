//! Linux cursor names and premultiplied pixels, from
//! `apps/desktop/src/platform/linux/common/linux_cursor_shape.cpp` and
//! `common/captured_cursor_image.h`.

use cacrremote_wire::cursor::RemoteCursorShape;

/// Alias order matters: exact matches win before suffix matches.
pub const CURSOR_ALIASES: &[(&str, RemoteCursorShape)] = &[
    ("help", RemoteCursorShape::Help),
    ("question-arrow", RemoteCursorShape::Help),
    ("left-ptr-help", RemoteCursorShape::Help),
    ("whats-this", RemoteCursorShape::Help),
    ("dnd-ask", RemoteCursorShape::Help),
    ("pointer", RemoteCursorShape::Pointer),
    ("hand", RemoteCursorShape::Pointer),
    ("hand1", RemoteCursorShape::Pointer),
    ("hand2", RemoteCursorShape::Pointer),
    ("link", RemoteCursorShape::Pointer),
    ("pointing-hand", RemoteCursorShape::Pointer),
    ("progress", RemoteCursorShape::Progress),
    ("left-ptr-watch", RemoteCursorShape::Progress),
    ("half-busy", RemoteCursorShape::Progress),
    ("wait", RemoteCursorShape::Wait),
    ("watch", RemoteCursorShape::Wait),
    ("crosshair", RemoteCursorShape::Crosshair),
    ("cross", RemoteCursorShape::Crosshair),
    ("cross-reverse", RemoteCursorShape::Crosshair),
    ("tcross", RemoteCursorShape::Crosshair),
    ("cell", RemoteCursorShape::Crosshair),
    ("plus", RemoteCursorShape::Crosshair),
    ("target", RemoteCursorShape::Crosshair),
    ("dotbox", RemoteCursorShape::Crosshair),
    ("dot-box-mask", RemoteCursorShape::Crosshair),
    ("text", RemoteCursorShape::Text),
    ("xterm", RemoteCursorShape::Text),
    ("ibeam", RemoteCursorShape::Text),
    ("vertical-text", RemoteCursorShape::Text),
    ("alias", RemoteCursorShape::Alias),
    ("dnd-link", RemoteCursorShape::Alias),
    ("copy", RemoteCursorShape::Copy),
    ("dnd-copy", RemoteCursorShape::Copy),
    ("move", RemoteCursorShape::Move),
    ("fleur", RemoteCursorShape::Move),
    ("size-all", RemoteCursorShape::Move),
    ("all-scroll", RemoteCursorShape::Move),
    ("dnd-move", RemoteCursorShape::Move),
    ("no-drop", RemoteCursorShape::NoDrop),
    ("dnd-no-drop", RemoteCursorShape::NoDrop),
    ("dnd-none", RemoteCursorShape::NoDrop),
    ("not-allowed", RemoteCursorShape::NotAllowed),
    ("forbidden", RemoteCursorShape::NotAllowed),
    ("crossed-circle", RemoteCursorShape::NotAllowed),
    ("circle", RemoteCursorShape::NotAllowed),
    ("pirate", RemoteCursorShape::NotAllowed),
    ("grab", RemoteCursorShape::Grab),
    ("openhand", RemoteCursorShape::Grab),
    ("open-hand", RemoteCursorShape::Grab),
    ("grabbing", RemoteCursorShape::Grabbing),
    ("closedhand", RemoteCursorShape::Grabbing),
    ("closed-hand", RemoteCursorShape::Grabbing),
    ("col-resize", RemoteCursorShape::ColResize),
    ("row-resize", RemoteCursorShape::RowResize),
    ("n-resize", RemoteCursorShape::NResize),
    ("top-side", RemoteCursorShape::NResize),
    ("top-tee", RemoteCursorShape::NResize),
    ("sb-up-arrow", RemoteCursorShape::NResize),
    ("e-resize", RemoteCursorShape::EResize),
    ("right-side", RemoteCursorShape::EResize),
    ("right-tee", RemoteCursorShape::EResize),
    ("sb-right-arrow", RemoteCursorShape::EResize),
    ("s-resize", RemoteCursorShape::SResize),
    ("bottom-side", RemoteCursorShape::SResize),
    ("bottom-tee", RemoteCursorShape::SResize),
    ("sb-down-arrow", RemoteCursorShape::SResize),
    ("w-resize", RemoteCursorShape::WResize),
    ("left-side", RemoteCursorShape::WResize),
    ("left-tee", RemoteCursorShape::WResize),
    ("sb-left-arrow", RemoteCursorShape::WResize),
    ("ne-resize", RemoteCursorShape::NeResize),
    ("top-right-corner", RemoteCursorShape::NeResize),
    ("ur-angle", RemoteCursorShape::NeResize),
    ("nw-resize", RemoteCursorShape::NwResize),
    ("top-left-corner", RemoteCursorShape::NwResize),
    ("ul-angle", RemoteCursorShape::NwResize),
    ("se-resize", RemoteCursorShape::SeResize),
    ("bottom-right-corner", RemoteCursorShape::SeResize),
    ("lr-angle", RemoteCursorShape::SeResize),
    ("sw-resize", RemoteCursorShape::SwResize),
    ("bottom-left-corner", RemoteCursorShape::SwResize),
    ("ll-angle", RemoteCursorShape::SwResize),
    ("ew-resize", RemoteCursorShape::EwResize),
    ("sb-h-double-arrow", RemoteCursorShape::EwResize),
    ("h-double-arrow", RemoteCursorShape::EwResize),
    ("size-hor", RemoteCursorShape::EwResize),
    ("split-h", RemoteCursorShape::EwResize),
    ("exchange", RemoteCursorShape::EwResize),
    ("ns-resize", RemoteCursorShape::NsResize),
    ("sb-v-double-arrow", RemoteCursorShape::NsResize),
    ("v-double-arrow", RemoteCursorShape::NsResize),
    ("double-arrow", RemoteCursorShape::NsResize),
    ("size-ver", RemoteCursorShape::NsResize),
    ("split-v", RemoteCursorShape::NsResize),
    ("nesw-resize", RemoteCursorShape::NeswResize),
    ("fd-double-arrow", RemoteCursorShape::NeswResize),
    ("size-bdiag", RemoteCursorShape::NeswResize),
    ("nwse-resize", RemoteCursorShape::NwseResize),
    ("bd-double-arrow", RemoteCursorShape::NwseResize),
    ("size-fdiag", RemoteCursorShape::NwseResize),
    ("default", RemoteCursorShape::Default),
    ("left-ptr", RemoteCursorShape::Default),
    ("left-arrow", RemoteCursorShape::Default),
    ("arrow", RemoteCursorShape::Default),
    ("top-left-arrow", RemoteCursorShape::Default),
    ("right-ptr", RemoteCursorShape::Default),
    ("center-ptr", RemoteCursorShape::Default),
    ("context-menu", RemoteCursorShape::Default),
];

/// Underscores and whitespace become `-`; ASCII letters are lowercased.
pub fn normalize_cursor_name(raw: &str) -> String {
    raw.bytes()
        .map(|byte| match byte {
            b'_' | b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r' => '-',
            _ => byte.to_ascii_lowercase() as char,
        })
        .collect()
}

/// `ShapeFromLinuxCursorName`: exact alias first, then a `-alias` suffix so
/// toolkit-prefixed names such as `theme-pointer` still resolve.
pub fn shape_from_linux_cursor_name(raw: &str) -> RemoteCursorShape {
    let name = normalize_cursor_name(raw);
    for (alias, shape) in CURSOR_ALIASES {
        if name == *alias {
            return *shape;
        }
    }
    for (alias, shape) in CURSOR_ALIASES {
        if name.len() > alias.len() + 1 && name.ends_with(alias) {
            let prefix = &name[..name.len() - alias.len()];
            if prefix.ends_with('-') {
                return *shape;
            }
        }
    }
    RemoteCursorShape::Default
}

fn straight_channel(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        return 0;
    }
    let value = (channel as u32 * 255 + alpha as u32 / 2) / alpha as u32;
    value.min(255) as u8
}

/// `WriteStraightCursorPixel`: ARGB with premultiplied channels to straight
/// RGBA.
pub fn write_straight_cursor_pixel(argb: u32) -> [u8; 4] {
    let alpha = (argb >> 24) as u8;
    [
        straight_channel((argb >> 16) as u8, alpha),
        straight_channel((argb >> 8) as u8, alpha),
        straight_channel(argb as u8, alpha),
        alpha,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalize_and_match_aliases() {
        assert_eq!(normalize_cursor_name("Left_Ptr"), "left-ptr");
        assert_eq!(normalize_cursor_name("left ptr"), "left-ptr");
        assert_eq!(normalize_cursor_name("XTERM"), "xterm");
        assert_eq!(
            shape_from_linux_cursor_name("left_ptr"),
            RemoteCursorShape::Default
        );
        assert_eq!(
            shape_from_linux_cursor_name("hand2"),
            RemoteCursorShape::Pointer
        );
        assert_eq!(
            shape_from_linux_cursor_name("theme-pointer"),
            RemoteCursorShape::Pointer
        );
        // Exact aliases win over a suffix of a longer alias.
        assert_eq!(
            shape_from_linux_cursor_name("pointer-progress"),
            RemoteCursorShape::Progress
        );
        assert_eq!(
            shape_from_linux_cursor_name("my-theme-wait"),
            RemoteCursorShape::Wait
        );
        assert_eq!(
            shape_from_linux_cursor_name("pointer_theme"),
            RemoteCursorShape::Default
        );
        assert_eq!(
            shape_from_linux_cursor_name("unknown-cursor"),
            RemoteCursorShape::Default
        );
    }

    #[test]
    fn premultiplied_pixels_become_straight_rgba() {
        assert_eq!(write_straight_cursor_pixel(0x0000_0000), [0, 0, 0, 0]);
        assert_eq!(
            write_straight_cursor_pixel(0xFFFF_FFFF),
            [255, 255, 255, 255]
        );
        assert_eq!(write_straight_cursor_pixel(0xFF80_4020), [128, 64, 32, 255]);
        // 50% alpha premultiplied white stays white.
        assert_eq!(
            write_straight_cursor_pixel(0x8080_8080),
            [255, 255, 255, 128]
        );
        // Rounding matches the C++ integer expression.
        assert_eq!(write_straight_cursor_pixel(0x8040_2010), [128, 64, 32, 128]);
    }
}
