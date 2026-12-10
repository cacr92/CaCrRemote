//! CaCrRemote terminal renderer, ported from `libs/terminal`.

pub mod input;
pub mod kitty;
pub mod metrics;
pub mod render;
pub mod sixel;
pub mod status;

pub use input::{Input, Session};
pub use kitty::{
    kitty, kitty_present, kitty_reply, kitty_shared_upload, parse_kitty_ack, KittyAck,
};
pub use metrics::TerminalMetrics;
pub use render::{
    convert, difference, fit, image_pixels, layout, layout_frame, lines, map_pointer, Cell,
    DecodedFrame, Grid, PixelFrame, Rect,
};
pub use sixel::{sixel, sixel_reply, sixel_viewport};
pub use status::{status_lines, StatusBar};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnsiDetail {
    Half,
    Quadrant,
}

/// Terminal viewport settings. Mirrors `cacrremote::terminal::Viewport`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub columns: i32,
    pub rows: i32,
    pub cell_aspect: f64,
    pub utf8: bool,
    pub colors: i32,
    pub detail: AnsiDetail,
    pub zoom: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub pixel_width: i32,
    pub pixel_height: i32,
    pub native: bool,
    pub pixel_mode: bool,
    pub row_offset: i32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 23,
            cell_aspect: 0.5,
            utf8: true,
            colors: 24,
            detail: AnsiDetail::Half,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            pixel_width: 0,
            pixel_height: 0,
            native: false,
            pixel_mode: false,
            row_offset: 0,
        }
    }
}
