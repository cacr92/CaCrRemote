//! CaCrRemote wire protocol, ported from `libs/wire`.
//!
//! This crate is the Rust equivalent of the C++ `cacrremote_wire` static library.
//! It carries the same JSON control messages, binary file-transfer framing,
//! clipboard framing, cursor policy, and release-version comparison.
//!
//! The wire format is the contract between desktop, CLI, MCP and the mobile
//! controllers. It must stay byte-compatible with the C++ implementation; the
//! differential tests under `rust/difftest` prove that.

pub mod app_version;
pub mod constants;
pub mod cursor;
pub mod display_resolution;
pub mod display_stream_id;
pub mod file_transfer;
pub mod first_frame_retry;
pub mod nlohmann_float;
pub mod preview_subscription;
pub mod privacy_control;
pub mod remote_action;
pub mod resolution_prefs;
pub mod web_clipboard;

pub use constants::*;
