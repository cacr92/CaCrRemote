//! LAN channel budgets, from `network/lan/lan_transport.cpp`.
//!
//! Message-count/byte budgets, heartbeat timing and admission limits. The
//! transport applies these; the numbers are kept together so they stay aligned
//! with the wire limits.

use std::time::{Duration, Instant};

pub const MAX_CHANNELS: usize = 24;
pub const MAX_DIALS: usize = 24;
pub const MAX_EVENTS: usize = 64;
pub const MAX_PREAUTH: usize = 16;
pub const MAX_MESSAGE: usize = 256 * 1024;
pub const MAX_PENDING_COUNT: usize = 256;
pub const MAX_PENDING_BYTES: usize = 1024 * 1024;
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
pub const PING_IDLE: Duration = Duration::from_secs(5);
pub const PING_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-channel count/byte budget for inbound and outbound messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageBudget {
    pub count: usize,
    pub bytes: usize,
}

impl MessageBudget {
    /// Empty and oversized messages are refused; the budget only charges
    /// accepted ones.
    pub fn charge(&mut self, size: usize) -> bool {
        if size == 0
            || size > MAX_MESSAGE
            || self.count >= MAX_PENDING_COUNT
            || self.bytes + size > MAX_PENDING_BYTES
        {
            return false;
        }
        self.count += 1;
        self.bytes += size;
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    ConnectionTimeout,
    HeartbeatTimeout,
}

/// A channel that never opened expires after 8 s; an unanswered ping after 15 s.
pub fn expired(
    now: Instant,
    created: Instant,
    opened: bool,
    ping_sent: Option<Instant>,
) -> Option<Expiry> {
    if !opened {
        return (now.duration_since(created) >= OPEN_TIMEOUT).then_some(Expiry::ConnectionTimeout);
    }
    ping_sent
        .filter(|sent| now.duration_since(*sent) >= PING_TIMEOUT)
        .map(|_| Expiry::HeartbeatTimeout)
}

/// A ping goes out after 5 s of silence and only when none is outstanding.
pub fn should_ping(now: Instant, last_ping: Instant, pending_ping: bool) -> bool {
    !pending_ping && now.duration_since(last_ping) >= PING_IDLE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Ok,
    Busy,
    PreauthLimit,
}

/// New inbound channels are also bounded before authentication.
pub fn admit_incoming(channels: usize, events: usize, preauth: usize) -> Admission {
    if preauth >= MAX_PREAUTH {
        Admission::PreauthLimit
    } else if channels >= MAX_CHANNELS || events >= MAX_EVENTS {
        Admission::Busy
    } else {
        Admission::Ok
    }
}

pub fn admit_outgoing(channels: usize, dials: usize, events: usize) -> bool {
    channels < MAX_CHANNELS && dials < MAX_DIALS && events < MAX_EVENTS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_budget_counts_and_bytes_bound() {
        let mut budget = MessageBudget::default();
        assert!(!budget.charge(0));
        assert!(!budget.charge(MAX_MESSAGE + 1));
        assert!(budget.charge(MAX_MESSAGE));
        assert_eq!(budget.count, 1);
        for _ in 1..4 {
            assert!(budget.charge(MAX_MESSAGE));
        }
        assert!(!budget.charge(1));
        assert_eq!(budget.bytes, MAX_PENDING_BYTES);
        let mut counts = MessageBudget::default();
        for _ in 0..MAX_PENDING_COUNT {
            assert!(counts.charge(1));
        }
        assert!(!counts.charge(1));
    }

    #[test]
    fn open_and_heartbeat_timeouts() {
        let now = Instant::now();
        assert_eq!(expired(now, now, false, None), None);
        assert_eq!(
            expired(now + OPEN_TIMEOUT, now, false, None),
            Some(Expiry::ConnectionTimeout)
        );
        assert_eq!(expired(now + OPEN_TIMEOUT, now, true, None), None);
        assert_eq!(
            expired(now + PING_TIMEOUT, now, true, Some(now)),
            Some(Expiry::HeartbeatTimeout)
        );
    }

    #[test]
    fn ping_only_after_idle_without_an_outstanding_one() {
        let now = Instant::now();
        assert!(!should_ping(now, now, false));
        assert!(should_ping(now + PING_IDLE, now, false));
        assert!(!should_ping(now + PING_IDLE, now, true));
    }

    #[test]
    fn admission_limits_match_the_transport() {
        assert_eq!(admit_incoming(0, 0, 0), Admission::Ok);
        assert_eq!(admit_incoming(MAX_CHANNELS, 0, 0), Admission::Busy);
        assert_eq!(admit_incoming(0, MAX_EVENTS, 0), Admission::Busy);
        assert_eq!(admit_incoming(0, 0, MAX_PREAUTH), Admission::PreauthLimit);
        assert!(admit_outgoing(0, 0, 0));
        assert!(!admit_outgoing(MAX_CHANNELS, 0, 0));
        assert!(!admit_outgoing(0, MAX_DIALS, 0));
        assert!(!admit_outgoing(0, 0, MAX_EVENTS));
    }
}
