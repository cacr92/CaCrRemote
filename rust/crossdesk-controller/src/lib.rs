//! CrossDesk controller logic, ported from `libs/controller`.
//!
//! The controller library mixes portable policy with MiniRTC, platform and
//! filesystem code. Each portable piece lands here and is held to the C++
//! behavior by the differential harness under `rust/difftest`.

pub mod controller_files;
pub mod cursor_presentation;
pub mod device_trust;
pub mod file_browser;
pub mod file_transfer_core;
pub mod game_input;
pub mod game_layout;
pub mod protocol;
pub mod relative_mouse;
pub mod video_timing;
