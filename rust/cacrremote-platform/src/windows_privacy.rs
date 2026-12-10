//! Portable Windows privacy-window policy, from `platform/windows/privacy`.
//!
//! Topology matching and the display-affinity constant compile everywhere; the
//! HWND broker process and band windows stay in the Windows backend.

/// `kPrivacyWindowDisplayAffinity`: show the cover locally while capture sees
/// the desktop behind it (`WDA_EXCLUDEFROMCAPTURE`).
pub const PRIVACY_WINDOW_DISPLAY_AFFINITY: u32 = 0x0000_0011;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn same_rect(a: Rect, b: Rect) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// `MatchPrivacyTopology`: every monitor has exactly one cover over it.
pub fn match_privacy_topology(monitors: &[Rect], covers: &[Rect]) -> bool {
    monitors.len() == covers.len()
        && monitors
            .iter()
            .all(|monitor| covers.iter().any(|cover| same_rect(*cover, *monitor)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn every_monitor_needs_its_own_cover() {
        let monitors = [rect(0, 0, 1920, 1080), rect(1920, 0, 3840, 1080)];
        assert!(match_privacy_topology(
            &monitors,
            &[rect(1920, 0, 3840, 1080), rect(0, 0, 1920, 1080)]
        ));
        // A missing, extra or misplaced cover fails.
        assert!(!match_privacy_topology(&monitors, &monitors[..1]));
        assert!(!match_privacy_topology(
            &monitors,
            &[monitors[0], monitors[1], monitors[1]]
        ));
        assert!(!match_privacy_topology(
            &monitors,
            &[monitors[0], rect(1920, 0, 3840, 1079)]
        ));
        assert!(match_privacy_topology(&[], &[]));
        assert!(!same_rect(monitors[0], monitors[1]));
    }
}
