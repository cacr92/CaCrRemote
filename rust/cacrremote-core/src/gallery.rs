//! DeskHub gallery helpers, from
//! `apps/desktop/src/gui/features/gallery/{preview_resolution,preview_bandwidth,gallery_stream_settings,gallery_fullscreen_transition,gallery_storage}.*`.
//!
//! These are the platform-free parts of the device wall: preview viewport
//! sizing, the per-device bandwidth budget, the persisted stream presets and
//! the fullscreen settle state machine.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use cacrremote_wire::preview_subscription::PreviewSubscription;

use crate::lan_identity::{format_endpoint, parse_endpoint};
use crate::recent_connection_ids::lan_record_id;

/// A preview viewport in physical pixels; `0,0` means "automatic".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewResolution {
    pub width: i32,
    pub height: i32,
}

impl PreviewResolution {
    /// Rounds a logical viewport up to physical pixels, bounded like the wire
    /// subscription allows.
    pub fn viewport(width: f32, height: f32, scale: f32) -> Self {
        if !width.is_finite() || !height.is_finite() || !scale.is_finite() {
            return Self::default();
        }
        if width <= 0.0 || height <= 0.0 || scale <= 0.0 {
            return Self::default();
        }
        let width = (f64::from(width) * f64::from(scale))
            .ceil()
            .clamp(2.0, 16384.0);
        let height = (f64::from(height) * f64::from(scale))
            .ceil()
            .clamp(2.0, 16384.0);
        Self {
            width: width as i32,
            height: height as i32,
        }
    }
}

/// Applies a new viewport only after it has been stable for 200 ms.
pub struct PreviewResolutionDebouncer {
    initialized: bool,
    applied: PreviewResolution,
    candidate: PreviewResolution,
    changed_at: Instant,
}

impl Default for PreviewResolutionDebouncer {
    fn default() -> Self {
        Self {
            initialized: false,
            applied: PreviewResolution::default(),
            candidate: PreviewResolution::default(),
            changed_at: Instant::now(),
        }
    }
}

impl PreviewResolutionDebouncer {
    pub fn update(
        &mut self,
        desired: PreviewResolution,
        now: Instant,
        reset: bool,
    ) -> PreviewResolution {
        if !self.initialized || reset {
            self.initialized = true;
            self.applied = desired;
            self.candidate = desired;
            self.changed_at = now;
        } else if self.candidate != desired {
            self.candidate = desired;
            self.changed_at = now;
        } else if now.saturating_duration_since(self.changed_at) >= Duration::from_millis(200) {
            self.applied = self.candidate;
        }
        self.applied
    }
}

/// Persisted device-wall stream presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSettings {
    pub resolution: i32,
    pub frame_rate: i32,
    pub bandwidth_mbps: i32,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            resolution: 0,
            frame_rate: 0,
            bandwidth_mbps: 20,
        }
    }
}

pub const STREAM_RESOLUTIONS: [PreviewResolution; 8] = [
    PreviewResolution {
        width: 0,
        height: 0,
    },
    PreviewResolution {
        width: 320,
        height: 180,
    },
    PreviewResolution {
        width: 640,
        height: 360,
    },
    PreviewResolution {
        width: 1280,
        height: 720,
    },
    PreviewResolution {
        width: 1920,
        height: 1080,
    },
    PreviewResolution {
        width: 2560,
        height: 1440,
    },
    PreviewResolution {
        width: 3840,
        height: 2160,
    },
    PreviewResolution {
        width: 0,
        height: 0,
    },
];
pub const STREAM_FRAME_RATES: [i32; 6] = [0, 15, 30, 60, 120, 144];
pub const STREAM_BANDWIDTH_MBPS: [i32; 6] = [2, 5, 10, 20, 50, 100];

impl StreamSettings {
    pub fn from_indices(resolution: i32, fps_index: i32, bandwidth_index: i32) -> Option<Self> {
        if !(0..STREAM_RESOLUTIONS.len() as i32).contains(&resolution)
            || !(0..STREAM_FRAME_RATES.len() as i32).contains(&fps_index)
            || !(0..STREAM_BANDWIDTH_MBPS.len() as i32).contains(&bandwidth_index)
        {
            return None;
        }
        Some(Self {
            resolution,
            frame_rate: STREAM_FRAME_RATES[fps_index as usize],
            bandwidth_mbps: STREAM_BANDWIDTH_MBPS[bandwidth_index as usize],
        })
    }

    pub fn frame_rate_index(&self) -> i32 {
        STREAM_FRAME_RATES
            .iter()
            .position(|rate| *rate == self.frame_rate)
            .map(|index| index as i32)
            .unwrap_or(STREAM_FRAME_RATES.len() as i32)
    }

    pub fn bandwidth_index(&self) -> i32 {
        STREAM_BANDWIDTH_MBPS
            .iter()
            .position(|rate| *rate == self.bandwidth_mbps)
            .map(|index| index as i32)
            .unwrap_or(STREAM_BANDWIDTH_MBPS.len() as i32)
    }

    pub fn valid(&self) -> bool {
        (0..STREAM_RESOLUTIONS.len() as i32).contains(&self.resolution)
            && (self.frame_rate_index() as usize) < STREAM_FRAME_RATES.len()
            && (self.bandwidth_index() as usize) < STREAM_BANDWIDTH_MBPS.len()
    }

    /// Lenient loader used by the workspace file; malformed values fall back
    /// to the default presets instead of failing the whole load.
    pub fn from_json(value: &Value) -> Self {
        let resolution = value.get("resolution").and_then(Value::as_i64);
        let frame_rate = value.get("frame_rate").and_then(Value::as_i64);
        let (Some(resolution), Some(frame_rate)) = (resolution, frame_rate) else {
            return Self::default();
        };
        if !(0..STREAM_RESOLUTIONS.len() as i64).contains(&resolution)
            || !(0..=i64::from(*STREAM_FRAME_RATES.last().expect("non-empty")))
                .contains(&frame_rate)
        {
            return Self::default();
        }
        let mut result = Self {
            resolution: resolution as i32,
            // Retired sparse presets migrate to the lowest current setting.
            frame_rate: if frame_rate == 1 || frame_rate == 8 {
                15
            } else {
                frame_rate as i32
            },
            ..Self::default()
        };
        if let Some(bandwidth) = value.get("bandwidth_mbps").and_then(Value::as_i64) {
            if let Some(found) = STREAM_BANDWIDTH_MBPS
                .iter()
                .find(|rate| i64::from(**rate) == bandwidth)
            {
                result.bandwidth_mbps = *found;
            }
        }
        if result.valid() {
            result
        } else {
            Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "resolution": self.resolution,
            "frame_rate": self.frame_rate,
            "bandwidth_mbps": self.bandwidth_mbps,
        })
    }

    /// Bounds for one device wall tile. `wall_managed` is false for a plain
    /// session window, which keeps the source resolution.
    pub fn resolution(
        &self,
        wall_managed: bool,
        wall_view: PreviewResolution,
        stream_view: PreviewResolution,
    ) -> PreviewResolution {
        if !wall_managed {
            return PreviewResolution::default();
        }
        if self.resolution != 0 && self.valid() {
            return STREAM_RESOLUTIONS[self.resolution as usize];
        }
        // Keep a bounded fallback until a rendered viewport is available.
        if wall_view.width == 0 && stream_view.width == 0 {
            return PreviewResolution {
                width: 320,
                height: 320,
            };
        }
        PreviewResolution {
            width: wall_view.width.max(stream_view.width),
            height: wall_view.height.max(stream_view.height),
        }
    }

    /// Older peers reject fps=15; they keep the interactive wire format.
    pub fn apply_frame_rate(&self, demand: &mut PreviewSubscription, supports_fps15: bool) {
        if !self.valid() || self.frame_rate == 0 {
            return;
        }
        demand.fps = if self.frame_rate == 15 && supports_fps15 {
            15
        } else {
            60
        };
        demand.frame_rate = self.frame_rate.max(30);
    }
}

/// One tile's video demand; `foreground` devices get four shares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewBandwidthDemand {
    pub desired_bps: i32,
    pub foreground: bool,
}

impl PreviewBandwidthDemand {
    /// A demand ceiling, not a throughput measurement.
    pub fn estimate(width: i32, height: i32, fps: i32) -> i32 {
        let pixels = if width > 0 && height > 0 {
            i64::from(width) * i64::from(height)
        } else {
            3840 * 2160
        };
        let max_rate = i64::from(
            *cacrremote_wire::constants::VIDEO_FRAME_RATES
                .last()
                .expect("non-empty"),
        );
        let fps = i64::from(fps).clamp(1, max_rate);
        let estimate = pixels * fps * 15 / 100;
        let rounded = (estimate + 49_999) / 50_000 * 50_000;
        rounded.clamp(150_000, 20_000_000) as i32
    }
}

/// Weighted max-min allocation over one shared video budget.
pub fn allocate_preview_bandwidth(demands: &[PreviewBandwidthDemand], budget_bps: i32) -> Vec<i32> {
    let mut result = vec![0; demands.len()];
    let mut remaining = budget_bps.max(0) as i64;
    let active = demands
        .iter()
        .filter(|demand| demand.desired_bps > 0)
        .count();
    let desired_total: i64 = demands
        .iter()
        .map(|demand| i64::from(demand.desired_bps.max(0)))
        .sum();
    if active == 0 || remaining == 0 {
        return result;
    }
    if desired_total <= remaining {
        for (index, demand) in demands.iter().enumerate() {
            result[index] = demand.desired_bps.max(0);
        }
        return result;
    }
    // First preserve a small fair share for every visible device, then
    // perform weighted max-min allocation. Satisfied devices return unused
    // capacity.
    let baseline = (remaining / active as i64).min(100_000);
    for (index, demand) in demands.iter().enumerate() {
        let share = i64::from(demand.desired_bps.max(0)).min(baseline);
        result[index] = share as i32;
        remaining -= share;
    }
    while remaining > 0 {
        let mut weights = 0i64;
        for (index, demand) in demands.iter().enumerate() {
            if i64::from(result[index]) < i64::from(demand.desired_bps) {
                weights += if demand.foreground { 4 } else { 1 };
            }
        }
        if weights == 0 {
            break;
        }
        let available = remaining;
        for (index, demand) in demands.iter().enumerate() {
            if remaining <= 0 {
                break;
            }
            if i64::from(result[index]) >= i64::from(demand.desired_bps) {
                continue;
            }
            let weight = if demand.foreground { 4 } else { 1 };
            let share = available * weight / weights;
            let extra = remaining
                .min(i64::from(demand.desired_bps) - i64::from(result[index]))
                .min(share.max(1));
            result[index] += extra as i32;
            remaining -= extra;
        }
    }
    result
}

/// UI refreshes much more often than video demand changes; keep the previous
/// result while membership, dimensions, cadence, priority and budget are
/// stable.
pub struct PreviewBandwidthAllocator {
    budget_bps: i32,
    demands: Vec<PreviewBandwidthDemand>,
    allocations: Vec<i32>,
}

impl Default for PreviewBandwidthAllocator {
    fn default() -> Self {
        Self {
            budget_bps: -1,
            demands: Vec::new(),
            allocations: Vec::new(),
        }
    }
}

impl PreviewBandwidthAllocator {
    pub fn allocate(&mut self, demands: &[PreviewBandwidthDemand], budget_bps: i32) -> &[i32] {
        if self.budget_bps != budget_bps || self.demands != demands {
            self.demands = demands.to_vec();
            self.budget_bps = budget_bps;
            self.allocations = allocate_preview_bandwidth(demands, budget_bps);
        }
        &self.allocations
    }
}

/// Guards input while a native fullscreen transition settles.
pub struct FullscreenTransition {
    phase: Phase,
    target: bool,
    geometry_changed: bool,
    width: u32,
    height: u32,
    scale: f32,
    phase_at: Instant,
    stable_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Pending,
    Settling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionAction {
    Idle,
    Apply,
    Finished,
    TimedOut,
}

impl Default for FullscreenTransition {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            target: false,
            geometry_changed: false,
            width: 0,
            height: 0,
            scale: 0.0,
            phase_at: Instant::now(),
            stable_at: Instant::now(),
        }
    }
}

impl FullscreenTransition {
    /// Begins a transition; returns false while one is already active.
    pub fn begin(&mut self, fullscreen: bool, now: Instant) -> bool {
        if self.active() {
            return false;
        }
        self.target = fullscreen;
        self.phase = Phase::Pending;
        self.phase_at = now;
        self.width = 0;
        self.height = 0;
        self.scale = 0.0;
        self.geometry_changed = false;
        true
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the C++ Advance call that the UI tick makes"
    )]
    pub fn advance(
        &mut self,
        now: Instant,
        width: u32,
        height: u32,
        scale: f32,
        fullscreen: bool,
        restoring: bool,
        size_valid: bool,
    ) -> TransitionAction {
        match self.phase {
            Phase::Pending => {
                if restoring
                    && now.saturating_duration_since(self.phase_at) >= Duration::from_millis(1500)
                {
                    self.cancel();
                    return TransitionAction::TimedOut;
                }
                // Apply on the next UI tick as soon as window restoration is
                // complete.
                if restoring {
                    return TransitionAction::Idle;
                }
                self.phase = Phase::Settling;
                self.phase_at = now;
                self.stable_at = now;
                self.width = width;
                self.height = height;
                self.scale = scale;
                TransitionAction::Apply
            }
            Phase::Settling => {
                let changed = width != self.width || height != self.height || scale != self.scale;
                if changed && size_valid {
                    self.geometry_changed = true;
                }
                if changed || !size_valid || fullscreen != self.target || restoring {
                    self.width = width;
                    self.height = height;
                    self.scale = scale;
                    self.stable_at = now;
                }
                // Some backends report the requested flag before delivering
                // new bounds. Also allow fullscreen modes whose client
                // dimensions genuinely match.
                if size_valid
                    && fullscreen == self.target
                    && !restoring
                    && (self.geometry_changed
                        || now.saturating_duration_since(self.phase_at)
                            >= Duration::from_millis(300))
                    && now.saturating_duration_since(self.stable_at) >= Duration::from_millis(32)
                {
                    self.cancel();
                    return TransitionAction::Finished;
                }
                if now.saturating_duration_since(self.phase_at) >= Duration::from_millis(1500) {
                    self.cancel();
                    return TransitionAction::TimedOut;
                }
                TransitionAction::Idle
            }
            Phase::Idle => TransitionAction::Idle,
        }
    }

    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    pub fn active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn target(&self) -> bool {
        self.target
    }
}

/// Registers a LAN endpoint and returns its stable history key.
pub fn register_lan_endpoint(
    endpoints: &mut std::collections::BTreeMap<String, String>,
    input: &str,
) -> Result<String, String> {
    let (address, port) = parse_endpoint(input, crate::lan_identity::DEFAULT_PORT)?;
    let id = lan_record_id(&address, port);
    endpoints.insert(id.clone(), format_endpoint(&address, port));
    Ok(id)
}

/// Writes through `<path>.tmp` and renames over the target.
pub fn write_atomically(path: &Path, text: &str) -> bool {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    let temporary = std::path::PathBuf::from(temporary);
    if std::fs::write(&temporary, text).is_err() {
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => true,
        Err(_) => {
            // Windows cannot replace an existing file with rename; the caller
            // keeps the previous file when the replacement fails.
            let _ = std::fs::remove_file(&temporary);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Instant {
        // A fixed origin is not available; offsets from a shared instant are.
        static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *ORIGIN.get_or_init(Instant::now) + Duration::from_millis(millis)
    }

    #[test]
    fn viewport_rounds_up_and_rejects_invalid() {
        assert_eq!(
            PreviewResolution::viewport(320.2, 180.1, 2.0),
            PreviewResolution {
                width: 641,
                height: 361
            }
        );
        assert_eq!(
            PreviewResolution::viewport(0.0, 10.0, 1.0),
            PreviewResolution::default()
        );
        assert_eq!(
            PreviewResolution::viewport(f32::NAN, 10.0, 1.0),
            PreviewResolution::default()
        );
        assert_eq!(
            PreviewResolution::viewport(1.0, 1.0, 1.0),
            PreviewResolution {
                width: 2,
                height: 2
            }
        );
    }

    #[test]
    fn resolution_debounces_for_200ms() {
        let mut debouncer = PreviewResolutionDebouncer::default();
        let first = PreviewResolution {
            width: 320,
            height: 180,
        };
        assert_eq!(debouncer.update(first, at(0), false), first);
        let second = PreviewResolution {
            width: 640,
            height: 360,
        };
        assert_eq!(debouncer.update(second, at(100), false), first);
        assert_eq!(debouncer.update(second, at(299), false), first);
        assert_eq!(debouncer.update(second, at(301), false), second);
    }

    #[test]
    fn stream_presets_validate_and_migrate() {
        assert_eq!(
            StreamSettings::from_indices(2, 2, 3),
            Some(StreamSettings {
                resolution: 2,
                frame_rate: 30,
                bandwidth_mbps: 20,
            })
        );
        assert_eq!(StreamSettings::from_indices(8, 0, 0), None);
        let migrated = StreamSettings::from_json(&json!({
            "resolution": 1,
            "frame_rate": 8,
            "bandwidth_mbps": 50,
        }));
        assert_eq!(migrated.frame_rate, 15);
        assert_eq!(migrated.bandwidth_mbps, 50);
        let sparse = StreamSettings::from_json(&json!({
            "resolution": 1,
            "frame_rate": 7,
        }));
        assert_eq!(sparse, StreamSettings::default());
    }

    #[test]
    fn stream_resolution_and_frame_rate_follow_the_wall() {
        let settings = StreamSettings {
            resolution: 2,
            frame_rate: 15,
            bandwidth_mbps: 20,
        };
        assert_eq!(
            settings.resolution(
                false,
                PreviewResolution::default(),
                PreviewResolution::default()
            ),
            PreviewResolution::default()
        );
        assert_eq!(
            settings.resolution(
                true,
                PreviewResolution::default(),
                PreviewResolution::default()
            ),
            PreviewResolution {
                width: 640,
                height: 360
            }
        );
        let automatic = StreamSettings::default();
        assert_eq!(
            automatic.resolution(
                true,
                PreviewResolution::default(),
                PreviewResolution::default()
            ),
            PreviewResolution {
                width: 320,
                height: 320
            }
        );
        assert_eq!(
            automatic.resolution(
                true,
                PreviewResolution {
                    width: 800,
                    height: 600
                },
                PreviewResolution {
                    width: 1280,
                    height: 400
                }
            ),
            PreviewResolution {
                width: 1280,
                height: 600
            }
        );
        let mut demand = PreviewSubscription::default();
        settings.apply_frame_rate(&mut demand, true);
        assert_eq!((demand.fps, demand.frame_rate), (15, 30));
        settings.apply_frame_rate(&mut demand, false);
        assert_eq!((demand.fps, demand.frame_rate), (60, 30));
        let interactive = StreamSettings::default();
        interactive.apply_frame_rate(&mut demand, false);
        assert_eq!((demand.fps, demand.frame_rate), (60, 30));
    }

    #[test]
    fn bandwidth_estimate_matches_ceiling() {
        assert_eq!(PreviewBandwidthDemand::estimate(0, 0, 30), 20_000_000);
        assert_eq!(PreviewBandwidthDemand::estimate(320, 180, 60), 550_000);
        assert_eq!(PreviewBandwidthDemand::estimate(1920, 1080, 30), 9_350_000);
    }

    #[test]
    fn bandwidth_is_allocated_fairly_then_by_weight() {
        let demands = [
            PreviewBandwidthDemand {
                desired_bps: 1_000_000,
                foreground: false,
            },
            PreviewBandwidthDemand {
                desired_bps: 1_000_000,
                foreground: true,
            },
        ];
        assert_eq!(
            allocate_preview_bandwidth(&demands, 1_000_000),
            vec![260_000, 740_000]
        );
        assert_eq!(
            allocate_preview_bandwidth(&demands, 10_000_000),
            vec![1_000_000, 1_000_000]
        );
        assert_eq!(allocate_preview_bandwidth(&demands, 0), vec![0, 0]);
        let mut allocator = PreviewBandwidthAllocator::default();
        assert_eq!(
            allocator.allocate(&demands, 1_000_000).to_vec(),
            vec![260_000, 740_000]
        );
        assert_eq!(
            allocator.allocate(&demands, 1_000_000).to_vec(),
            vec![260_000, 740_000]
        );
    }

    #[test]
    fn fullscreen_transition_settles_and_times_out() {
        let mut transition = FullscreenTransition::default();
        assert!(transition.begin(true, at(0)));
        assert!(!transition.begin(true, at(1)));
        assert_eq!(
            transition.advance(at(10), 0, 0, 0.0, true, true, false),
            TransitionAction::Idle
        );
        assert_eq!(
            transition.advance(at(20), 100, 100, 1.0, true, false, true),
            TransitionAction::Apply
        );
        assert_eq!(
            transition.advance(at(30), 100, 100, 1.0, true, false, true),
            TransitionAction::Idle
        );
        assert_eq!(
            transition.advance(at(400), 100, 100, 1.0, true, false, true),
            TransitionAction::Finished
        );
        assert!(!transition.active());

        assert!(transition.begin(false, at(0)));
        assert_eq!(
            transition.advance(at(2000), 0, 0, 0.0, false, true, false),
            TransitionAction::TimedOut
        );
    }

    #[test]
    fn atomic_write_replaces_the_file() {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-gallery-write-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("wall.json");
        assert!(write_atomically(&path, "one"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "one");
        assert!(write_atomically(&path, "two"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "two");
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
