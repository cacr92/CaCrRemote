//! CaCrRemote controller logic, ported from `libs/controller`.
//!
//! The controller library mixes portable policy with MiniRTC, platform and
//! filesystem code. Each portable piece lands here and is held to the C++
//! behavior by the differential harness under `rust/difftest`.

// The session status object is one deeply nested `json!` literal.
#![recursion_limit = "256"]

pub mod controller_files;
pub mod controller_session;
pub mod cursor_presentation;
pub mod device_trust;
pub mod diagnostics;
pub mod encoded_video;
pub mod file_browser;
pub mod file_transfer_core;
pub mod frame_image;
pub mod game_input;
pub mod game_layout;
pub mod latest_frame;
pub mod macos_modifier_swap;
pub mod protocol;
pub mod relative_mouse;
pub mod video_timing;
