//! `config_center/*`: the desktop's `config.ini` model and migrations.
//!
//! Values, defaults and migrations match `ConfigCenter` exactly, including the
//! legacy-key cleanup that is persisted on the next save. Settings that need a
//! platform backend stay pure data here:
//!
//! shortcut: proxy URL normalization/validation, signal-server address parsing
//! and credential storage need MiniRTC (unit 9); autostart/daemon/privacy-mode
//! side effects need the platform backends (unit 8). Those setters persist the
//! value only, and `ExportSharedHostConfig`/`ApplySharedHostConfig` follow with
//! the proxy unit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

use crate::ini::Ini;

const SECTION: &str = "Settings";

pub const DEFAULT_DIRECT_START_BITRATE_BPS: i32 = 2_500_000;
pub const DEFAULT_RELAY_START_BITRATE_BPS: i32 = 1_500_000;
pub const DEFAULT_SERVER_HOST: &str = "127.0.0.1";
pub const DEFAULT_SERVER_PORT: i32 = 9099;
const MIN_START_BITRATE_BPS: i64 = 300_000;
const MAX_START_BITRATE_BPS: i64 = 20_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Chinese = 0,
    English = 1,
    Russian = 2,
    TraditionalChinese = 3,
    Japanese = 4,
    Korean = 5,
    German = 6,
    French = 7,
    Spanish = 8,
    BrazilianPortuguese = 9,
    Turkish = 10,
    Hebrew = 11,
    System = 12,
}

impl Language {
    /// `config.ini` and console commands reserve 10 for "follow system".
    pub const SYSTEM_SETTING: i64 = 10;

    pub fn from_setting(value: i64) -> Self {
        if value == Self::SYSTEM_SETTING {
            return Self::System;
        }
        if !(0..=Self::System as i64).contains(&value) {
            return Self::English;
        }
        let index = if value > Self::SYSTEM_SETTING {
            value - 1
        } else {
            value
        };
        Self::from_index(index as i32)
    }

    pub fn setting_value(self) -> i64 {
        let index = self as i64;
        if self == Self::System {
            Self::SYSTEM_SETTING
        } else if index >= Self::SYSTEM_SETTING {
            index + 1
        } else {
            index
        }
    }

    fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Chinese,
            1 => Self::English,
            2 => Self::Russian,
            3 => Self::TraditionalChinese,
            4 => Self::Japanese,
            5 => Self::Korean,
            6 => Self::German,
            7 => Self::French,
            8 => Self::Spanish,
            9 => Self::BrazilianPortuguese,
            10 => Self::Turkish,
            11 => Self::Hebrew,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    DeviceId,
    DirectIp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncodeFormat {
    H264 = 3,
    H265 = 2,
    Av1 = 1,
}

/// Display order shared by the desktop and console settings.
pub const VIDEO_ENCODE_FORMATS: [VideoEncodeFormat; 3] = [
    VideoEncodeFormat::H264,
    VideoEncodeFormat::H265,
    VideoEncodeFormat::Av1,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnMode {
    Disabled = 0,
    AutoUdpTcp = 1,
    ForceUdp = 2,
    ForceTcp = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlintBackendPreference {
    Automatic,
    Gpu,
    Software,
}

impl SlintBackendPreference {
    fn names() -> [&'static str; 3] {
        [
            "auto",
            if cfg!(target_os = "macos") {
                "winit-skia"
            } else {
                "winit-femtovg"
            },
            "winit-software",
        ]
    }

    fn name(self) -> &'static str {
        Self::names()[self as usize]
    }

    fn from_name(name: &str) -> Self {
        Self::names()
            .iter()
            .position(|candidate| *candidate == name)
            .map_or(Self::Automatic, |index| match index {
                1 => Self::Gpu,
                2 => Self::Software,
                _ => Self::Automatic,
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyScreenMode {
    Cover,
    Black,
    DisplayOff,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxyMode {
    #[default]
    Off,
    System,
    Manual,
    SignalingOnly,
    /// `network_proxy_mode` held a value the desktop does not understand.
    Invalid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub url: String,
    pub username: String,
    pub credential: String,
}

impl ProxySettings {
    pub fn full(&self) -> bool {
        matches!(self.mode, ProxyMode::Manual | ProxyMode::System)
    }

    fn mode_value(&self) -> i64 {
        match self.mode {
            ProxyMode::Off => 0,
            ProxyMode::System => 1,
            ProxyMode::Manual => 2,
            ProxyMode::SignalingOnly => 3,
            ProxyMode::Invalid => -1,
        }
    }

    fn from_mode_value(value: &str) -> Self {
        let bytes = value.as_bytes();
        let mode = if bytes.len() == 1 && (b'0'..=b'3').contains(&bytes[0]) {
            match bytes[0] {
                b'0' => ProxyMode::Off,
                b'1' => ProxyMode::System,
                b'2' => ProxyMode::Manual,
                _ => ProxyMode::SignalingOnly,
            }
        } else {
            ProxyMode::Invalid
        };
        Self {
            mode,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamWindowSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartingBitrateCorrection {
    pub key: String,
    pub entered: String,
    pub fallback_bps: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    RepairFile,
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadError {
    /// No file yet; in `RepairFile` mode defaults were written.
    Missing,
    /// The file exists but could not be read. Access restrictions were applied.
    Unreadable,
}

pub struct ConfigCenter {
    path: PathBuf,
    ini: Ini,
    slint_backend: SlintBackendPreference,
    invalid_start_bitrates: Vec<StartingBitrateCorrection>,

    language: Language,
    connection_mode: ConnectionMode,
    enable_ip_direct: bool,
    ip_direct_only: bool,
    desktop_realtime_rate_control: bool,
    video_encode_format: VideoEncodeFormat,
    turn_mode: TurnMode,
    direct_start_bitrate_bps: i32,
    relay_start_bitrate_bps: i32,
    disable_receiver_padding_probing: bool,
    proxy: ProxySettings,
    signal_server_host: String,
    signal_server_port: i32,
    enable_self_hosted: bool,
    enable_autostart: bool,
    enable_daemon: bool,
    enable_privacy_screen: bool,
    privacy_local_unlock_allowed: bool,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    privacy_screen_mode: PrivacyScreenMode,
    #[cfg(target_os = "macos")]
    auto_virtual_display: bool,
    #[cfg(target_os = "macos")]
    macos_immersive_fullscreen: bool,
    mute_local_audio: bool,
    lock_on_disconnect: bool,
    trusted_devices_only: bool,
    save_remote_previews: bool,
    pause_video_when_minimized: bool,
    use_remote_cursor: bool,
    clipboard_sync_enabled: bool,
    clipboard_disabled_devices: BTreeSet<String>,
    swap_macos_ctrl_cmd: bool,
    mouse_sensitivity_percent: i32,
    legacy_wheel_sensitivity_percent: i32,
    device_wheel_sensitivity: BTreeMap<String, i32>,
    stream_window_sizes: Map<String, Value>,
    portable_service_prompt_suppressed: bool,
    last_presented_release: String,
    file_transfer_save_path: String,
}

impl ConfigCenter {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ini: Ini::new(),
            slint_backend: SlintBackendPreference::Automatic,
            invalid_start_bitrates: Vec::new(),
            language: Language::System,
            // Direct-connect build: no ID signaling service and no TURN relay.
            connection_mode: ConnectionMode::DirectIp,
            enable_ip_direct: true,
            ip_direct_only: true,
            desktop_realtime_rate_control: true,
            video_encode_format: VideoEncodeFormat::H265,
            turn_mode: TurnMode::Disabled,
            direct_start_bitrate_bps: DEFAULT_DIRECT_START_BITRATE_BPS,
            relay_start_bitrate_bps: DEFAULT_RELAY_START_BITRATE_BPS,
            disable_receiver_padding_probing: true,
            proxy: ProxySettings::default(),
            signal_server_host: String::new(),
            signal_server_port: 0,
            enable_self_hosted: false,
            enable_autostart: false,
            enable_daemon: false,
            enable_privacy_screen: false,
            privacy_local_unlock_allowed: true,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            privacy_screen_mode: PrivacyScreenMode::Cover,
            #[cfg(target_os = "macos")]
            auto_virtual_display: true,
            #[cfg(target_os = "macos")]
            macos_immersive_fullscreen: true,
            mute_local_audio: false,
            lock_on_disconnect: false,
            trusted_devices_only: false,
            save_remote_previews: true,
            pause_video_when_minimized: true,
            use_remote_cursor: true,
            clipboard_sync_enabled: true,
            clipboard_disabled_devices: BTreeSet::new(),
            swap_macos_ctrl_cmd: false,
            mouse_sensitivity_percent: 100,
            legacy_wheel_sensitivity_percent: 100,
            device_wheel_sensitivity: BTreeMap::new(),
            stream_window_sizes: Map::new(),
            portable_service_prompt_suppressed: false,
            last_presented_release: String::new(),
            file_transfer_save_path: String::new(),
        }
    }

    pub fn open(path: impl Into<PathBuf>, mode: LoadMode) -> (Self, Option<LoadError>) {
        let mut center = Self::new(path);
        let error = center.load(mode).err();
        (center, error)
    }

    /// Read the file and run every migration the desktop performs.
    pub fn load(&mut self, mode: LoadMode) -> Result<(), LoadError> {
        self.invalid_start_bitrates.clear();
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if mode == LoadMode::RepairFile {
                    let _ = self.save();
                }
                return Err(LoadError::Missing);
            }
            Err(_) => {
                // An unreadable existing configuration must not silently disable
                // access restrictions or overwrite the user's settings.
                self.trusted_devices_only = true;
                self.ip_direct_only = true;
                self.clipboard_sync_enabled = false;
                return Err(LoadError::Unreadable);
            }
        };
        self.ini = Ini::parse(&String::from_utf8_lossy(&bytes));

        self.slint_backend = SlintBackendPreference::from_name(
            self.ini.get(SECTION, "slint_backend").unwrap_or("auto"),
        );

        let mut persist = false;
        // Hardware codecs are always preferred, with software fallback in MiniRTC.
        persist |= self.ini.delete(SECTION, "hardware_video_codec");
        // These options now belong only to the active remote connection.
        for key in [
            "video_quality",
            "video_frame_rate",
            "video_adaptation_policy",
            "video_content_type",
            "screen_content",
            "enable_desktop_quality_optimization",
            "enable_minimize_to_tray",
            "silent_autostart",
            "sponsorship_prompt_dismissed",
        ] {
            persist |= self.ini.delete(SECTION, key);
        }

        self.language = Language::from_setting(self.ini.get_long(
            SECTION,
            "language",
            self.language.setting_value(),
        ));

        self.enable_ip_direct = self.ini.get_bool(SECTION, "enable_ip_direct", true);
        self.ip_direct_only = self.ini.get_bool(SECTION, "ip_direct_only", false);
        self.connection_mode = if self.enable_ip_direct
            && self.ini.get(SECTION, "connection_mode").unwrap_or("id") == "ip"
        {
            ConnectionMode::DirectIp
        } else {
            ConnectionMode::DeviceId
        };
        // This build connects directly only: migrate any stored ID-mode
        // configuration so no signaling service is contacted.
        if !self.enable_ip_direct || !self.ip_direct_only {
            self.enable_ip_direct = true;
            self.ip_direct_only = true;
            self.connection_mode = ConnectionMode::DirectIp;
            self.ini.set_bool(SECTION, "enable_ip_direct", true);
            self.ini.set_bool(SECTION, "ip_direct_only", true);
            self.ini.set(SECTION, "connection_mode", "ip");
            persist = true;
        }

        // Windows selects the capture backend automatically; discard old choices.
        persist |= self.ini.delete(SECTION, "screen_capture_method");

        let legacy_single_pass = self.ini.get_bool(SECTION, "nvenc_single_pass", true);
        self.desktop_realtime_rate_control =
            self.ini
                .get_bool(SECTION, "desktop_realtime_rate_control", legacy_single_pass);
        if self.ini.delete(SECTION, "nvenc_single_pass") {
            self.ini.set_bool(
                SECTION,
                "desktop_realtime_rate_control",
                self.desktop_realtime_rate_control,
            );
            persist = true;
        }

        let codec = self.ini.get_long(SECTION, "video_encode_format", 0);
        self.video_encode_format =
            video_format_from_setting(codec).unwrap_or(VideoEncodeFormat::H265);
        if codec != self.video_encode_format as i64 {
            self.ini.set_long(
                SECTION,
                "video_encode_format",
                self.video_encode_format as i64,
            );
            persist = true;
        }

        match self.ini.get(SECTION, "turn_mode") {
            Some(value) if !value.is_empty() => {
                let parsed = self
                    .ini
                    .get_long(SECTION, "turn_mode", self.turn_mode as i64);
                self.turn_mode = turn_mode_from_setting(parsed).unwrap_or(TurnMode::AutoUdpTcp);
            }
            _ => {
                let legacy_enabled =
                    self.ini
                        .get_bool(SECTION, "enable_turn", self.turn_mode != TurnMode::Disabled);
                self.turn_mode = if legacy_enabled {
                    TurnMode::AutoUdpTcp
                } else {
                    TurnMode::Disabled
                };
                self.ini
                    .set_long(SECTION, "turn_mode", self.turn_mode as i64);
                persist = true;
            }
        }
        // No relay server is used: keep every connection on the direct path.
        if self.turn_mode != TurnMode::Disabled {
            self.turn_mode = TurnMode::Disabled;
            self.ini
                .set_long(SECTION, "turn_mode", TurnMode::Disabled as i64);
            self.ini.set_bool(SECTION, "enable_turn", false);
            persist = true;
        }
        // The current application always requests encrypted native media.
        if !self.ini.get_bool(SECTION, "enable_srtp", false) {
            self.ini.set_bool(SECTION, "enable_srtp", true);
            persist = true;
        }

        self.direct_start_bitrate_bps = self
            .read_starting_bitrate("direct_start_bitrate_bps", DEFAULT_DIRECT_START_BITRATE_BPS);
        self.relay_start_bitrate_bps =
            self.read_starting_bitrate("relay_start_bitrate_bps", DEFAULT_RELAY_START_BITRATE_BPS);
        self.disable_receiver_padding_probing =
            self.ini
                .get_bool(SECTION, "disable_receiver_padding_probing", true);
        if !self
            .ini
            .get_long_value_exists(SECTION, "disable_receiver_padding_probing")
        {
            self.ini.set_bool(
                SECTION,
                "disable_receiver_padding_probing",
                self.disable_receiver_padding_probing,
            );
            persist = true;
        }
        // Repair invalid values so the file shows the estimates actually used.
        for (key, value) in [
            ("direct_start_bitrate_bps", self.direct_start_bitrate_bps),
            ("relay_start_bitrate_bps", self.relay_start_bitrate_bps),
        ] {
            if value.to_string() != self.ini.get(SECTION, key).unwrap_or("") {
                self.ini.set_long(SECTION, key, value as i64);
                persist = true;
            }
        }

        self.enable_self_hosted = self.ini.get_bool(SECTION, "enable_self_hosted", false);
        self.proxy = read_proxy(&self.ini);

        self.signal_server_host = self
            .ini
            .get(SECTION, "signal_server_host")
            .filter(|value| !value.is_empty())
            .unwrap_or("")
            .to_string();
        self.signal_server_port = match self
            .ini
            .get(SECTION, "signal_server_port")
            .filter(|value| !value.is_empty())
        {
            Some(_) => self.ini.get_long(SECTION, "signal_server_port", 0) as i32,
            None => 0,
        };

        self.enable_autostart = self.ini.get_bool(SECTION, "enable_autostart", false);
        self.enable_daemon = self.ini.get_bool(SECTION, "enable_daemon", false);
        self.enable_privacy_screen = self.ini.get_bool(SECTION, "enable_privacy_screen", false);
        self.privacy_local_unlock_allowed =
            self.ini
                .get_bool(SECTION, "privacy_local_unlock_allowed", true);
        #[cfg(target_os = "macos")]
        {
            self.auto_virtual_display = self.ini.get_bool(SECTION, "auto_virtual_display", true);
            self.macos_immersive_fullscreen =
                self.ini
                    .get_bool(SECTION, "macos_immersive_fullscreen", true);
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            // Display-off took precedence when older versions allowed both.
            let mut mode = PrivacyScreenMode::Cover;
            if self.ini.get_bool(SECTION, "privacy_display_off", false) {
                mode = PrivacyScreenMode::DisplayOff;
            } else if self.ini.get_bool(SECTION, "privacy_black_screen", false) {
                mode = PrivacyScreenMode::Black;
            }
            self.privacy_screen_mode = mode;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        {
            persist |= self.ini.delete(SECTION, "privacy_black_screen");
            persist |= self.ini.delete(SECTION, "privacy_display_off");
        }

        self.mute_local_audio = self.ini.get_bool(SECTION, "mute_local_audio", false);
        self.lock_on_disconnect = self.ini.get_bool(SECTION, "lock_on_disconnect", false);
        self.trusted_devices_only = self
            .ini
            .get_long_value_exists(SECTION, "trusted_devices_only")
            && self.ini.get_bool(SECTION, "trusted_devices_only", true);
        self.save_remote_previews = self.ini.get_bool(SECTION, "save_remote_previews", true);
        self.pause_video_when_minimized =
            self.ini
                .get_bool(SECTION, "pause_video_when_minimized", true);
        self.use_remote_cursor = self.ini.get_bool(SECTION, "use_remote_cursor", true);
        self.clipboard_sync_enabled = self.ini.get_bool(SECTION, "clipboard_sync_enabled", true);

        self.clipboard_disabled_devices.clear();
        if let Some(Value::Array(devices)) =
            parse_json(SECTION, &self.ini, "clipboard_disabled_devices")
        {
            for device in devices {
                if let Value::String(device) = device {
                    self.clipboard_disabled_devices.insert(device);
                }
            }
        }

        self.swap_macos_ctrl_cmd = self.ini.get_bool(SECTION, "swap_macos_ctrl_cmd", false);
        self.mouse_sensitivity_percent = self.read_sensitivity("mouse_sensitivity_percent");
        self.legacy_wheel_sensitivity_percent = self.read_sensitivity("wheel_sensitivity_percent");
        self.device_wheel_sensitivity.clear();
        if let Some(Value::Object(devices)) =
            parse_json(SECTION, &self.ini, "device_wheel_sensitivity")
        {
            for (device, value) in devices {
                if let Some(percent) = value.as_i64() {
                    if !device.is_empty() && valid_sensitivity(percent) {
                        self.device_wheel_sensitivity.insert(device, percent as i32);
                    }
                }
            }
        }
        self.stream_window_sizes =
            match parse_json(SECTION, &self.ini, "device_stream_window_sizes") {
                Some(Value::Object(sizes)) => sizes,
                _ => Map::new(),
            };

        let portable = self
            .ini
            .get_bool(SECTION, "portable_service_prompt_suppressed", false);
        self.portable_service_prompt_suppressed = portable;
        self.last_presented_release = self
            .ini
            .get(SECTION, "last_presented_release")
            .or_else(|| {
                self.ini
                    .get(SECTION, "sponsorship_prompt_dismissed_version")
            })
            .unwrap_or("")
            .to_string();
        self.file_transfer_save_path = self
            .ini
            .get(SECTION, "file_transfer_save_path")
            .filter(|value| !value.is_empty())
            .unwrap_or("")
            .to_string();

        if mode == LoadMode::RepairFile && persist && self.save().is_err() {
            return Err(LoadError::Unreadable);
        }
        Ok(())
    }

    /// Write every field, then replace the file atomically.
    pub fn save(&mut self) -> std::io::Result<()> {
        self.ini
            .set(SECTION, "slint_backend", self.slint_backend.name());
        self.ini
            .set_long(SECTION, "language", self.language.setting_value());
        self.ini.set(
            SECTION,
            "connection_mode",
            match self.connection_mode {
                ConnectionMode::DirectIp => "ip",
                ConnectionMode::DeviceId => "id",
            },
        );
        self.ini
            .set_bool(SECTION, "enable_ip_direct", self.enable_ip_direct);
        self.ini
            .set_bool(SECTION, "ip_direct_only", self.ip_direct_only);
        self.ini.set_bool(
            SECTION,
            "desktop_realtime_rate_control",
            self.desktop_realtime_rate_control,
        );
        self.ini.set_long(
            SECTION,
            "video_encode_format",
            self.video_encode_format as i64,
        );
        self.ini
            .set_long(SECTION, "turn_mode", self.turn_mode as i64);
        self.ini.set_long(
            SECTION,
            "direct_start_bitrate_bps",
            self.direct_start_bitrate_bps as i64,
        );
        self.ini.set_long(
            SECTION,
            "relay_start_bitrate_bps",
            self.relay_start_bitrate_bps as i64,
        );
        self.ini.set_bool(
            SECTION,
            "disable_receiver_padding_probing",
            self.disable_receiver_padding_probing,
        );
        self.ini
            .set_bool(SECTION, "enable_turn", self.turn_mode != TurnMode::Disabled);
        self.ini.set_bool(SECTION, "enable_srtp", true);
        self.ini
            .set_bool(SECTION, "enable_self_hosted", self.enable_self_hosted);

        write_proxy(&mut self.ini, &self.proxy);
        // Only save the endpoint when it is actually in use.
        if self.enable_self_hosted {
            self.ini
                .set(SECTION, "signal_server_host", &self.signal_server_host);
            self.ini.set_long(
                SECTION,
                "signal_server_port",
                self.signal_server_port as i64,
            );
        }

        self.ini
            .set_bool(SECTION, "enable_autostart", self.enable_autostart);
        self.ini
            .set_bool(SECTION, "enable_daemon", self.enable_daemon);
        self.ini
            .set_bool(SECTION, "enable_privacy_screen", self.enable_privacy_screen);
        self.ini.set_bool(
            SECTION,
            "privacy_local_unlock_allowed",
            self.privacy_local_unlock_allowed,
        );
        #[cfg(target_os = "macos")]
        {
            self.ini
                .set_bool(SECTION, "auto_virtual_display", self.auto_virtual_display);
            self.ini.set_bool(
                SECTION,
                "macos_immersive_fullscreen",
                self.macos_immersive_fullscreen,
            );
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            self.ini.set_bool(
                SECTION,
                "privacy_black_screen",
                self.privacy_screen_mode == PrivacyScreenMode::Black,
            );
            self.ini.set_bool(
                SECTION,
                "privacy_display_off",
                self.privacy_screen_mode == PrivacyScreenMode::DisplayOff,
            );
        }
        self.ini
            .set_bool(SECTION, "mute_local_audio", self.mute_local_audio);
        self.ini
            .set_bool(SECTION, "lock_on_disconnect", self.lock_on_disconnect);
        self.ini
            .set_bool(SECTION, "trusted_devices_only", self.trusted_devices_only);
        self.ini
            .set_bool(SECTION, "save_remote_previews", self.save_remote_previews);
        self.ini.set_bool(
            SECTION,
            "pause_video_when_minimized",
            self.pause_video_when_minimized,
        );
        self.ini
            .set_bool(SECTION, "use_remote_cursor", self.use_remote_cursor);
        self.ini.set_bool(
            SECTION,
            "clipboard_sync_enabled",
            self.clipboard_sync_enabled,
        );
        self.ini
            .set_bool(SECTION, "swap_macos_ctrl_cmd", self.swap_macos_ctrl_cmd);
        self.ini.set_long(
            SECTION,
            "mouse_sensitivity_percent",
            self.mouse_sensitivity_percent as i64,
        );
        self.ini.set_bool(
            SECTION,
            "portable_service_prompt_suppressed",
            self.portable_service_prompt_suppressed,
        );
        self.ini.set(
            SECTION,
            "last_presented_release",
            &self.last_presented_release,
        );
        self.ini.set(
            SECTION,
            "file_transfer_save_path",
            &self.file_transfer_save_path,
        );

        self.commit()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn take_invalid_starting_bitrates(&mut self) -> Vec<StartingBitrateCorrection> {
        std::mem::take(&mut self.invalid_start_bitrates)
    }

    // setters

    pub fn set_language(&mut self, language: Language) -> bool {
        if self
            .store(&[("language", language.setting_value().to_string())])
            .is_err()
        {
            return false;
        }
        self.language = language;
        true
    }

    pub fn set_slint_backend(&mut self, backend: SlintBackendPreference) -> bool {
        if backend == self.slint_backend {
            return true;
        }
        if self
            .store(&[("slint_backend", backend.name().to_string())])
            .is_err()
        {
            return false;
        }
        self.slint_backend = backend;
        true
    }

    pub fn set_connection_mode(&mut self, mode: ConnectionMode) -> bool {
        if mode == ConnectionMode::DirectIp && !self.is_ip_direct_enabled() {
            return false;
        }
        if mode == ConnectionMode::DeviceId && self.ip_direct_only {
            return false;
        }
        if mode == self.connection_mode {
            return true;
        }
        let text = if mode == ConnectionMode::DirectIp {
            "ip"
        } else {
            "id"
        };
        if self
            .store(&[("connection_mode", text.to_string())])
            .is_err()
        {
            return false;
        }
        self.connection_mode = mode;
        true
    }

    pub fn set_network_access(&mut self, enable_ip: bool, ip_only: bool) -> bool {
        if enable_ip == self.enable_ip_direct && ip_only == self.ip_direct_only {
            return true;
        }
        let mode = if enable_ip {
            self.connection_mode
        } else {
            ConnectionMode::DeviceId
        };
        let values = [
            ("enable_ip_direct", bool_text(enable_ip)),
            ("ip_direct_only", bool_text(ip_only)),
            (
                "connection_mode",
                if mode == ConnectionMode::DirectIp {
                    "ip".to_string()
                } else {
                    "id".to_string()
                },
            ),
        ];
        if self.store(&values).is_err() {
            return false;
        }
        self.enable_ip_direct = enable_ip;
        self.ip_direct_only = ip_only;
        self.connection_mode = mode;
        true
    }

    pub fn mirror_host_ip_policy(&mut self, only: bool, enable_ip: Option<bool>) -> bool {
        self.use_persisted_host_ip_policy(only, enable_ip);
        if self.ini.get_bool(SECTION, "ip_direct_only", false) == only
            && self.ini.get_bool(SECTION, "enable_ip_direct", true) == self.enable_ip_direct
        {
            return true;
        }
        let values = [
            ("ip_direct_only", bool_text(only)),
            ("enable_ip_direct", bool_text(self.enable_ip_direct)),
        ];
        self.store(&values).is_ok()
    }

    pub fn use_persisted_host_ip_policy(&mut self, only: bool, enable_ip: Option<bool>) {
        if let Some(enable_ip) = enable_ip {
            self.enable_ip_direct = enable_ip;
        }
        self.ip_direct_only = only;
    }

    pub fn set_desktop_realtime_rate_control(&mut self, enabled: bool) -> bool {
        if self.desktop_realtime_rate_control == enabled {
            return true;
        }
        if self
            .store(&[("desktop_realtime_rate_control", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.desktop_realtime_rate_control = enabled;
        true
    }

    pub fn set_video_encode_format(&mut self, format: VideoEncodeFormat) -> bool {
        if !VIDEO_ENCODE_FORMATS.contains(&format) {
            return false;
        }
        if self
            .store(&[("video_encode_format", (format as i64).to_string())])
            .is_err()
        {
            return false;
        }
        self.video_encode_format = format;
        true
    }

    pub fn set_turn_mode(&mut self, mode: TurnMode) -> bool {
        if turn_mode_from_setting(mode as i64).is_none() {
            return false;
        }
        let values = [
            ("turn_mode", (mode as i64).to_string()),
            ("enable_turn", bool_text(mode != TurnMode::Disabled)),
        ];
        if self.store(&values).is_err() {
            return false;
        }
        self.turn_mode = mode;
        true
    }

    pub fn set_force_relay(&mut self, force_relay: bool) -> bool {
        if !force_relay {
            return self.set_turn_mode(TurnMode::AutoUdpTcp);
        }
        // Preserve an explicitly configured TCP relay.
        let mode = if self.turn_mode == TurnMode::ForceTcp {
            TurnMode::ForceTcp
        } else {
            TurnMode::ForceUdp
        };
        self.set_turn_mode(mode)
    }

    pub fn set_server_port(&mut self, port: i32) -> bool {
        if !(1..=65535).contains(&port)
            || self
                .store(&[("signal_server_port", port.to_string())])
                .is_err()
        {
            return false;
        }
        self.signal_server_port = port;
        true
    }

    pub fn set_self_hosted(&mut self, enabled: bool) -> bool {
        if enabled
            && (self.signal_server_host.is_empty()
                || !(1..=65535).contains(&self.signal_server_port))
        {
            return false;
        }
        if self
            .store(&[("enable_self_hosted", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.enable_self_hosted = enabled;
        true
    }

    pub fn set_autostart(&mut self, enabled: bool) -> bool {
        let values = [
            ("enable_autostart", bool_text(enabled)),
            ("autostart_tray_migrated", "true".to_string()),
        ];
        if self.store(&values).is_err() {
            return false;
        }
        self.enable_autostart = enabled;
        true
    }

    pub fn set_daemon(&mut self, enabled: bool) -> bool {
        if self
            .store(&[("enable_daemon", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.enable_daemon = enabled;
        true
    }

    pub fn set_privacy_screen(&mut self, enabled: bool) -> bool {
        if self.enable_privacy_screen == enabled {
            return true;
        }
        if self
            .store(&[("enable_privacy_screen", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.enable_privacy_screen = enabled;
        true
    }

    pub fn set_privacy_local_unlock(&mut self, allowed: bool) -> bool {
        if self.privacy_local_unlock_allowed == allowed {
            return true;
        }
        if self
            .store(&[("privacy_local_unlock_allowed", bool_text(allowed))])
            .is_err()
        {
            return false;
        }
        self.privacy_local_unlock_allowed = allowed;
        true
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub fn set_privacy_screen_mode(&mut self, mode: PrivacyScreenMode) -> bool {
        if self.privacy_screen_mode == mode {
            return true;
        }
        let values = [
            (
                "privacy_black_screen",
                bool_text(mode == PrivacyScreenMode::Black),
            ),
            (
                "privacy_display_off",
                bool_text(mode == PrivacyScreenMode::DisplayOff),
            ),
        ];
        if self.store(&values).is_err() {
            return false;
        }
        self.privacy_screen_mode = mode;
        true
    }

    #[cfg(target_os = "macos")]
    pub fn set_auto_virtual_display(&mut self, enabled: bool) -> bool {
        if self.auto_virtual_display == enabled {
            return true;
        }
        if self
            .store(&[("auto_virtual_display", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.auto_virtual_display = enabled;
        true
    }

    #[cfg(target_os = "macos")]
    pub fn set_macos_immersive_fullscreen(&mut self, enabled: bool) -> bool {
        if self.macos_immersive_fullscreen == enabled {
            return true;
        }
        if self
            .store(&[("macos_immersive_fullscreen", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.macos_immersive_fullscreen = enabled;
        true
    }

    pub fn is_mute_local_audio(&self) -> bool {
        self.mute_local_audio
    }

    pub fn set_mute_local_audio(&mut self, enabled: bool) -> bool {
        if self.mute_local_audio == enabled {
            return true;
        }
        if self
            .store(&[("mute_local_audio", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.mute_local_audio = enabled;
        true
    }

    pub fn set_lock_on_disconnect(&mut self, enabled: bool) -> bool {
        if self
            .store(&[("lock_on_disconnect", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.lock_on_disconnect = enabled;
        true
    }

    pub fn set_trusted_devices_only(&mut self, enabled: bool) -> bool {
        if self
            .store(&[("trusted_devices_only", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.trusted_devices_only = enabled;
        true
    }

    pub fn set_save_remote_previews(&mut self, enabled: bool) -> bool {
        if self
            .store(&[("save_remote_previews", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.save_remote_previews = enabled;
        true
    }

    pub fn set_pause_video_when_minimized(&mut self, enabled: bool) -> bool {
        if self
            .store(&[("pause_video_when_minimized", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.pause_video_when_minimized = enabled;
        true
    }

    pub fn set_use_remote_cursor(&mut self, enabled: bool) -> bool {
        if self.use_remote_cursor == enabled {
            return true;
        }
        if self
            .store(&[("use_remote_cursor", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.use_remote_cursor = enabled;
        true
    }

    pub fn set_clipboard_sync_enabled(&mut self, enabled: bool) -> bool {
        if self.clipboard_sync_enabled == enabled {
            return true;
        }
        if self
            .store(&[("clipboard_sync_enabled", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.clipboard_sync_enabled = enabled;
        true
    }

    pub fn set_device_clipboard_sync_enabled(&mut self, device: &str, enabled: bool) -> bool {
        if device.is_empty() || enabled == self.is_device_clipboard_sync_enabled(device) {
            return !device.is_empty();
        }
        let mut disabled = self.clipboard_disabled_devices.clone();
        if enabled {
            disabled.remove(device);
        } else {
            disabled.insert(device.to_string());
        }
        let json = serde_json::to_string(&disabled).unwrap_or_else(|_| "[]".to_string());
        if self.store(&[("clipboard_disabled_devices", json)]).is_err() {
            return false;
        }
        self.clipboard_disabled_devices = disabled;
        true
    }

    pub fn set_swap_macos_ctrl_cmd(&mut self, enabled: bool) -> bool {
        if self.swap_macos_ctrl_cmd == enabled {
            return true;
        }
        if self
            .store(&[("swap_macos_ctrl_cmd", bool_text(enabled))])
            .is_err()
        {
            return false;
        }
        self.swap_macos_ctrl_cmd = enabled;
        true
    }

    pub fn set_input_sensitivity(
        &mut self,
        device: &str,
        mouse_percent: i32,
        wheel_percent: i32,
    ) -> bool {
        if device.is_empty()
            || !valid_sensitivity(mouse_percent as i64)
            || !valid_sensitivity(wheel_percent as i64)
        {
            return false;
        }
        let mouse = ("mouse_sensitivity_percent", mouse_percent.to_string());
        if wheel_percent != self.wheel_sensitivity_percent(device) {
            let mut devices = self.device_wheel_sensitivity.clone();
            devices.insert(device.to_string(), wheel_percent);
            let json = serde_json::to_string(&devices).unwrap_or_else(|_| "{}".to_string());
            if self
                .store(&[mouse, ("device_wheel_sensitivity", json)])
                .is_err()
            {
                return false;
            }
            self.device_wheel_sensitivity = devices;
        } else if mouse_percent != self.mouse_sensitivity_percent && self.store(&[mouse]).is_err() {
            return false;
        }
        self.mouse_sensitivity_percent = mouse_percent;
        true
    }

    pub fn set_stream_window_size(&mut self, device: &str, size: StreamWindowSize) -> bool {
        if device.is_empty() || !valid_stream_window_size(size.width, size.height) {
            return false;
        }
        if self.stream_window_size(device).as_ref() == Some(&size) {
            return true;
        }
        let mut sizes = self.stream_window_sizes.clone();
        sizes.insert(
            device.to_string(),
            Value::Array(vec![Value::from(size.width), Value::from(size.height)]),
        );
        let json = serde_json::to_string(&sizes).unwrap_or_else(|_| "{}".to_string());
        if self.store(&[("device_stream_window_sizes", json)]).is_err() {
            return false;
        }
        self.stream_window_sizes = sizes;
        true
    }

    pub fn set_portable_service_prompt_suppressed(&mut self, suppressed: bool) -> bool {
        self.portable_service_prompt_suppressed = suppressed;
        self.ini
            .set_bool(SECTION, "portable_service_prompt_suppressed", suppressed);
        self.commit().is_ok()
    }

    pub fn set_last_presented_release(&mut self, version: &str) -> bool {
        if version.is_empty()
            || self
                .store(&[("last_presented_release", version.to_string())])
                .is_err()
        {
            return false;
        }
        self.last_presented_release = version.to_string();
        true
    }

    pub fn set_file_transfer_save_path(&mut self, path: &str) -> bool {
        if path.len() >= 512
            || path.bytes().any(|byte| byte < 32 || byte == 127)
            || self
                .store(&[("file_transfer_save_path", path.to_string())])
                .is_err()
        {
            return false;
        }
        self.file_transfer_save_path = path.to_string();
        true
    }

    pub fn set_proxy_settings(&mut self, proxy: ProxySettings) -> bool {
        if proxy == self.proxy {
            return true;
        }
        let values = proxy_values(&proxy);
        if self.store(&values).is_err() {
            return false;
        }
        self.proxy = proxy;
        true
    }

    // getters

    /// `ExportSharedHostConfig`: the host-only settings the machine identity
    /// carries across users. Local UI, startup and preview choices stay out.
    pub fn export_shared_host_config(
        &self,
        ip_only: Option<bool>,
        enable_ip: Option<bool>,
    ) -> String {
        let mut host = Ini::new();
        host.set_long(SECTION, "shared_identity_config_version", 1);
        host.set_bool(SECTION, "enable_self_hosted", self.enable_self_hosted);
        write_proxy(&mut host, &self.proxy);
        host.set(SECTION, "signal_server_host", &self.signal_server_host);
        host.set_long(
            SECTION,
            "signal_server_port",
            i64::from(self.signal_server_port),
        );
        host.set_long(SECTION, "turn_mode", self.turn_mode as i64);
        host.set_long(
            SECTION,
            "direct_start_bitrate_bps",
            i64::from(self.direct_start_bitrate_bps),
        );
        host.set_long(
            SECTION,
            "relay_start_bitrate_bps",
            i64::from(self.relay_start_bitrate_bps),
        );
        host.set_bool(
            SECTION,
            "disable_receiver_padding_probing",
            self.disable_receiver_padding_probing,
        );
        host.set_bool(
            SECTION,
            "desktop_realtime_rate_control",
            self.desktop_realtime_rate_control,
        );
        // Older persistent hosts still read the NVIDIA-only spelling.
        host.set_bool(
            SECTION,
            "nvenc_single_pass",
            self.desktop_realtime_rate_control,
        );
        host.set_long(
            SECTION,
            "video_encode_format",
            self.video_encode_format as i64,
        );
        host.set_bool(SECTION, "trusted_devices_only", self.trusted_devices_only);
        host.set_bool(SECTION, "lock_on_disconnect", self.lock_on_disconnect);
        host.set_bool(SECTION, "enable_privacy_screen", false);
        host.set_bool(SECTION, "save_remote_previews", false);
        host.set_bool(
            SECTION,
            "enable_ip_direct",
            enable_ip.unwrap_or(self.enable_ip_direct),
        );
        host.set_bool(SECTION, "shared_lan_policy", true);
        host.set_bool(
            SECTION,
            "ip_direct_only",
            ip_only.unwrap_or(self.ip_direct_only),
        );
        host.render()
    }

    /// `ApplySharedHostConfig`: rejects documents without the shared version.
    /// `import_ip_policy` is reserved for bootstrap; ordinary snapshots keep
    /// the local ID/LAN policy.
    pub fn apply_shared_host_config(
        &mut self,
        contents: &str,
        import_ip_policy: bool,
        apply_lan_availability: bool,
    ) -> bool {
        let host = Ini::parse(contents);
        if host.get_long(SECTION, "shared_identity_config_version", 0) != 1 {
            return false;
        }
        let ip_only = if import_ip_policy {
            host.get_bool(SECTION, "ip_direct_only", false)
        } else {
            self.ip_direct_only
        };
        let enable_ip = if (import_ip_policy || apply_lan_availability)
            && host.get_bool(SECTION, "shared_lan_policy", false)
        {
            host.get_bool(SECTION, "enable_ip_direct", false)
        } else {
            self.enable_ip_direct
        };
        let self_hosted = host.get_bool(SECTION, "enable_self_hosted", false);
        let proxy = read_proxy(&host);
        if !crate::config_center::proxy_settings_valid(&proxy) {
            return false;
        }
        let server = host.get(SECTION, "signal_server_host").unwrap_or("");
        let port = host.get_long(SECTION, "signal_server_port", 0);
        let turn = host.get_long(SECTION, "turn_mode", self.turn_mode as i64);
        let Some(turn) = turn_mode_from_value(turn) else {
            return false;
        };
        if self_hosted
            && (!(1..=65535).contains(&port)
                || crate::config_center::signal_server_address_valid(server).is_none())
        {
            return false;
        }
        let Some(format) = VIDEO_ENCODE_FORMATS.iter().copied().find(|format| {
            *format as i64
                == host.get_long(
                    SECTION,
                    "video_encode_format",
                    self.video_encode_format as i64,
                )
        }) else {
            return false;
        };
        self.set_network_access(enable_ip, ip_only);
        // The endpoint must be in place before enabling a self-hosted server.
        self.ini.set(SECTION, "signal_server_host", server);
        self.signal_server_host = server.to_string();
        self.ini.set_long(SECTION, "signal_server_port", port);
        self.signal_server_port = port as i32;
        self.set_self_hosted(self_hosted);
        self.set_proxy_settings(proxy);
        self.set_turn_mode(turn);
        self.set_video_encode_format(format);
        self.set_trusted_devices_only(host.get_bool(SECTION, "trusted_devices_only", false));
        self.set_lock_on_disconnect(host.get_bool(SECTION, "lock_on_disconnect", false));
        self.set_privacy_screen(false);
        self.set_save_remote_previews(false);
        self.set_desktop_realtime_rate_control(host.get_bool(
            SECTION,
            "desktop_realtime_rate_control",
            host.get_bool(
                SECTION,
                "nvenc_single_pass",
                self.desktop_realtime_rate_control,
            ),
        ));
        if let Some(rate) = read_shared_bitrate(&host, "direct_start_bitrate_bps") {
            self.direct_start_bitrate_bps = rate;
            self.ini
                .set_long(SECTION, "direct_start_bitrate_bps", i64::from(rate));
        }
        if let Some(rate) = read_shared_bitrate(&host, "relay_start_bitrate_bps") {
            self.relay_start_bitrate_bps = rate;
            self.ini
                .set_long(SECTION, "relay_start_bitrate_bps", i64::from(rate));
        }
        self.disable_receiver_padding_probing = host.get_bool(
            SECTION,
            "disable_receiver_padding_probing",
            self.disable_receiver_padding_probing,
        );
        self.ini.set_bool(
            SECTION,
            "disable_receiver_padding_probing",
            self.disable_receiver_padding_probing,
        );
        true
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn slint_backend(&self) -> SlintBackendPreference {
        self.slint_backend
    }

    pub fn connection_mode(&self) -> ConnectionMode {
        if self.ip_direct_only {
            return ConnectionMode::DirectIp;
        }
        if self.enable_ip_direct {
            self.connection_mode
        } else {
            ConnectionMode::DeviceId
        }
    }

    /// Keep LAN available until the Windows host acknowledges leaving IP-only.
    pub fn is_ip_direct_enabled(&self) -> bool {
        self.ip_direct_only || self.enable_ip_direct
    }

    pub fn is_ip_direct_only(&self) -> bool {
        self.ip_direct_only
    }

    pub fn video_encode_format(&self) -> VideoEncodeFormat {
        self.video_encode_format
    }

    pub fn video_encode_format_index(&self) -> usize {
        VIDEO_ENCODE_FORMATS
            .iter()
            .position(|format| *format == self.video_encode_format)
            .unwrap_or(VIDEO_ENCODE_FORMATS.len())
    }

    pub fn is_desktop_realtime_rate_control_enabled(&self) -> bool {
        self.desktop_realtime_rate_control
    }

    pub fn turn_mode(&self) -> TurnMode {
        self.turn_mode
    }

    pub fn direct_start_bitrate_bps(&self) -> i32 {
        self.direct_start_bitrate_bps
    }

    pub fn relay_start_bitrate_bps(&self) -> i32 {
        self.relay_start_bitrate_bps
    }

    pub fn is_receiver_padding_probing_disabled(&self) -> bool {
        self.disable_receiver_padding_probing
    }

    pub fn is_force_relay(&self) -> bool {
        matches!(self.turn_mode, TurnMode::ForceUdp | TurnMode::ForceTcp)
    }

    /// SRTP is always on; the stored switch is kept for older builds.
    pub fn is_srtp_enabled(&self) -> bool {
        true
    }

    pub fn proxy_settings(&self) -> &ProxySettings {
        &self.proxy
    }

    pub fn signal_server_host(&self) -> &str {
        &self.signal_server_host
    }

    pub fn signal_server_port(&self) -> i32 {
        self.signal_server_port
    }

    pub fn default_server_host(&self) -> &'static str {
        DEFAULT_SERVER_HOST
    }

    pub fn default_signal_server_port(&self) -> i32 {
        DEFAULT_SERVER_PORT
    }

    pub fn is_self_hosted(&self) -> bool {
        self.enable_self_hosted
    }

    pub fn is_autostart_enabled(&self) -> bool {
        self.enable_autostart
    }

    pub fn is_daemon_enabled(&self) -> bool {
        self.enable_daemon
    }

    pub fn is_privacy_screen_enabled(&self) -> bool {
        self.enable_privacy_screen
    }

    pub fn is_privacy_local_unlock_allowed(&self) -> bool {
        self.privacy_local_unlock_allowed
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub fn privacy_screen_mode(&self) -> PrivacyScreenMode {
        self.privacy_screen_mode
    }

    #[cfg(target_os = "macos")]
    pub fn is_auto_virtual_display_enabled(&self) -> bool {
        self.auto_virtual_display
    }

    #[cfg(target_os = "macos")]
    pub fn is_macos_immersive_fullscreen_enabled(&self) -> bool {
        self.macos_immersive_fullscreen
    }

    pub fn is_lock_on_disconnect(&self) -> bool {
        self.lock_on_disconnect
    }

    pub fn is_trusted_devices_only(&self) -> bool {
        self.trusted_devices_only
    }

    pub fn is_save_remote_previews(&self) -> bool {
        self.save_remote_previews
    }

    pub fn is_pause_video_when_minimized(&self) -> bool {
        self.pause_video_when_minimized
    }

    pub fn use_remote_cursor(&self) -> bool {
        self.use_remote_cursor
    }

    pub fn is_clipboard_sync_enabled(&self) -> bool {
        self.clipboard_sync_enabled
    }

    pub fn is_device_clipboard_sync_enabled(&self, device: &str) -> bool {
        !self.clipboard_disabled_devices.contains(device)
    }

    pub fn is_swap_macos_ctrl_cmd(&self) -> bool {
        self.swap_macos_ctrl_cmd
    }

    pub fn mouse_sensitivity_percent(&self) -> i32 {
        self.mouse_sensitivity_percent
    }

    pub fn wheel_sensitivity_percent(&self, device: &str) -> i32 {
        self.device_wheel_sensitivity
            .get(device)
            .copied()
            .unwrap_or(self.legacy_wheel_sensitivity_percent)
    }

    pub fn stream_window_size(&self, device: &str) -> Option<StreamWindowSize> {
        let value = self.stream_window_sizes.get(device)?;
        let Value::Array(values) = value else {
            return None;
        };
        if values.len() != 2 {
            return None;
        }
        let width = values[0].as_i64()?;
        let height = values[1].as_i64()?;
        if !valid_stream_window_size_i64(width, height) {
            return None;
        }
        Some(StreamWindowSize {
            width: width as i32,
            height: height as i32,
        })
    }

    pub fn is_portable_service_prompt_suppressed(&self) -> bool {
        self.portable_service_prompt_suppressed
    }

    pub fn last_presented_release(&self) -> &str {
        &self.last_presented_release
    }

    pub fn file_transfer_save_path(&self) -> &str {
        &self.file_transfer_save_path
    }

    // internals

    fn read_starting_bitrate(&mut self, key: &str, fallback: i32) -> i32 {
        let Some(value) = self.ini.get(SECTION, key) else {
            return fallback;
        };
        if let Some(bps) = parse_from_chars(value) {
            if (MIN_START_BITRATE_BPS..=MAX_START_BITRATE_BPS).contains(&bps) {
                return bps as i32;
            }
        }
        let printable = value.len() <= 24 && value.bytes().all(|byte| (32..=126).contains(&byte));
        self.invalid_start_bitrates.push(StartingBitrateCorrection {
            key: key.to_string(),
            entered: if printable {
                value.to_string()
            } else {
                String::new()
            },
            fallback_bps: fallback,
        });
        fallback
    }

    fn read_sensitivity(&self, key: &str) -> i32 {
        let percent = self.ini.get_long(SECTION, key, 100);
        if valid_sensitivity(percent) {
            percent as i32
        } else {
            100
        }
    }

    /// Apply values and persist them; on failure restore the previous text.
    fn store(&mut self, values: &[(&str, String)]) -> Result<(), ()> {
        let previous: Vec<(&str, Option<String>)> = values
            .iter()
            .map(|(key, _)| (*key, self.ini.get(SECTION, key).map(str::to_string)))
            .collect();
        for (key, value) in values {
            self.ini.set(SECTION, key, value);
        }
        if self.commit().is_ok() {
            return Ok(());
        }
        for (key, old) in previous {
            match old {
                Some(value) => self.ini.set(SECTION, key, &value),
                None => {
                    self.ini.delete(SECTION, key);
                }
            }
        }
        Err(())
    }

    /// Write beside the destination and rename only after a complete save.
    fn commit(&self) -> std::io::Result<()> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let text = self.ini.render();
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let temporary = parent.join(format!(
            ".{}.tmp-{stamp}-{}",
            self.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "config.ini".to_string()),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let result = (|| -> std::io::Result<()> {
            std::fs::write(&temporary, text.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(metadata) = std::fs::metadata(&self.path) {
                    if metadata.is_file() {
                        std::fs::set_permissions(
                            &temporary,
                            std::fs::Permissions::from_mode(metadata.permissions().mode()),
                        )?;
                    }
                }
            }
            std::fs::rename(&temporary, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

fn bool_text(value: bool) -> String {
    if value {
        "true".to_string()
    } else {
        "false".to_string()
    }
}

fn video_format_from_setting(value: i64) -> Option<VideoEncodeFormat> {
    match value {
        // Combined H.264/H.265 in the previous release.
        0 | 2 => Some(VideoEncodeFormat::H265),
        3 => Some(VideoEncodeFormat::H264),
        1 => Some(VideoEncodeFormat::Av1),
        _ => None,
    }
}

fn turn_mode_from_setting(value: i64) -> Option<TurnMode> {
    match value {
        0 => Some(TurnMode::Disabled),
        1 => Some(TurnMode::AutoUdpTcp),
        2 => Some(TurnMode::ForceUdp),
        3 => Some(TurnMode::ForceTcp),
        _ => None,
    }
}

fn valid_sensitivity(percent: i64) -> bool {
    (10..=500).contains(&percent)
}

fn valid_stream_window_size_i64(width: i64, height: i64) -> bool {
    (640..=32768).contains(&width) && (360..=32768).contains(&height)
}

fn valid_stream_window_size(width: i32, height: i32) -> bool {
    valid_stream_window_size_i64(width as i64, height as i64)
}

/// `std::from_chars` for an integer: sign and digits only, whole string.
fn parse_from_chars(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn turn_mode_from_value(value: i64) -> Option<TurnMode> {
    match value {
        0 => Some(TurnMode::Disabled),
        1 => Some(TurnMode::AutoUdpTcp),
        2 => Some(TurnMode::ForceUdp),
        3 => Some(TurnMode::ForceTcp),
        _ => None,
    }
}

fn proxy_settings_valid(proxy: &ProxySettings) -> bool {
    match proxy.mode {
        ProxyMode::Off | ProxyMode::System => true,
        ProxyMode::Manual => normalize_proxy(&proxy.url, false).is_some(),
        ProxyMode::SignalingOnly => normalize_proxy(&proxy.url, true).is_some(),
        ProxyMode::Invalid => false,
    }
}

fn normalize_proxy(input: &str, signaling: bool) -> Option<String> {
    let mut output = [0i8; 272];
    let call = if signaling {
        cacrremote_minirtc_sys::MiniRtcNormalizeSignalingProxy
    } else {
        cacrremote_minirtc_sys::MiniRtcNormalizeNetworkProxy
    };
    // SAFETY: the input slice and the fixed output buffer are live for the call.
    let status = unsafe {
        call(
            input.as_ptr().cast(),
            input.len(),
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: success writes a NUL-terminated value inside the buffer.
    Some(
        unsafe { std::ffi::CStr::from_ptr(output.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn signal_server_address_valid(input: &str) -> Option<()> {
    let mut output =
        std::mem::MaybeUninit::<cacrremote_minirtc_sys::MiniRtcSignalServerAddress>::zeroed();
    // SAFETY: the input slice and output struct are live for the call.
    let status = unsafe {
        cacrremote_minirtc_sys::MiniRtcParseSignalServerAddress(
            input.as_ptr().cast(),
            input.len(),
            output.as_mut_ptr(),
        )
    };
    (status == 0).then_some(())
}

fn read_shared_bitrate(ini: &Ini, key: &str) -> Option<i32> {
    let value = ini.get_long(SECTION, key, MIN_START_BITRATE_BPS);
    (MIN_START_BITRATE_BPS..=MAX_START_BITRATE_BPS)
        .contains(&value)
        .then_some(value as i32)
}

fn read_proxy(ini: &Ini) -> ProxySettings {
    let legacy = ini.get(SECTION, "signaling_proxy").unwrap_or("");
    let mode_text = ini
        .get(SECTION, "network_proxy_mode")
        .unwrap_or(if legacy.is_empty() { "0" } else { "3" });
    let mut proxy = ProxySettings::from_mode_value(mode_text);
    proxy.url = if proxy.mode == ProxyMode::SignalingOnly {
        legacy.to_string()
    } else {
        ini.get(SECTION, "network_proxy_url")
            .unwrap_or("")
            .to_string()
    };
    proxy.username = ini
        .get(SECTION, "network_proxy_user")
        .unwrap_or("")
        .to_string();
    proxy.credential = ini
        .get(SECTION, "network_proxy_credential")
        .unwrap_or("")
        .to_string();
    proxy
}

fn proxy_values(proxy: &ProxySettings) -> Vec<(&'static str, String)> {
    vec![
        ("network_proxy_mode", proxy.mode_value().to_string()),
        (
            "network_proxy_url",
            if proxy.full() {
                proxy.url.clone()
            } else {
                String::new()
            },
        ),
        (
            "signaling_proxy",
            if proxy.mode == ProxyMode::SignalingOnly {
                proxy.url.clone()
            } else {
                String::new()
            },
        ),
        ("network_proxy_user", proxy.username.clone()),
        ("network_proxy_credential", proxy.credential.clone()),
    ]
}

fn write_proxy(ini: &mut Ini, proxy: &ProxySettings) {
    for (key, value) in proxy_values(proxy) {
        ini.set(SECTION, key, &value);
    }
}

fn parse_json(section: &str, ini: &Ini, key: &str) -> Option<Value> {
    let text = ini.get(section, key)?;
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::SECTION;
    use super::{
        ConfigCenter, Language, LoadError, LoadMode, PrivacyScreenMode, ProxyMode, ProxySettings,
        StreamWindowSize, TurnMode, VideoEncodeFormat,
    };
    use super::{ConnectionMode, SlintBackendPreference};
    use std::path::{Path, PathBuf};

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-config-{name}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn center(name: &str) -> (ConfigCenter, PathBuf) {
        let path = directory(name).join("config.ini");
        let config = ConfigCenter::new(&path);
        (config, path)
    }

    fn load_repair(config: &mut ConfigCenter) {
        // A missing file is created with defaults and still reports `Missing`.
        let outcome = config.load(LoadMode::RepairFile);
        assert!(outcome.is_ok() || outcome == Err(LoadError::Missing));
    }

    fn reload(config: &ConfigCenter, path: &Path) -> ConfigCenter {
        let (reloaded, error) = ConfigCenter::open(path, LoadMode::ReadOnly);
        assert_eq!(error, None, "reload failed for {:?}", config.path());
        reloaded
    }

    #[test]
    fn first_load_repairs_the_file_with_defaults() {
        let (mut config, path) = center("defaults");
        assert_eq!(config.load(LoadMode::RepairFile), Err(LoadError::Missing));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains("[Settings]"));
        assert!(text.contains("video_encode_format = 2"));
        assert!(text.contains("turn_mode = 0"));
        assert!(text.contains("ip_direct_only = true"));
        assert!(text.contains("enable_srtp = true"));
        assert!(text.contains("direct_start_bitrate_bps = 2500000"));

        let reloaded = reload(&config, &path);
        assert_eq!(reloaded.language(), Language::System);
        assert_eq!(reloaded.video_encode_format(), VideoEncodeFormat::H265);
        assert_eq!(reloaded.turn_mode(), TurnMode::Disabled);
        assert_eq!(reloaded.connection_mode(), ConnectionMode::DirectIp);
        assert!(reloaded.is_ip_direct_only());
        assert!(reloaded.is_srtp_enabled());
        assert_eq!(reloaded.signal_server_host(), "");
        assert_eq!(reloaded.signal_server_port(), 0);
        assert_eq!(reloaded.default_server_host(), "127.0.0.1");
        assert_eq!(reloaded.default_signal_server_port(), 9099);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn legacy_values_are_migrated_on_load() {
        let (mut config, path) = center("legacy");
        std::fs::write(
            &path,
            "\u{feff}[Settings]\n\
             language = 11\n\
             video_encode_format = 0\n\
             enable_turn = false\n\
             nvenc_single_pass = true\n\
             hardware_video_codec = 1\n\
             direct_start_bitrate_bps = 99\n\
             signal_server_host = example.org\n\
             trusted_devices_only = yes\n\
             last_presented_release =\n\
             sponsorship_prompt_dismissed_version = 1.2.3\n",
        )
        .unwrap();
        load_repair(&mut config);
        assert_eq!(config.language(), Language::Turkish);
        assert_eq!(config.video_encode_format(), VideoEncodeFormat::H265);
        assert_eq!(config.turn_mode(), TurnMode::Disabled);
        assert!(!config.is_force_relay());
        assert!(config.is_desktop_realtime_rate_control_enabled());
        assert_eq!(config.direct_start_bitrate_bps(), 2_500_000);
        assert!(config.is_trusted_devices_only());
        // A present-but-empty key wins over the legacy fallback, as in SimpleIni.
        assert_eq!(config.last_presented_release(), "");
        assert_eq!(config.signal_server_host(), "example.org");
        let corrections = config.take_invalid_starting_bitrates();
        assert_eq!(corrections.len(), 1);
        assert_eq!(corrections[0].key, "direct_start_bitrate_bps");
        assert_eq!(corrections[0].entered, "99");
        assert!(config.take_invalid_starting_bitrates().is_empty());

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hardware_video_codec"));
        assert!(!text.contains("nvenc_single_pass"));
        assert!(text.contains("turn_mode = 0"));
        assert!(text.contains("video_encode_format = 2"));
        assert!(text.contains("direct_start_bitrate_bps = 2500000"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn language_setting_values_round_trip() {
        let cases = [
            (0, Language::Chinese),
            (1, Language::English),
            (9, Language::BrazilianPortuguese),
            (10, Language::System),
            (11, Language::Turkish),
            (12, Language::Hebrew),
            (13, Language::English),
            (-1, Language::English),
        ];
        for (setting, language) in cases {
            assert_eq!(Language::from_setting(setting), language);
        }
        assert_eq!(Language::System.setting_value(), 10);
        assert_eq!(Language::Turkish.setting_value(), 11);
        assert_eq!(Language::Hebrew.setting_value(), 12);
        assert_eq!(Language::Chinese.setting_value(), 0);
    }

    #[test]
    fn connection_policy_keeps_lan_until_acknowledged() {
        let (mut config, path) = center("connection");
        load_repair(&mut config);
        assert_eq!(config.connection_mode(), ConnectionMode::DirectIp);
        assert!(config.is_ip_direct_enabled());

        assert!(config.set_network_access(false, true));
        assert_eq!(config.connection_mode(), ConnectionMode::DirectIp);
        assert!(!config.set_connection_mode(ConnectionMode::DeviceId));
        assert!(config.is_ip_direct_enabled());

        config.use_persisted_host_ip_policy(false, Some(true));
        assert_eq!(config.connection_mode(), ConnectionMode::DeviceId);
        assert!(config.set_network_access(true, false));
        assert_eq!(config.connection_mode(), ConnectionMode::DeviceId);
        assert!(config.set_connection_mode(ConnectionMode::DirectIp));
        assert_eq!(
            reload(&config, &path).connection_mode(),
            ConnectionMode::DirectIp
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn proxy_keys_read_and_write_their_own_spelling() {
        let (mut config, path) = center("proxy");
        std::fs::write(
            &path,
            "[Settings]\nsignaling_proxy = http://proxy:8080\nnetwork_proxy_url = ignored\n",
        )
        .unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert_eq!(config.proxy_settings().mode, ProxyMode::SignalingOnly);
        assert_eq!(config.proxy_settings().url, "http://proxy:8080");

        let full = ProxySettings {
            mode: ProxyMode::Manual,
            url: "http://proxy:3128".to_string(),
            username: "user".to_string(),
            credential: "0123456789abcdef0123456789abcdef".to_string(),
        };
        assert!(config.set_proxy_settings(full.clone()));
        assert_eq!(reload(&config, &path).proxy_settings(), &full);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("network_proxy_url = http://proxy:3128"));
        assert!(text.contains("signaling_proxy = \n"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sensitivity_and_window_sizes_round_trip_through_json() {
        let (mut config, path) = center("devices");
        load_repair(&mut config);
        assert_eq!(config.wheel_sensitivity_percent("laptop"), 100);
        assert!(config.set_input_sensitivity("laptop", 150, 200));
        assert_eq!(config.mouse_sensitivity_percent(), 150);
        assert_eq!(config.wheel_sensitivity_percent("laptop"), 200);
        assert_eq!(config.wheel_sensitivity_percent("desktop"), 100);
        assert!(!config.set_input_sensitivity("laptop", 5, 200));
        assert!(config.set_stream_window_size(
            "laptop",
            StreamWindowSize {
                width: 1280,
                height: 720
            }
        ));
        assert!(!config.set_stream_window_size(
            "laptop",
            StreamWindowSize {
                width: 100,
                height: 720
            }
        ));

        let reloaded = reload(&config, &path);
        assert_eq!(reloaded.mouse_sensitivity_percent(), 150);
        assert_eq!(reloaded.wheel_sensitivity_percent("laptop"), 200);
        assert_eq!(
            reloaded.stream_window_size("laptop"),
            Some(StreamWindowSize {
                width: 1280,
                height: 720
            })
        );
        assert_eq!(reloaded.stream_window_size("desktop"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn invalid_device_json_is_ignored() {
        let (mut config, path) = center("bad-json");
        std::fs::write(
            &path,
            "[Settings]\n\
             clipboard_disabled_devices = {\"a\":1}\n\
             device_wheel_sensitivity = {\"a\":7,\"b\":100,\"c\":\"100\",\"\":100}\n\
             device_stream_window_sizes = {\"a\":[1,2],\"b\":[1280,720,0]}\n",
        )
        .unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert!(config.is_device_clipboard_sync_enabled("a"));
        assert_eq!(config.wheel_sensitivity_percent("a"), 100);
        assert_eq!(config.wheel_sensitivity_percent("b"), 100);
        assert_eq!(config.stream_window_size("a"), None);
        assert_eq!(config.stream_window_size("b"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn clipboard_and_setting_setters_persist() {
        let (mut config, path) = center("setters");
        load_repair(&mut config);
        assert!(!config.set_device_clipboard_sync_enabled("", false));
        assert!(config.set_device_clipboard_sync_enabled("phone", false));
        assert!(!config.is_device_clipboard_sync_enabled("phone"));
        assert!(config.set_device_clipboard_sync_enabled("phone", true));
        assert!(config.is_device_clipboard_sync_enabled("phone"));

        assert!(config.set_language(Language::Japanese));
        assert!(config.set_slint_backend(SlintBackendPreference::Software));
        assert!(config.set_video_encode_format(VideoEncodeFormat::Av1));
        assert!(config.set_turn_mode(TurnMode::ForceUdp));
        assert!(config.is_force_relay());
        assert!(config.set_turn_mode(TurnMode::ForceTcp));
        assert!(config.set_force_relay(false));
        assert_eq!(config.turn_mode(), TurnMode::AutoUdpTcp);
        assert!(!config.set_last_presented_release(""));
        assert!(config.set_last_presented_release("0.2.0"));
        assert!(!config.set_file_transfer_save_path("a\nb"));
        assert!(config.set_file_transfer_save_path("/tmp/downloads"));
        assert!(config.set_autostart(true));
        assert!(config.set_daemon(true));
        assert!(config.set_privacy_screen(true));
        assert!(config.set_privacy_local_unlock(false));
        assert!(config.set_mute_local_audio(true));
        assert!(config.set_lock_on_disconnect(true));
        assert!(config.set_save_remote_previews(false));
        assert!(config.set_pause_video_when_minimized(false));
        assert!(config.set_use_remote_cursor(false));
        assert!(config.set_clipboard_sync_enabled(false));
        assert!(config.set_swap_macos_ctrl_cmd(true));
        assert!(config.set_portable_service_prompt_suppressed(true));

        let reloaded = reload(&config, &path);
        assert_eq!(reloaded.language(), Language::Japanese);
        assert_eq!(reloaded.slint_backend(), SlintBackendPreference::Software);
        assert_eq!(reloaded.video_encode_format(), VideoEncodeFormat::Av1);
        assert_eq!(reloaded.turn_mode(), TurnMode::Disabled);
        assert!(reloaded.is_autostart_enabled());
        assert!(reloaded.is_daemon_enabled());
        assert!(reloaded.is_privacy_screen_enabled());
        assert!(!reloaded.is_privacy_local_unlock_allowed());
        assert!(reloaded.is_lock_on_disconnect());
        assert!(!reloaded.is_save_remote_previews());
        assert!(!reloaded.is_pause_video_when_minimized());
        assert!(!reloaded.use_remote_cursor());
        assert!(!reloaded.is_clipboard_sync_enabled());
        assert!(reloaded.is_swap_macos_ctrl_cmd());
        assert!(reloaded.is_portable_service_prompt_suppressed());
        assert_eq!(reloaded.last_presented_release(), "0.2.0");
        assert_eq!(reloaded.file_transfer_save_path(), "/tmp/downloads");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn self_hosted_endpoint_is_only_saved_when_active() {
        let (mut config, path) = center("self-hosted");
        load_repair(&mut config);
        assert!(!config.set_self_hosted(true));
        assert!(config.set_server_port(9443));
        assert!(!config.set_server_port(0));
        // Server host parsing needs MiniRTC; set the field through a file instead.
        std::fs::write(
            &path,
            "[Settings]\nsignal_server_host = example.org\nsignal_server_port = 9443\n",
        )
        .unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert!(config.set_self_hosted(true));
        config.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("signal_server_host = example.org"));
        assert!(text.contains("signal_server_port = 9443"));
        let reloaded = reload(&config, &path);
        assert!(reloaded.is_self_hosted());
        assert_eq!(reloaded.signal_server_host(), "example.org");
        assert_eq!(reloaded.signal_server_port(), 9443);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unreadable_configuration_restricts_access() {
        let (mut config, path) = center("unreadable");
        // A directory cannot be read as a file, but it does exist.
        std::fs::create_dir(&path).unwrap();
        assert_eq!(config.load(LoadMode::ReadOnly), Err(LoadError::Unreadable));
        assert!(config.is_trusted_devices_only());
        assert!(config.is_ip_direct_only());
        assert!(!config.is_clipboard_sync_enabled());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_is_atomic_and_preserves_permissions() {
        let (mut config, path) = center("atomic");
        load_repair(&mut config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
            assert!(config.set_language(Language::English));
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640);
            let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
                .collect();
            assert!(leftovers.is_empty());
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn privacy_mode_reads_display_off_first() {
        let (mut config, path) = center("privacy");
        std::fs::write(
            &path,
            "[Settings]\nprivacy_black_screen = true\nprivacy_display_off = true\n",
        )
        .unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert_eq!(config.privacy_screen_mode(), PrivacyScreenMode::DisplayOff);
        std::fs::write(&path, "[Settings]\nprivacy_black_screen = true\n").unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert_eq!(config.privacy_screen_mode(), PrivacyScreenMode::Black);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn shared_host_config_round_trips_host_preferences() {
        let (mut host, host_path) = center("shared-export");
        std::fs::write(
            &host_path,
            "[Settings]\n\
             enable_self_hosted = true\n\
             signal_server_host = example.org\n\
             signal_server_port = 9443\n\
             turn_mode = 3\n\
             video_encode_format = 3\n\
             trusted_devices_only = true\n\
             lock_on_disconnect = true\n\
             desktop_realtime_rate_control = false\n\
             direct_start_bitrate_bps = 3000000\n\
             relay_start_bitrate_bps = 1000000\n\
             disable_receiver_padding_probing = false\n\
             language = 1\n\
             privacy_black_screen = true\n\
             save_remote_previews = true\n",
        )
        .unwrap();
        host.load(LoadMode::ReadOnly).unwrap();
        let exported = host.export_shared_host_config(Some(true), Some(false));

        let (mut target, target_path) = center("shared-apply");
        assert!(target.set_language(Language::English));
        assert!(target.set_privacy_screen(true));
        assert!(target.set_save_remote_previews(true));
        assert!(target.apply_shared_host_config(&exported, true, true));

        assert!(target.is_self_hosted());
        assert_eq!(target.signal_server_host(), "example.org");
        assert_eq!(target.signal_server_port(), 9443);
        assert_eq!(target.turn_mode(), TurnMode::Disabled);
        assert_eq!(target.video_encode_format(), VideoEncodeFormat::H264);
        assert!(target.is_trusted_devices_only());
        assert!(target.is_lock_on_disconnect());
        assert!(!target.is_desktop_realtime_rate_control_enabled());
        assert_eq!(target.direct_start_bitrate_bps(), 3_000_000);
        assert_eq!(target.relay_start_bitrate_bps(), 1_000_000);
        assert!(!target.disable_receiver_padding_probing);
        // The imported document carried the IP policy for a bootstrap.
        assert!(target.is_ip_direct_only());
        assert!(target.is_ip_direct_enabled());
        // Local-only choices are neither exported nor imported.
        assert_eq!(target.language(), Language::English);
        assert!(!target.is_privacy_screen_enabled());
        assert!(!target.is_save_remote_previews());
        let _ = std::fs::remove_dir_all(host_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(target_path.parent().unwrap());
    }

    #[test]
    fn shared_host_config_keeps_local_network_policy_unless_imported() {
        let (mut host, host_path) = center("shared-local");
        std::fs::write(
            &host_path,
            "[Settings]\nenable_ip_direct = true\nip_direct_only = false\n",
        )
        .unwrap();
        host.load(LoadMode::ReadOnly).unwrap();
        let exported = host.export_shared_host_config(None, None);
        assert!(exported.contains("shared_lan_policy = true"));

        let (mut target, target_path) = center("shared-local-target");
        assert!(target.set_network_access(false, true));
        assert!(target.apply_shared_host_config(&exported, false, false));
        assert!(target.is_ip_direct_only());
        assert!(!target.enable_ip_direct);

        // An applied LAN availability update imports the host's enable flag.
        assert!(target.apply_shared_host_config(&exported, false, true));
        assert!(target.is_ip_direct_only());
        assert!(target.enable_ip_direct);
        let _ = std::fs::remove_dir_all(host_path.parent().unwrap());
        let _ = std::fs::remove_dir_all(target_path.parent().unwrap());
    }

    #[test]
    fn shared_host_config_rejects_stale_or_invalid_documents() {
        let (mut config, path) = center("shared-reject");
        load_repair(&mut config);
        assert!(!config.apply_shared_host_config(
            "[Settings]\nsignal_server_port = 9443\n",
            false,
            false
        ));
        assert!(!config.apply_shared_host_config(
            "[Settings]\nshared_identity_config_version = 1\nturn_mode = 9\n",
            false,
            false
        ));
        assert!(!config.apply_shared_host_config(
            "[Settings]\nshared_identity_config_version = 1\nvideo_encode_format = 9\n",
            false,
            false
        ));
        assert!(!config.apply_shared_host_config(
            "[Settings]\nshared_identity_config_version = 1\n\
             network_proxy_mode = 2\nnetwork_proxy_url = not a proxy\n",
            false,
            false
        ));
        assert!(!config.apply_shared_host_config(
            "[Settings]\nshared_identity_config_version = 1\n\
             enable_self_hosted = true\nsignal_server_host = \n",
            false,
            false
        ));
        assert!(config.apply_shared_host_config(
            "[Settings]\nshared_identity_config_version = 1\n",
            false,
            false
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_failed_atomic_write_removes_its_temporary_and_rolls_back() {
        let root = directory("atomic-failure");
        // Renaming the temporary file over a directory fails after the write.
        let path = root.join("config.ini");
        std::fs::create_dir(&path).unwrap();
        let mut config = ConfigCenter::new(&path);
        assert!(!config.set_language(Language::English));
        assert_eq!(config.language(), Language::System);
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary file was not cleaned up");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_store_restores_the_previous_key_text() {
        let (mut config, path) = center("store-rollback");
        std::fs::write(&path, "[Settings]\nlanguage = 4\n").unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert_eq!(config.language(), Language::Japanese);
        // The parent is a regular file, so the atomic write cannot succeed.
        config.path = path.join("blocked").join("config.ini");
        assert!(!config.set_language(Language::English));
        assert_eq!(config.language(), Language::Japanese);
        assert_eq!(config.ini.get(SECTION, "language"), Some("4"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn malformed_json_values_fall_back_to_defaults() {
        let (mut config, path) = center("malformed-json");
        std::fs::write(
            &path,
            "[Settings]\n\
             clipboard_disabled_devices = not-json\n\
             device_wheel_sensitivity = {broken\n\
             device_stream_window_sizes = [1,2]\n",
        )
        .unwrap();
        config.load(LoadMode::ReadOnly).unwrap();
        assert!(config.is_device_clipboard_sync_enabled("phone"));
        assert_eq!(config.wheel_sensitivity_percent("phone"), 100);
        assert_eq!(config.stream_window_size("phone"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
