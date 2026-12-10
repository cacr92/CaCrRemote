//! CaCrRemote CLI logic, ported from `apps/cli`.
//!
//! The CLI drives MiniRTC through `ControllerSession`; the pure validation and
//! translation layers land here first and are held to the C++ behavior by the
//! differential harness under `rust/difftest`.

#[cfg(unix)]
pub mod agent;
pub mod automation;
#[cfg(unix)]
pub mod bridge;
#[cfg(unix)]
pub mod terminal_io;
#[cfg(unix)]
pub mod video_server;
#[cfg(unix)]
pub mod view;
