//! System-audio capture controller, from `apps/desktop/src/speaker_capturer`.
//!
//! Platform capturers push 48 kHz mono S16 PCM. The worker serializes start,
//! health checks and stop away from the host loop, keeps the newest 80 ms of
//! audio and hands the sink 480-sample (10 ms) frames. Start failures retry
//! with backoff; a silently stopped capture is restarted.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// MiniRTC sends 10 ms of 48 kHz mono S16 per call.
pub const FRAME_SAMPLES: usize = 480;
const QUEUE_SAMPLES: usize = 8 * FRAME_SAMPLES;

pub type SpeakerSink = Box<dyn FnMut(&[i16]) + Send + 'static>;

/// A platform backend; the worker creates, uses and drops it on one thread.
pub trait SpeakerCapturer {
    /// Starts delivering PCM to `sink`. The sink may be called from a native
    /// callback thread.
    fn start(&mut self, sink: SpeakerSink) -> bool;
    fn is_running(&self) -> bool;
    fn stop(&mut self);
    /// Configured before `start`, never during capture: suppress the host's
    /// own playback while a controller listens.
    fn set_mute_local_output(&mut self, _mute: bool) {}
}

pub type SpeakerFactory = Arc<dyn Fn() -> Option<Box<dyn SpeakerCapturer>> + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_delay: Duration,
    pub health_interval: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay: Duration::from_secs(1),
            health_interval: Duration::from_millis(100),
        }
    }
}

struct Inner {
    factory: SpeakerFactory,
    sink: Arc<Mutex<SpeakerSink>>,
    enabled: bool,
    shutdown: bool,
    mute_local_output: bool,
    mute_failed: bool,
    generation: u64,
    callback_attempt: u64,
    queue: VecDeque<i16>,
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
    running: AtomicBool,
    policy: RetryPolicy,
}

fn lock(shared: &Shared) -> MutexGuard<'_, Inner> {
    shared
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cancelled(inner: &Inner, generation: u64) -> bool {
    inner.shutdown || !inner.enabled || inner.generation != generation
}

impl Shared {
    /// Native callbacks enqueue; a full queue drops the oldest audio.
    fn push(self: &Arc<Self>, data: &[i16], generation: u64, attempt: u64) {
        let mut inner = lock(self);
        if inner.shutdown || inner.generation != generation || inner.callback_attempt != attempt {
            return;
        }
        let had_frame = inner.queue.len() >= FRAME_SAMPLES;
        let keep_from = data.len().saturating_sub(QUEUE_SAMPLES);
        for &sample in &data[keep_from..] {
            if inner.queue.len() == QUEUE_SAMPLES {
                inner.queue.pop_front();
            }
            inner.queue.push_back(sample);
        }
        if !had_frame && inner.queue.len() >= FRAME_SAMPLES {
            self.wake.notify_all();
        }
    }
}

/// The backend for this platform, or `None` where capture is not ported yet.
pub fn platform_speaker() -> Option<Box<dyn SpeakerCapturer>> {
    #[cfg(target_os = "macos")]
    {
        Some(Box::new(crate::macos_speaker::MacSpeakerCapturer::new()))
    }
    #[cfg(target_os = "windows")]
    {
        Some(Box::new(
            crate::windows_speaker::WindowsSpeakerCapturer::new(),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Whether this platform can capture while muting the host's own playback.
pub fn platform_supports_muted_output() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::macos_speaker::muted_output_supported()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Owns the capture worker; dropping it stops capture first.
pub struct SpeakerCaptureController {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    done: mpsc::Receiver<()>,
}

impl SpeakerCaptureController {
    pub fn new(factory: SpeakerFactory, sink: SpeakerSink) -> Self {
        Self::with_policy(factory, sink, RetryPolicy::default())
    }

    pub fn with_policy(factory: SpeakerFactory, sink: SpeakerSink, policy: RetryPolicy) -> Self {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                factory,
                sink: Arc::new(Mutex::new(sink)),
                enabled: false,
                shutdown: false,
                mute_local_output: false,
                mute_failed: false,
                generation: 0,
                callback_attempt: 0,
                queue: VecDeque::new(),
            }),
            wake: Condvar::new(),
            running: AtomicBool::new(false),
            policy: RetryPolicy {
                max_attempts: policy.max_attempts.max(1),
                ..policy
            },
        });
        let (sender, done) = mpsc::channel();
        let worker = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                run(&shared);
                let _ = sender.send(());
            })
        };
        Self {
            shared,
            worker: Some(worker),
            done,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut inner = lock(&self.shared);
        if inner.shutdown || inner.enabled == enabled {
            return;
        }
        inner.enabled = enabled;
        inner.mute_failed = false;
        inner.generation += 1;
        if !enabled {
            self.shared.running.store(false, Ordering::Relaxed);
        }
        self.shared.wake.notify_all();
    }

    /// Restarts capture with the new output mode; the old backend restores the
    /// host's playback as it stops.
    pub fn set_mute_local_output(&self, mute: bool) {
        let mut inner = lock(&self.shared);
        if inner.shutdown || inner.mute_local_output == mute {
            return;
        }
        inner.mute_local_output = mute;
        inner.mute_failed = false;
        inner.generation += 1;
        self.shared.wake.notify_all();
    }

    /// Takes a failed muted capture once, for the host to report.
    pub fn take_mute_failure(&self) -> bool {
        let mut inner = lock(&self.shared);
        std::mem::take(&mut inner.mute_failed)
    }

    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Relaxed)
    }

    pub fn shutdown(&mut self) {
        {
            let mut inner = lock(&self.shared);
            if inner.shutdown {
                return;
            }
            inner.shutdown = true;
            inner.enabled = false;
            inner.queue.clear();
            self.shared.wake.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            // A native stop can block; the worker is detached after the grace
            // period instead of delaying process exit.
            let _ = self.done.recv_timeout(Duration::from_secs(5));
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for SpeakerCaptureController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(shared: &Arc<Shared>) {
    let mut inner = lock(shared);
    while !inner.shutdown {
        inner = shared
            .wake
            .wait_while(inner, |inner| !inner.shutdown && !inner.enabled)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.shutdown {
            break;
        }
        let generation = inner.generation;
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            if cancelled(&inner, generation) {
                break;
            }
            let attempt_id = {
                inner.callback_attempt += 1;
                inner.callback_attempt
            };
            let mute = inner.mute_local_output;
            let factory = Arc::clone(&inner.factory);
            drop(inner);
            let mut capturer = factory();
            let started = capturer.as_mut().is_some_and(|capturer| {
                capturer.set_mute_local_output(mute);
                let shared = Arc::clone(shared);
                capturer.start(Box::new(move |data| {
                    shared.push(data, generation, attempt_id)
                }))
            });
            inner = lock(shared);
            if started && !cancelled(&inner, generation) {
                inner.callback_attempt = attempt_id;
                shared.running.store(true, Ordering::Relaxed);
                inner =
                    capture_until_stopped(inner, shared, &mut capturer, generation, &mut attempt);
                shared.running.store(false, Ordering::Relaxed);
            }
            inner.callback_attempt = 0;
            inner.queue.clear();
            drop(inner);
            if let Some(capturer) = capturer.as_mut() {
                capturer.stop();
            }
            drop(capturer);
            inner = lock(shared);
            if cancelled(&inner, generation) {
                break;
            }
            if attempt >= shared.policy.max_attempts {
                // Stay disabled until the viewer toggles audio again.
                inner.enabled = false;
                inner.mute_failed = mute;
                shared.wake.notify_all();
                inner = shared
                    .wake
                    .wait_while(inner, |inner| !inner.shutdown && !inner.enabled)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                break;
            }
            let delay = shared.policy.initial_delay * (1u32 << (attempt - 1).min(5));
            let (guard, _) = shared
                .wake
                .wait_timeout_while(inner, delay, |inner| !cancelled(inner, generation))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner = guard;
            if cancelled(&inner, generation) {
                break;
            }
        }
    }
}

/// Delivers frames and watches the backend until it stops or is cancelled.
/// Takes the lock and returns it so the caller keeps a single guard variable.
fn capture_until_stopped<'a>(
    mut inner: MutexGuard<'a, Inner>,
    shared: &'a Arc<Shared>,
    capturer: &mut Option<Box<dyn SpeakerCapturer>>,
    generation: u64,
    attempt: &mut u32,
) -> MutexGuard<'a, Inner> {
    let mut stable_after = Instant::now() + shared.policy.initial_delay;
    let mut next_check = Instant::now() + shared.policy.health_interval;
    loop {
        let wait = next_check.saturating_duration_since(Instant::now());
        let (guard, _) = shared
            .wake
            .wait_timeout_while(inner, wait, |inner| {
                !cancelled(inner, generation) && inner.queue.len() < FRAME_SAMPLES
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner = guard;
        if cancelled(&inner, generation) {
            return inner;
        }
        let now = Instant::now();
        if now >= next_check {
            // A backend that reports stopped must be recreated.
            drop(inner);
            let healthy = capturer
                .as_ref()
                .is_some_and(|capturer| capturer.is_running());
            inner = lock(shared);
            if !healthy {
                return inner;
            }
            if now >= stable_after {
                *attempt = 1;
            }
            next_check = now + shared.policy.health_interval;
            stable_after = stable_after.max(now);
            continue;
        }
        if inner.queue.len() >= FRAME_SAMPLES {
            let frame: Vec<i16> = inner.queue.drain(..FRAME_SAMPLES).collect();
            let sink = Arc::clone(&inner.sink);
            drop(inner);
            {
                let mut sink = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                (*sink)(&frame);
            }
            inner = lock(shared);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct FakeState {
        sink: Mutex<Option<SpeakerSink>>,
        running: AtomicBool,
        starts: AtomicUsize,
        stopped: AtomicUsize,
        fail_starts: AtomicUsize,
        mute: AtomicBool,
    }

    struct FakeCapturer {
        state: Arc<FakeState>,
    }

    impl SpeakerCapturer for FakeCapturer {
        fn start(&mut self, sink: SpeakerSink) -> bool {
            if self
                .state
                .fail_starts
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
            {
                return false;
            }
            *self
                .state
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
            self.state.running.store(true, Ordering::Relaxed);
            self.state.starts.fetch_add(1, Ordering::Relaxed);
            true
        }

        fn is_running(&self) -> bool {
            self.state.running.load(Ordering::Relaxed)
        }

        fn stop(&mut self) {
            self.state.running.store(false, Ordering::Relaxed);
            self.state.stopped.fetch_add(1, Ordering::Relaxed);
            self.state
                .sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }

        fn set_mute_local_output(&mut self, mute: bool) {
            self.state.mute.store(mute, Ordering::Relaxed);
        }
    }

    fn fake() -> (Arc<FakeState>, SpeakerFactory) {
        let state = Arc::new(FakeState::default());
        let factory_state = Arc::clone(&state);
        let factory: SpeakerFactory = Arc::new(move || {
            Some(Box::new(FakeCapturer {
                state: Arc::clone(&factory_state),
            }) as Box<dyn SpeakerCapturer>)
        });
        (state, factory)
    }

    fn fast_policy() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 3,
            initial_delay: Duration::from_millis(20),
            health_interval: Duration::from_millis(10),
        }
    }

    /// Calls the installed fake sink with samples the backend would deliver.
    fn feed(state: &FakeState, samples: &[i16]) {
        let mut sink = state
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sink) = sink.as_mut() {
            sink(samples);
        }
    }

    fn wait_until(condition: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn start_capture(
        state: &FakeState,
        factory: SpeakerFactory,
    ) -> (SpeakerCaptureController, mpsc::Receiver<Vec<i16>>) {
        let (sender, receiver) = mpsc::channel();
        let controller = SpeakerCaptureController::with_policy(
            factory,
            Box::new(move |frame: &[i16]| {
                let _ = sender.send(frame.to_vec());
            }),
            fast_policy(),
        );
        controller.set_enabled(true);
        assert!(
            wait_until(|| state.starts.load(Ordering::Relaxed) > 0
                && state
                    .sink
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .is_some()),
            "capture did not start"
        );
        (controller, receiver)
    }

    #[test]
    fn frames_are_delivered_in_ten_millisecond_slices() {
        let (state, factory) = fake();
        let (mut controller, frames) = start_capture(&state, factory);
        feed(&state, &vec![7i16; FRAME_SAMPLES]);
        assert_eq!(
            frames.recv_timeout(Duration::from_secs(2)).unwrap(),
            vec![7i16; FRAME_SAMPLES]
        );

        // A partial frame waits for the rest; the queue keeps the tail.
        feed(&state, &vec![2i16; 600]);
        assert_eq!(
            frames.recv_timeout(Duration::from_secs(2)).unwrap(),
            vec![2i16; FRAME_SAMPLES]
        );
        feed(&state, &vec![3i16; 360]);
        assert_eq!(
            frames.recv_timeout(Duration::from_secs(2)).unwrap(),
            vec![2i16; 120]
                .into_iter()
                .chain(vec![3i16; 360])
                .collect::<Vec<_>>()
        );
        controller.shutdown();
    }

    #[test]
    fn a_failed_start_retries_before_delivering() {
        let (state, factory) = fake();
        state.fail_starts.store(1, Ordering::Relaxed);
        let (mut controller, frames) = start_capture(&state, factory);
        feed(&state, &vec![5i16; FRAME_SAMPLES]);
        assert_eq!(
            frames.recv_timeout(Duration::from_secs(2)).unwrap(),
            vec![5i16; FRAME_SAMPLES]
        );
        assert_eq!(state.starts.load(Ordering::Relaxed), 1);
        controller.shutdown();
    }

    #[test]
    fn disabling_stops_capture_and_delivery() {
        let (state, factory) = fake();
        let (mut controller, frames) = start_capture(&state, factory);
        controller.set_enabled(false);
        assert!(wait_until(|| !state.running.load(Ordering::Relaxed)));
        assert!(wait_until(|| state.stopped.load(Ordering::Relaxed) > 0));
        assert!(frames.recv_timeout(Duration::from_millis(100)).is_err());
        controller.shutdown();
    }

    #[test]
    fn changing_the_mute_mode_restarts_capture() {
        let (state, factory) = fake();
        let (mut controller, _frames) = start_capture(&state, factory);
        assert!(!state.mute.load(Ordering::Relaxed));
        let starts = state.starts.load(Ordering::Relaxed);

        controller.set_mute_local_output(true);
        assert!(wait_until(
            || state.starts.load(Ordering::Relaxed) > starts && state.mute.load(Ordering::Relaxed)
        ));
        assert!(state.stopped.load(Ordering::Relaxed) >= 1);
        controller.shutdown();
    }

    #[test]
    fn a_muted_capture_that_never_starts_reports_the_failure() {
        let (state, factory) = fake();
        state.fail_starts.store(3, Ordering::Relaxed);
        let mut controller =
            SpeakerCaptureController::with_policy(factory, Box::new(|_: &[i16]| {}), fast_policy());
        controller.set_mute_local_output(true);
        controller.set_enabled(true);
        assert!(wait_until(|| controller.take_mute_failure()));
        controller.shutdown();
    }

    #[test]
    fn shutdown_stops_the_worker() {
        let (state, factory) = fake();
        let (mut controller, _frames) = start_capture(&state, factory);
        controller.shutdown();
        assert!(!state.running.load(Ordering::Relaxed));
        assert!(controller.worker.is_none());
    }
}
