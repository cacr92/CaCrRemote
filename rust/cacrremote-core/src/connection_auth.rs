//! `gui/runtime/connection_auth_state.h`: one session's password prompt and
//! server-requested retry delay.
//!
//! shortcut: `MiniRtcParseJoinFailure` arrives with the MiniRTC bindings
//! (unit 9); callers pass its parsed kind and delay here.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

/// Mirrors `MiniRtcJoinFailureKind`; other variants gain fields with unit 9.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinFailureKind {
    #[default]
    Unknown,
    AuthenticationFailed,
    PasswordRequired,
    Throttled,
    Busy,
    NotAuthenticated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JoinFailure {
    pub kind: JoinFailureKind,
    pub retry_after: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub password_required: bool,
    pub validating: bool,
    pub checking_delivery: bool,
    pub received: bool,
    pub unresponsive: bool,
    pub incorrect_password: bool,
    pub error: JoinFailureKind,
    pub retry_after: i32,
}

#[derive(Default)]
struct Inner {
    snapshot: Snapshot,
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub struct ConnectionAuthState {
    inner: Mutex<Inner>,
}

impl ConnectionAuthState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether a password is being validated.
    pub fn begin(&self, password: &str, now: Instant) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        if inner.retry_at.is_some_and(|retry| retry > now) {
            return false;
        }
        inner.snapshot = Snapshot {
            password_required: password.is_empty(),
            validating: !password.is_empty(),
            ..Snapshot::default()
        };
        inner.retry_at = None;
        inner.snapshot.validating
    }

    pub fn rejected(&self, reply: &Value, failure: JoinFailure, now: Instant) {
        let unresponsive =
            reply.get("error_code").and_then(Value::as_str) == Some("REMOTE_UNRESPONSIVE");
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.snapshot = Snapshot {
            error: failure.kind,
            unresponsive,
            incorrect_password: failure.kind == JoinFailureKind::AuthenticationFailed,
            password_required: failure.kind == JoinFailureKind::AuthenticationFailed
                || failure.kind == JoinFailureKind::PasswordRequired,
            ..Snapshot::default()
        };
        inner.retry_at = Some(now + Duration::from_secs(failure.retry_after.max(0) as u64));
    }

    pub fn delivery(&self, received: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.snapshot.checking_delivery = !received;
            inner.snapshot.received = received;
        }
    }

    pub fn complete(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.snapshot.validating = false;
        }
    }

    pub fn get(&self, now: Instant) -> Snapshot {
        let Ok(inner) = self.inner.lock() else {
            return Snapshot::default();
        };
        let mut snapshot = inner.snapshot.clone();
        if let Some(retry_at) = inner.retry_at {
            if retry_at > now {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the server-requested delay is a small second count"
                )]
                let seconds = retry_at.duration_since(now).as_secs_f64().ceil() as i32;
                snapshot.retry_after = seconds;
            }
        }
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::{ConnectionAuthState, JoinFailure, JoinFailureKind};
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[test]
    fn begin_prompts_for_a_password_and_honors_the_retry_window() {
        let state = ConnectionAuthState::new();
        let now = Instant::now();
        assert!(!state.begin("", now));
        let snapshot = state.get(now);
        assert!(snapshot.password_required);
        assert!(!snapshot.validating);

        assert!(state.begin("secret", now));
        assert!(state.get(now).validating);

        state.rejected(
            &json!({"error_code": "AUTH_FAILED"}),
            JoinFailure {
                kind: JoinFailureKind::AuthenticationFailed,
                retry_after: 5,
            },
            now,
        );
        let rejected = state.get(now);
        assert!(rejected.password_required);
        assert!(rejected.incorrect_password);
        assert_eq!(rejected.error, JoinFailureKind::AuthenticationFailed);
        assert_eq!(rejected.retry_after, 5);
        // A retry before the deadline is refused without changing the state.
        assert!(!state.begin("secret", now + Duration::from_secs(1)));
        assert!(state.begin("secret", now + Duration::from_secs(5)));
        let after = state.get(now + Duration::from_secs(5));
        assert!(after.validating);
        assert_eq!(after.retry_after, 0);
        assert!(!after.password_required);
    }

    #[test]
    fn delivery_and_completion_update_the_snapshot() {
        let state = ConnectionAuthState::new();
        let now = Instant::now();
        state.begin("secret", now);
        state.delivery(false);
        let waiting = state.get(now);
        assert!(waiting.checking_delivery);
        assert!(!waiting.received);
        state.delivery(true);
        state.complete();
        let done = state.get(now);
        assert!(done.received);
        assert!(!done.checking_delivery);
        assert!(!done.validating);
    }

    #[test]
    fn rejection_details_cover_unresponsive_and_non_auth_failures() {
        let state = ConnectionAuthState::new();
        let now = Instant::now();
        state.rejected(
            &json!({"error_code": "REMOTE_UNRESPONSIVE"}),
            JoinFailure {
                kind: JoinFailureKind::Unknown,
                retry_after: 2,
            },
            now,
        );
        let snapshot = state.get(now);
        assert!(snapshot.unresponsive);
        assert!(!snapshot.incorrect_password);
        assert!(!snapshot.password_required);
        // 1.2s remaining rounds up to 2s.
        assert_eq!(state.get(now + Duration::from_millis(800)).retry_after, 2);
    }
}
