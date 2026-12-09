//! LAN authentication throttles, from `network/lan/lan_auth_limiter.*`.
//!
//! Failure budgets are keyed by transport peer IP and credential target, never
//! by connection handle. Verification runs outside the lock, but its
//! reservation counts against the limit so concurrent guesses cannot exceed it.

use std::any::Any;
use std::collections::HashMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const SOURCE_FAILURES: usize = 20;
pub const TARGET_FAILURES: usize = 5;
/// Per dimension.
pub const MAX_ENTRIES: usize = 16_384;
pub const WINDOW: Duration = Duration::from_secs(900);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

type Clock = Box<dyn Fn() -> Instant + Send + Sync>;
type PanicPayload = Box<dyn Any + Send + 'static>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyResult {
    pub authenticated: bool,
    /// Positive only when verification was not attempted.
    pub retry_after: i32,
}

struct Failures {
    count: usize,
    pending: usize,
    expires: Instant,
}

#[derive(Default)]
struct State {
    sources: HashMap<String, Failures>,
    targets: HashMap<String, Failures>,
    next_cleanup: Option<Instant>,
}

pub struct DeviceAuthLimiter {
    clock: Clock,
    source_failure_limit: usize,
    target_failure_limit: usize,
    state: Mutex<State>,
}

impl DeviceAuthLimiter {
    /// Zero limits are rejected the way the original constructor throws.
    pub fn new() -> Result<Self, &'static str> {
        Self::with_limits(SOURCE_FAILURES, TARGET_FAILURES)
    }

    pub fn with_limits(source: usize, target: usize) -> Result<Self, &'static str> {
        Self::with_clock(Box::new(Instant::now), source, target)
    }

    pub fn with_clock(
        clock: Clock,
        source_failure_limit: usize,
        target_failure_limit: usize,
    ) -> Result<Self, &'static str> {
        if source_failure_limit == 0 || target_failure_limit == 0 {
            return Err("Authentication failure limits must be positive");
        }
        Ok(Self {
            clock,
            source_failure_limit,
            target_failure_limit,
            state: Mutex::new(State::default()),
        })
    }

    pub fn verify<F>(
        &self,
        source: &str,
        target: &str,
        verify: F,
    ) -> Result<VerifyResult, PanicPayload>
    where
        F: FnOnce() -> bool,
    {
        {
            // Reserve both budgets atomically, then release the lock for hashing.
            let mut state = self.lock();
            let now = (self.clock)();
            if state.next_cleanup.map_or(true, |next| now >= next) {
                prune(&mut state.sources, now);
                prune(&mut state.targets, now);
                state.next_cleanup = Some(now + CLEANUP_INTERVAL);
            }
            let source_key = if source.is_empty() { "unknown" } else { source };
            let source_retry = retry(
                &mut state.sources,
                source_key,
                self.source_failure_limit,
                now,
            );
            let target_retry = retry(&mut state.targets, target, self.target_failure_limit, now);
            let retry_after = source_retry.max(target_retry);
            if retry_after > 0 {
                return Ok(VerifyResult {
                    authenticated: false,
                    retry_after,
                });
            }
            // Floods of new keys must not evict live lockouts.
            if (!state.sources.contains_key(source_key) && state.sources.len() >= MAX_ENTRIES)
                || (!state.targets.contains_key(target) && state.targets.len() >= MAX_ENTRIES)
            {
                return Ok(VerifyResult {
                    authenticated: false,
                    retry_after: WINDOW.as_secs() as i32,
                });
            }
            reserve(&mut state.sources, source_key, now);
            reserve(&mut state.targets, target, now);
        }
        let outcome = catch_unwind(AssertUnwindSafe(verify));
        let authenticated = match &outcome {
            Ok(authenticated) => *authenticated,
            Err(_) => false,
        };
        {
            let mut state = self.lock();
            let finished = (self.clock)();
            finish(
                &mut state.sources,
                source_key_for(source),
                self.source_failure_limit,
                finished,
                authenticated,
            );
            finish(
                &mut state.targets,
                target,
                self.target_failure_limit,
                finished,
                authenticated,
            );
        }
        match outcome {
            Ok(authenticated) => Ok(VerifyResult {
                authenticated,
                retry_after: 0,
            }),
            Err(payload) => resume_unwind(payload),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // INFALLIBLE: no code panics while holding this lock.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn source_key_for(source: &str) -> &str {
    if source.is_empty() {
        "unknown"
    } else {
        source
    }
}

fn prune(buckets: &mut HashMap<String, Failures>, now: Instant) {
    buckets.retain(|_, bucket| bucket.expires > now || bucket.pending > 0);
}

fn retry(buckets: &mut HashMap<String, Failures>, key: &str, limit: usize, now: Instant) -> i32 {
    let Some(bucket) = buckets.get_mut(key) else {
        return 0;
    };
    if bucket.expires <= now {
        bucket.count = 0;
        bucket.expires = now + WINDOW;
    }
    if bucket.count < limit {
        return if bucket.count + bucket.pending >= limit {
            1
        } else {
            0
        };
    }
    ceil_seconds(bucket.expires.saturating_duration_since(now))
}

fn reserve(buckets: &mut HashMap<String, Failures>, key: &str, now: Instant) {
    let bucket = buckets.entry(key.to_string()).or_insert(Failures {
        count: 0,
        pending: 0,
        expires: now + WINDOW,
    });
    bucket.pending += 1;
}

fn finish(
    buckets: &mut HashMap<String, Failures>,
    key: &str,
    limit: usize,
    finished: Instant,
    authenticated: bool,
) {
    let Some(bucket) = buckets.get_mut(key) else {
        return;
    };
    bucket.pending = bucket.pending.saturating_sub(1);
    if bucket.expires <= finished {
        bucket.count = 0;
        bucket.expires = finished + WINDOW;
    }
    // The reservation already owns this bucket; blocked requests do not
    // extend the cooldown.
    if !authenticated {
        bucket.count += 1;
        if bucket.count == limit {
            bucket.expires = finished + WINDOW;
        }
    }
    if bucket.count == 0 && bucket.pending == 0 {
        buckets.remove(key);
    }
}

fn ceil_seconds(duration: Duration) -> i32 {
    let seconds = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
    i32::try_from(seconds).unwrap_or(i32::MAX)
}

struct Window {
    count: usize,
    expires: Instant,
}

#[derive(Default)]
struct WorkState {
    sources: HashMap<String, Window>,
    next_cleanup: Option<Instant>,
}

/// Admission before expensive work (registration, password changes), separate
/// from credential failure budgets.
pub struct CredentialWorkLimiter {
    clock: Clock,
    source_limit: usize,
    state: Mutex<WorkState>,
}

impl CredentialWorkLimiter {
    pub fn new() -> Result<Self, &'static str> {
        Self::with_limit(60)
    }

    pub fn with_limit(source_limit: usize) -> Result<Self, &'static str> {
        Self::with_clock(Box::new(Instant::now), source_limit)
    }

    pub fn with_clock(clock: Clock, source_limit: usize) -> Result<Self, &'static str> {
        if source_limit == 0 {
            return Err("Credential source limit must be positive");
        }
        Ok(Self {
            clock,
            source_limit,
            state: Mutex::new(WorkState::default()),
        })
    }

    pub fn admit(&self, source: &str) -> i32 {
        let window = CLEANUP_INTERVAL;
        let mut state = self.lock();
        let now = (self.clock)();
        if state.next_cleanup.map_or(true, |next| now >= next) {
            state.sources.retain(|_, entry| entry.expires > now);
            state.next_cleanup = Some(now + window);
        }
        let key = source_key_for(source);
        if !state.sources.contains_key(key) && state.sources.len() >= MAX_ENTRIES {
            return window.as_secs() as i32;
        }
        let entry = state.sources.entry(key.to_string()).or_insert(Window {
            count: 0,
            expires: now + window,
        });
        if entry.expires <= now {
            entry.count = 0;
            entry.expires = now + window;
        }
        if entry.count >= self.source_limit {
            return ceil_seconds(entry.expires.saturating_duration_since(now));
        }
        entry.count += 1;
        0
    }

    fn lock(&self) -> MutexGuard<'_, WorkState> {
        // INFALLIBLE: no code panics while holding this lock.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};

    fn clock(base: Instant) -> (Clock, Arc<AtomicU64>) {
        let offset = Arc::new(AtomicU64::new(0));
        let shared = offset.clone();
        (
            Box::new(move || base + Duration::from_millis(shared.load(Ordering::Relaxed))),
            offset,
        )
    }

    fn advance(offset: &AtomicU64, milliseconds: u64) {
        offset.fetch_add(milliseconds, Ordering::Relaxed);
    }

    #[test]
    fn source_budget_locks_out_for_the_window() {
        let base = Instant::now();
        let (clock, offset) = clock(base);
        let limiter = DeviceAuthLimiter::with_clock(clock, 2, 100).expect("valid limits");
        let mut targets = 0;
        for attempt in 0..2 {
            let target = format!("target-{attempt}");
            let result = limiter
                .verify("198.51.100.7", &target, || false)
                .expect("no panic");
            assert!(!result.authenticated);
            assert_eq!(result.retry_after, 0);
            targets += 1;
        }
        let result = limiter
            .verify("198.51.100.7", "fresh-target", || panic!("must not run"))
            .expect("no panic");
        assert!(!result.authenticated);
        assert_eq!(result.retry_after, 900);

        advance(&offset, 900_000);
        let result = limiter
            .verify("198.51.100.7", "fresh-target", || true)
            .expect("no panic");
        assert!(result.authenticated);
        assert_eq!(result.retry_after, 0);
        assert_eq!(targets, 2);
    }

    #[test]
    fn target_budget_is_shared_across_sources() {
        let base = Instant::now();
        let (clock, _offset) = clock(base);
        let limiter = DeviceAuthLimiter::with_clock(clock, 100, 2).expect("valid limits");
        assert!(
            !limiter
                .verify("a", "device", || false)
                .expect("no panic")
                .authenticated
        );
        assert!(
            !limiter
                .verify("b", "device", || false)
                .expect("no panic")
                .authenticated
        );
        let result = limiter
            .verify("c", "device", || panic!("must not run"))
            .expect("no panic");
        assert_eq!(result.retry_after, 900);
        // The per-source budget is still open for other targets.
        assert!(
            limiter
                .verify("c", "other", || true)
                .expect("no panic")
                .authenticated
        );
    }

    #[test]
    fn missing_source_is_keyed_as_unknown() {
        let base = Instant::now();
        let (clock, _offset) = clock(base);
        let limiter = DeviceAuthLimiter::with_clock(clock, 1, 1).expect("valid limits");
        assert!(
            !limiter
                .verify("", "device", || false)
                .expect("no panic")
                .authenticated
        );
        let result = limiter
            .verify("", "other", || panic!("must not run"))
            .expect("no panic");
        assert_eq!(result.retry_after, 900);
    }

    #[test]
    fn in_flight_verification_counts_toward_the_limit() {
        let limiter = Arc::new(DeviceAuthLimiter::with_limits(1, 100).expect("valid limits"));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = {
            let limiter = limiter.clone();
            std::thread::spawn(move || {
                limiter
                    .verify("peer", "device", || {
                        started_tx.send(()).expect("started");
                        release_rx.recv().expect("release");
                        true
                    })
                    .expect("no panic")
            })
        };
        started_rx.recv().expect("worker started");
        let blocked = limiter
            .verify("peer", "device", || panic!("must not run"))
            .expect("no panic");
        assert_eq!(blocked.retry_after, 1);
        release_tx.send(()).expect("release worker");
        assert!(worker.join().expect("worker").authenticated);
        // The reservation was released, so the next attempt is admitted.
        assert!(
            limiter
                .verify("peer", "device", || true)
                .expect("no panic")
                .authenticated
        );
    }

    #[test]
    fn a_panicking_verification_releases_its_reservation() {
        // A panic counts as one failure (as in the original) but must not leave
        // the pending reservation behind.
        let limiter = DeviceAuthLimiter::with_limits(2, 2).expect("valid limits");
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let _ = limiter.verify("peer", "device", || panic!("boom"));
        }));
        assert!(caught.is_err());
        assert!(
            limiter
                .verify("peer", "device", || true)
                .expect("no panic")
                .authenticated
        );
    }

    #[test]
    fn zero_limits_are_rejected() {
        assert!(DeviceAuthLimiter::with_limits(0, 1).is_err());
        assert!(DeviceAuthLimiter::with_limits(1, 0).is_err());
        assert!(CredentialWorkLimiter::with_limit(0).is_err());
    }

    #[test]
    fn credential_work_is_capped_per_minute() {
        let base = Instant::now();
        let (clock, offset) = clock(base);
        let limiter = CredentialWorkLimiter::with_clock(clock, 2).expect("valid limit");
        assert_eq!(limiter.admit("peer"), 0);
        assert_eq!(limiter.admit("peer"), 0);
        assert_eq!(limiter.admit("peer"), 60);
        advance(&offset, 60_000);
        assert_eq!(limiter.admit("peer"), 0);
        // Unknown sources have their own budget.
        assert_eq!(limiter.admit(""), 0);
        assert_eq!(limiter.admit(""), 0);
        assert_eq!(limiter.admit(""), 60);
    }
}
