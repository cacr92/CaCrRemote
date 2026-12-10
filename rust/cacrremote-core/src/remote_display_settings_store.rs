//! `gui/features/settings/remote_display_settings_store.*`: per-device
//! resolution preferences and live video settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cacrremote_wire::constants::VIDEO_FRAME_RATES;
use cacrremote_wire::display_resolution::{
    valid_display_resolution_preference, DisplayResolutionPreference, MAX_RESOLUTION_DISPLAYS,
};
use cacrremote_wire::remote_action::{valid_video_settings, VideoSettings};
use cacrremote_wire::resolution_prefs::{
    display_resolution_preferences_json, read_display_resolution_preferences,
};
use serde_json::{json, Value};

use crate::private_file;

const MAX_STORE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct RemoteDisplaySettingsStore {
    path: PathBuf,
    resolutions: BTreeMap<String, Vec<DisplayResolutionPreference>>,
    video: BTreeMap<String, VideoSettings>,
}

impl RemoteDisplaySettingsStore {
    /// Reads an existing store; returns false for an unreadable or invalid one.
    pub fn load(&mut self, path: &Path) -> bool {
        self.path = path.to_path_buf();
        self.resolutions.clear();
        self.video.clear();
        let Ok(metadata) = std::fs::metadata(path) else {
            return !path.exists();
        };
        if !metadata.is_file() || metadata.len() > MAX_STORE_BYTES as u64 {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(json) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        if json.get("version").and_then(Value::as_u64) != Some(1) {
            return false;
        }
        let Some(devices) = json.get("devices").and_then(Value::as_object) else {
            return false;
        };
        for (device, values) in devices {
            if device.is_empty() {
                continue;
            }
            if let Some(preferences) = read_display_resolution_preferences(values) {
                self.resolutions.insert(device.clone(), preferences);
            }
        }
        if let Some(video) = json.get("video_settings").and_then(Value::as_object) {
            for (device, value) in video {
                if device.is_empty() {
                    continue;
                }
                if let Some(settings) = read_video_settings(value) {
                    self.video.insert(device.clone(), settings);
                }
            }
        }
        true
    }

    pub fn resolutions(&self, device: &str) -> Vec<DisplayResolutionPreference> {
        self.resolutions.get(device).cloned().unwrap_or_default()
    }

    /// Replaces the display's preference, evicting the oldest entry at the cap.
    pub fn remember_resolution(
        &mut self,
        device: &str,
        preference: &DisplayResolutionPreference,
    ) -> bool {
        if device.is_empty() || !valid_display_resolution_preference(preference) {
            return false;
        }
        let mut updated = self.resolutions.clone();
        let preferences = updated.entry(device.to_string()).or_default();
        match preferences
            .iter_mut()
            .find(|saved| saved.display_key == preference.display_key)
        {
            Some(saved) => {
                if saved.resolution == preference.resolution
                    && saved.pixel_size == preference.pixel_size
                {
                    return true;
                }
                *saved = preference.clone();
            }
            None => {
                if preferences.len() >= MAX_RESOLUTION_DISPLAYS {
                    preferences.remove(0);
                }
                preferences.push(preference.clone());
            }
        }
        if !self.save(Some(&updated), None) {
            return false;
        }
        self.resolutions = updated;
        true
    }

    pub fn video_settings(&self, device: &str) -> Option<VideoSettings> {
        self.video.get(device).copied()
    }

    pub fn remember_video_settings(&mut self, device: &str, settings: &VideoSettings) -> bool {
        if device.is_empty() || !valid_video_settings(settings) {
            return false;
        }
        if self.video.get(device).is_some_and(|saved| {
            saved.quality == settings.quality
                && saved.frame_rate == settings.frame_rate
                && saved.preference == settings.preference
        }) {
            return true;
        }
        let mut updated = self.video.clone();
        updated.insert(
            device.to_string(),
            VideoSettings {
                request_id: 0,
                accepted: false,
                ..*settings
            },
        );
        if !self.save(None, Some(&updated)) {
            return false;
        }
        self.video = updated;
        true
    }

    fn save(
        &self,
        resolutions: Option<&BTreeMap<String, Vec<DisplayResolutionPreference>>>,
        video: Option<&BTreeMap<String, VideoSettings>>,
    ) -> bool {
        if self.path.as_os_str().is_empty() {
            return false;
        }
        let resolutions = resolutions.unwrap_or(&self.resolutions);
        let video = video.unwrap_or(&self.video);
        let mut devices = serde_json::Map::new();
        for (device, preferences) in resolutions {
            devices.insert(
                device.clone(),
                display_resolution_preferences_json(preferences),
            );
        }
        let mut video_settings = serde_json::Map::new();
        for (device, settings) in video {
            video_settings.insert(
                device.clone(),
                json!([settings.quality, settings.frame_rate, settings.preference]),
            );
        }
        let text = serde_json::to_string_pretty(&json!({
            "version": 1,
            "devices": Value::Object(devices),
            "video_settings": Value::Object(video_settings),
        }))
        .ok()
        .unwrap_or_default();
        if text.len() > MAX_STORE_BYTES {
            return false;
        }
        if let Some(parent) = self.path.parent() {
            if private_file::ensure_directory(parent, false).is_err() {
                return false;
            }
        }
        private_file::write(&self.path, &text).is_ok()
    }
}

fn read_video_settings(value: &Value) -> Option<VideoSettings> {
    let values = value.as_array()?;
    if values.len() != 3 {
        return None;
    }
    let last_rate = *VIDEO_FRAME_RATES.last()? as i64;
    let mut parts = [0i32; 3];
    for (index, value) in values.iter().enumerate() {
        let number = value.as_i64()?;
        if !(0..=last_rate).contains(&number) {
            return None;
        }
        parts[index] = number as i32;
    }
    let settings = VideoSettings {
        quality: parts[0],
        frame_rate: parts[1],
        preference: parts[2],
        ..VideoSettings::default()
    };
    valid_video_settings(&settings).then_some(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::display_resolution::DisplayResolution;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-display-settings-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn resolution_preferences_round_trip() {
        let root = temp_dir("round-trip");
        let path = root.join("remote_display_resolutions.json");
        let mut store = RemoteDisplaySettingsStore::default();
        assert!(store.load(&path));
        let preference = DisplayResolutionPreference {
            display_key: "screen-a".into(),
            resolution: DisplayResolution {
                width: 2560,
                height: 1440,
            },
            pixel_size: Some(DisplayResolution {
                width: 5120,
                height: 2880,
            }),
        };
        assert!(store.remember_resolution("device@1", &preference));
        let mut reloaded = RemoteDisplaySettingsStore::default();
        assert!(reloaded.load(&path));
        assert_eq!(reloaded.resolutions("device@1"), vec![preference]);
        assert!(reloaded.resolutions("other").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn video_settings_round_trip_and_validation() {
        let root = temp_dir("video");
        let path = root.join("store.json");
        let mut store = RemoteDisplaySettingsStore::default();
        assert!(store.load(&path));
        assert!(store.remember_video_settings(
            "device",
            &VideoSettings {
                quality: 2,
                frame_rate: 60,
                preference: 1,
                ..VideoSettings::default()
            }
        ));
        assert!(!store.remember_video_settings(
            "device",
            &VideoSettings {
                quality: 3,
                ..VideoSettings::default()
            }
        ));
        let mut reloaded = RemoteDisplaySettingsStore::default();
        assert!(reloaded.load(&path));
        let saved = reloaded.video_settings("device").unwrap();
        assert_eq!(saved.quality, 2);
        assert_eq!(saved.frame_rate, 60);
        assert_eq!(saved.preference, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_or_oversized_files_are_rejected() {
        let root = temp_dir("invalid");
        let path = root.join("store.json");
        std::fs::write(&path, "{\"version\":2,\"devices\":{}}").unwrap();
        let mut store = RemoteDisplaySettingsStore::default();
        assert!(!store.load(&path));
        assert!(store.resolutions("device").is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(!store.load(&path));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolution_list_evicts_the_oldest_display() {
        let root = temp_dir("evict");
        let path = root.join("store.json");
        let mut store = RemoteDisplaySettingsStore::default();
        assert!(store.load(&path));
        for index in 0..=MAX_RESOLUTION_DISPLAYS {
            assert!(store.remember_resolution(
                "device",
                &DisplayResolutionPreference {
                    display_key: format!("screen-{index}"),
                    resolution: DisplayResolution {
                        width: 1920,
                        height: 1080,
                    },
                    pixel_size: None,
                }
            ));
        }
        let saved = store.resolutions("device");
        assert_eq!(saved.len(), MAX_RESOLUTION_DISPLAYS);
        assert_eq!(saved[0].display_key, "screen-1");
        let _ = std::fs::remove_dir_all(root);
    }
}
