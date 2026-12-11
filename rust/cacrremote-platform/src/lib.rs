//! CaCrRemote platform layer, ported from `apps/desktop/src/platform`.
//!
//! Portable ownership and buffer plumbing lands first; the per-OS capture and
//! input backends follow (unit 8).

pub mod autostart_task;
pub mod captured_nv12_frame;
pub mod file_offer;
pub mod hdr_tone_map;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod instance_activation;
pub mod keyboard_capture_chords;
#[cfg(target_os = "macos")]
pub mod macos_autostart;
pub mod macos_capture;
#[cfg(target_os = "macos")]
pub mod macos_clipboard;
#[cfg(target_os = "macos")]
pub mod macos_drop_directory;
#[cfg(target_os = "macos")]
pub mod macos_file_offer;
#[cfg(target_os = "macos")]
pub mod macos_headless_display;
#[cfg(target_os = "macos")]
pub mod macos_input;
#[cfg(target_os = "macos")]
pub mod macos_muted_tap;
#[cfg(target_os = "macos")]
pub mod macos_paths;
#[cfg(target_os = "macos")]
pub mod macos_permissions;
#[cfg(target_os = "macos")]
pub mod macos_privacy;
#[cfg(target_os = "macos")]
pub mod macos_privacy_capture;
#[cfg(target_os = "macos")]
pub mod macos_privacy_display;
#[cfg(target_os = "macos")]
pub mod macos_resolution;
#[cfg(target_os = "macos")]
pub mod macos_sck;
#[cfg(target_os = "macos")]
pub mod macos_screen_lock;
#[cfg(target_os = "macos")]
pub mod macos_speaker;
#[cfg(target_os = "macos")]
pub mod macos_system_info;
#[cfg(target_os = "macos")]
pub mod macos_update;
#[cfg(target_os = "macos")]
pub mod macos_window;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod microphone;
pub mod nv12_scaler;
pub mod privacy_controller;
pub mod runtime_daemon;
#[cfg(target_os = "macos")]
pub mod runtime_daemon_macos;
#[cfg(target_os = "windows")]
pub mod runtime_daemon_windows;
pub mod sdr_color;
pub mod session_microphone_defaults;
pub mod single_instance;
pub mod speaker_capture;
pub mod video_resolution;
#[cfg(target_os = "windows")]
pub mod windows_autostart;
pub mod windows_capture;
pub mod windows_clipboard;
#[cfg(target_os = "windows")]
pub mod windows_dxgi_capture;
#[cfg(target_os = "windows")]
pub mod windows_file_offer;
#[cfg(target_os = "windows")]
pub mod windows_gdi_capture;
#[cfg(target_os = "windows")]
pub mod windows_hdr_capture;
pub mod windows_input;
#[cfg(target_os = "windows")]
pub mod windows_keyboard_capture;
pub mod windows_privacy;
#[cfg(target_os = "windows")]
pub mod windows_privacy_display;
#[cfg(target_os = "windows")]
pub mod windows_privacy_screen;
#[cfg(target_os = "windows")]
pub mod windows_resolution;
#[cfg(target_os = "windows")]
pub mod windows_screen_lock;
#[cfg(target_os = "windows")]
pub mod windows_send_input;
pub mod windows_service;
#[cfg(target_os = "windows")]
pub mod windows_speaker;
#[cfg(target_os = "windows")]
pub mod windows_system_info;
#[cfg(target_os = "windows")]
pub mod windows_update;
#[cfg(target_os = "windows")]
pub mod windows_virtual_display;
#[cfg(target_os = "windows")]
pub mod windows_wgc_capture;

pub use captured_nv12_frame::{CapturedFrame, FramePool};
pub use windows_capture::{DisplayInfo, DisplayPresence, ScreenCaptureMethod};
