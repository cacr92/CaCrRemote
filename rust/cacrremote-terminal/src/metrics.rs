//! Port of `libs/terminal/src/terminal_metrics.cpp`.
//!
//! Keeps reported cell geometry across queries and never combines partial
//! replies from different query cycles.

use crate::Viewport;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TerminalMetrics {
    cell_width: f64,
    cell_height: f64,
    pixel_width: i32,
    pixel_height: i32,
    columns: i32,
    rows: i32,
    queried: bool,
    direct_reply: bool,
}

impl TerminalMetrics {
    pub fn begin_query(&mut self) {
        self.queried = true;
        self.direct_reply = false;
        self.pixel_width = 0;
        self.pixel_height = 0;
        self.columns = 0;
        self.rows = 0;
    }

    pub fn report(&mut self, sequence: &[u8]) {
        if !self.queried
            || sequence.len() < 9
            || !sequence.starts_with(b"\x1b[")
            || sequence.last() != Some(&b't')
        {
            return;
        }
        let body = &sequence[2..sequence.len() - 1];
        let mut parts = body.split(|byte| *byte == b';');
        let (Some(kind), Some(height), Some(width)) = (parts.next(), parts.next(), parts.next())
        else {
            return;
        };
        if parts.next().is_some() {
            return;
        }
        let (Some(kind), Some(height), Some(width)) = (
            parse_positive(kind),
            parse_positive(height),
            parse_positive(width),
        ) else {
            return;
        };
        match kind {
            6 => {
                // CSI 16 t replies with character height, then width.
                if self.set_cell_size(width as f64, height as f64) {
                    self.direct_reply = true;
                }
            }
            4 => {
                self.pixel_width = width;
                self.pixel_height = height;
            }
            8 => {
                self.columns = width;
                self.rows = height;
            }
            _ => return,
        }
        // VTE supports text-area pixels/cells even when CSI 16 t is unavailable.
        if !self.direct_reply
            && self.pixel_width != 0
            && self.pixel_height != 0
            && self.columns != 0
            && self.rows != 0
        {
            self.set_cell_size(
                f64::from(self.pixel_width) / f64::from(self.columns),
                f64::from(self.pixel_height) / f64::from(self.rows),
            );
        }
    }

    pub fn apply(&self, viewport: &mut Viewport) {
        if !self.known() {
            return;
        }
        viewport.cell_aspect = self.cell_width / self.cell_height;
        viewport.pixel_width = (self.cell_width * f64::from(viewport.columns)).round() as i32;
        viewport.pixel_height = (self.cell_height * f64::from(viewport.rows)).round() as i32;
    }

    pub fn known(&self) -> bool {
        self.cell_width > 0.0
    }

    fn set_cell_size(&mut self, width: f64, height: f64) -> bool {
        if width < 1.0
            || height < 1.0
            || width > 1024.0
            || height > 1024.0
            || width / height < 0.2
            || width / height > 2.0
        {
            return false;
        }
        self.cell_width = width;
        self.cell_height = height;
        true
    }
}

/// `std::from_chars` for a positive int: digits only, no sign, no overflow.
fn parse_positive(text: &[u8]) -> Option<i32> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value: i64 = 0;
    for byte in text {
        value = value * 10 + i64::from(byte - b'0');
        if value > 1_048_576 {
            return None;
        }
    }
    let value = value as i32;
    (value > 0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> TerminalMetrics {
        let mut metrics = TerminalMetrics::default();
        metrics.begin_query();
        metrics
    }

    #[test]
    fn parses_direct_cell_replies() {
        let mut metrics = metrics();
        metrics.report(b"\x1b[6;18;9t");
        assert!(metrics.known());
        let mut viewport = Viewport::default();
        metrics.apply(&mut viewport);
        assert_eq!(viewport.cell_aspect, 0.5);
        assert_eq!(viewport.pixel_width, 720);
        assert_eq!(viewport.pixel_height, 414);
    }

    #[test]
    fn derives_cells_from_pixel_and_character_replies() {
        let mut metrics = metrics();
        metrics.report(b"\x1b[4;480;800t");
        metrics.report(b"\x1b[8;24;40t");
        assert!(metrics.known());
        let mut viewport = Viewport::default();
        metrics.apply(&mut viewport);
        assert_eq!(viewport.cell_aspect, 1.0);
        assert_eq!(viewport.pixel_width, 1600);
        assert_eq!(viewport.pixel_height, 460);
    }

    #[test]
    fn ignores_replies_outside_a_query() {
        let mut metrics = TerminalMetrics::default();
        metrics.report(b"\x1b[6;18;9t");
        assert!(!metrics.known());
    }

    #[test]
    fn rejects_malformed_and_out_of_range_replies() {
        let mut metrics = metrics();
        for reply in [
            &b"\x1b[6;18t"[..],
            b"\x1b[6;18;9;1t",
            b"\x1b[6;0;9t",
            b"\x1b[6;18;x9t",
            b"\x1b[6;-18;9t",
            b"\x1b[6;18;9u",
            b"\x1b[7;18;9t",
            b"\x1b[6;2000;9t",
            b"\x1b[6;100;9t",
        ] {
            metrics.report(reply);
        }
        assert!(!metrics.known());
    }

    #[test]
    fn begin_query_discards_partial_state() {
        let mut metrics = metrics();
        metrics.report(b"\x1b[4;480;800t");
        metrics.begin_query();
        metrics.report(b"\x1b[8;24;40t");
        assert!(!metrics.known());
    }

    #[test]
    fn accepts_the_cell_aspect_limits() {
        let mut at_limit = metrics();
        at_limit.report(b"\x1b[6;10;2t");
        assert!(at_limit.known());
        let mut too_narrow = metrics();
        too_narrow.report(b"\x1b[6;11;2t");
        assert!(!too_narrow.known());
        let mut too_wide = metrics();
        too_wide.report(b"\x1b[6;5;11t");
        assert!(!too_wide.known());
    }
}
