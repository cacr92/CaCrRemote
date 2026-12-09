//! CrossDesk desktop business layer, ported from `apps/desktop/src`.
//!
//! Platform capture/input code, the MiniRTC bridge and the Tauri UI arrive in
//! their own units; this crate starts with the portable state machines.

pub mod announcement_inbox;
pub mod build_identity;
pub mod clipboard_controller;
pub mod clipboard_file_protocol;
pub mod clipboard_file_transfer;
pub mod clipboard_text_channels;
pub mod config_center;
pub mod connection_auth;
pub mod cursor_image;
pub mod cursor_image_decode;
pub mod desktop_automation;
pub mod device_login;
pub mod device_presence;
pub mod gui_state;
pub mod history_record;
pub mod host_session;
pub mod hpke;
pub mod identity_cache;
pub mod identity_store;
pub mod ini;
pub mod lan_auth_limiter;
pub mod lan_certificate;
pub mod lan_channel_policy;
pub mod lan_dial_policy;
pub mod lan_identity;
pub mod lan_identity_store;
pub mod lan_mdns_wire;
pub mod lan_password_store;
pub mod lan_session;
pub mod lan_signal;
pub mod lan_tls;
pub mod lan_transport_policy;
pub mod legacy_display_input;
pub mod legacy_history;
pub mod local_host_status;
pub mod net_traffic_stats;
pub mod preview_subscriptions;
pub mod privacy;
pub mod private_file;
pub mod rd_log;
pub mod received_video_stats;
pub mod recent_connection_ids;
pub mod recent_connections_store;
pub mod remote_input;
pub mod session_lifecycle;
pub mod shared_cursor_state;
pub mod thumbnail_image;
pub mod trusted_devices;
pub mod unlock_exchange;
pub mod update_checker;
pub mod update_controller;
pub mod updater;
pub mod video_latency;
