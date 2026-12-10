//! CaCrRemote MCP server, ported from `apps/mcp`.
//!
//! The browser panels under `apps/mcp/ui` stay web assets; this crate is the
//! Node side of the app: device store, session broker and MCP server.

pub mod browser;
pub mod browser_host;
pub mod common;
pub mod engine;
pub mod environment;
pub mod native;
pub mod schema;
pub mod server;
pub mod sessions;
pub mod store;
pub mod terminal;
pub mod terminal_view;
pub mod tool_text;
