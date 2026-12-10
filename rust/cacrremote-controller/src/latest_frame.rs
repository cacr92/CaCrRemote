//! `libs/controller`: the replaceable latest decoded frame plus the shared
//! bounded JSON and metadata text guards.
//!
//! Callback memory is copied synchronously; only the newest pending picture is
//! kept, so a slow renderer never builds a backlog.
//!
//! shortcut: platform native descriptors are not accepted; frames arrive as
//! packed CPU NV12 (the desktop peer is created with `native_video_output`
//! off). The Windows native canvas lands with the platform unit.

use std::time::Instant;

use serde_json::Value;

/// One borrowed decoded frame as delivered by the transport.
pub struct FrameInput<'a> {
    pub width: u32,
    pub height: u32,
    /// Borrowed packed NV12; empty when only a native descriptor exists.
    pub data: &'a [u8],
    /// The transport supplied a descriptor instead of packed pixels.
    pub has_native_frame: bool,
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    pub frame_id: u64,
    pub queued: Instant,
    pub nv12: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub received: u64,
    pub replaced: u64,
    pub invalid: u64,
    pub pending: bool,
}

#[derive(Default)]
pub struct LatestFrame {
    pending: Option<DecodedFrame>,
    spare: Vec<u8>,
    generation: u64,
    received: u64,
    dropped: u64,
    invalid: u64,
}

impl LatestFrame {
    pub fn new() -> Self {
        Self::default()
    }

    /// Copies the frame and replaces any unconsumed picture.
    pub fn submit(&mut self, frame: &FrameInput<'_>, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        let (width, height) = (u64::from(frame.width), u64::from(frame.height));
        if width == 0
            || height == 0
            || width & 1 != 0
            || height & 1 != 0
            || width > 8192
            || height > 8192
            || width * height > 16_777_216
        {
            self.invalid += 1;
            return false;
        }
        let size = (width * height * 3 / 2) as usize;
        if frame.data.len() < size {
            self.invalid += 1;
            return false;
        }
        self.spare.clear();
        self.spare.extend_from_slice(&frame.data[..size]);
        self.received += 1;
        let decoded = DecodedFrame {
            width: frame.width,
            height: frame.height,
            generation,
            frame_id: self.received,
            queued: Instant::now(),
            nv12: std::mem::take(&mut self.spare),
        };
        if let Some(previous) = self.pending.replace(decoded) {
            self.spare = previous.nv12;
            self.dropped += 1;
        }
        true
    }

    /// Transfers ownership of the newest frame. The caller's old buffer is
    /// recycled only when it is larger than the spare.
    pub fn take(&mut self, recycle: Option<&mut Vec<u8>>) -> Option<DecodedFrame> {
        let frame = self.pending.take()?;
        if let Some(recycle) = recycle {
            if recycle.capacity() > self.spare.capacity() {
                std::mem::swap(recycle, &mut self.spare);
            }
        }
        Some(frame)
    }

    pub fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.pending = None;
        self.spare.clear();
    }

    pub fn stats(&self) -> FrameStats {
        FrameStats {
            received: self.received,
            replaced: self.dropped,
            invalid: self.invalid,
            pending: self.pending.is_some(),
        }
    }

    /// The desktop reports these counters as JSON.
    pub fn stats_json(&self) -> Value {
        let stats = self.stats();
        serde_json::json!({
            "received": stats.received,
            "replaced": stats.replaced,
            "invalid": stats.invalid,
            "pending": u8::from(stats.pending),
        })
    }
}

/// Parses untrusted JSON with a 64 KiB and 32-level bound; an empty value means
/// the input was refused.
pub fn parse_bounded_json(text: &str) -> Value {
    if text.len() > 65_536 {
        return Value::Null;
    }
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if byte == b'{' || byte == b'[' {
            depth += 1;
            if depth > 32 {
                return Value::Null;
            }
        } else if byte == b'}' || byte == b']' {
            depth -= 1;
            if depth < 0 {
                return Value::Null;
            }
        }
    }
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// ASCII-only metadata avoids escape injection, C1 controls and bidi spoofing.
pub fn safe_text(text: &str, limit: usize) -> String {
    text.bytes()
        .take(limit)
        .map(|byte| {
            if (32..127).contains(&byte) {
                char::from(byte)
            } else {
                '?'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame<'a>(width: u32, height: u32, data: &'a [u8]) -> FrameInput<'a> {
        FrameInput {
            width,
            height,
            data,
            has_native_frame: false,
        }
    }

    #[test]
    fn the_newest_frame_replaces_the_pending_one() {
        let mut latest = LatestFrame::new();
        assert!(latest.submit(&frame(2, 2, &[1u8; 6]), 0));
        assert!(latest.submit(&frame(2, 2, &[2u8; 6]), 0));
        assert_eq!(
            latest.stats(),
            FrameStats {
                received: 2,
                replaced: 1,
                invalid: 0,
                pending: true,
            }
        );
        let taken = latest.take(None).expect("pending frame");
        assert_eq!(taken.nv12, [2u8; 6]);
        assert_eq!((taken.width, taken.height), (2, 2));
        assert_eq!(taken.frame_id, 2);
        assert!(!latest.stats().pending);
        assert!(latest.take(None).is_none());
    }

    #[test]
    fn malformed_or_stale_frames_are_rejected() {
        let mut latest = LatestFrame::new();
        assert!(!latest.submit(&frame(2, 2, &[0u8; 6]), 1));
        assert_eq!(latest.stats().received, 0);

        for (width, height) in [(0, 2), (2, 0), (3, 2), (2, 3), (8194, 2)] {
            assert!(!latest.submit(&frame(width, height, &[0u8; 6]), 0));
        }
        // A native-only frame carries no pixels.
        assert!(!latest.submit(
            &FrameInput {
                width: 2,
                height: 2,
                data: &[],
                has_native_frame: true,
            },
            0
        ));
        // Too short for the packed size.
        assert!(!latest.submit(&frame(4, 4, &[0u8; 23]), 0));
        assert_eq!(latest.stats().invalid, 7);
    }

    #[test]
    fn reset_drops_the_pending_frame_and_arms_a_new_generation() {
        let mut latest = LatestFrame::new();
        assert!(latest.submit(&frame(2, 2, &[1u8; 6]), 0));
        latest.reset(7);
        assert!(latest.take(None).is_none());
        assert!(!latest.submit(&frame(2, 2, &[1u8; 6]), 0));
        assert!(latest.submit(&frame(2, 2, &[1u8; 6]), 7));
        // Counters survive a reset, matching the desktop.
        assert_eq!(latest.stats().received, 2);
    }

    #[test]
    fn a_larger_recycled_buffer_is_kept() {
        let mut latest = LatestFrame::new();
        assert!(latest.submit(&frame(2, 2, &[1u8; 6]), 0));
        let mut recycle = Vec::with_capacity(1024);
        let frame = latest.take(Some(&mut recycle)).expect("frame");
        assert_eq!(frame.nv12, [1u8; 6]);
        assert!(recycle.capacity() < 6);
        assert!(latest.spare.capacity() >= 1024);
    }

    #[test]
    fn unbounded_json_is_refused() {
        assert_eq!(parse_bounded_json(r#"{"a":1}"#)["a"], 1);
        assert_eq!(
            parse_bounded_json(&("[".repeat(33) + &"]".repeat(33))),
            Value::Null
        );
        assert!(parse_bounded_json("[[]]").is_array());
        assert_eq!(parse_bounded_json("}"), Value::Null);
        assert_eq!(parse_bounded_json("not json"), Value::Null);
        assert_eq!(parse_bounded_json(&" ".repeat(65_537)), Value::Null);
    }

    #[test]
    fn metadata_text_is_ascii_and_bounded() {
        assert_eq!(safe_text("远程", 8), "??????");
        assert_eq!(safe_text("abc\ndef", 5), "abc?d");
        assert_eq!(safe_text("abc", 10), "abc");
    }
}
