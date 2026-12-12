//! CaCrRemote desktop client on Tauri 2.
//!
//! The web UI talks to the ported business layer in `cacrremote-core`; the
//! host shell in `host.rs`, the controller shell in `session.rs` and the
//! platform backends in `cacrremote-platform` provide capture, input and the
//! MiniRTC session.

mod clipboard;
mod display_modes;
mod gallery;
mod host;
mod session;
mod transfers;
pub mod update;
mod viewer_clipboard;
#[cfg(target_os = "windows")]
pub mod windows_drivers;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cacrremote_core::build_identity::build_identity;
use cacrremote_core::config_center::{
    ConfigCenter, ConnectionMode, Language, LoadMode, PrivacyScreenMode, ProxyMode, ProxySettings,
    TurnMode, VIDEO_ENCODE_FORMATS,
};
use cacrremote_core::diagnostic_export::{self, DiagnosticLogDirectories, ExportError};
use cacrremote_core::identity_cache::IdentityCache;
use cacrremote_core::identity_store;
use cacrremote_core::rd_log;
use cacrremote_core::trusted_devices::TrustedDevices;
use cacrremote_core::{log_info, log_warn};
use cacrremote_minirtc::{
    normalize_network_proxy, normalize_signaling_proxy, valid_proxy_settings, ProxyKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Emitter, Manager};

const APP_NAME: &str = "CaCrRemote";
const LANGUAGES: &str = include_str!("../../../../localization/catalog.json");

/// Set once the tray icon exists; closing the window then hides it.
static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);

struct Paths {
    config_dir: PathBuf,
    cache_dir: PathBuf,
    log_dir: PathBuf,
    lan_dir: PathBuf,
}

struct AppState {
    config: Mutex<ConfigCenter>,
    paths: Paths,
    identity: Arc<Mutex<IdentityCache>>,
    sessions: Sessions,
    pending: Mutex<HashMap<String, PendingConnect>>,
    host: host::Host,
    gallery: gallery::Gallery,
    updates: update::Updates,
    /// The Windows service owns the host; this window only imports the
    /// machine identity and publishes settings changes back to it.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    managed: AtomicBool,
}

/// Controller sessions keyed by the window that owns them; every window has
/// one, and the main window's lives under `main`.
struct Sessions {
    map: Mutex<HashMap<String, Arc<session::Session>>>,
    next: AtomicU64,
    focused: Mutex<String>,
}

impl Sessions {
    fn new() -> Self {
        let mut map = HashMap::new();
        map.insert("main".to_string(), Arc::new(session::Session::new("main")));
        Self {
            map: Mutex::new(map),
            next: AtomicU64::new(0),
            focused: Mutex::new("main".to_string()),
        }
    }

    fn get_or_create(&self, label: &str) -> Arc<session::Session> {
        let mut map = self
            .map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(label.to_string())
            .or_insert_with(|| Arc::new(session::Session::new(label)))
            .clone()
    }

    fn get(&self, label: &str) -> Option<Arc<session::Session>> {
        self.map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(label)
            .cloned()
    }

    fn all(&self) -> Vec<Arc<session::Session>> {
        self.map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect()
    }

    fn others(&self, label: &str) -> Vec<Arc<session::Session>> {
        self.all()
            .into_iter()
            .filter(|session| session.label() != label)
            .collect()
    }

    fn labels_for(&self, remote_id: &str) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|session| session.remote_id() == remote_id)
            .map(|session| session.label().to_string())
            .collect()
    }

    fn remove(&self, label: &str) -> Option<Arc<session::Session>> {
        self.map
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(label)
    }

    fn next_label(&self) -> String {
        let next = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        format!("session-{next}")
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn focused(&self) -> Arc<session::Session> {
        let label = self
            .focused
            .lock()
            .map(|label| label.clone())
            .unwrap_or_else(|_| "main".to_string());
        self.get_or_create(&label)
    }

    fn set_focused(&self, label: &str, focused: bool) {
        if focused {
            if let Ok(mut current) = self.focused.lock() {
                *current = label.to_string();
            }
            if let Some(session) = self.get(label) {
                session.set_focused(true);
            }
        } else if let Some(session) = self.get(label) {
            session.set_focused(false);
        }
    }
}

/// What a session window connects to once its UI is ready.
#[derive(Clone)]
enum PendingConnect {
    Id {
        remote_id: String,
        remember: bool,
    },
    Lan {
        address: String,
        port: u16,
        credential: String,
        remember: bool,
    },
}

/// The GUI's claim on the machine identity, released when the window exits.
#[cfg(target_os = "windows")]
static GUI_IDENTITY: Mutex<Option<cacrremote_platform::windows_service::unattended::GuiIdentity>> =
    Mutex::new(None);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsDto {
    language_setting: i64,
    direct_ip_mode: bool,
    enable_ip_direct: bool,
    ip_direct_only: bool,
    video_encode_format: usize,
    direct_start_bitrate_bps: i32,
    relay_start_bitrate_bps: i32,
    force_relay: bool,
    desktop_realtime_rate_control: bool,
    proxy_mode: i32,
    proxy_url: String,
    proxy_username: String,
    proxy_credential: String,
    signal_server_host: String,
    signal_server_port: i32,
    self_hosted: bool,
    autostart: bool,
    daemon: bool,
    privacy_screen: bool,
    privacy_local_unlock: bool,
    privacy_mode: i32,
    lock_on_disconnect: bool,
    trusted_devices_only: bool,
    save_remote_previews: bool,
    auto_virtual_display: bool,
    pause_video_when_minimized: bool,
    use_remote_cursor: bool,
    clipboard_sync: bool,
    mute_local_audio: bool,
    mute_local_audio_available: bool,
    file_transfer_save_path: String,
    swap_macos_ctrl_cmd: bool,
    swap_macos_ctrl_cmd_available: bool,
    macos_immersive_fullscreen: bool,
    macos_immersive_fullscreen_available: bool,
}

impl SettingsDto {
    fn load(config: &ConfigCenter) -> Self {
        let proxy = config.proxy_settings();
        Self {
            language_setting: config.language().setting_value(),
            direct_ip_mode: config.connection_mode() == ConnectionMode::DirectIp,
            enable_ip_direct: config.is_ip_direct_enabled(),
            ip_direct_only: config.is_ip_direct_only(),
            video_encode_format: config.video_encode_format_index(),
            direct_start_bitrate_bps: config.direct_start_bitrate_bps(),
            relay_start_bitrate_bps: config.relay_start_bitrate_bps(),
            force_relay: config.is_force_relay(),
            desktop_realtime_rate_control: config.is_desktop_realtime_rate_control_enabled(),
            proxy_mode: proxy_mode_value(proxy.mode),
            proxy_url: proxy.url.clone(),
            proxy_username: proxy.username.clone(),
            proxy_credential: proxy.credential.clone(),
            signal_server_host: if config.signal_server_host().is_empty() {
                config.default_server_host().to_string()
            } else {
                config.signal_server_host().to_string()
            },
            signal_server_port: config.signal_server_port(),
            self_hosted: config.is_self_hosted(),
            autostart: config.is_autostart_enabled(),
            daemon: config.is_daemon_enabled(),
            privacy_screen: config.is_privacy_screen_enabled(),
            privacy_local_unlock: config.is_privacy_local_unlock_allowed(),
            privacy_mode: privacy_mode_index(config),
            lock_on_disconnect: config.is_lock_on_disconnect(),
            trusted_devices_only: config.is_trusted_devices_only(),
            save_remote_previews: config.is_save_remote_previews(),
            auto_virtual_display: config.is_auto_virtual_display_enabled(),
            pause_video_when_minimized: config.is_pause_video_when_minimized(),
            use_remote_cursor: config.use_remote_cursor(),
            clipboard_sync: config.is_clipboard_sync_enabled(),
            mute_local_audio: config.is_mute_local_audio(),
            mute_local_audio_available:
                cacrremote_platform::speaker_capture::platform_supports_muted_output(),
            file_transfer_save_path: config.file_transfer_save_path().to_string(),
            swap_macos_ctrl_cmd: config.is_swap_macos_ctrl_cmd(),
            swap_macos_ctrl_cmd_available: cacrremote_controller::macos_modifier_swap::SUPPORTED,
            macos_immersive_fullscreen: config.is_macos_immersive_fullscreen_enabled(),
            macos_immersive_fullscreen_available: cfg!(target_os = "macos"),
        }
    }

    fn apply(&self, config: &mut ConfigCenter) -> Result<(), String> {
        config.set_language(Language::from_setting(self.language_setting));
        // Direct-connect build: ignore any stored ID-mode, IP-disable or relay
        // choice so a stale client cannot bring the server paths back.
        config.set_connection_mode(ConnectionMode::DirectIp);
        config.set_network_access(true, true);
        if let Some(format) = VIDEO_ENCODE_FORMATS.get(self.video_encode_format) {
            config.set_video_encode_format(*format);
        }
        if config.turn_mode() != TurnMode::Disabled {
            config.set_turn_mode(TurnMode::Disabled);
        }
        config.set_desktop_realtime_rate_control(self.desktop_realtime_rate_control);
        config.set_proxy_settings(ProxySettings {
            mode: proxy_mode_from_value(self.proxy_mode),
            url: self.proxy_url.clone(),
            username: self.proxy_username.clone(),
            credential: self.proxy_credential.clone(),
        });
        if self.signal_server_port > 0 {
            config.set_server_port(self.signal_server_port);
        }
        config.set_self_hosted(self.self_hosted);
        config.set_autostart(self.autostart);
        config.set_daemon(self.daemon);
        config.set_privacy_screen(self.privacy_screen);
        config.set_privacy_local_unlock(self.privacy_local_unlock);
        apply_privacy_mode(config, self.privacy_mode);
        config.set_lock_on_disconnect(self.lock_on_disconnect);
        config.set_trusted_devices_only(self.trusted_devices_only);
        config.set_save_remote_previews(self.save_remote_previews);
        config.set_auto_virtual_display(self.auto_virtual_display);
        config.set_pause_video_when_minimized(self.pause_video_when_minimized);
        config.set_use_remote_cursor(self.use_remote_cursor);
        config.set_clipboard_sync_enabled(self.clipboard_sync);
        config.set_mute_local_audio(self.mute_local_audio);
        config.set_swap_macos_ctrl_cmd(self.swap_macos_ctrl_cmd);
        if config.is_macos_immersive_fullscreen_enabled() != self.macos_immersive_fullscreen {
            config.set_macos_immersive_fullscreen(self.macos_immersive_fullscreen);
        }
        if !config.set_file_transfer_save_path(&self.file_transfer_save_path) {
            return Err("Invalid file save path".into());
        }
        config.save().map_err(|error| error.to_string())
    }
}

/// Applies the login item on platforms with a ported autostart backend.
#[cfg(target_os = "macos")]
fn apply_autostart(enabled: bool) -> bool {
    use cacrremote_platform::macos_autostart;
    if enabled {
        let executable = macos_autostart::autostart_executable_path();
        !executable.is_empty() && macos_autostart::enable_autostart(APP_NAME, &executable)
    } else {
        !macos_autostart::is_autostart_enabled(APP_NAME)
            || macos_autostart::disable_autostart(APP_NAME)
    }
}

#[cfg(target_os = "windows")]
fn apply_autostart(enabled: bool) -> bool {
    use cacrremote_platform::windows_autostart;
    if enabled {
        let executable = windows_autostart::autostart_executable_path();
        !executable.is_empty() && windows_autostart::enable_autostart(APP_NAME, &executable)
    } else {
        !windows_autostart::is_autostart_enabled(APP_NAME)
            || windows_autostart::disable_autostart(APP_NAME)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn apply_autostart(_enabled: bool) -> bool {
    true
}

fn proxy_mode_value(mode: ProxyMode) -> i32 {
    match mode {
        ProxyMode::Off | ProxyMode::Invalid => 0,
        ProxyMode::System => 1,
        ProxyMode::Manual => 2,
        ProxyMode::SignalingOnly => 3,
    }
}

/// Settings transport for the privacy mode: 0 cover, 1 black, 2 display off.
fn privacy_mode_index(config: &ConfigCenter) -> i32 {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        match config.privacy_screen_mode() {
            PrivacyScreenMode::Cover => 0,
            PrivacyScreenMode::Black => 1,
            PrivacyScreenMode::DisplayOff => 2,
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = config;
        0
    }
}

fn apply_privacy_mode(config: &mut ConfigCenter, mode: i32) {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let mode = match mode {
            1 => PrivacyScreenMode::Black,
            2 => PrivacyScreenMode::DisplayOff,
            _ => PrivacyScreenMode::Cover,
        };
        config.set_privacy_screen_mode(mode);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (config, mode);
    }
}

fn proxy_mode_from_value(value: i32) -> ProxyMode {
    match value {
        1 => ProxyMode::System,
        2 => ProxyMode::Manual,
        3 => ProxyMode::SignalingOnly,
        _ => ProxyMode::Off,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildInfo {
    version: &'static str,
    cacrremote_revision: &'static str,
    cacrremote_state: &'static str,
    minirtc_revision: &'static str,
    minirtc_state: &'static str,
}

#[tauri::command]
fn settings(state: tauri::State<'_, AppState>) -> Result<SettingsDto, String> {
    let config = state.config.lock().map_err(|_| "Settings unavailable")?;
    Ok(SettingsDto::load(&config))
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PermissionStatusDto {
    accessibility: bool,
    screen_recording: bool,
    migration_running: bool,
    migration_failed: bool,
}

#[tauri::command]
fn macos_permission_status() -> PermissionStatusDto {
    #[cfg(target_os = "macos")]
    {
        let status = cacrremote_platform::macos_permissions::status();
        PermissionStatusDto {
            accessibility: status.accessibility,
            screen_recording: status.screen_recording,
            migration_running: status.migration_running,
            migration_failed: status.migration_failed,
        }
    }
    #[cfg(not(target_os = "macos"))]
    PermissionStatusDto::default()
}

/// `kind` is `screen` or `accessibility`.
#[tauri::command]
fn macos_request_permission(kind: String) {
    #[cfg(target_os = "macos")]
    {
        use cacrremote_platform::macos_permissions::PermissionKind;
        let kind = if kind == "accessibility" {
            PermissionKind::Accessibility
        } else {
            PermissionKind::ScreenCapture
        };
        cacrremote_platform::macos_permissions::request(kind);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = kind;
}

#[tauri::command]
fn macos_retry_permission_migration() {
    #[cfg(target_os = "macos")]
    cacrremote_platform::macos_permissions::start_migration(true);
}

#[cfg(target_os = "macos")]
fn sync_immersive_fullscreen(window: &tauri::Window) {
    let enabled = window
        .state::<AppState>()
        .config
        .lock()
        .map(|config| config.is_macos_immersive_fullscreen_enabled())
        .unwrap_or(true);
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    cacrremote_platform::macos_window::set_immersive_fullscreen(fullscreen && enabled);
}

#[tauri::command]
fn save_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    mut settings: SettingsDto,
) -> Result<(), String> {
    let kind = match settings.proxy_mode {
        0 => None,
        1 | 2 => Some(ProxyKind::Full),
        3 => Some(ProxyKind::SignalingOnly),
        _ => return Err("Invalid proxy settings".into()),
    };
    if let Some(kind) = kind {
        let normalize = match kind {
            ProxyKind::Full => normalize_network_proxy,
            ProxyKind::SignalingOnly => normalize_signaling_proxy,
        };
        settings.proxy_url = normalize(&settings.proxy_url).ok_or("Invalid proxy address")?;
        if !valid_proxy_settings(
            kind.into(),
            &settings.proxy_url,
            &settings.proxy_username,
            &settings.proxy_credential,
        ) {
            return Err("Invalid proxy settings".into());
        }
    } else if !settings.proxy_url.is_empty()
        || !settings.proxy_username.is_empty()
        || !settings.proxy_credential.is_empty()
    {
        return Err("Invalid proxy settings".into());
    }
    let mut config = state.config.lock().map_err(|_| "Settings unavailable")?;
    let previous_ip_direct = config.is_ip_direct_enabled();
    let previous_ip_only = config.is_ip_direct_only();
    let previous_autostart = config.is_autostart_enabled();
    let previous_daemon = config.is_daemon_enabled();
    settings.apply(&mut config)?;
    let ip_direct = config.is_ip_direct_enabled();
    let ip_only = config.is_ip_direct_only();
    let autostart = config.is_autostart_enabled();
    let daemon = config.is_daemon_enabled();
    drop(config);
    if autostart != previous_autostart && !apply_autostart(autostart) {
        // Keep the stored preference in step with the login item that exists.
        if let Ok(mut config) = state.config.lock() {
            let _ = config.set_autostart(previous_autostart);
        }
        return Err("Cannot configure autostart".into());
    }
    if daemon != previous_daemon
        && cacrremote_platform::runtime_daemon::set_enabled(daemon).is_err()
    {
        // Keep the stored preference in step with the watcher that exists.
        if let Ok(mut config) = state.config.lock() {
            let _ = config.set_daemon(previous_daemon);
        }
        return Err("Cannot configure restart after abnormal exit".into());
    }
    // Turning on IP-only mode stops the ID-signaling host and controller,
    // like `StopIdConnections` in the C++ client.
    if ip_only && !previous_ip_only {
        state.host.stop();
        for session in state.sessions.all() {
            session.stop(&app);
        }
    } else if ip_direct != previous_ip_direct && state.host.snapshot().running {
        // The LAN listener is created when the host loop starts, so a running
        // host cannot pick up the new IP-direct setting; the user starts it again.
        state.host.stop();
    }
    state.host.set_clipboard_sync(settings.clipboard_sync);
    for session in state.sessions.all() {
        let key = session.preference_key();
        let clipboard_sync = state
            .config
            .lock()
            .map(|config| {
                config.is_clipboard_sync_enabled()
                    && (key.is_empty() || config.is_device_clipboard_sync_enabled(&key))
            })
            .unwrap_or(false);
        session.set_clipboard_sync(clipboard_sync);
        session.set_macos_modifier_swap(settings.swap_macos_ctrl_cmd);
    }
    state
        .host
        .set_lock_on_disconnect(settings.lock_on_disconnect);
    state.host.set_mute_local_audio(settings.mute_local_audio);
    #[cfg(target_os = "macos")]
    state
        .host
        .set_headless_enabled(settings.auto_virtual_display);
    if let Ok(config) = state.config.lock() {
        state.host.set_privacy_settings(&config);
    }
    #[cfg(target_os = "windows")]
    publish_managed_snapshot(&state)?;
    Ok(())
}

#[tauri::command]
fn localization_catalog() -> &'static str {
    LANGUAGES
}

#[tauri::command]
fn identity(state: tauri::State<'_, AppState>) -> Result<Option<Value>, String> {
    identity_store::read(&state.paths.config_dir.join("trusted-devices"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrustedDeviceDto {
    public_key: String,
    name: String,
    device_id: String,
    fingerprint: String,
}

fn open_trusted_devices(state: &AppState) -> Result<TrustedDevices, String> {
    let require_existing = state
        .config
        .lock()
        .map_err(|_| "Settings unavailable")?
        .is_trusted_devices_only();
    TrustedDevices::open(
        &state.paths.config_dir.join("trusted-devices"),
        &state.paths.cache_dir,
        require_existing,
    )
}

#[tauri::command]
fn trusted_devices(state: tauri::State<'_, AppState>) -> Result<Vec<TrustedDeviceDto>, String> {
    Ok(open_trusted_devices(&state)?
        .list()
        .into_iter()
        .map(|device| TrustedDeviceDto {
            fingerprint: TrustedDevices::fingerprint_of(&device.public_key).unwrap_or_default(),
            public_key: device.public_key,
            name: device.name,
            device_id: device.device_id,
        })
        .collect())
}

#[tauri::command]
fn remove_trusted_device(
    state: tauri::State<'_, AppState>,
    public_key: String,
) -> Result<(), String> {
    open_trusted_devices(&state)?.remove(&public_key)?;
    #[cfg(target_os = "windows")]
    publish_managed_snapshot(&state)?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalIdentityDto {
    device_id: String,
    self_hosted_id: String,
    registered: bool,
}

/// The local device ID used by direct connections, never the credential half.
#[tauri::command]
fn local_identity(state: tauri::State<'_, AppState>) -> Result<LocalIdentityDto, String> {
    let (direct_only, self_hosted) = {
        let config = state.config.lock().map_err(|_| "Settings unavailable")?;
        (config.is_ip_direct_only(), config.is_self_hosted())
    };
    let identity = state.identity.lock().map_err(|_| "Identity unavailable")?;
    // Direct connections use the LAN identity created on this machine; no
    // signaling service assigns one.
    let device_id = if direct_only {
        let running = state.host.lan_status().identity;
        if running.is_empty() {
            // The identity exists even before the listener starts, so the ID
            // is visible on first launch.
            cacrremote_core::lan_identity_store::LanIdentity::open(&state.paths.lan_dir)
                .map(|identity| identity.id().to_string())
                .unwrap_or_default()
        } else {
            running
        }
    } else {
        identity
            .active_identity(self_hosted)
            .split('@')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    Ok(LocalIdentityDto {
        registered: !device_id.is_empty(),
        device_id,
        self_hosted_id: identity.self_hosted_id.clone(),
    })
}

impl AppState {
    fn session_for(&self, label: &str) -> Arc<session::Session> {
        self.sessions.get_or_create(label)
    }

    /// Runs an input action on the window's session and, when group control is
    /// on there, mirrors it to every other connected session.
    fn apply_input<R>(
        &self,
        label: &str,
        action: impl Fn(&mut cacrremote_controller::controller_session::ControllerSession) -> R,
    ) -> Result<R, String> {
        let session = self.session_for(label);
        let result = session.with(&action)?;
        if session.group_control() {
            for other in self.sessions.others(label) {
                if other.connected() {
                    let _ = other.with(&action);
                }
            }
        }
        Ok(result)
    }
}

fn connect_id_session(
    app: &tauri::AppHandle,
    state: &AppState,
    session: &session::Session,
    remote_id: &str,
    remember: bool,
) -> Result<session::SessionSnapshot, String> {
    let remote_id = remote_id.trim();
    if remote_id.is_empty() {
        return Err("Enter a remote device ID".into());
    }
    let config = state.config.lock().map_err(|_| "Settings unavailable")?;
    if config.is_ip_direct_only() {
        return Err("IP direct mode does not use ID connections".into());
    }
    let history_directory = state.paths.cache_dir.join("thumbnails");
    let self_hosted = config.is_self_hosted();
    let active = state
        .identity
        .lock()
        .map_err(|_| "Identity unavailable")?
        .active_identity(self_hosted)
        .to_string();
    let device_id = active.split('@').next().unwrap_or_default().to_string();
    // Opening also creates or migrates the signing key the host uses, so the
    // controller can answer a trusted-only host's challenge.
    let trusted_directory = state.paths.config_dir.join("trusted-devices");
    let _ = TrustedDevices::open(&trusted_directory, &state.paths.cache_dir, false);
    let trust_seed = identity_store::read(&trusted_directory)
        .ok()
        .flatten()
        .and_then(|identity| {
            identity
                .get("trust_private_key")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let trust = trust_seed.map(|seed| session::DeviceTrust {
        device_id,
        name: host::host_name(),
        seed,
    });
    session.start(
        app,
        &config,
        &state.paths.log_dir.to_string_lossy(),
        &history_directory,
        remote_id,
        remember,
        trust,
    )
}

/// Applies the wall's saved stream settings to a wall session's preview.
fn apply_wall_preview(state: &AppState, session: &session::Session) {
    let Ok(settings) = state.gallery.stream_settings() else {
        return;
    };
    let (width, height) = match settings.resolution {
        0 | 7 => (640, 360),
        index => {
            let resolution = &cacrremote_core::gallery::STREAM_RESOLUTIONS[index as usize];
            (resolution.width, resolution.height)
        }
    };
    let fps = cacrremote_core::gallery::STREAM_FRAME_RATES
        .get(settings.frame_rate as usize)
        .copied()
        .unwrap_or(15)
        .clamp(1, 60);
    let bitrate = settings.bandwidth_mbps.max(1) * 125_000;
    let _ = session.with(|controller| controller.set_preview(fps, width, height, 0, bitrate));
}

fn connect_lan_session(
    app: &tauri::AppHandle,
    state: &AppState,
    session: &session::Session,
    address: &str,
    port: u16,
    credential: &str,
    remember: bool,
) -> Result<session::SessionSnapshot, String> {
    let config = state.config.lock().map_err(|_| "Settings unavailable")?;
    if !config.is_ip_direct_enabled() {
        return Err("LAN direct connections are disabled".into());
    }
    let address = address.trim();
    if address.is_empty() {
        return Err("Enter a LAN address".into());
    }
    session.start_direct(
        app,
        &config,
        &state.paths.log_dir.to_string_lossy(),
        &state.paths.cache_dir.join("thumbnails"),
        address,
        u32::from(port),
        credential.to_string(),
        remember,
    )
}

#[tauri::command]
fn start_session(
    window: tauri::Window,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    remote_id: String,
    remember: bool,
) -> Result<session::SessionSnapshot, String> {
    connect_id_session(
        &app,
        &state,
        &state.session_for(window.label()),
        &remote_id,
        remember,
    )
}

/// Connects the window to the device the wall opened it for.
#[tauri::command]
fn session_connect_pending(
    window: tauri::Window,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Option<session::SessionSnapshot>, String> {
    let pending = state
        .pending
        .lock()
        .map_err(|_| "Session unavailable")?
        .remove(window.label());
    let session = state.session_for(window.label());
    session.set_wall(true);
    apply_wall_preview(&state, &session);
    match pending {
        Some(PendingConnect::Id {
            remote_id,
            remember,
        }) => connect_id_session(&app, &state, &session, &remote_id, remember).map(Some),
        Some(PendingConnect::Lan {
            address,
            port,
            credential,
            remember,
        }) => connect_lan_session(
            &app,
            &state,
            &session,
            &address,
            port,
            &credential,
            remember,
        )
        .map(Some),
        None => Ok(None),
    }
}

/// Opens a window with its own controller session and reports its label.
#[tauri::command]
fn open_session_window(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    remote_id: String,
    credential: String,
    endpoint: Option<String>,
) -> Result<String, String> {
    let label = state.sessions.next_label();
    let (pending, title) = match endpoint {
        Some(endpoint) => {
            let (address, port) = cacrremote_core::lan_identity::parse_endpoint(
                &endpoint,
                cacrremote_core::lan_identity::DEFAULT_PORT,
            )?;
            (
                PendingConnect::Lan {
                    address: address.clone(),
                    port: port as u16,
                    credential,
                    remember: true,
                },
                address,
            )
        }
        None => {
            let remote = if credential.is_empty() {
                remote_id.clone()
            } else {
                format!("{remote_id}@{credential}")
            };
            (
                PendingConnect::Id {
                    remote_id: remote,
                    remember: true,
                },
                remote_id,
            )
        }
    };
    state
        .pending
        .lock()
        .map_err(|_| "Session unavailable")?
        .insert(label.clone(), pending);
    let window = tauri::WebviewWindowBuilder::new(
        &app,
        &label,
        tauri::WebviewUrl::App("index.html?sessionWindow=1".into()),
    )
    .title(format!("{APP_NAME} — {title}"))
    .inner_size(1280.0, 800.0)
    .min_inner_size(800.0, 520.0)
    .build()
    .map_err(|error| {
        if let Ok(mut pending) = state.pending.lock() {
            pending.remove(&label);
        }
        error.to_string()
    })?;
    let _ = window.set_focus();
    Ok(label)
}

#[tauri::command]
fn stop_session(window: tauri::Window, app: tauri::AppHandle, state: tauri::State<'_, AppState>) {
    let session = state.session_for(window.label());
    session.stop(&app);
}

#[tauri::command]
fn session_snapshot(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
) -> session::SessionSnapshot {
    let session = state.session_for(window.label());
    session.snapshot()
}

#[tauri::command]
fn session_files(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    paths: Vec<String>,
) -> Result<u32, String> {
    let session = state.session_for(window.label());
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    session.queue_files(&paths)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalEntryDto {
    name: String,
    path: String,
    directory: bool,
    size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalListingDto {
    path: String,
    parent: String,
    entries: Vec<LocalEntryDto>,
}

/// Lists a local directory for the file browser's left pane.
#[tauri::command]
fn local_directory(path: Option<String>) -> Result<LocalListingDto, String> {
    let home = std::env::var("HOME").map_err(|_| "HOME unavailable")?;
    let requested = path.filter(|value| !value.is_empty()).unwrap_or(home);
    if requested.contains('\0') || !requested.starts_with('/') {
        return Err("INVALID_PATH".into());
    }
    let directory = std::path::Path::new(&requested);
    if !directory.is_dir() {
        return Err("NOT_A_DIRECTORY".into());
    }
    let canonical = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&canonical)
        .map_err(|error| error.to_string())?
        .flatten()
    {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() && !metadata.is_file() {
            continue;
        }
        if entries.len() >= 512 {
            break;
        }
        entries.push(LocalEntryDto {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path().to_string_lossy().into_owned(),
            directory: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
        });
    }
    entries.sort_by(|left, right| {
        right
            .directory
            .cmp(&left.directory)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(LocalListingDto {
        path: canonical.to_string_lossy().into_owned(),
        parent: canonical
            .parent()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
        entries,
    })
}

#[tauri::command]
fn session_files_cancel(window: tauri::Window, state: tauri::State<'_, AppState>) {
    let session = state.session_for(window.label());
    session.cancel_files();
}

#[tauri::command]
fn session_file_progress(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
) -> session::FilePushSnapshot {
    let session = state.session_for(window.label());
    session.file_progress()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecentConnectionDto {
    remote_id: String,
    host_name: String,
    platform: String,
    connected_at: i64,
    preview: Option<String>,
    online: Option<bool>,
    kind: String,
    controller_id: String,
}

#[tauri::command]
fn recent_connections(state: tauri::State<'_, AppState>) -> Vec<RecentConnectionDto> {
    let directory = state.paths.cache_dir.join("thumbnails");
    cacrremote_core::recent_connections_store::list(&directory)
        .into_iter()
        .map(|stored| {
            let record = stored.record;
            let preview = std::fs::read(cacrremote_core::recent_connections_store::preview_path(
                &directory,
                &record.remote_id,
            ))
            .ok()
            .map(|bytes| cacrremote_controller::frame_image::image_base64(&bytes));
            let online = cacrremote_core::recent_connection_ids::is_remote_id(&record.remote_id)
                .then(|| state.host.is_online(&record.remote_id));
            RecentConnectionDto {
                remote_id: record.remote_id,
                host_name: record.host_name,
                platform: record.platform.name().to_string(),
                connected_at: record.connected_at,
                preview,
                online,
                kind: record.kind.name().to_string(),
                controller_id: record.controller_id,
            }
        })
        .collect()
}

#[tauri::command]
fn remove_recent_connection(
    state: tauri::State<'_, AppState>,
    remote_id: String,
) -> Result<bool, String> {
    let directory = state.paths.cache_dir.join("thumbnails");
    cacrremote_core::recent_connections_store::remove(&directory, &remote_id)
}

#[tauri::command]
fn session_status(window: tauri::Window, state: tauri::State<'_, AppState>) -> Value {
    let session = state.session_for(window.label());
    session.status()
}

#[tauri::command]
fn subscribe_frames(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    channel: tauri::ipc::Channel<tauri::ipc::Response>,
) {
    let session = state.session_for(window.label());
    session.subscribe(channel);
}

#[tauri::command]
fn subscribe_audio(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    channel: tauri::ipc::Channel<tauri::ipc::Response>,
) {
    let session = state.session_for(window.label());
    session.subscribe_audio(channel);
}

#[tauri::command]
fn session_set_audio(window: tauri::Window, state: tauri::State<'_, AppState>, enabled: bool) {
    let session = state.session_for(window.label());
    session.set_audio(enabled);
}

#[tauri::command]
fn session_set_microphone(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<session::SessionSnapshot, String> {
    let session = state.session_for(window.label());
    session.set_microphone(enabled)
}

#[tauri::command]
fn session_set_control(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.with(|session| session.set_control(enabled))
}

#[tauri::command]
fn session_pointer(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    x: f32,
    y: f32,
    flag: i32,
    wheel: i32,
) -> Result<bool, String> {
    state.apply_input(window.label(), |session| session.pointer(x, y, flag, wheel))
}

#[tauri::command]
fn session_wheel(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    x: f32,
    y: f32,
    vertical: bool,
    delta: f32,
) -> Result<bool, String> {
    let session = state.session_for(window.label());
    let key = session.preference_key();
    let percent = state
        .config
        .lock()
        .map_err(|_| "Settings unavailable")?
        .wheel_sensitivity_percent(&key);
    let result = session.wheel(x, y, vertical, delta, percent);
    if session.group_control() {
        // shortcut: group control uses the source window's wheel sensitivity.
        for other in state.sessions.others(window.label()) {
            if other.connected() {
                let _ = other.wheel(x, y, vertical, delta, percent);
            }
        }
    }
    result
}

#[tauri::command]
fn wheel_sensitivity(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
) -> Result<i32, String> {
    let session = state.session_for(window.label());
    let key = session.preference_key();
    Ok(state
        .config
        .lock()
        .map_err(|_| "Settings unavailable")?
        .wheel_sensitivity_percent(&key))
}

#[tauri::command]
fn save_wheel_sensitivity(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    percent: i32,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    let key = session.preference_key();
    if key.is_empty() {
        return Err("Connect to a device first".into());
    }
    let mut config = state.config.lock().map_err(|_| "Settings unavailable")?;
    let mouse = config.mouse_sensitivity_percent();
    if !config.set_input_sensitivity(&key, mouse, percent) {
        return Err("Invalid wheel sensitivity".into());
    }
    Ok(())
}

#[tauri::command]
fn session_key(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    key: i32,
    down: bool,
    scan_code: u32,
    extended: bool,
) -> Result<bool, String> {
    state.apply_input(window.label(), |session| {
        session.key_with_scan(key, down, scan_code, extended)
    })
}

/// Effective clipboard sync for this device: the global switch and its opt-out.
#[tauri::command]
fn session_clipboard_sync(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
) -> Result<bool, String> {
    let session = state.session_for(window.label());
    let key = session.preference_key();
    let config = state.config.lock().map_err(|_| "Settings unavailable")?;
    Ok(config.is_clipboard_sync_enabled()
        && (key.is_empty() || config.is_device_clipboard_sync_enabled(&key)))
}

#[tauri::command]
fn session_set_clipboard_sync(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    let session = state.session_for(window.label());
    let key = session.preference_key();
    if key.is_empty() {
        return Err("Connect to a device first".into());
    }
    let effective = {
        let mut config = state.config.lock().map_err(|_| "Settings unavailable")?;
        if !config.set_device_clipboard_sync_enabled(&key, enabled) {
            return Err("Cannot save clipboard sync".into());
        }
        config.is_clipboard_sync_enabled() && enabled
    };
    session.set_clipboard_sync(effective);
    Ok(effective)
}

#[tauri::command]
fn session_keyboard_focus(focused: bool) {
    #[cfg(target_os = "windows")]
    cacrremote_platform::windows_keyboard_capture::set_keyboard_focused(focused);
    let _ = focused;
}

#[tauri::command]
fn session_text(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    text: String,
) -> Result<bool, String> {
    state.apply_input(window.label(), |session| session.text(&text))
}

#[tauri::command]
fn session_set_preview(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    fps: i32,
    width: i32,
    height: i32,
    quality: i32,
    bitrate: i32,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.with(|session| session.set_preview(fps, width, height, quality, bitrate))?
}

#[tauri::command]
fn session_select_display(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    index: i32,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.select_display(index)
}

#[tauri::command]
fn session_resolution(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    display: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.change_resolution(display, width, height)
}

#[tauri::command]
fn session_video_settings(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    quality: i32,
    frame_rate: i32,
    preference: i32,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.change_video_settings(quality, frame_rate, preference)
}

#[tauri::command]
fn session_toggle_privacy(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    relock: bool,
) -> Result<(), String> {
    let session = state.session_for(window.label());
    session.toggle_privacy(relock)
}

#[tauri::command]
fn session_dismiss_privacy_unlock(window: tauri::Window, state: tauri::State<'_, AppState>) {
    let session = state.session_for(window.label());
    session.dismiss_privacy_unlock();
}

#[tauri::command]
fn session_file_browser(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    request: Value,
) -> Result<Value, String> {
    let session = state.session_for(window.label());
    session.files(&request)
}

#[tauri::command]
fn session_clipboard(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    write: bool,
    text: String,
) -> Result<u64, String> {
    let session = state.session_for(window.label());
    session.with(|session| session.clipboard(write, &text))
}

#[tauri::command]
fn session_group_control(window: tauri::Window, state: tauri::State<'_, AppState>) -> bool {
    state.session_for(window.label()).group_control()
}

#[tauri::command]
fn session_set_group_control(
    window: tauri::Window,
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> bool {
    let session = state.session_for(window.label());
    session.set_group_control(enabled);
    enabled
}

/// Mutes or unmutes every open session (wall batch control).
#[tauri::command]
fn sessions_set_audio(state: tauri::State<'_, AppState>, enabled: bool) -> u32 {
    let sessions = state.sessions.all();
    let count = sessions.len() as u32;
    for session in sessions {
        session.set_audio(enabled);
    }
    count
}

/// Queues files on every connected session (wall batch distribution).
#[tauri::command]
fn sessions_queue_files(
    state: tauri::State<'_, AppState>,
    paths: Vec<String>,
) -> Result<u32, String> {
    let paths: Vec<PathBuf> = paths.into_iter().map(Into::into).collect();
    if paths.is_empty() {
        return Err("Select files first".into());
    }
    let mut queued = 0u32;
    for session in state.sessions.all() {
        if session.connected() && session.queue_files(&paths).is_ok() {
            queued += 1;
        }
    }
    Ok(queued)
}

/// Stops the selected devices' sessions and closes their windows.
#[tauri::command]
fn sessions_close(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    remote_ids: Vec<String>,
) -> u32 {
    let mut closed = 0u32;
    for remote_id in remote_ids {
        for label in state.sessions.labels_for(&remote_id) {
            if let Some(session) = state.sessions.get(&label) {
                session.stop(&app);
            }
            if label == "main" {
                continue;
            }
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.close();
            } else {
                state.sessions.remove(&label);
            }
            closed += 1;
        }
    }
    closed
}

/// Live preview images for the device wall, keyed by device id.
#[tauri::command]
fn gallery_previews(state: tauri::State<'_, AppState>) -> HashMap<String, String> {
    let mut previews = HashMap::new();
    for session in state.sessions.all() {
        let id = session.remote_id();
        if id.is_empty() || !session.connected() {
            continue;
        }
        if let Some(image) = session.preview_base64() {
            previews.insert(id, image);
        }
    }
    previews
}

/// Re-applies the wall's stream settings to every session it opened.
#[tauri::command]
fn apply_wall_previews(state: tauri::State<'_, AppState>) -> u32 {
    let mut applied = 0u32;
    for session in state.sessions.all() {
        if session.wall() {
            apply_wall_preview(&state, &session);
            applied += 1;
        }
    }
    applied
}

/// Starts hosting for the active identity; shared by the command and launch.
///
/// IP-direct-only mode has no ID registration to wait for; the LAN listener
/// still needs the capture pipeline, so hosting starts with an empty identity.
fn start_hosting(
    app: &tauri::AppHandle,
    state: &AppState,
    fps: u32,
) -> Result<host::HostSnapshot, String> {
    // The service owns the machine host; starting a second peer here would
    // fight it for the identity, LAN listeners and capture.
    #[cfg(target_os = "windows")]
    if state.managed.load(Ordering::Relaxed) {
        return Ok(machine_host_snapshot());
    }
    let config = state.config.lock().map_err(|_| "Settings unavailable")?;
    let direct_only = config.is_ip_direct_only();
    if direct_only && !config.is_ip_direct_enabled() {
        return Err("IP direct mode requires IP connections".into());
    }
    let self_hosted = config.is_self_hosted();
    let identity = {
        let cache = state.identity.lock().map_err(|_| "Identity unavailable")?;
        cache.active_identity(self_hosted).to_string()
    };
    if !direct_only && identity.is_empty() {
        return Err("Register this device before hosting".into());
    }
    state.host.start(
        app,
        &config,
        &state.paths.log_dir.to_string_lossy(),
        &state.paths.cache_dir,
        &state.paths.config_dir.join("trusted-devices"),
        &state.paths.cache_dir.join("thumbnails"),
        &state.paths.lan_dir,
        &identity,
        self_hosted,
        fps,
    )
}

/// The desktop hosts on launch once it has something to serve: a registered
/// identity, or IP-direct mode with no ID registration at all.
fn should_auto_host(ip_direct_only: bool, identity: &str) -> bool {
    ip_direct_only || !identity.is_empty()
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Polls the activation endpoint so a later launch brings this window back.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn watch_instance_activation(
    app: tauri::AppHandle,
    receiver: cacrremote_platform::instance_activation::InstanceActivationReceiver,
) {
    std::thread::spawn(move || loop {
        if receiver.take_request() {
            show_main_window(&app);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    });
}

fn catalog_label(catalog: &Value, key: &str, language: &str) -> String {
    catalog["strings"][key][language]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| key.to_owned())
}

/// Catalog languages follow the `Language` enum order; `System` falls back to
/// the process locale like the web UI falls back to `navigator.language`.
fn tray_language(config: &ConfigCenter, catalog: &Value) -> String {
    let language = config.language();
    if language != Language::System {
        if let Some(tag) = catalog["languages"]
            .get(language as usize)
            .and_then(Value::as_str)
        {
            return tag.to_owned();
        }
    }
    system_language_tag().to_owned()
}

fn system_language_tag() -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_default()
        .to_lowercase();
    match () {
        _ if locale.starts_with("zh-hant") || locale.starts_with("zh_tw") => "zh-Hant",
        _ if locale.starts_with("zh_hk") => "zh-Hant",
        _ if locale.starts_with("zh") => "zh-Hans",
        _ if locale.starts_with("pt") => "pt-BR",
        _ if locale.starts_with("ru") => "ru",
        _ if locale.starts_with("ja") => "ja",
        _ if locale.starts_with("ko") => "ko",
        _ if locale.starts_with("de") => "de",
        _ if locale.starts_with("fr") => "fr",
        _ if locale.starts_with("es") => "es",
        _ if locale.starts_with("tr") => "tr",
        _ if locale.starts_with("he") || locale.starts_with("iw") => "he",
        _ => "en",
    }
}

fn install_tray(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let catalog: Value = serde_json::from_str(LANGUAGES).unwrap_or(Value::Null);
    let language = {
        let state = app.state::<AppState>();
        let config = state.config.lock().map_err(|_| "Settings unavailable")?;
        tray_language(&config, &catalog)
    };
    let show = MenuItem::with_id(
        app,
        "show",
        catalog_label(&catalog, "显示主界面", &language),
        true,
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(
        app,
        "settings",
        catalog_label(&catalog, "设置", &language),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        "quit",
        catalog_label(&catalog, "退出", &language),
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &show,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    TrayIconBuilder::with_id("main")
        .icon(tauri::image::Image::from_bytes(include_bytes!(
            "../icons/icon.png"
        ))?)
        .tooltip(APP_NAME)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "settings" => {
                show_main_window(app);
                let _ = app.emit("open-settings", ());
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    TRAY_ACTIVE.store(true, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
fn start_host(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    fps: Option<u32>,
) -> Result<host::HostSnapshot, String> {
    start_hosting(&app, &state, fps.unwrap_or(60))
}

#[tauri::command]
fn stop_host(state: tauri::State<'_, AppState>) {
    // The machine host's lifetime belongs to the service and the GUI owner
    // marker, not to this window's start/stop buttons.
    #[cfg(target_os = "windows")]
    if state.managed.load(Ordering::Relaxed) {
        return;
    }
    state.host.stop();
}

#[tauri::command]
fn host_snapshot(state: tauri::State<'_, AppState>) -> host::HostSnapshot {
    #[cfg(target_os = "windows")]
    if state.managed.load(Ordering::Relaxed) {
        return machine_host_snapshot();
    }
    state.host.snapshot()
}

#[tauri::command]
fn announcements(state: tauri::State<'_, AppState>) -> Result<host::AnnouncementSnapshot, String> {
    state.host.announcements()
}

#[tauri::command]
fn file_transfers(state: tauri::State<'_, AppState>) -> Vec<transfers::FileTransferDto> {
    state.host.file_transfers()
}

#[tauri::command]
fn announcement_refresh(
    state: tauri::State<'_, AppState>,
) -> Result<host::AnnouncementSnapshot, String> {
    state.host.with_announcements(|inbox| inbox.refresh(false))
}

#[tauri::command]
fn announcement_load_more(
    state: tauri::State<'_, AppState>,
) -> Result<host::AnnouncementSnapshot, String> {
    state.host.with_announcements(|inbox| inbox.load_more())
}

#[tauri::command]
fn announcement_read(
    state: tauri::State<'_, AppState>,
    id: i64,
    revision: i64,
) -> Result<host::AnnouncementSnapshot, String> {
    state.host.with_announcements(|inbox| {
        inbox.read(id, revision);
    })
}

#[tauri::command]
fn announcement_read_all(
    state: tauri::State<'_, AppState>,
) -> Result<host::AnnouncementSnapshot, String> {
    state.host.with_announcements(|inbox| {
        inbox.read_all();
    })
}

#[tauri::command]
fn announcement_dismiss(
    state: tauri::State<'_, AppState>,
    id: i64,
    revision: i64,
) -> Result<host::AnnouncementSnapshot, String> {
    state.host.with_announcements(|inbox| {
        inbox.dismiss(id, revision);
    })
}

/// Opens an http(s) link in the system browser.
#[tauri::command]
fn open_url(url: String) -> bool {
    if !is_web_url(&url) {
        return false;
    }
    let (command, args): (&str, Vec<&str>) = if cfg!(target_os = "windows") {
        (
            "rundll32.exe",
            vec!["url.dll,FileProtocolHandler", url.as_str()],
        )
    } else if cfg!(target_os = "macos") {
        ("open", vec![url.as_str()])
    } else {
        ("xdg-open", vec![url.as_str()])
    };
    std::process::Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

fn is_web_url(url: &str) -> bool {
    let rest = url
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
        .map(|_| &url[7..])
        .or_else(|| {
            url.get(..8)
                .filter(|prefix| prefix.eq_ignore_ascii_case("https://"))
                .map(|_| &url[8..])
        });
    let Some(rest) = rest else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.ends_with('@')
        && !rest
            .chars()
            .any(|ch| ch <= ' ' || ch == '\u{7f}' || matches!(ch, '\\' | '<' | '>' | '"'))
}

#[tauri::command]
fn build_info() -> BuildInfo {
    let identity = build_identity();
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        cacrremote_revision: identity.cacrremote_revision,
        cacrremote_state: identity.cacrremote_state,
        minirtc_revision: identity.minirtc_revision,
        minirtc_state: identity.minirtc_state,
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

#[tauri::command]
fn diagnostic_file_name() -> String {
    diagnostic_export::diagnostic_file_name(now_seconds())
}

/// Error codes let the window choose its localized feedback message.
#[tauri::command]
fn export_diagnostics(
    state: tauri::State<'_, AppState>,
    destination: String,
) -> Result<(), String> {
    let directories = DiagnosticLogDirectories {
        application: state.paths.log_dir.clone(),
        transport: state.paths.log_dir.clone(),
        ..DiagnosticLogDirectories::default()
    };
    match diagnostic_export::export_diagnostics(
        &directories,
        Path::new(&destination),
        env!("CARGO_PKG_VERSION"),
        now_seconds(),
    ) {
        ExportError::None => Ok(()),
        ExportError::NoLogs => Err("no_logs".into()),
        ExportError::ReadFailed => Err("read_failed".into()),
        ExportError::WriteFailed => Err("write_failed".into()),
    }
}

fn environment_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn resolve_paths() -> Paths {
    let home = environment_path("HOME")
        .or_else(|| environment_path("USERPROFILE"))
        .unwrap_or_default();
    #[cfg(target_os = "windows")]
    {
        let roaming = environment_path("APPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join(APP_NAME);
        let local = environment_path("LOCALAPPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join(APP_NAME);
        let cache_dir = local.join("cache");
        Paths {
            lan_dir: cache_dir.join("lan"),
            config_dir: roaming,
            cache_dir,
            log_dir: local.join("logs"),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let config_root =
            environment_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let cache_root = environment_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        let cache_dir = cache_root.join(APP_NAME);
        Paths {
            lan_dir: cache_dir.join("lan"),
            config_dir: config_root.join(APP_NAME),
            cache_dir,
            log_dir: home.join("Library").join("Logs").join(APP_NAME),
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let config_root =
            environment_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let cache_root = environment_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        let cache_dir = cache_root.join(APP_NAME);
        Paths {
            lan_dir: cache_dir.join("lan"),
            config_dir: config_root.join(APP_NAME),
            cache_dir: cache_dir.clone(),
            log_dir: cache_dir.join("logs"),
        }
    }
}

/// The unattended host reads the machine identity cache, never a user profile.
#[cfg(target_os = "windows")]
fn initialize_unattended(cache_dir: PathBuf, log_dir: PathBuf) -> AppState {
    initialize_at(Paths {
        lan_dir: cacrremote_platform::windows_service::unattended::lan_directory(),
        config_dir: cache_dir.clone(),
        cache_dir,
        log_dir,
    })
}

fn initialize_at(paths: Paths) -> AppState {
    let _ = std::fs::create_dir_all(&paths.config_dir);
    let _ = std::fs::create_dir_all(&paths.cache_dir);
    let _ = std::fs::create_dir_all(&paths.log_dir);
    rd_log::init_logger(&paths.log_dir, "cacrremote");
    let (config, error) =
        ConfigCenter::open(paths.cache_dir.join("config.ini"), LoadMode::RepairFile);
    if let Some(error) = error {
        log_warn!("Could not load config.ini: {error:?}");
    }
    log_info!("CaCrRemote desktop (Tauri) starting");
    let identity = IdentityCache::load(&paths.cache_dir);
    let gallery = gallery::Gallery::new(&paths.cache_dir.join("thumbnails"));
    let updates = update::Updates::new(paths.cache_dir.join("update"));
    AppState {
        config: Mutex::new(config),
        paths,
        identity: Arc::new(Mutex::new(identity)),
        sessions: Sessions::new(),
        pending: Mutex::new(HashMap::new()),
        host: host::Host::new(),
        gallery,
        updates,
        managed: AtomicBool::new(false),
    }
}

/// Machine host status shown in Settings; Windows only.
#[tauri::command]
fn unattended_status() -> Result<Value, String> {
    #[cfg(target_os = "windows")]
    {
        let text = cacrremote_platform::windows_service::unattended::read_unattended_status();
        serde_json::from_str(&text).map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(serde_json::json!({"enabled": false, "online": false, "supported": false}))
    }
}

/// The heartbeat written by the service's SYSTEM host, mapped onto the
/// window's host snapshot.
#[cfg(target_os = "windows")]
fn machine_host_snapshot() -> host::HostSnapshot {
    use cacrremote_platform::windows_service::unattended;

    let text = unattended::read_unattended_status();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let running = value
        .get("running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let online = value
        .get("online")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let device_id = value
        .get("device_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let password = value
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let peer_id = match (device_id.is_empty(), password.is_empty()) {
        (false, false) => format!("{device_id}@password"),
        _ => device_id.to_string(),
    };
    host::HostSnapshot {
        running,
        signal: if online {
            "registered"
        } else if running {
            "connecting"
        } else {
            ""
        }
        .into(),
        peer_id,
        controllers: value
            .get("controllers")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        displays: value.get("displays").and_then(Value::as_u64).unwrap_or(0) as usize,
        error: String::new(),
        managed: true,
    }
}

/// Import the machine identity into this user's stores and become a frontend
/// for the service's SYSTEM host.
#[cfg(target_os = "windows")]
fn adopt_managed_identity(state: &AppState) -> Result<bool, String> {
    use cacrremote_platform::windows_service::unattended;

    if state.managed.load(Ordering::Relaxed) {
        return Ok(true);
    }
    if !unattended::shared_identity_configured() {
        return Ok(false);
    }
    let identity = unattended::attach_gui_identity(
        &state.paths.cache_dir,
        &state.paths.config_dir.join("trusted-devices"),
    )?;
    let host_config = identity.host_config.clone();
    if let Ok(mut config) = state.config.lock() {
        if config.apply_shared_host_config(&host_config, true, true) {
            let _ = config.save();
        } else {
            log_warn!("Cannot apply the shared host configuration");
        }
    }
    if let Ok(mut cache) = state.identity.lock() {
        *cache = IdentityCache::load(&state.paths.cache_dir);
    }
    *GUI_IDENTITY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(identity);
    state.managed.store(true, Ordering::Relaxed);
    Ok(true)
}

#[cfg(target_os = "windows")]
fn attach_managed_identity(
    paths: &Paths,
) -> Option<cacrremote_platform::windows_service::unattended::GuiIdentity> {
    use cacrremote_platform::windows_service::unattended;

    if !unattended::shared_identity_configured() {
        return None;
    }
    if !unattended::is_administrator_process() {
        log_warn!("Unattended startup is configured; run as administrator to attach to it");
        return None;
    }
    match unattended::attach_gui_identity(
        &paths.cache_dir,
        &paths.config_dir.join("trusted-devices"),
    ) {
        Ok(identity) => Some(identity),
        Err(error) => {
            log_warn!("Cannot attach to the machine identity: {error}");
            None
        }
    }
}

/// Publish the window's shared settings so the running machine host reloads
/// them. A no-op outside managed mode.
#[cfg(target_os = "windows")]
fn publish_managed_snapshot(state: &AppState) -> Result<(), String> {
    use cacrremote_platform::windows_service::unattended;

    if !state.managed.load(Ordering::Relaxed) {
        return Ok(());
    }
    let host_config = state
        .config
        .lock()
        .map_err(|_| "Settings unavailable")?
        .export_shared_host_config(None, None);
    unattended::publish_shared_snapshot(
        &state.paths.cache_dir,
        &state.paths.config_dir.join("trusted-devices"),
        &host_config,
    )
}

/// Applies the pre-login host switch from Settings.
#[tauri::command]
fn set_unattended_startup(
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        if !enabled {
            return set_unattended(false);
        }
        // Only one peer may own the identity: hand the host to the service
        // before the snapshot makes the service launch its own.
        state.host.stop();
        let message = set_unattended(true)?;
        adopt_managed_identity(&state)?;
        Ok(message)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (&state, enabled);
        Err("Unattended startup is available on Windows only".into())
    }
}

/// Enables or disables boot startup (`--unattended-enable/disable`).
///
/// Enabling publishes this user's device identity and host settings into the
/// machine profile, registers the service for automatic start and starts it.
/// The GUI commands use the same entry point.
#[cfg(target_os = "windows")]
pub fn set_unattended(enabled: bool) -> Result<String, String> {
    use cacrremote_platform::windows_service::{host, registration, unattended};

    if !unattended::is_administrator_process() {
        return Err("Run this command from an administrator terminal.".into());
    }
    if !enabled {
        if !unattended::set_unattended_enabled(Some(false)) {
            return Err("Could not save the unattended startup preference".into());
        }
        registration::set_start_type(registration::SERVICE_DEMAND_START).map_err(|code| {
            format!("Could not change the Windows service to manual startup ({code})")
        })?;
        return Ok("Unattended host disabled.".into());
    }
    let paths = resolve_paths();
    let (config, error) =
        ConfigCenter::open(paths.cache_dir.join("config.ini"), LoadMode::ReadOnly);
    if let Some(error) = error {
        return Err(format!(
            "Could not read the previous CaCrRemote settings: {error:?}"
        ));
    }
    if config.is_ip_direct_only()
        || (config.is_ip_direct_enabled()
            && paths.config_dir.join("lan").join("password-key").exists())
    {
        unattended::prepare_lan_profile(&paths.config_dir.join("lan"))?;
    }
    let host_config = config.export_shared_host_config(None, None);
    let snapshot = unattended::prepare_initial_snapshot(
        &paths.cache_dir,
        &paths.config_dir.join("trusted-devices"),
        &host_config,
        config.is_ip_direct_only(),
    )?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let state = registration::query_registration(&executable).state;
    if state == registration::ServiceRegistrationState::NotInstalled {
        registration::install(&executable, registration::SERVICE_DEMAND_START)
            .map_err(|code| format!("Could not register the Windows service ({code})"))?;
    } else if state != registration::ServiceRegistrationState::Current
        && !registration::repair(&executable)
    {
        return Err("Could not repair the Windows service registration".into());
    }
    registration::set_start_type(registration::SERVICE_AUTO_START).map_err(|code| {
        format!("Could not register the Windows service for boot startup ({code})")
    })?;
    if registration::start().is_err() {
        return Err("The Windows service did not start or respond".into());
    }
    // Boot hosting waits for the shared snapshot, so commit it last.
    let mut started = false;
    for _ in 0..40 {
        if cacrremote_platform::windows_service::query_named_pipe(
            host::SERVICE_PIPE_NAME,
            b"ping",
            2000,
        )
        .is_ok()
        {
            started = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if !started {
        return Err("The Windows service did not start or respond".into());
    }
    if !unattended::set_unattended_enabled(Some(true)) {
        return Err("Could not save the unattended startup preference".into());
    }
    unattended::commit_initial_snapshot(&snapshot)?;
    Ok("Unattended host enabled for boot startup with the GUI's device ID and password.".into())
}

/// The service spawns this binary as `--unattended-host` in the console
/// session under a SYSTEM token. It serves the machine identity with no
/// window, publishing the heartbeat and status the service and CLI read.
#[cfg(target_os = "windows")]
pub fn run_unattended(stop_event_name: &str, lifetime_name: &str) -> i32 {
    use cacrremote_platform::windows_service::unattended;
    use std::sync::atomic::AtomicBool;

    static EXITING: AtomicBool = AtomicBool::new(false);
    let identity = match unattended::acquire_host_identity() {
        Ok(identity) => identity,
        Err(error) => {
            log_warn!("Cannot acquire the unattended host identity: {error}");
            return 1;
        }
    };
    let log_dir = match std::env::var_os("LOCALAPPDATA") {
        Some(local) => unattended::unattended_log_path_from(std::path::Path::new(&local)),
        None => identity.cache.join("logs"),
    };
    let state = initialize_unattended(identity.cache.clone(), log_dir);
    let log_directory = state.paths.log_dir.to_string_lossy().into_owned();
    let _ = std::fs::create_dir_all(&state.paths.log_dir);
    let power = unattended::UnattendedPower::new(stop_event_name);
    let stop = match unattended::open_unattended_stop_event(stop_event_name) {
        Ok(stop) => stop,
        Err(error) => {
            log_warn!("{error}");
            return 1;
        }
    };
    let lifetime_name = lifetime_name.to_string();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            let state = app.state::<AppState>();
            let _ = start_hosting(app.handle(), &state, 60)?;
            let handle = app.handle().clone();
            let status_handle = handle.clone();
            std::thread::spawn(move || {
                let mut published_online = false;
                let mut published_restarting = false;
                let mut published_identity = String::new();
                let mut published_controllers: Vec<String> = Vec::new();
                let mut published_displays = 0usize;
                let mut next_poll = std::time::Instant::now();
                let mut next_write = std::time::Instant::now();
                let mut next_heartbeat = std::time::Instant::now();
                while !EXITING.load(Ordering::Relaxed) {
                    let now = std::time::Instant::now();
                    if now >= next_heartbeat {
                        power.signal_heartbeat();
                        next_heartbeat = now + std::time::Duration::from_secs(1);
                    }
                    if now >= next_poll {
                        next_poll = now + std::time::Duration::from_millis(250);
                        let state = status_handle.state::<AppState>();
                        let snapshot = state.host.snapshot();
                        let self_hosted = state
                            .config
                            .lock()
                            .map(|config| config.is_self_hosted())
                            .unwrap_or(false);
                        let identity = state
                            .identity
                            .lock()
                            .map(|cache| cache.active_identity(self_hosted).to_string())
                            .unwrap_or_default();
                        let online = snapshot.signal == "registered";
                        let restarting = snapshot.signal == "serverRestarting";
                        let changed = online != published_online
                            || restarting != published_restarting
                            || identity != published_identity
                            || snapshot.controllers != published_controllers
                            || snapshot.displays != published_displays;
                        if changed || now >= next_write {
                            if unattended::write_unattended_status(
                                &identity,
                                online,
                                unattended::current_session_id(),
                                restarting,
                                &snapshot.controllers,
                                snapshot.displays,
                            )
                            .is_ok()
                            {
                                published_online = online;
                                published_restarting = restarting;
                                published_identity = identity;
                                published_controllers = snapshot.controllers;
                                published_displays = snapshot.displays;
                                next_write = now + std::time::Duration::from_secs(5);
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
            // The logged-in GUI publishes settings and trusted devices into
            // the machine snapshot; a change restarts the host so its peer,
            // LAN listeners and trust store pick them up.
            let reload_handle = handle.clone();
            std::thread::spawn(move || {
                let mut applied = unattended::read_shared_snapshot().ok();
                while !EXITING.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    let Ok(bytes) = unattended::read_shared_snapshot() else {
                        continue;
                    };
                    if applied.as_deref() == Some(bytes.as_slice()) {
                        continue;
                    }
                    let host_config =
                        serde_json::from_slice::<Value>(&bytes)
                            .ok()
                            .and_then(|snapshot| {
                                snapshot
                                    .get("host_config")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            });
                    let Some(host_config) = host_config else {
                        continue;
                    };
                    applied = Some(bytes);
                    let state = reload_handle.state::<AppState>();
                    {
                        let Ok(mut config) = state.config.lock() else {
                            continue;
                        };
                        // The machine snapshot is authoritative for the host,
                        // including the ID/LAN policy it was published with.
                        if !config.apply_shared_host_config(&host_config, true, true) {
                            log_warn!(
                                "Invalid shared host configuration; keeping the running host"
                            );
                            continue;
                        }
                        let _ = config.save();
                    }
                    state.host.stop();
                    for _ in 0..40 {
                        if !state.host.snapshot().running {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    if let Err(error) = start_hosting(&reload_handle, &state, 60) {
                        log_warn!("Cannot restart the unattended host: {error}");
                    }
                }
            });
            std::thread::spawn(move || {
                let _ = unattended::wait_for_unattended_stop(&stop, &lifetime_name);
                let state = handle.state::<AppState>();
                let (self_hosted, _) = state
                    .config
                    .lock()
                    .map(|config| (config.is_self_hosted(), config.is_ip_direct_only()))
                    .unwrap_or((false, false));
                let identity = state
                    .identity
                    .lock()
                    .map(|cache| cache.active_identity(self_hosted).to_string())
                    .unwrap_or_default();
                let _ = unattended::write_unattended_status(
                    &identity,
                    false,
                    unattended::current_session_id(),
                    false,
                    &[],
                    0,
                );
                EXITING.store(true, Ordering::Relaxed);
                handle.exit(0);
            });
            log_info!("Unattended host listening on machine identity {log_directory}");
            Ok(())
        })
        .build(context);
    match app {
        Ok(app) => {
            app.run(|_app, event| {
                if let tauri::RunEvent::Exit = event {
                    EXITING.store(true, Ordering::Relaxed);
                }
            });
            0
        }
        Err(error) => {
            log_warn!("Cannot start the unattended host: {error}");
            1
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Display-off privacy re-executes this binary as a guard child; it must
    // never reach the window or the single-instance locks.
    #[cfg(target_os = "macos")]
    if std::env::args_os().any(|argument| {
        argument.to_str().is_some_and(|argument| {
            argument == cacrremote_platform::macos_privacy_display::GUARD_ARGUMENT
        })
    }) {
        std::process::exit(
            cacrremote_platform::macos_privacy_display::run_mac_privacy_display_guard(),
        );
    }
    // The crash-recovery watcher is this same binary; keep it away from the
    // window and the single-instance locks, like the original daemon argument.
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(code) = cacrremote_platform::runtime_daemon::run(&arguments) {
        std::process::exit(code);
    }
    // One instance per user, matching the desktop launcher; the update helper
    // waits on these same locks after the window closes.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let instance = cacrremote_platform::single_instance::SingleInstanceGuard::new(APP_NAME);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if instance.try_acquire(cacrremote_platform::single_instance::InstanceRole::Launcher)
        != cacrremote_platform::single_instance::InstanceResult::Acquired
        || instance.try_acquire(cacrremote_platform::single_instance::InstanceRole::Client)
            != cacrremote_platform::single_instance::InstanceResult::Acquired
    {
        log_warn!("CaCrRemote is already running");
        // A second launch brings the running window forward, as the desktop
        // does, instead of only exiting.
        if let Err(error) = cacrremote_platform::instance_activation::request_activation(APP_NAME) {
            log_warn!("{error}");
        }
        return;
    }
    let paths = resolve_paths();
    // The installer registers the lock-screen service for on-demand use; start
    // it with the GUI. Without unattended mode it stops itself once no client
    // process remains.
    #[cfg(target_os = "windows")]
    if let Ok(executable) = std::env::current_exe() {
        if cacrremote_platform::windows_service::query_registration(&executable).state
            != cacrremote_platform::windows_service::ServiceRegistrationState::NotInstalled
        {
            let _ = cacrremote_platform::windows_service::start();
        }
    }
    // Attach before opening the identity store: the machine snapshot is
    // imported into this user's cache first, then the window reads it.
    #[cfg(target_os = "windows")]
    let managed_identity = attach_managed_identity(&paths);
    let state = initialize_at(paths);
    #[cfg(target_os = "windows")]
    if let Some(identity) = managed_identity {
        state.managed.store(true, Ordering::Relaxed);
        let host_config = identity.host_config.clone();
        if let Ok(mut config) = state.config.lock() {
            if config.apply_shared_host_config(&host_config, true, true) {
                let _ = config.save();
            } else {
                log_warn!("Cannot apply the shared host configuration");
            }
        }
        *GUI_IDENTITY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(identity);
    }
    // The watcher reuses the executable and the GUI arguments, so initialize it
    // before the first setting can start it.
    let daemon_enabled = state
        .config
        .lock()
        .map(|config| config.is_daemon_enabled())
        .unwrap_or(false);
    cacrremote_platform::runtime_daemon::initialize(std::env::args_os().skip(1).collect());
    if daemon_enabled {
        if let Err(error) = cacrremote_platform::runtime_daemon::set_enabled(true) {
            log_warn!("Could not start the crash-recovery watcher: {error}");
        }
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .setup(|app| {
            install_tray(app)?;
            #[cfg(target_os = "macos")]
            cacrremote_platform::macos_permissions::start_migration(false);
            #[cfg(target_os = "windows")]
            {
                let enabled_handle = app.handle().clone();
                let forward_handle = app.handle().clone();
                let fullscreen_handle = app.handle().clone();
                if let Err(error) = cacrremote_platform::windows_keyboard_capture::start(
                    move || {
                        enabled_handle
                            .state::<AppState>()
                            .sessions
                            .focused()
                            .control_enabled()
                    },
                    move |key, down, scan_code, extended| {
                        let _ = forward_handle
                            .state::<AppState>()
                            .sessions
                            .focused()
                            .forward_keyboard_edge(key, down, scan_code, extended);
                    },
                    move || {
                        let label = {
                            let state = fullscreen_handle.state::<AppState>();
                            state.sessions.focused().label().to_string()
                        };
                        if let Some(window) = fullscreen_handle.get_webview_window(&label) {
                            let fullscreen = window.is_fullscreen().unwrap_or(false);
                            let _ = window.set_fullscreen(!fullscreen);
                        }
                    },
                ) {
                    log_warn!("Could not install the Windows keyboard capture hook: {error}");
                }
            }
            // A login launch (`--autostart` from the LaunchAgent or the logon
            // task) stays in the tray; the window only appears when asked for.
            if std::env::args_os().any(|argument| argument == "--autostart") {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            // A second launch raises this window instead of opening another.
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            match cacrremote_platform::instance_activation::InstanceActivationReceiver::start(
                APP_NAME,
            ) {
                Ok(receiver) => watch_instance_activation(app.handle().clone(), receiver),
                Err(error) => log_warn!("Cannot watch for instance activation: {error}"),
            }
            // The C++ client hosts from launch; a failure here (no screen
            // recording permission yet) leaves the window free to start it.
            let state = app.state::<AppState>();
            let (ip_direct_only, self_hosted) = state
                .config
                .lock()
                .map(|config| (config.is_ip_direct_only(), config.is_self_hosted()))
                .unwrap_or((false, false));
            let identity = state
                .identity
                .lock()
                .map(|cache| cache.active_identity(self_hosted).to_string())
                .unwrap_or_default();
            let managed = {
                #[cfg(target_os = "windows")]
                {
                    state.managed.load(Ordering::Relaxed)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    false
                }
            };
            if !managed && should_auto_host(ip_direct_only, &identity) {
                if let Err(error) = start_hosting(app.handle(), &state, 60) {
                    log_warn!("Could not start hosting automatically: {error}");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(focused) => {
                window
                    .state::<AppState>()
                    .sessions
                    .set_focused(window.label(), *focused);
                #[cfg(target_os = "windows")]
                cacrremote_platform::windows_keyboard_capture::set_focused(*focused);
            }
            tauri::WindowEvent::CloseRequested { api, .. }
                if window.label() == "main" && TRAY_ACTIVE.load(Ordering::Relaxed) =>
            {
                api.prevent_close();
                let _ = window.hide();
            }
            tauri::WindowEvent::Destroyed => {
                let app = window.app_handle().clone();
                let state = window.state::<AppState>();
                if let Some(session) = state.sessions.remove(window.label()) {
                    session.stop(&app);
                }
                if let Ok(mut pending) = state.pending.lock() {
                    pending.remove(window.label());
                };
                #[cfg(target_os = "macos")]
                if window.label() != "main" {
                    sync_immersive_fullscreen(window);
                }
            }
            tauri::WindowEvent::Resized(_) =>
            {
                #[cfg(target_os = "macos")]
                if window.label() != "main" {
                    sync_immersive_fullscreen(window);
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            settings,
            save_settings,
            macos_permission_status,
            macos_request_permission,
            macos_retry_permission_migration,
            localization_catalog,
            identity,
            trusted_devices,
            remove_trusted_device,
            local_identity,
            start_session,
            session::connect_lan,
            stop_session,
            session_snapshot,
            session_files,
            session_files_cancel,
            local_directory,
            session_file_progress,
            session_status,
            recent_connections,
            remove_recent_connection,
            gallery::gallery_snapshot,
            gallery::gallery_add,
            gallery::gallery_add_many,
            gallery::gallery_remove,
            gallery::gallery_forget,
            gallery::gallery_set_groups,
            gallery::gallery_rename_group,
            gallery::gallery_delete_group,
            gallery::gallery_swap,
            gallery::gallery_select,
            gallery::gallery_select_all,
            gallery::gallery_page,
            gallery::gallery_capacity,
            gallery::gallery_stream,
            gallery::gallery_register_endpoint,
            subscribe_frames,
            subscribe_audio,
            session_set_audio,
            session_set_microphone,
            session_set_control,
            session_pointer,
            session_wheel,
            wheel_sensitivity,
            save_wheel_sensitivity,
            session_clipboard_sync,
            session_set_clipboard_sync,
            session_key,
            session_keyboard_focus,
            session_text,
            session_set_preview,
            session_select_display,
            session_resolution,
            session_video_settings,
            session_toggle_privacy,
            session_dismiss_privacy_unlock,
            session_file_browser,
            session_clipboard,
            session_connect_pending,
            open_session_window,
            session_group_control,
            session_set_group_control,
            sessions_set_audio,
            sessions_queue_files,
            sessions_close,
            gallery_previews,
            apply_wall_previews,
            start_host,
            stop_host,
            unattended_status,
            set_unattended_startup,
            host_snapshot,
            host::lan_status,
            host::lan_update,
            host::lan_new_password,
            announcements,
            file_transfers,
            announcement_refresh,
            announcement_load_more,
            announcement_read,
            announcement_read_all,
            announcement_dismiss,
            open_url,
            build_info,
            diagnostic_file_name,
            export_diagnostics,
            update::update_check,
            update::update_state,
            update::update_start,
            update::update_cancel
        ])
        .build(tauri::generate_context!())
        .expect("error while running the CaCrRemote desktop app");
    app.run(|_app, _event| {
        if let tauri::RunEvent::Exit = _event {
            #[cfg(target_os = "windows")]
            cacrremote_platform::windows_keyboard_capture::stop();
            // A normal quit disarms the watcher; only an abnormal exit restarts.
            cacrremote_platform::runtime_daemon::shutdown(false);
            // Releasing the claim lets the service stop a disabled host.
            #[cfg(target_os = "windows")]
            GUI_IDENTITY
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        // A Dock click on macOS reopens the hidden window, as the C++ tray does.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = _event {
            show_main_window(_app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        catalog_label, is_web_url, proxy_mode_from_value, proxy_mode_value, should_auto_host,
        Sessions, SettingsDto, LANGUAGES,
    };
    use crate::session::Session;
    use cacrremote_core::config_center::{LoadMode, ProxyMode, ProxySettings};
    use std::sync::Arc;

    #[test]
    fn hosting_starts_at_launch_with_an_identity_or_in_ip_direct_only_mode() {
        assert!(should_auto_host(false, "123456789"));
        assert!(should_auto_host(true, "123456789"));
        assert!(should_auto_host(true, ""));
        assert!(!should_auto_host(false, ""));
    }

    #[test]
    fn tray_labels_use_the_catalog_and_fall_back_to_the_key() {
        let catalog: serde_json::Value = serde_json::from_str(LANGUAGES).unwrap();
        assert_eq!(
            catalog_label(&catalog, "显示主界面", "zh-Hans"),
            "显示主界面"
        );
        assert_eq!(catalog_label(&catalog, "退出", "en"), "Exit");
        assert_eq!(catalog_label(&catalog, "退出", "xx"), "退出");
        assert_eq!(catalog_label(&catalog, "missing-key", "en"), "missing-key");
    }

    #[test]
    fn only_http_links_open_in_the_browser() {
        assert!(is_web_url(
            "https://github.com/cacr92/CaCrRemote/notes?id=1"
        ));
        assert!(is_web_url("HTTP://example.com"));
        assert!(!is_web_url("https://"));
        assert!(!is_web_url("https://@"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("https://example.com/\"quoted\""));
        assert!(!is_web_url("https://example.com/a b"));
        assert!(!is_web_url("javascript:alert(1)"));
    }

    #[test]
    fn proxy_modes_round_trip_through_the_ui_value() {
        for mode in [
            ProxyMode::Off,
            ProxyMode::System,
            ProxyMode::Manual,
            ProxyMode::SignalingOnly,
        ] {
            assert_eq!(proxy_mode_from_value(proxy_mode_value(mode)), mode);
        }
        assert_eq!(proxy_mode_from_value(99), ProxyMode::Off);
    }

    #[test]
    fn saved_settings_reload_with_the_same_values() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-desktop-roundtrip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.ini");
        let mut config =
            cacrremote_core::config_center::ConfigCenter::open(&path, LoadMode::RepairFile).0;
        let mut settings = SettingsDto::load(&config);
        settings.direct_ip_mode = true;
        settings.enable_ip_direct = true;
        settings.ip_direct_only = true;
        settings.video_encode_format = 2;
        settings.proxy_mode = 2;
        settings.proxy_url = "http://127.0.0.1:3128".into();
        settings.signal_server_port = 9500;
        settings.privacy_screen = true;
        settings.privacy_mode = 2;
        settings.trusted_devices_only = true;
        settings.clipboard_sync = true;
        settings.language_setting = 11;
        settings.apply(&mut config).unwrap();

        let mut reloaded =
            cacrremote_core::config_center::ConfigCenter::open(&path, LoadMode::RepairFile).0;
        let loaded = SettingsDto::load(&reloaded);
        assert!(loaded.direct_ip_mode);
        assert!(loaded.ip_direct_only);
        assert_eq!(loaded.video_encode_format, 2);
        assert_eq!(loaded.proxy_mode, 2);
        assert_eq!(loaded.proxy_url, "http://127.0.0.1:3128");
        assert_eq!(loaded.signal_server_port, 9500);
        assert!(loaded.privacy_screen);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        assert_eq!(loaded.privacy_mode, 2);
        assert!(loaded.trusted_devices_only);
        assert!(loaded.clipboard_sync);
        assert_eq!(loaded.language_setting, 11);
        // The second open is writable, not a read-only fallback.
        assert!(reloaded.set_language(cacrremote_core::config_center::Language::English));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn sessions_keep_one_manager_per_window() {
        let sessions = Sessions::new();
        let main = sessions.get_or_create("main");
        assert_eq!(main.label(), "main");
        assert!(Arc::ptr_eq(&main, &sessions.get_or_create("main")));
        let label = sessions.next_label();
        assert_eq!(label, "session-1");
        let extra = sessions.get_or_create(&label);
        assert_eq!(extra.label(), "session-1");
        assert_ne!(sessions.next_label(), label);
        assert_eq!(sessions.all().len(), 2);
        assert_eq!(sessions.others("main").len(), 1);
        assert_eq!(sessions.labels_for("").len(), 2);
        assert!(sessions.remove(&label).is_some());
        assert!(sessions.get(&label).is_none());
        assert_eq!(sessions.all().len(), 1);
    }

    #[test]
    fn group_control_is_per_session() {
        let first = Session::new("main");
        let second = Session::new("session-1");
        assert!(!first.group_control());
        first.set_group_control(true);
        assert!(first.group_control());
        assert!(!second.group_control());
    }

    #[test]
    fn settings_dto_reads_the_ported_configuration() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-desktop-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let mut config = cacrremote_core::config_center::ConfigCenter::open(
            directory.join("config.ini"),
            cacrremote_core::config_center::LoadMode::RepairFile,
        )
        .0;
        assert!(config.set_proxy_settings(ProxySettings {
            mode: ProxyMode::Manual,
            url: "http://127.0.0.1:8080".into(),
            username: "user".into(),
            credential: "secret".into(),
        }));
        config.set_language(cacrremote_core::config_center::Language::Japanese);
        let settings = SettingsDto::load(&config);
        assert_eq!(settings.proxy_mode, 2);
        assert_eq!(settings.proxy_url, "http://127.0.0.1:8080");
        assert_eq!(settings.language_setting, 4);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn settings_dto_serializes_the_camel_case_ui_contract() {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-desktop-settings-contract-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let config = cacrremote_core::config_center::ConfigCenter::open(
            directory.join("config.ini"),
            cacrremote_core::config_center::LoadMode::RepairFile,
        )
        .0;
        let value = serde_json::to_value(SettingsDto::load(&config)).expect("settings json");
        let object = value.as_object().expect("object");
        for key in [
            "languageSetting",
            "directIpMode",
            "enableIpDirect",
            "ipDirectOnly",
            "videoEncodeFormat",
            "directStartBitrateBps",
            "relayStartBitrateBps",
            "forceRelay",
            "desktopRealtimeRateControl",
            "proxyMode",
            "proxyUrl",
            "proxyUsername",
            "proxyCredential",
            "signalServerHost",
            "signalServerPort",
            "selfHosted",
            "autostart",
            "daemon",
            "privacyScreen",
            "privacyLocalUnlock",
            "privacyMode",
            "lockOnDisconnect",
            "trustedDevicesOnly",
            "saveRemotePreviews",
            "autoVirtualDisplay",
            "pauseVideoWhenMinimized",
            "useRemoteCursor",
            "clipboardSync",
            "muteLocalAudio",
            "muteLocalAudioAvailable",
            "fileTransferSavePath",
            "swapMacosCtrlCmd",
            "swapMacosCtrlCmdAvailable",
            "macosImmersiveFullscreen",
            "macosImmersiveFullscreenAvailable",
        ] {
            assert!(object.contains_key(key), "missing settings field {key}");
        }
        assert_eq!(object.len(), 35);
        assert!(!object.contains_key("language_setting"));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
