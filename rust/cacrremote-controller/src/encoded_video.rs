//! `EncodedVideo` tap: queue Annex B access units for the decoder consumer and
//! ask for a keyframe at most once per second.
//!
//! Parameter sets are cached with their start codes, so a cached SPS/PPS can be
//! prepended to an IDR without re-encoding. Any parameter-set change resets the
//! queue and waits for the next keyframe.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cacrremote_wire::display_stream_id::make_display_stream_id;

/// NAL spans include their Annex B start code.
const MAX_ACCESS_UNIT: usize = 4 * 1024 * 1024;
const MAX_FRAMES: usize = 60;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_PARAMETER_SET: usize = 65_536;
const KEY_REQUEST_INTERVAL: Duration = Duration::from_secs(1);

pub struct EncodedVideoFrame {
    pub data: Vec<u8>,
    pub generation: u64,
    pub sequence: u64,
    pub timestamp_us: u64,
    pub key: bool,
}

pub struct EncodedVideoTap {
    stopping: bool,
    output: bool,
    frames: VecDeque<EncodedVideoFrame>,
    bytes: usize,
    sps: Vec<u8>,
    pps: Vec<u8>,
    wait_key: bool,
    request_key: bool,
    generation: u64,
    sequence: u64,
    key_requested: Option<Instant>,
    origin: Instant,
}

impl Default for EncodedVideoTap {
    fn default() -> Self {
        Self::new()
    }
}

impl EncodedVideoTap {
    pub fn new() -> Self {
        Self {
            stopping: false,
            output: false,
            frames: VecDeque::new(),
            bytes: 0,
            sps: Vec::new(),
            pps: Vec::new(),
            wait_key: true,
            request_key: false,
            generation: 0,
            sequence: 0,
            key_requested: None,
            origin: Instant::now(),
        }
    }

    /// Enabling or forcing a keyframe drops queued data and waits for an IDR.
    pub fn set_output(&mut self, enabled: bool, request_keyframe: bool) {
        if self.output != enabled || request_keyframe {
            self.clear();
            self.wait_key = true;
            self.request_key = enabled;
        }
        self.output = enabled;
    }

    pub fn set_stopping(&mut self, stopping: bool) {
        self.stopping = stopping;
    }

    /// Drops queued frames and parameter sets; waits for the next keyframe.
    pub fn reset(&mut self) {
        self.clear();
        self.sps.clear();
        self.pps.clear();
        self.key_requested = None;
        self.sequence = 0;
        self.generation = 0;
    }

    /// Returns true when the caller should ask the remote for a keyframe.
    pub fn on_access_unit(
        &mut self,
        data: &[u8],
        stream: &str,
        display: i32,
        generation: u64,
        now: Instant,
    ) -> bool {
        if self.stopping
            || !self.output
            || data.is_empty()
            || data.len() > MAX_ACCESS_UNIT
            || stream.len() >= 64
            || stream != make_display_stream_id(display.max(0) as usize)
        {
            return false;
        }
        if self.generation != generation {
            self.generation = generation;
            self.frames.clear();
            self.bytes = 0;
            self.sps.clear();
            self.pps.clear();
            self.wait_key = true;
            self.request_key = true;
        }

        let mut key = false;
        let mut at = 0;
        while at + 3 < data.len() {
            let Some(prefix) = start_code(data, at) else {
                at += 1;
                continue;
            };
            let body = at + prefix;
            if body >= data.len() {
                break;
            }
            let mut end = body + 1;
            while end < data.len() && start_code(data, end).is_none() {
                end += 1;
            }
            let nal_type = data[body] & 31;
            key |= nal_type == 5;
            if (nal_type == 7 || nal_type == 8) && end - at <= MAX_PARAMETER_SET {
                let parameter = if nal_type == 7 {
                    &mut self.sps
                } else {
                    &mut self.pps
                };
                let next = &data[at..end];
                if parameter.as_slice() != next {
                    parameter.clear();
                    parameter.extend_from_slice(next);
                    self.clear();
                }
            }
            at = end;
        }

        self.sequence += 1;
        let output_size = data.len()
            + if key {
                self.sps.len() + self.pps.len()
            } else {
                0
            };
        if self.frames.len() >= MAX_FRAMES || self.bytes + output_size > MAX_BYTES {
            self.clear();
        }
        if key && !self.sps.is_empty() && !self.pps.is_empty() {
            self.wait_key = false;
            self.request_key = false;
        }
        if !self.wait_key {
            let mut frame = EncodedVideoFrame {
                data: Vec::with_capacity(output_size),
                generation,
                sequence: self.sequence,
                timestamp_us: now.duration_since(self.origin).as_micros() as u64,
                key,
            };
            if key {
                frame.data.extend_from_slice(&self.sps);
                frame.data.extend_from_slice(&self.pps);
            }
            frame.data.extend_from_slice(data);
            if frame.data.len() <= MAX_ACCESS_UNIT {
                self.bytes += frame.data.len();
                self.frames.push_back(frame);
            } else {
                self.wait_key = true;
                self.request_key = true;
            }
        }
        if self.request_key
            && self.key_requested.map_or(true, |last| {
                now.duration_since(last) >= KEY_REQUEST_INTERVAL
            })
        {
            self.key_requested = Some(now);
            return true;
        }
        false
    }

    pub fn take(&mut self) -> Option<EncodedVideoFrame> {
        let frame = self.frames.pop_front()?;
        self.bytes -= frame.data.len();
        Some(frame)
    }

    pub fn queued_frames(&self) -> usize {
        self.frames.len()
    }

    pub fn output_enabled(&self) -> bool {
        self.output
    }

    pub fn waiting_keyframe(&self) -> bool {
        self.wait_key
    }

    pub fn has_parameter_sets(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    pub fn received(&self) -> u64 {
        self.sequence
    }

    pub fn queued_bytes(&self) -> usize {
        self.bytes
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
        self.wait_key = true;
        self.request_key = true;
    }
}

fn start_code(data: &[u8], at: usize) -> Option<usize> {
    if at + 3 <= data.len() && data[at] == 0 && data[at + 1] == 0 {
        if data[at + 2] == 1 {
            return Some(3);
        }
        if at + 4 <= data.len() && data[at + 2] == 0 && data[at + 3] == 1 {
            return Some(4);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = "Display1";
    const SPS: [u8; 5] = [0, 0, 1, 0x67, 0x4d];
    const PPS: [u8; 4] = [0, 0, 1, 0x68];
    const IDR: [u8; 5] = [0, 0, 0, 1, 0x65];
    const SLICE: [u8; 5] = [0, 0, 1, 0x41, 0x00];

    fn tap() -> EncodedVideoTap {
        let mut tap = EncodedVideoTap::new();
        tap.set_output(true, true);
        tap
    }

    #[test]
    fn parameter_sets_are_prepended_to_a_keyframe() {
        let mut tap = tap();
        let now = Instant::now();
        tap.on_access_unit(&SPS, STREAM, 0, 0, now);
        tap.on_access_unit(&PPS, STREAM, 0, 0, now);
        assert_eq!(tap.queued_frames(), 0);
        tap.on_access_unit(&IDR, STREAM, 0, 0, now);
        let frame = tap.take().expect("keyframe");
        assert!(frame.key);
        assert_eq!(frame.data, [&SPS[..], &PPS[..], &IDR[..]].concat());
        assert_eq!(frame.sequence, 3);
        assert!(tap.take().is_none());

        // Non-key slices are queued once parameter sets are known.
        tap.on_access_unit(&SLICE, STREAM, 0, 0, now);
        let delta = tap.take().expect("slice");
        assert!(!delta.key);
        assert_eq!(delta.data, SLICE);
    }

    #[test]
    fn a_parameter_set_change_resets_the_queue() {
        let mut tap = tap();
        let now = Instant::now();
        tap.on_access_unit(&SPS, STREAM, 0, 0, now);
        tap.on_access_unit(&PPS, STREAM, 0, 0, now);
        tap.on_access_unit(&IDR, STREAM, 0, 0, now);
        assert_eq!(tap.queued_frames(), 1);
        let changed = [0, 0, 1, 0x67, 0x64];
        tap.on_access_unit(&changed, STREAM, 0, 0, now);
        assert_eq!(tap.queued_frames(), 0);
        // A new IDR is required before frames flow again.
        tap.on_access_unit(&SLICE, STREAM, 0, 0, now);
        assert_eq!(tap.queued_frames(), 0);
        tap.on_access_unit(&IDR, STREAM, 0, 0, now);
        assert_eq!(tap.queued_frames(), 1);
    }

    #[test]
    fn keyframe_requests_are_rate_limited() {
        let now = Instant::now();
        let mut tap = tap();
        // No parameter sets yet, so every frame wants a keyframe.
        assert!(tap.on_access_unit(&IDR, STREAM, 0, 0, now));
        assert!(!tap.on_access_unit(&IDR, STREAM, 0, 0, now + Duration::from_millis(900)));
        assert!(tap.on_access_unit(&IDR, STREAM, 0, 0, now + Duration::from_secs(2)));
    }

    #[test]
    fn foreign_streams_and_oversized_units_are_ignored() {
        let now = Instant::now();
        let mut tap = tap();
        assert!(!tap.on_access_unit(&SPS, "Display2", 0, 0, now));
        assert!(!tap.on_access_unit(&SPS, &"x".repeat(64), 0, 0, now));
        let oversized = vec![0u8; MAX_ACCESS_UNIT + 1];
        assert!(!tap.on_access_unit(&oversized, STREAM, 0, 0, now));
        assert_eq!(tap.queued_frames(), 0);
    }

    #[test]
    fn a_generation_change_drops_parameter_sets() {
        let now = Instant::now();
        let mut tap = tap();
        tap.on_access_unit(&SPS, STREAM, 0, 0, now);
        tap.on_access_unit(&PPS, STREAM, 0, 0, now);
        tap.on_access_unit(&IDR, STREAM, 0, 0, now);
        tap.on_access_unit(&SLICE, STREAM, 0, 1, now);
        assert_eq!(tap.queued_frames(), 0);
        tap.on_access_unit(&IDR, STREAM, 0, 1, now);
        // Parameter sets were dropped with the generation, so the IDR waits.
        assert_eq!(tap.queued_frames(), 0);
    }

    #[test]
    fn stopping_and_disabled_output_drop_frames() {
        let now = Instant::now();
        let mut tap = EncodedVideoTap::new();
        assert!(!tap.on_access_unit(&SPS, STREAM, 0, 0, now));
        tap.set_stopping(true);
        tap.set_output(true, false);
        assert!(!tap.on_access_unit(&SPS, STREAM, 0, 0, now));
    }

    #[test]
    fn the_queue_is_bounded() {
        let now = Instant::now();
        let mut tap = tap();
        tap.on_access_unit(&SPS, STREAM, 0, 0, now);
        tap.on_access_unit(&PPS, STREAM, 0, 0, now);
        for _ in 0..MAX_FRAMES + 1 {
            tap.on_access_unit(&IDR, STREAM, 0, 0, now);
        }
        assert_eq!(tap.queued_frames(), 1);
    }
}
