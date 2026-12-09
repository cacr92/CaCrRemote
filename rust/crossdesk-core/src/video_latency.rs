//! Video pipeline latency diagnostics, from
//! `apps/desktop/src/gui/rendering/video_latency.h`.
//!
//! A frame carries its own statistics handle, so a renderer can mark stages
//! without holding the peer. Latency averages prefer real presentations and
//! fall back to GPU/submission estimates; neither confirms pixels reached the
//! screen.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Intervals above this are reported as gaps; static video can also have gaps.
pub const FRAME_GAP_THRESHOLD_MS: f64 = 200.0;
const SAMPLE_WINDOW: Duration = Duration::from_secs(1);
const MAX_SAMPLES: usize = 240;
const PIPELINE_IDENTITIES: usize = 1024;
const MAX_CAPTURE_AGE_MS: f64 = 5_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum VideoFrameStage {
    Received = 0,
    Accepted,
    Replaced,
    Busy,
    Committed,
    GpuCompleted,
    Presented,
}

impl VideoFrameStage {
    pub const COUNT: usize = 7;

    fn index(self) -> usize {
        self as usize
    }
}

/// Non-cumulative arrival cadence: <=2, (2,8], (8,16], (16,33], >33 ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CadenceTiming {
    pub buckets: [u64; 5],
    pub samples: u64,
    pub total_ms: f64,
    pub max_ms: f64,
}

impl CadenceTiming {
    pub fn add(&mut self, ms: f64) {
        if !ms.is_finite() || ms < 0.0 {
            return;
        }
        const UPPER_MS: [f64; 4] = [2.0, 8.0, 16.0, 33.0];
        let mut bucket = 0;
        while bucket < UPPER_MS.len() && ms > UPPER_MS[bucket] {
            bucket += 1;
        }
        self.buckets[bucket] += 1;
        self.samples += 1;
        self.total_ms += ms;
        self.max_ms = self.max_ms.max(ms);
    }

    pub fn average(&self) -> f64 {
        if self.samples == 0 {
            0.0
        } else {
            self.total_ms / self.samples as f64
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameGapSnapshot {
    pub intervals: usize,
    pub interval_total_ms: f64,
    pub interval_max_ms: f64,
    pub gap_count: usize,
    pub gap_total_ms: f64,
    pub gap_max_ms: f64,
    pub ongoing_gap_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PipelineSnapshot {
    pub frames: [u64; VideoFrameStage::COUNT],
    pub render_ticks: u64,
    pub timer_late_samples: u64,
    pub timer_late_total_ms: f64,
    pub timer_late_max_ms: f64,
    pub commit_timing_samples: u64,
    pub receive_to_commit_total_ms: f64,
    pub receive_to_commit_max_ms: f64,
    pub drawable_wait_total_ms: f64,
    pub drawable_wait_max_ms: f64,
    pub arrival_intervals: CadenceTiming,
    pub receive_to_accept: CadenceTiming,
    pub pending_at_replace: CadenceTiming,
    pub pending_at_commit: CadenceTiming,
    pub arrival_out_of_order: u64,
    pub scheduler_ticks: u64,
    pub scheduler_skipped_deadlines: u64,
    pub scheduler_late_total_ms: f64,
    pub scheduler_late_max_ms: f64,
    pub arrival_wakeups: u64,
    pub wake_queue_total_ms: f64,
    pub wake_queue_max_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DiagnosticsSnapshot {
    pub gaps: [FrameGapSnapshot; 2],
    pub pipeline: PipelineSnapshot,
    pub window_ms: f64,
    pub stream_index: i32,
    pub final_snapshot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot {
    pub average_ms: f64,
    pub samples: usize,
    pub estimated: bool,
}

/// One received frame; cheap to clone and shared with the renderer.
#[derive(Clone)]
pub struct VideoLatencyFrame {
    pub stats: Option<Arc<VideoLatencyStats>>,
    pub id: u64,
    pub capture_time: Instant,
    pub capture_valid: bool,
    pub received_time: Option<Instant>,
}

impl VideoLatencyFrame {
    pub fn mark_presented(&self, now: Instant) {
        if let Some(stats) = &self.stats {
            stats.record(self, now, false);
        }
    }

    /// GPU completion and submission do not confirm screen display.
    pub fn mark_estimated(&self, now: Instant) {
        if let Some(stats) = &self.stats {
            stats.record(self, now, true);
        }
    }

    /// Fallback for renderers exposing submission but no presentation time.
    pub fn mark_submitted(&self, now: Instant) {
        self.mark_estimated(now);
    }

    pub fn mark_stage(&self, stage: VideoFrameStage, now: Instant, drawable_wait_ms: f64) {
        if let Some(stats) = &self.stats {
            stats.record_stage(self, stage, now, drawable_wait_ms);
        }
    }

    /// Translates a host-clock event, excluding callback scheduling delay.
    pub fn from_host_time(event_time_s: f64, host_now_s: f64, now: Instant) -> Option<Instant> {
        let age = host_now_s - event_time_s;
        if event_time_s <= 0.0
            || !age.is_finite()
            || !(0.0..=MAX_CAPTURE_AGE_MS / 1_000.0).contains(&age)
        {
            return None;
        }
        Some(now - Duration::from_secs_f64(age))
    }
}

#[derive(Clone, Copy)]
struct Sample {
    id: u64,
    time: Instant,
    ms: f64,
    estimated: bool,
}

#[derive(Clone, Copy, Default)]
struct FrameGapState {
    last_id: u64,
    last_time: Option<Instant>,
    interval: FrameGapSnapshot,
}

#[derive(Clone, Copy, Default)]
struct PipelineIdentity {
    id: u64,
    stages: u32,
    accepted_at: Option<Instant>,
}

struct Inner {
    issued_id: u64,
    last_id: u64,
    samples: VecDeque<Sample>,
    gap_tracking_enabled: bool,
    gap_stream_index: i32,
    gap_min_frame_id: u64,
    gaps: [FrameGapState; 2],
    pipeline: PipelineSnapshot,
    last_received_time: Option<Instant>,
    pipeline_seen: [PipelineIdentity; PIPELINE_IDENTITIES],
    diagnostic_window_started: Option<Instant>,
}

pub struct VideoLatencyStats {
    inner: Mutex<Inner>,
}

impl Default for VideoLatencyStats {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoLatencyStats {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                issued_id: 0,
                last_id: 0,
                samples: VecDeque::new(),
                gap_tracking_enabled: false,
                gap_stream_index: 0,
                gap_min_frame_id: 0,
                gaps: [FrameGapState::default(); 2],
                pipeline: PipelineSnapshot::default(),
                last_received_time: None,
                pipeline_seen: [PipelineIdentity::default(); PIPELINE_IDENTITIES],
                diagnostic_window_started: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // INFALLIBLE: no code panics while holding this lock.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Issues a frame and records the arrival. A capture timestamp more than
    /// five seconds old (or from the future) still issues an identity so
    /// cadence measurement keeps working without a cross-machine clock.
    pub fn frame(
        self: &Arc<Self>,
        captured_us: u64,
        local_now_us: i64,
        now: Instant,
    ) -> VideoLatencyFrame {
        let valid_capture = captured_us != 0
            && local_now_us > 0
            && captured_us <= local_now_us as u64
            && (local_now_us as u64 - captured_us) <= 5_000_000;
        let mut inner = self.lock();
        inner.issued_id += 1;
        let frame = VideoLatencyFrame {
            stats: Some(Arc::clone(self)),
            id: inner.issued_id,
            capture_time: if valid_capture {
                now - Duration::from_micros(local_now_us as u64 - captured_us)
            } else {
                now
            },
            capture_valid: valid_capture,
            received_time: Some(now),
        };
        record_stage_locked(&mut inner, &frame, VideoFrameStage::Received, now, 0.0);
        frame
    }

    pub fn record(&self, frame: &VideoLatencyFrame, now: Instant, estimated: bool) {
        let ms = millis_since(frame.capture_time, now);
        let mut inner = self.lock();
        if !estimated {
            record_stage_locked(&mut inner, frame, VideoFrameStage::Presented, now, 0.0);
        }
        if inner.gap_tracking_enabled && frame.id > inner.gap_min_frame_id {
            let gap = &mut inner.gaps[if estimated { 1 } else { 0 }];
            // Redraws, estimate upgrades, and out-of-order delivery must not
            // add another interval or move the endpoint backwards.
            if frame.id > gap.last_id && gap.last_time.map_or(true, |last| now > last) {
                if let Some(last) = gap.last_time {
                    let interval_ms = millis_since(last, now);
                    let value = &mut gap.interval;
                    value.intervals += 1;
                    value.interval_total_ms += interval_ms;
                    value.interval_max_ms = value.interval_max_ms.max(interval_ms);
                    if interval_ms > FRAME_GAP_THRESHOLD_MS {
                        value.gap_count += 1;
                        value.gap_total_ms += interval_ms;
                        value.gap_max_ms = value.gap_max_ms.max(interval_ms);
                    }
                }
                gap.last_id = frame.id;
                gap.last_time = Some(now);
            }
        }
        if !frame.capture_valid || ms < 0.0 || ms > 5_000.0 {
            return;
        }
        if frame.id <= inner.last_id {
            // A late presentation can upgrade its own estimate once, but never
            // revive a pruned frame or overwrite a real presentation.
            if estimated {
                return;
            }
            match inner
                .samples
                .iter_mut()
                .find(|sample| sample.id == frame.id)
            {
                Some(sample) if sample.estimated => {
                    *sample = Sample {
                        id: frame.id,
                        time: now,
                        ms,
                        estimated: false,
                    };
                }
                _ => return,
            }
        } else {
            inner.last_id = frame.id;
            inner.samples.push_back(Sample {
                id: frame.id,
                time: now,
                ms,
                estimated,
            });
        }
        prune(&mut inner, now);
    }

    pub fn get(&self, now: Instant) -> Option<Snapshot> {
        let mut inner = self.lock();
        prune(&mut inner, now);
        if inner.samples.is_empty() {
            return None;
        }
        let mut presented_sum = 0.0;
        let mut estimated_sum = 0.0;
        let mut presented_count = 0;
        for sample in &inner.samples {
            if sample.estimated {
                estimated_sum += sample.ms;
            } else {
                presented_sum += sample.ms;
                presented_count += 1;
            }
        }
        if presented_count != 0 {
            return Some(Snapshot {
                average_ms: presented_sum / presented_count as f64,
                samples: presented_count,
                estimated: false,
            });
        }
        Some(Snapshot {
            average_ms: estimated_sum / inner.samples.len() as f64,
            samples: inner.samples.len(),
            estimated: true,
        })
    }

    pub fn record_render_tick(&self, timer_lateness_ms: Option<f64>) {
        let mut inner = self.lock();
        if !inner.gap_tracking_enabled {
            return;
        }
        inner.pipeline.render_ticks += 1;
        let Some(late_ms) = timer_lateness_ms.filter(|value| value.is_finite()) else {
            return;
        };
        let late_ms = late_ms.max(0.0);
        inner.pipeline.timer_late_samples += 1;
        inner.pipeline.timer_late_total_ms += late_ms;
        inner.pipeline.timer_late_max_ms = inner.pipeline.timer_late_max_ms.max(late_ms);
    }

    /// Counts every due scheduler tick, including ticks with no dirty frame.
    pub fn record_scheduler_tick(&self, late_ms: f64, skipped_deadlines: u64) {
        let mut inner = self.lock();
        if !inner.gap_tracking_enabled || !late_ms.is_finite() {
            return;
        }
        let late_ms = late_ms.max(0.0);
        inner.pipeline.scheduler_ticks += 1;
        inner.pipeline.scheduler_skipped_deadlines += skipped_deadlines;
        inner.pipeline.scheduler_late_total_ms += late_ms;
        inner.pipeline.scheduler_late_max_ms = inner.pipeline.scheduler_late_max_ms.max(late_ms);
    }

    pub fn record_frame_wake(&self, queued_ms: f64) {
        let mut inner = self.lock();
        if !inner.gap_tracking_enabled || !queued_ms.is_finite() {
            return;
        }
        let queued_ms = queued_ms.max(0.0);
        inner.pipeline.arrival_wakeups += 1;
        inner.pipeline.wake_queue_total_ms += queued_ms;
        inner.pipeline.wake_queue_max_ms = inner.pipeline.wake_queue_max_ms.max(queued_ms);
    }

    pub fn record_stage(
        &self,
        frame: &VideoLatencyFrame,
        stage: VideoFrameStage,
        now: Instant,
        drawable_wait_ms: f64,
    ) {
        let mut inner = self.lock();
        record_stage_locked(&mut inner, frame, stage, now, drawable_wait_ms);
    }

    /// Index 0 uses actual presentation times; index 1 uses estimates.
    pub fn take_frame_gap_stats(&self, now: Instant) -> [FrameGapSnapshot; 2] {
        let mut inner = self.lock();
        let mut result = [FrameGapSnapshot::default(); 2];
        if !inner.gap_tracking_enabled {
            return result;
        }
        for (index, state) in inner.gaps.iter_mut().enumerate() {
            result[index] = state.interval;
            if let Some(last) = state.last_time {
                let age_ms = millis_since(last, now);
                if age_ms > FRAME_GAP_THRESHOLD_MS {
                    result[index].ongoing_gap_ms = age_ms;
                }
            }
            state.interval = FrameGapSnapshot::default();
        }
        result
    }

    pub fn set_frame_gap_tracking_enabled(
        &self,
        enabled: bool,
        stream_index: i32,
        now: Instant,
    ) -> Option<DiagnosticsSnapshot> {
        let mut inner = self.lock();
        if inner.gap_tracking_enabled == enabled && inner.gap_stream_index == stream_index {
            return None;
        }
        let tail = take_diagnostics_locked(&mut inner, now, true);
        inner.gap_tracking_enabled = enabled;
        inner.gap_stream_index = stream_index;
        inner.gap_min_frame_id = inner.issued_id;
        inner.gaps = [FrameGapState::default(); 2];
        inner.pipeline = PipelineSnapshot::default();
        inner.last_received_time = None;
        inner.diagnostic_window_started = Some(now);
        tail
    }

    pub fn take_diagnostics(&self, now: Instant) -> Option<DiagnosticsSnapshot> {
        let mut inner = self.lock();
        take_diagnostics_locked(&mut inner, now, false)
    }

    pub fn reset(&self, now: Instant) -> Option<DiagnosticsSnapshot> {
        let mut inner = self.lock();
        let tail = take_diagnostics_locked(&mut inner, now, true);
        inner.samples.clear();
        inner.last_id = inner.issued_id;
        inner.gap_min_frame_id = inner.issued_id;
        inner.gap_tracking_enabled = false;
        inner.gaps = [FrameGapState::default(); 2];
        inner.pipeline = PipelineSnapshot::default();
        inner.last_received_time = None;
        tail
    }
}

fn record_stage_locked(
    inner: &mut Inner,
    frame: &VideoLatencyFrame,
    stage: VideoFrameStage,
    now: Instant,
    drawable_wait_ms: f64,
) {
    if !inner.gap_tracking_enabled
        || frame.id <= inner.gap_min_frame_id
        || frame.id > inner.issued_id
    {
        return;
    }
    let index = stage.index();
    if index >= VideoFrameStage::COUNT {
        return;
    }
    let slot = (frame.id as usize) % PIPELINE_IDENTITIES;
    let seen = &mut inner.pipeline_seen[slot];
    if seen.id > frame.id {
        return;
    }
    if seen.id != frame.id {
        *seen = PipelineIdentity {
            id: frame.id,
            stages: 0,
            accepted_at: None,
        };
    }
    let bit = 1u32 << index;
    if seen.stages & bit != 0 {
        return;
    }
    seen.stages |= bit;
    inner.pipeline.frames[index] += 1;
    if stage == VideoFrameStage::Received {
        if let Some(last) = inner.last_received_time {
            if now < last {
                // Preview conversion can deliver callbacks out of order; do
                // not interpret the negative interval as a burst.
                inner.pipeline.arrival_out_of_order += 1;
            } else {
                inner
                    .pipeline
                    .arrival_intervals
                    .add(millis_since(last, now));
                inner.last_received_time = Some(now);
            }
        } else {
            inner.last_received_time = Some(now);
        }
    } else if stage == VideoFrameStage::Accepted {
        seen.accepted_at = Some(now);
        if let Some(received) = frame.received_time {
            inner
                .pipeline
                .receive_to_accept
                .add(millis_since(received, now));
        }
    } else if matches!(
        stage,
        VideoFrameStage::Replaced | VideoFrameStage::Committed
    ) {
        if let Some(accepted) = seen.accepted_at {
            let pending = if stage == VideoFrameStage::Replaced {
                &mut inner.pipeline.pending_at_replace
            } else {
                &mut inner.pipeline.pending_at_commit
            };
            pending.add(millis_since(accepted, now));
        }
    }
    if stage == VideoFrameStage::Committed {
        if let Some(received) = frame.received_time {
            if now >= received {
                let delay_ms = millis_since(received, now);
                inner.pipeline.commit_timing_samples += 1;
                inner.pipeline.receive_to_commit_total_ms += delay_ms;
                inner.pipeline.receive_to_commit_max_ms =
                    inner.pipeline.receive_to_commit_max_ms.max(delay_ms);
            }
        }
        if drawable_wait_ms.is_finite() && drawable_wait_ms >= 0.0 {
            inner.pipeline.drawable_wait_total_ms += drawable_wait_ms;
            inner.pipeline.drawable_wait_max_ms =
                inner.pipeline.drawable_wait_max_ms.max(drawable_wait_ms);
        }
    }
}

fn take_diagnostics_locked(
    inner: &mut Inner,
    now: Instant,
    final_snapshot: bool,
) -> Option<DiagnosticsSnapshot> {
    if !inner.gap_tracking_enabled {
        return None;
    }
    let mut result = DiagnosticsSnapshot {
        pipeline: inner.pipeline,
        stream_index: inner.gap_stream_index,
        final_snapshot,
        window_ms: inner
            .diagnostic_window_started
            .map_or(0.0, |start| millis_since(start, now).max(0.0)),
        ..DiagnosticsSnapshot::default()
    };
    for (index, state) in inner.gaps.iter_mut().enumerate() {
        result.gaps[index] = state.interval;
        if let Some(last) = state.last_time {
            let age_ms = millis_since(last, now);
            if age_ms > FRAME_GAP_THRESHOLD_MS {
                result.gaps[index].ongoing_gap_ms = age_ms;
            }
        }
        state.interval = FrameGapSnapshot::default();
    }
    inner.pipeline = PipelineSnapshot::default();
    inner.diagnostic_window_started = Some(now);
    Some(result)
}

fn prune(inner: &mut Inner, now: Instant) {
    // Estimate upgrades can change timestamps out of order.
    inner
        .samples
        .retain(|sample| now.saturating_duration_since(sample.time) <= SAMPLE_WINDOW);
    while inner.samples.len() > MAX_SAMPLES {
        inner.samples.pop_front();
    }
}

/// Signed milliseconds from `start` to `end`.
fn millis_since(start: Instant, end: Instant) -> f64 {
    match end.checked_duration_since(start) {
        Some(duration) => duration.as_secs_f64() * 1_000.0,
        None => -(start.duration_since(end).as_secs_f64() * 1_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> Arc<VideoLatencyStats> {
        Arc::new(VideoLatencyStats::new())
    }

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn cadence_buckets_split_at_the_documented_boundaries() {
        let mut cadence = CadenceTiming::default();
        for ms in [0.0, 2.0, 2.5, 8.0, 8.5, 16.0, 16.5, 33.0, 33.5] {
            cadence.add(ms);
        }
        assert_eq!(cadence.buckets, [2, 2, 2, 2, 1]);
        assert_eq!(cadence.samples, 9);
        assert_eq!(cadence.max_ms, 33.5);
        assert!((cadence.average() - 120.0 / 9.0).abs() < 1e-9);
        // Invalid values do not count.
        cadence.add(f64::NAN);
        cadence.add(-1.0);
        assert_eq!(cadence.samples, 9);
        assert_eq!(CadenceTiming::default().average(), 0.0);
    }

    #[test]
    fn latency_prefers_presentations_and_falls_back_to_estimates() {
        let stats = stats();
        let start = Instant::now();
        // Host captures 40 ms and 60 ms before each arrival.
        let first = stats.frame(9_960_000, 10_000_000, start);
        first.mark_estimated(start);
        let second = stats.frame(9_940_000, 10_000_000, at(start, 100));
        second.mark_estimated(at(start, 100));

        let snapshot = stats.get(at(start, 200)).expect("samples");
        assert!(snapshot.estimated);
        assert_eq!(snapshot.samples, 2);
        assert!((snapshot.average_ms - 50.0).abs() < 0.001);

        // One real presentation makes the average precise and drops estimates.
        first.mark_presented(start);
        let snapshot = stats.get(at(start, 200)).expect("presented");
        assert!(!snapshot.estimated);
        assert_eq!(snapshot.samples, 1);
        assert!((snapshot.average_ms - 40.0).abs() < 0.001);

        // A redraw of an already presented frame is ignored.
        first.mark_presented(at(start, 300));
        assert_eq!(stats.get(at(start, 300)).unwrap().samples, 1);
    }

    #[test]
    fn invalid_capture_times_still_issue_identities_but_yield_no_samples() {
        let stats = stats();
        let start = Instant::now();
        // Zero, future, and older-than-five-seconds captures.
        for (captured, local) in [(0, 1_000_000), (2_000_000, 1_000_000), (1, 6_000_002)] {
            let frame = stats.frame(captured, local, start);
            frame.mark_presented(start);
        }
        assert!(stats.get(start).is_none());
        // The next valid frame still records.
        let valid = stats.frame(1, 1_001, start);
        valid.mark_presented(start + Duration::from_millis(5));
        assert_eq!(
            stats
                .get(start + Duration::from_millis(10))
                .unwrap()
                .samples,
            1
        );
    }

    #[test]
    fn samples_prune_after_one_second_and_cap_at_240() {
        let stats = stats();
        let start = Instant::now();
        for index in 0..260u64 {
            let now = start + Duration::from_millis(index);
            let frame = stats.frame(1, 1_000, now);
            frame.mark_presented(now);
        }
        let snapshot = stats.get(start + Duration::from_millis(259)).unwrap();
        assert_eq!(snapshot.samples, MAX_SAMPLES);

        // All old samples age out of the one-second window.
        assert!(stats.get(start + Duration::from_secs(2)).is_none());
    }

    #[test]
    fn gap_tracking_requires_enablement_and_separates_estimates() {
        let stats = stats();
        let start = Instant::now();
        assert_eq!(
            stats.take_frame_gap_stats(start),
            [FrameGapSnapshot::default(); 2]
        );

        assert!(stats
            .set_frame_gap_tracking_enabled(true, 3, start)
            .is_none());
        // Enabling with the same index reports nothing new.
        assert!(stats
            .set_frame_gap_tracking_enabled(true, 3, start)
            .is_none());

        let a = stats.frame(1, 1_000, start);
        let b = stats.frame(1, 1_000, at(start, 100));
        let c = stats.frame(1, 1_000, at(start, 400));
        a.mark_presented(at(start, 10));
        b.mark_presented(at(start, 110));
        c.mark_presented(at(start, 410));
        let gaps = stats.take_frame_gap_stats(at(start, 500));
        assert_eq!(gaps[0].intervals, 2);
        assert!((gaps[0].interval_total_ms - 400.0).abs() < 0.001);
        assert_eq!(gaps[0].gap_count, 1);
        assert_eq!(gaps[0].gap_max_ms, 300.0);

        // Estimated endpoints live in their own slot.
        let d = stats.frame(1, 1_000, at(start, 600));
        d.mark_estimated(at(start, 610));
        let gaps = stats.take_frame_gap_stats(at(start, 900));
        assert_eq!(gaps[1].intervals, 0);
        assert!((gaps[1].ongoing_gap_ms - 290.0).abs() < 0.001);
        assert!((gaps[0].ongoing_gap_ms - 490.0).abs() < 0.001);

        // Re-presenting a frame already counted in this slot adds no interval.
        b.mark_presented(at(start, 120));
        let gaps = stats.take_frame_gap_stats(at(start, 1_000));
        assert_eq!(gaps[0].intervals, 0);
    }

    #[test]
    fn pipeline_stages_are_counted_once_and_commits_measure_pending_time() {
        let stats = stats();
        let start = Instant::now();
        stats.set_frame_gap_tracking_enabled(true, 0, start);
        let frame = stats.frame(1_000, 1_000_000, start);
        frame.mark_stage(VideoFrameStage::Accepted, at(start, 5), 0.0);
        frame.mark_stage(VideoFrameStage::Accepted, at(start, 6), 0.0);
        frame.mark_stage(VideoFrameStage::Committed, at(start, 20), 1.5);

        let diagnostics = stats.take_diagnostics(at(start, 100)).unwrap();
        assert_eq!(
            diagnostics.pipeline.frames[VideoFrameStage::Received.index()],
            1
        );
        assert_eq!(
            diagnostics.pipeline.frames[VideoFrameStage::Accepted.index()],
            1
        );
        assert_eq!(
            diagnostics.pipeline.frames[VideoFrameStage::Committed.index()],
            1
        );
        assert_eq!(diagnostics.pipeline.commit_timing_samples, 1);
        assert!((diagnostics.pipeline.receive_to_commit_total_ms - 20.0).abs() < 0.001);
        assert_eq!(diagnostics.pipeline.drawable_wait_total_ms, 1.5);
        assert!((diagnostics.pipeline.receive_to_accept.average() - 5.0).abs() < 0.001);
        assert!((diagnostics.pipeline.pending_at_commit.average() - 15.0).abs() < 0.001);
        assert_eq!(diagnostics.window_ms, 100.0);
        assert!(!diagnostics.final_snapshot);

        // Taking diagnostics resets the pipeline counters and window.
        let diagnostics = stats.take_diagnostics(at(start, 150)).unwrap();
        assert_eq!(diagnostics.pipeline.frames, [0; VideoFrameStage::COUNT]);
        assert_eq!(diagnostics.window_ms, 50.0);
    }

    #[test]
    fn ticks_and_wakes_only_count_while_tracking() {
        let stats = stats();
        let start = Instant::now();
        stats.record_render_tick(Some(5.0));
        stats.record_scheduler_tick(3.0, 1);
        stats.record_frame_wake(2.0);
        assert!(stats.take_diagnostics(start).is_none());

        stats.set_frame_gap_tracking_enabled(true, 0, start);
        stats.record_render_tick(Some(f64::NAN));
        stats.record_render_tick(Some(-1.0));
        stats.record_scheduler_tick(f64::INFINITY, 9);
        stats.record_scheduler_tick(4.0, 2);
        stats.record_frame_wake(1.5);
        let diagnostics = stats.take_diagnostics(at(start, 10)).unwrap();
        assert_eq!(diagnostics.pipeline.render_ticks, 2);
        assert_eq!(diagnostics.pipeline.timer_late_samples, 1);
        assert_eq!(diagnostics.pipeline.timer_late_max_ms, 0.0);
        assert_eq!(diagnostics.pipeline.scheduler_ticks, 1);
        assert_eq!(diagnostics.pipeline.scheduler_skipped_deadlines, 2);
        assert!((diagnostics.pipeline.scheduler_late_total_ms - 4.0).abs() < 0.001);
        assert_eq!(diagnostics.pipeline.arrival_wakeups, 1);
        assert_eq!(diagnostics.pipeline.wake_queue_max_ms, 1.5);
    }

    #[test]
    fn out_of_order_arrivals_and_stale_stage_callbacks_are_ignored() {
        let stats = stats();
        let start = Instant::now();
        stats.set_frame_gap_tracking_enabled(true, 0, start);
        let first = stats.frame(1, 1_000, at(start, 100));
        let second = stats.frame(1, 1_000, at(start, 90));
        let _third = stats.frame(1, 1_000, at(start, 110));
        first.mark_stage(VideoFrameStage::Accepted, at(start, 110), 0.0);
        // A cached redraw of an older frame must not replace the newer slot.
        second.mark_stage(VideoFrameStage::Accepted, at(start, 120), 0.0);

        let diagnostics = stats.take_diagnostics(at(start, 200)).unwrap();
        assert_eq!(diagnostics.pipeline.arrival_out_of_order, 1);
        assert_eq!(
            diagnostics.pipeline.frames[VideoFrameStage::Accepted.index()],
            2
        );
        let intervals = diagnostics.pipeline.arrival_intervals;
        assert_eq!(intervals.samples, 1);
        assert!((intervals.total_ms - 10.0).abs() < 0.001);
    }

    #[test]
    fn disabling_or_resetting_reports_a_final_snapshot_and_invalidates_ids() {
        let stats = stats();
        let start = Instant::now();
        stats.set_frame_gap_tracking_enabled(true, 2, start);
        let old = stats.frame(1, 1_000, at(start, 10));
        old.mark_stage(VideoFrameStage::Accepted, at(start, 20), 0.0);

        let tail = stats.reset(at(start, 30)).expect("final tail");
        assert!(tail.final_snapshot);
        assert_eq!(tail.stream_index, 2);
        assert_eq!(tail.pipeline.frames[VideoFrameStage::Accepted.index()], 1);
        // Tracking is off after a reset, so late callbacks are not counted.
        old.mark_stage(VideoFrameStage::Presented, at(start, 40), 0.0);
        assert!(stats.take_diagnostics(at(start, 50)).is_none());
        old.mark_presented(at(start, 40));
        assert!(stats.get(at(start, 50)).is_none());
    }

    #[test]
    fn host_time_translation_rejects_implausible_ages() {
        let now = Instant::now();
        let translated = VideoLatencyFrame::from_host_time(10.0, 10.25, now).expect("valid");
        assert_eq!(translated, now - Duration::from_millis(250));
        for (event, host_now) in [(0.0, 1.0), (1.0, 0.5), (1.0, 7.0), (f64::NAN, 1.0)] {
            assert!(VideoLatencyFrame::from_host_time(event, host_now, now).is_none());
        }
    }
}
