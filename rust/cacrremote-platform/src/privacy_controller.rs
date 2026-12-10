//! `privacy/privacy_controller.*`: the host privacy-screen state machine.
//!
//! The controller owns the published [`PrivacyStatus`], serializes controller
//! commands and settings edits, and drives a [`PrivacyBackend`] on its own
//! thread exactly like the C++ worker: native enable and teardown can block for
//! seconds, while `snapshot`/`enable`/`disable` stay responsive. The macOS
//! backend (cover windows, input tap, display isolation) lives in the platform
//! unit.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cacrremote_wire::remote_action::{PrivacyState, PrivacyStatus};

pub const PRIVACY_CAPTURE_CHANGED: &str = "Capture changed; privacy screen is being turned off";

/// Text drawn on a live cover; `display_off` selects the isolated desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivacyScreenText {
    pub unlock_hint: String,
    pub locked_hint: String,
    pub allow_local_unlock: bool,
    pub black_screen: bool,
    pub display_off: bool,
}

impl Default for PrivacyScreenText {
    fn default() -> Self {
        Self {
            unlock_hint: "To turn off the privacy screen, press".into(),
            locked_hint: "Privacy screen is on. Local unlocking is disabled.".into(),
            allow_local_unlock: true,
            black_screen: false,
            display_off: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyCapabilities {
    pub overlay: bool,
    pub block_input: bool,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivacyHealth {
    pub failure: String,
    pub emergency_exit: bool,
    pub ready: bool,
}

impl Default for PrivacyHealth {
    fn default() -> Self {
        Self {
            failure: String::new(),
            emergency_exit: false,
            ready: true,
        }
    }
}

/// Native work behind the state machine. Every call runs on the controller
/// thread; `wake` is the only method other threads may call.
pub trait PrivacyBackend: Send + Sync {
    fn query(&self) -> PrivacyCapabilities {
        self.query_for_mode(false)
    }
    fn query_for_mode(&self, display_off: bool) -> PrivacyCapabilities;
    fn enable(&self, block_input: bool, text: &PrivacyScreenText) -> Result<(), String>;
    fn update_text(&self, _text: &PrivacyScreenText) {}
    fn recover(&self);
    fn is_recovered(&self) -> bool;
    fn recovery_pending(&self) -> bool {
        false
    }
    fn poll(&self) -> PrivacyHealth;
    /// Waits on native events and controller wakeups for at most `timeout`.
    fn wait_for_events(&self, timeout: Duration);
    fn wake(&self);
}

pub type Factory = Arc<dyn Fn() -> Option<Arc<dyn PrivacyBackend>> + Send + Sync>;

struct State {
    status: PrivacyStatus,
    text: PrivacyScreenText,
    text_pending: bool,
    quit: bool,
    enable_pending: bool,
    disable_pending: bool,
    block_requested: bool,
    automatic_enable: bool,
    resume_after_unlock: bool,
    capture_running: bool,
    preparing_display_off: bool,
    failure: String,
    started: Option<Instant>,
    last_capability_check: Option<Instant>,
}

impl State {
    fn new() -> Self {
        Self {
            status: PrivacyStatus {
                state: PrivacyState::Unsupported,
                reason: "Privacy screen is not available on this platform".into(),
                ..PrivacyStatus::default()
            },
            text: PrivacyScreenText::default(),
            text_pending: false,
            quit: false,
            enable_pending: false,
            disable_pending: false,
            block_requested: false,
            automatic_enable: false,
            resume_after_unlock: false,
            capture_running: false,
            preparing_display_off: false,
            failure: String::new(),
            started: None,
            last_capability_check: None,
        }
    }

    /// Bumps the revision and records the reason, as the C++ `SetState`.
    fn set_state(&mut self, state: PrivacyState, reason: &str) {
        self.status.state = state;
        self.status.remote_paused = false; // Wire compatibility; privacy never pauses a session.
        self.status.revision = self.status.revision.wrapping_add(1);
        let mut reason = reason.to_string();
        if reason.len() >= 256 {
            let mut end = 255;
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            reason.truncate(end);
        }
        self.status.reason = reason;
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.started
            .map(|started| now.saturating_duration_since(started))
            .unwrap_or_default()
    }
}

struct Shared {
    state: Mutex<State>,
    wakeup: Condvar,
    engaged: AtomicBool,
    display_off_frame: AtomicU64,
    /// Set by the worker so other threads can wake the native run loop.
    backend: Mutex<Option<Arc<dyn PrivacyBackend>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Wakes the backend run loop and the worker's condition variable.
    fn wake_locked(&self) {
        let backend = self
            .backend
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(backend) = backend {
            backend.wake();
        }
        self.wakeup.notify_all();
    }
}

pub struct PrivacyController {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl PrivacyController {
    pub fn new(factory: Factory) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::new()),
            wakeup: Condvar::new(),
            engaged: AtomicBool::new(false),
            display_off_frame: AtomicU64::new(0),
            backend: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || run(&worker_shared, factory));
        Self {
            shared,
            worker: Some(worker),
        }
    }

    pub fn snapshot(&self) -> PrivacyStatus {
        self.shared.lock().status.clone()
    }

    pub fn set_text(&self, text: PrivacyScreenText) {
        let mut state = self.shared.lock();
        if state.text == text {
            return;
        }
        if state.text.display_off != text.display_off && !self.engaged() {
            state.last_capability_check = None;
        }
        state.text = text;
        state.text_pending = true;
        self.shared.wake_locked();
    }

    pub fn enable(&self, block_input: bool, wait_for_recovery: bool) {
        let mut state = self.shared.lock();
        if state.quit {
            return;
        }
        if self.engaged() && !state.disable_pending {
            // Another controller may have restored privacy before this lock
            // arrived; acknowledge it so the caller does not wait for a
            // transition that will never happen.
            if wait_for_recovery {
                let (status, reason) = (state.status.state, state.status.reason.clone());
                state.set_state(status, &reason);
            }
            return;
        }
        if state.disable_pending && !wait_for_recovery {
            return;
        }
        if !state.status.supported || (block_input && !state.status.input_block_supported) {
            state.set_state(PrivacyState::Unsupported, "Privacy screen is unavailable");
            return;
        }
        self.shared.engaged.store(true, Ordering::Relaxed);
        state.block_requested = block_input;
        state.automatic_enable = false;
        state.resume_after_unlock = false;
        state.enable_pending = true;
        state.failure.clear();
        state.started = Some(Instant::now());
        state.set_state(PrivacyState::Starting, "Enabling privacy screen");
        self.shared.wake_locked();
    }

    pub fn enable_on_connection(&self) {
        let mut state = self.shared.lock();
        enable_on_connection_locked(&self.shared, &mut state);
    }

    pub fn disable(&self) {
        let mut state = self.shared.lock();
        disable_locked(&self.shared, &mut state);
    }

    pub fn disconnected(&self) {
        self.disable();
    }

    pub fn reject_command(&self, reason: &str) {
        let mut state = self.shared.lock();
        if state.disable_pending {
            state.failure = reason.to_string();
            state.set_state(PrivacyState::Failed, reason);
        } else if self.engaged() {
            // A rejected command must not remove an already working cover.
            let status = state.status.state;
            state.set_state(status, reason);
        } else {
            state.set_state(PrivacyState::Failed, reason);
        }
    }

    pub fn suspend_for_desktop(&self) {
        let mut state = self.shared.lock();
        if state.quit {
            return;
        }
        if state.automatic_enable {
            state.resume_after_unlock = true;
        }
        let reason = if state.automatic_enable {
            "Secure desktop or lock screen; automatic privacy will resume after desktop recovery"
        } else {
            "Secure desktop or lock screen; privacy screen will turn off"
        };
        fail_locked(&self.shared, &mut state, reason);
    }

    pub fn resume_after_desktop_recovery(&self) {
        let mut state = self.shared.lock();
        // Wait for the entire post-unlock restart, including display selection.
        if state.capture_running && state.resume_after_unlock && state.automatic_enable {
            enable_on_connection_locked(&self.shared, &mut state);
        }
    }

    pub fn cancel_automatic_resume(&self) {
        let mut state = self.shared.lock();
        state.resume_after_unlock = false;
        // Changing the setting cancels pending activation, but leaves an
        // already active cover under the explicit on/off controls.
        if state.automatic_enable && state.enable_pending {
            disable_locked(&self.shared, &mut state);
        }
        state.automatic_enable = false;
    }

    pub fn fail(&self, reason: &str) {
        let mut state = self.shared.lock();
        fail_locked(&self.shared, &mut state, reason);
    }

    pub fn engaged(&self) -> bool {
        self.shared.engaged.load(Ordering::Relaxed)
    }

    /// Includes automatic privacy suspended until the user desktop recovers.
    pub fn requested(&self) -> bool {
        let state = self.shared.lock();
        self.engaged() || (state.automatic_enable && state.resume_after_unlock)
    }

    pub fn preparing_display_off(&self) -> bool {
        if !self.engaged() {
            return false;
        }
        let state = self.shared.lock();
        state.status.state == PrivacyState::Starting
            && if state.enable_pending {
                state.text.display_off
            } else {
                state.preparing_display_off
            }
    }

    pub fn capture_changed(&self, running: bool) {
        let mut state = self.shared.lock();
        // Windows announces a stopped capture while preparing the first
        // session. Keep automatic privacy pending until capture starts, within
        // its deadline. Once capture was running or backend enable began, a
        // stop remains a fault.
        let waiting_for_initial_capture =
            state.automatic_enable && state.enable_pending && !state.capture_running;
        state.capture_running = running;
        if !running
            && !waiting_for_initial_capture
            && !(state.preparing_display_off && state.status.state == PrivacyState::Starting)
        {
            fail_locked(&self.shared, &mut state, PRIVACY_CAPTURE_CHANGED);
        }
        self.shared.wake_locked();
    }

    pub fn capture_display_lost(&self) {
        let mut state = self.shared.lock();
        state.capture_running = false;
        self.shared.wake_locked();
    }

    pub fn idle_capture_stopped(&self) {
        let mut state = self.shared.lock();
        // Stop() runs without the admission lock. Its final capture
        // notification may have interrupted the next controller's automatic
        // activation.
        if state.automatic_enable
            && !state.resume_after_unlock
            && !state.capture_running
            && state.failure == PRIVACY_CAPTURE_CHANGED
        {
            enable_on_connection_locked(&self.shared, &mut state);
        }
    }

    pub fn note_display_off_frame(&self) {
        self.note_host_display_off_frame(now_ms());
    }

    /// Keeps the largest tick seen; the host tick and the local clock are the
    /// same monotonic millisecond base.
    pub fn note_host_display_off_frame(&self, tick: u64) {
        let mut previous = self.shared.display_off_frame.load(Ordering::Relaxed);
        while tick > previous {
            match self.shared.display_off_frame.compare_exchange_weak(
                previous,
                tick,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => previous = current,
            }
        }
    }

    pub fn display_off_frame_time(&self) -> u64 {
        self.shared.display_off_frame.load(Ordering::Relaxed)
    }

    pub fn shutdown(&mut self) {
        {
            let mut state = self.shared.lock();
            state.quit = true;
            self.shared.wake_locked();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for PrivacyController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn enable_on_connection_locked(shared: &Shared, state: &mut State) {
    if state.quit || (shared.engaged.load(Ordering::Relaxed) && !state.disable_pending) {
        return;
    }
    // A reconnect may arrive before asynchronous AppKit recovery has completed.
    shared.engaged.store(true, Ordering::Relaxed);
    state.block_requested = true;
    state.automatic_enable = true;
    state.resume_after_unlock = false;
    state.enable_pending = true;
    state.failure.clear();
    state.started = Some(Instant::now());
    state.set_state(PrivacyState::Starting, "Enabling privacy on connection");
    shared.wake_locked();
}

fn disable_locked(shared: &Shared, state: &mut State) {
    // A suspended session is no longer engaged, but still has automatic intent.
    state.automatic_enable = false;
    state.resume_after_unlock = false;
    // Nothing to restore when privacy is already off and no cleanup is retrying.
    if state.quit || (!shared.engaged.load(Ordering::Relaxed) && !state.disable_pending) {
        return;
    }
    state.enable_pending = false;
    state.failure.clear();
    state.disable_pending = true;
    state.set_state(PrivacyState::Stopping, "Restoring local desktop and input");
    shared.wake_locked();
}

fn fail_locked(shared: &Shared, state: &mut State, reason: &str) {
    if !shared.engaged.load(Ordering::Relaxed) || state.disable_pending {
        return;
    }
    state.failure = reason.to_string();
    state.enable_pending = false;
    state.disable_pending = true;
    state.set_state(PrivacyState::Failed, reason);
    shared.wake_locked();
}

pub fn now_ms() -> u64 {
    use std::sync::OnceLock;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn run(shared: &Shared, factory: Factory) {
    let backend = factory();
    if let Some(backend) = backend.as_ref() {
        *shared
            .backend
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(backend));
    }
    let mut display_off = false;
    let mut black_screen = false;
    let mut isolated_since: Option<Instant> = None;
    let mut activation_tick = 0u64;
    loop {
        let mut state = shared.lock();
        if state.quit {
            break;
        }
        // Capability checks refresh every two seconds while privacy is off, so
        // a granted permission or completed cleanup publishes a retry.
        let capability_due = state.last_capability_check.map_or(true, |checked| {
            !shared.engaged.load(Ordering::Relaxed) && checked.elapsed() >= Duration::from_secs(2)
        });
        if capability_due {
            state.last_capability_check = Some(Instant::now());
            let text_display_off = state.text.display_off;
            drop(state);
            let caps = backend
                .as_ref()
                .map(|backend| backend.query_for_mode(text_display_off))
                .unwrap_or_default();
            state = shared.lock();
            if state.quit {
                break;
            }
            let changed = state.status.supported != caps.overlay
                || state.status.input_block_supported != caps.block_input;
            state.status.supported = caps.overlay;
            state.status.input_block_supported = caps.block_input;
            // Cleanup can finish and capture can recover without either
            // capability changing. Publish off so controllers can retry.
            let retry_ready = state.status.state == PrivacyState::Failed
                && state.capture_running
                && caps.overlay
                && (!state.block_requested || caps.block_input);
            if !shared.engaged.load(Ordering::Relaxed)
                && (changed || state.status.revision == 0 || retry_ready)
            {
                let next = if caps.overlay {
                    PrivacyState::Off
                } else {
                    PrivacyState::Unsupported
                };
                state.set_state(next, &caps.reason);
            }
        }
        if state.disable_pending {
            if let Some(backend) = backend.as_ref() {
                drop(state);
                backend.recover();
                state = shared.lock();
                if backend.recovery_pending() {
                    drop(state);
                    backend.wait_for_events(Duration::from_millis(25));
                    continue;
                }
            }
            state.preparing_display_off = false;
            state.disable_pending = false;
            let recovered = backend
                .as_ref()
                .map_or(true, |backend| backend.is_recovered());
            if !recovered {
                state.enable_pending = false;
                state.disable_pending = true; // Retry native cleanup without affecting the session.
                                              // Report the stuck cleanup once; every retry would otherwise
                                              // bump the revision and rebroadcast the status to controllers.
                if state.status.state != PrivacyState::Failed {
                    state.set_state(
                        PrivacyState::Failed,
                        "Could not release every privacy resource",
                    );
                }
            } else {
                state.status.overlay_active = false;
                state.status.input_blocked = false;
                if !state.enable_pending {
                    shared.engaged.store(false, Ordering::Relaxed);
                    let (next, reason) = if state.failure.is_empty() {
                        (PrivacyState::Off, "Privacy screen is off".to_string())
                    } else {
                        (PrivacyState::Failed, state.failure.clone())
                    };
                    state.set_state(next, &reason);
                }
            }
        }
        if state.enable_pending && !state.disable_pending {
            let text_display_off = state.text.display_off;
            drop(state);
            let caps = backend
                .as_ref()
                .map(|backend| backend.query_for_mode(text_display_off))
                .unwrap_or_default();
            state = shared.lock();
            if state.quit {
                break;
            }
            if !state.enable_pending || state.disable_pending {
                continue;
            }
            state.status.supported = caps.overlay;
            state.status.input_block_supported = caps.block_input;
            let now = Instant::now();
            if !caps.overlay || (state.block_requested && !caps.block_input) {
                let reason = format!("Privacy screen unavailable: {}", caps.reason);
                fail_locked(shared, &mut state, &reason);
            } else if !state.capture_running {
                if !state.automatic_enable || state.elapsed(now) > Duration::from_secs(10) {
                    fail_locked(
                        shared,
                        &mut state,
                        "No desktop capture available for privacy screen",
                    );
                }
            } else {
                state.enable_pending = false;
                let block_input = state.block_requested;
                let text = state.text.clone();
                display_off = text.display_off;
                black_screen = text.black_screen;
                state.preparing_display_off = display_off;
                activation_tick = now_ms();
                isolated_since = None;
                drop(state);
                let enabled = backend
                    .as_ref()
                    .map(|backend| backend.enable(block_input, &text))
                    .unwrap_or_else(|| Err("Privacy backend unavailable".to_string()));
                state = shared.lock();
                if state.quit {
                    break;
                }
                match enabled {
                    // No-op if a disable arrived meanwhile; that path recovers anyway.
                    Err(error) => fail_locked(shared, &mut state, &error),
                    Ok(()) => {
                        state.status.overlay_active = true;
                        state.status.input_blocked = block_input;
                        state.started = Some(Instant::now());
                    }
                }
            }
        }
        if state.text_pending {
            if let Some(backend) = backend.as_ref() {
                let mut text = state.text.clone();
                // Switching physical outputs takes effect on the next
                // activation. Keep the current cover style while applying live
                // unlock and language edits.
                if state.status.overlay_active && text.display_off != display_off {
                    text.display_off = display_off;
                    text.black_screen = black_screen;
                } else {
                    black_screen = text.black_screen;
                }
                state.text_pending = false;
                drop(state);
                backend.update_text(&text);
                state = shared.lock();
                if state.quit {
                    break;
                }
            }
        }
        let monitoring = shared.engaged.load(Ordering::Relaxed) && !state.disable_pending;
        drop(state);
        let health = backend
            .as_ref()
            .map(|backend| backend.poll())
            .unwrap_or_default();
        state = shared.lock();
        if state.quit {
            break;
        }
        if monitoring && shared.engaged.load(Ordering::Relaxed) && !state.disable_pending {
            let now = Instant::now();
            if health.emergency_exit && state.text.allow_local_unlock {
                state.status.local_unlock_revision =
                    state.status.local_unlock_revision.wrapping_add(1);
                state.automatic_enable = false;
                state.resume_after_unlock = false;
                state.failure.clear();
                state.enable_pending = false;
                state.disable_pending = true;
                state.set_state(
                    PrivacyState::Stopping,
                    "Local shortcut: restoring desktop and input",
                );
            } else if !health.failure.is_empty() {
                fail_locked(shared, &mut state, &health.failure);
            } else if !state.enable_pending && state.status.state == PrivacyState::Starting {
                if display_off && health.ready && isolated_since.is_none() {
                    isolated_since = Some(now);
                }
                let frame_ready =
                    shared.display_off_frame.load(Ordering::Relaxed) > activation_tick;
                if health.ready && (!display_off || frame_ready) {
                    state.set_state(PrivacyState::On, "Privacy screen is on");
                } else if isolated_since.is_some_and(|since| {
                    now.saturating_duration_since(since) > Duration::from_secs(10)
                }) {
                    fail_locked(
                        shared,
                        &mut state,
                        "No captured frame from the isolated desktop",
                    );
                } else {
                    let limit = if display_off {
                        Duration::from_secs(150)
                    } else {
                        Duration::from_secs(3)
                    };
                    if state.elapsed(now) > limit {
                        fail_locked(shared, &mut state, "Privacy screen did not become ready");
                    }
                }
            }
        }
        if let Some(backend) = backend.as_ref() {
            let timeout = if shared.engaged.load(Ordering::Relaxed) || state.disable_pending {
                Duration::from_millis(25)
            } else {
                Duration::from_millis(2000)
            };
            drop(state);
            backend.wait_for_events(timeout);
            state = shared.lock();
            if state.quit {
                break;
            }
        } else {
            while !state.quit && !state.enable_pending && !state.disable_pending {
                state = shared
                    .wakeup
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.quit {
                break;
            }
        }
    }
    if let Some(backend) = backend {
        backend.recover();
        *shared
            .backend
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[derive(Default)]
    struct FakeState {
        caps: PrivacyCapabilities,
        enable_error: Option<String>,
        recovery_pending: bool,
        hold_recovery: bool,
        recovered: bool,
        ready: bool,
        failure: String,
        emergency_exit: bool,
        enabled: bool,
        text: PrivacyScreenText,
        enabled_with_input_block: bool,
        enables: usize,
        recovers: usize,
        updates: usize,
    }

    struct FakeBackend {
        state: Mutex<FakeState>,
        wake_calls: AtomicUsize,
    }

    impl FakeBackend {
        fn new(caps: PrivacyCapabilities) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(FakeState {
                    caps,
                    recovered: true,
                    ready: true,
                    ..FakeState::default()
                }),
                wake_calls: AtomicUsize::new(0),
            })
        }

        fn state(&self) -> MutexGuard<'_, FakeState> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    impl PrivacyBackend for FakeBackend {
        fn query_for_mode(&self, _display_off: bool) -> PrivacyCapabilities {
            self.state().caps.clone()
        }

        fn enable(&self, block_input: bool, text: &PrivacyScreenText) -> Result<(), String> {
            let mut state = self.state();
            state.enables += 1;
            if let Some(error) = state.enable_error.clone() {
                return Err(error);
            }
            state.enabled = true;
            state.enabled_with_input_block = block_input;
            state.text = text.clone();
            state.recovered = false;
            Ok(())
        }

        fn update_text(&self, text: &PrivacyScreenText) {
            let mut state = self.state();
            state.updates += 1;
            state.text = text.clone();
        }

        fn recover(&self) {
            let mut state = self.state();
            state.recovers += 1;
            state.enabled = false;
            state.recovered = true;
            state.recovery_pending = state.hold_recovery;
        }

        fn is_recovered(&self) -> bool {
            self.state().recovered
        }

        fn recovery_pending(&self) -> bool {
            self.state().recovery_pending
        }

        fn poll(&self) -> PrivacyHealth {
            let state = self.state();
            PrivacyHealth {
                failure: state.failure.clone(),
                emergency_exit: state.emergency_exit,
                ready: state.ready,
            }
        }

        fn wait_for_events(&self, _timeout: Duration) {
            thread::sleep(Duration::from_millis(1));
        }

        fn wake(&self) {
            self.wake_calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn overlay_caps() -> PrivacyCapabilities {
        PrivacyCapabilities {
            overlay: true,
            block_input: true,
            reason: "available".into(),
        }
    }

    fn controller(backend: &Arc<FakeBackend>) -> PrivacyController {
        let backend = Arc::clone(backend);
        PrivacyController::new(Arc::new(move || {
            Some(Arc::clone(&backend) as Arc<dyn PrivacyBackend>)
        }))
    }

    fn wait_for(controller: &PrivacyController, state: PrivacyState) -> PrivacyStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = controller.snapshot();
            if status.state == state {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "privacy never reached {state:?}: {status:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn publishes_capability_until_capture_turns_privacy_on() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        let status = wait_for(&controller, PrivacyState::Off);
        assert!(status.supported);
        assert!(status.input_block_supported);
        assert_eq!(status.reason, "available");

        // Without capture the explicit request fails instead of hanging.
        controller.enable(true, false);
        let status = wait_for(&controller, PrivacyState::Failed);
        assert_eq!(
            status.reason,
            "No desktop capture available for privacy screen"
        );
        assert!(!status.overlay_active);
    }

    #[test]
    fn enable_with_capture_reports_on_and_disable_recovers() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.enable(true, false);
        let status = wait_for(&controller, PrivacyState::On);
        assert!(status.overlay_active);
        assert!(status.input_blocked);
        assert_eq!(status.reason, "Privacy screen is on");
        {
            let state = backend.state();
            assert!(state.enabled);
            assert!(state.enabled_with_input_block);
        }
        controller.disable();
        let status = wait_for(&controller, PrivacyState::Off);
        assert!(!status.overlay_active);
        assert!(!controller.engaged());
        assert!(backend.state().recovers >= 1);
    }

    #[test]
    fn local_unlock_shortcut_reports_stopping_and_recovers() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.enable(false, false);
        wait_for(&controller, PrivacyState::On);
        backend.state().emergency_exit = true;
        backend.state().hold_recovery = true;
        // Recovery is asynchronous on macOS; hold it so the stopping state is
        // observable, then let cleanup finish.
        let status = wait_for(&controller, PrivacyState::Stopping);
        assert_eq!(status.local_unlock_revision, 1);
        assert!(status.reason.starts_with("Local shortcut"));
        backend.state().hold_recovery = false;
        let status = wait_for(&controller, PrivacyState::Off);
        assert_eq!(status.reason, "Privacy screen is off");
        assert_eq!(status.local_unlock_revision, 1);
    }

    #[test]
    fn capture_loss_fails_a_live_privacy_screen() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.enable(true, false);
        wait_for(&controller, PrivacyState::On);
        controller.capture_changed(false);
        let status = wait_for(&controller, PrivacyState::Failed);
        assert_eq!(status.reason, PRIVACY_CAPTURE_CHANGED);
        let deadline = Instant::now() + Duration::from_secs(2);
        while controller.engaged() {
            assert!(Instant::now() < deadline, "privacy never recovered");
            thread::sleep(Duration::from_millis(5));
        }
        let status = controller.snapshot();
        assert_eq!(status.state, PrivacyState::Failed);
        assert!(!status.overlay_active);
    }

    #[test]
    fn automatic_enable_waits_for_capture_and_can_be_cancelled() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.enable_on_connection();
        assert!(controller.requested());
        // The initial capture stop is expected while the session starts.
        controller.capture_changed(false);
        assert_eq!(controller.snapshot().state, PrivacyState::Starting);
        controller.capture_changed(true);
        wait_for(&controller, PrivacyState::On);
        // Cancelling the automatic intent leaves a live cover under the
        // explicit on/off controls, as the C++ controller does.
        controller.cancel_automatic_resume();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(controller.snapshot().state, PrivacyState::On);
        controller.disable();
        wait_for(&controller, PrivacyState::Off);
    }

    #[test]
    fn display_off_mode_requires_an_isolated_desktop_frame() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.set_text(PrivacyScreenText {
            display_off: true,
            ..PrivacyScreenText::default()
        });
        controller.enable(true, false);
        // Capabilities are re-queried for display-off mode before enabling;
        // the fake reports the same overlay, and readiness waits for a frame.
        thread::sleep(Duration::from_millis(50));
        assert_ne!(controller.snapshot().state, PrivacyState::On);
        thread::sleep(Duration::from_millis(5));
        controller.note_display_off_frame();
        wait_for(&controller, PrivacyState::On);
    }

    #[test]
    fn rejected_commands_keep_a_working_cover() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.reject_command("not allowed");
        let status = wait_for(&controller, PrivacyState::Failed);
        assert_eq!(status.reason, "not allowed");

        controller.capture_changed(true);
        controller.enable(true, false);
        wait_for(&controller, PrivacyState::On);
        let revision = controller.snapshot().revision;
        controller.reject_command("locked setting");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let status = controller.snapshot();
            if status.revision > revision && status.reason == "locked setting" {
                assert_eq!(status.state, PrivacyState::On);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "reason never updated: {status:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn background_text_edits_reach_a_live_cover() {
        let backend = FakeBackend::new(overlay_caps());
        let controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.enable(false, false);
        wait_for(&controller, PrivacyState::On);
        controller.set_text(PrivacyScreenText {
            unlock_hint: "按这里解除".into(),
            allow_local_unlock: false,
            ..PrivacyScreenText::default()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if backend.state().text.unlock_hint == "按这里解除" {
                assert!(!backend.state().text.allow_local_unlock);
                break;
            }
            assert!(Instant::now() < deadline, "text was never applied");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(backend.state().updates >= 1);
    }

    #[test]
    fn shutdown_recovers_the_backend() {
        let backend = FakeBackend::new(overlay_caps());
        let mut controller = controller(&backend);
        wait_for(&controller, PrivacyState::Off);
        controller.capture_changed(true);
        controller.enable(true, false);
        wait_for(&controller, PrivacyState::On);
        controller.shutdown();
        assert!(backend.state().recovers >= 1);
        assert!(!backend.state().enabled);
    }
}
