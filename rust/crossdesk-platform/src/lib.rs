//! CrossDesk platform layer, ported from `apps/desktop/src/platform`.
//!
//! Portable ownership and buffer plumbing lands first; the per-OS capture and
//! input backends follow (unit 8).

pub mod captured_nv12_frame;

pub use captured_nv12_frame::{CapturedFrame, FramePool};
