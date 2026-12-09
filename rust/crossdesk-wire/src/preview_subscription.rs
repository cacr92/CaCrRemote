//! Preview subscription, from `preview_subscription.h`.
//!
//! Versioned independently from the interactive video settings.

use serde_json::{json, Map, Value};

use crate::constants::is_video_frame_rate;

/// A preview subscription requested by a controller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewSubscription {
    pub request_id: u32,
    /// 0 pauses; 1/8 legacy previews; 15 negotiated preview; 60 interactive.
    pub fps: i32,
    pub quality: i32,
    pub frame_rate: i32,
    pub preference: i32,
    pub audio: bool,
    /// v2 bounds are physical pixels. 0/0 restores the legacy source limit.
    pub width: i32,
    pub height: i32,
    pub version: i32,
    /// Optional negotiated extension: total video budget for this peer, in bps.
    pub max_bitrate_bps: Option<i32>,
}

impl PreviewSubscription {
    /// True when `(width, height)` is `(0, 0)` or a valid bounded resolution.
    pub fn valid_resolution(width: i32, height: i32) -> bool {
        (width == 0 && height == 0)
            || (width >= 2 && height >= 2 && width <= 16384 && height <= 16384)
    }

    /// Builds an interactive subscription.
    pub fn interactive(quality: i32, frame_rate: i32, preference: i32, audio: bool) -> Self {
        Self {
            request_id: 0,
            fps: 60,
            quality,
            frame_rate,
            preference,
            audio,
            ..Self::default()
        }
    }

    /// True when this request id is newer than `other` (wrapping comparison).
    pub fn is_newer_than(&self, other: &Self) -> bool {
        self.request_id.wrapping_sub(other.request_id) as i32 > 0
    }

    /// True when every presentational setting matches `other`.
    pub fn same_settings(&self, other: &Self) -> bool {
        self.fps == other.fps
            && self.quality == other.quality
            && self.frame_rate == other.frame_rate
            && self.encoder_preference() == other.encoder_preference()
            && self.audio == other.audio
            && self.width == other.width
            && self.height == other.height
            && self.version == other.version
            && self.max_bitrate_bps == other.max_bitrate_bps
    }

    /// Sparse preview input preserves spatial detail instead of applying the
    /// interactive frame-rate/keyframe latency budget to it.
    pub fn encoder_preference(&self) -> i32 {
        if self.fps == 1 || self.fps == 8 || self.fps == 15 {
            1
        } else {
            self.preference
        }
    }

    /// Serializes the subscription.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("type".into(), json!("deskhub_preview"));
        object.insert("version".into(), json!(self.version));
        object.insert("request_id".into(), json!(self.request_id));
        object.insert("fps".into(), json!(self.fps));
        object.insert("quality".into(), json!(self.quality));
        object.insert("frame_rate".into(), json!(self.frame_rate));
        object.insert("preference".into(), json!(self.encoder_preference()));
        object.insert("audio".into(), json!(self.audio));
        if self.version == 2 {
            object.insert("width".into(), json!(self.width));
            object.insert("height".into(), json!(self.height));
        }
        if let Some(bitrate) = self.max_bitrate_bps {
            object.insert("max_bitrate_bps".into(), json!(bitrate));
        }
        Value::Object(object)
    }

    /// Parses a subscription; `None` on any invalid field.
    pub fn parse(json: &Value) -> Option<Self> {
        let version = json.get("version")?;
        if json.get("type")?.as_str()? != "deskhub_preview" {
            return None;
        }
        let version = version.as_i64()?;
        if version != 1 && version != 2 {
            return None;
        }
        for key in ["request_id", "fps", "quality", "frame_rate", "preference"] {
            json.get(key)?.as_i64()?;
        }
        let id = json.get("request_id")?.as_i64()?;
        if id <= 0 || id > u32::MAX as i64 {
            return None;
        }
        let max_rate = i64::from(
            *crate::constants::VIDEO_FRAME_RATES
                .last()
                .expect("non-empty"),
        );
        for key in ["fps", "quality", "frame_rate", "preference"] {
            let value = json.get(key)?.as_i64()?;
            if value < 0 || value > max_rate {
                return None;
            }
        }
        let mut result = Self {
            request_id: id as u32,
            fps: json.get("fps")?.as_i64()? as i32,
            quality: json.get("quality")?.as_i64()? as i32,
            frame_rate: json.get("frame_rate")?.as_i64()? as i32,
            preference: json.get("preference")?.as_i64()? as i32,
            version: version as i32,
            ..Self::default()
        };
        if !matches!(result.fps, 0 | 1 | 8 | 15 | 60)
            || !(0..=2).contains(&result.quality)
            || !is_video_frame_rate(i64::from(result.frame_rate))
            || !(0..=2).contains(&result.preference)
        {
            return None;
        }
        if let Some(audio) = json.get("audio") {
            result.audio = audio.as_bool()?;
        }
        if result.version == 2 {
            for key in ["width", "height"] {
                let value = json.get(key)?.as_i64()?;
                if !(0..=16384).contains(&value) {
                    return None;
                }
            }
            result.width = json.get("width")?.as_i64()? as i32;
            result.height = json.get("height")?.as_i64()? as i32;
            if !Self::valid_resolution(result.width, result.height) {
                return None;
            }
        }
        if let Some(bitrate) = json.get("max_bitrate_bps") {
            let bitrate = bitrate.as_i64()?;
            if !(0..=100_000_000).contains(&bitrate) {
                return None;
            }
            result.max_bitrate_bps = Some(bitrate as i32);
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_defaults() {
        let sub = PreviewSubscription::interactive(1, 60, 2, true);
        assert_eq!(sub.fps, 60);
        assert_eq!(sub.encoder_preference(), 2);
        assert!(sub.audio);
    }

    #[test]
    fn sparse_preview_prefers_quality() {
        for fps in [1, 8, 15] {
            let sub = PreviewSubscription {
                fps,
                preference: 0,
                ..PreviewSubscription::default()
            };
            assert_eq!(sub.encoder_preference(), 1);
        }
        let interactive = PreviewSubscription {
            fps: 60,
            preference: 0,
            ..PreviewSubscription::default()
        };
        assert_eq!(interactive.encoder_preference(), 0);
    }

    #[test]
    fn round_trip_v2() {
        let sub = PreviewSubscription {
            request_id: 7,
            fps: 15,
            quality: 2,
            frame_rate: 30,
            preference: 2,
            audio: true,
            width: 1920,
            height: 1080,
            version: 2,
            max_bitrate_bps: Some(5_000_000),
        };
        // fps 15 makes EncoderPreference() == 1, which is what the wire carries.
        let parsed = PreviewSubscription::parse(&sub.to_json()).expect("parses");
        assert_eq!(
            parsed,
            PreviewSubscription {
                preference: 1,
                ..sub.clone()
            }
        );
    }

    #[test]
    fn parse_rejects_invalid() {
        assert!(PreviewSubscription::parse(&json!({})).is_none());
        assert!(PreviewSubscription::parse(&json!({"type":"other","version":1,"request_id":1,"fps":0,"quality":0,"frame_rate":30,"preference":0})).is_none());
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":3,"request_id":1,"fps":0,"quality":0,"frame_rate":30,"preference":0})).is_none());
        // request_id 0 invalid
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":1,"request_id":0,"fps":0,"quality":0,"frame_rate":30,"preference":0})).is_none());
        // fps not allowed
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":1,"request_id":1,"fps":30,"quality":0,"frame_rate":30,"preference":0})).is_none());
        // frame_rate not allowed
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":1,"request_id":1,"fps":0,"quality":0,"frame_rate":45,"preference":0})).is_none());
        // v2 width/height required
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":2,"request_id":1,"fps":0,"quality":0,"frame_rate":30,"preference":0})).is_none());
        // v2 partial resolution invalid
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":2,"request_id":1,"fps":0,"quality":0,"frame_rate":30,"preference":0,"width":1920,"height":0})).is_none());
        // v2 0/0 valid
        assert!(PreviewSubscription::parse(&json!({"type":"deskhub_preview","version":2,"request_id":1,"fps":0,"quality":0,"frame_rate":30,"preference":0,"width":0,"height":0})).is_some());
    }

    #[test]
    fn newer_and_same_settings() {
        let a = PreviewSubscription {
            request_id: 5,
            ..PreviewSubscription::default()
        };
        let b = PreviewSubscription {
            request_id: 3,
            ..PreviewSubscription::default()
        };
        assert!(a.is_newer_than(&b));
        assert!(!b.is_newer_than(&a));
        // Wrapping: 0 is newer than u32::MAX.
        let wrap = PreviewSubscription {
            request_id: 0,
            ..PreviewSubscription::default()
        };
        let max = PreviewSubscription {
            request_id: u32::MAX,
            ..PreviewSubscription::default()
        };
        assert!(wrap.is_newer_than(&max));
        let c = PreviewSubscription {
            fps: 60,
            ..a.clone()
        };
        assert!(!a.same_settings(&c));
    }
}
