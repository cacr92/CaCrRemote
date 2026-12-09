//! LAN dial candidate policy, from `network/lan/lan_transport.cpp`.
//!
//! Candidate ordering, the error ranking that stops unusable paths early and
//! the dial deadline wording. Socket I/O and TLS stay platform-side.

use std::collections::{HashSet, VecDeque};
use std::net::IpAddr;
use std::time::Duration;

use crate::lan_identity::is_ip_address;
use crate::lan_transport_policy::socket_address;

pub const MAX_CANDIDATES: usize = 16;
pub const STAGGER_MIN: Duration = Duration::from_millis(250);
pub const STAGGER_MAX: Duration = Duration::from_millis(2000);

/// 0 empty, 1 retryable, 2 incompatible, 3 untrusted, 4 host key changed.
pub fn error_rank(error: &str) -> u8 {
    if error.starts_with("HostKeyChanged:") {
        4
    } else if matches!(error, "InvalidCertificate" | "FingerprintMissing") {
        3
    } else if matches!(error, "IncompatibleProtocol" | "UnsupportedNetworkPath") {
        2
    } else if error.is_empty() {
        0
    } else {
        1
    }
}

/// Addresses discovered so far and the ones still to try.
#[derive(Debug, Default)]
pub struct AddressQueue {
    candidates: HashSet<String>,
    pending: VecDeque<String>,
}

impl AddressQueue {
    pub fn candidates(&self) -> &HashSet<String> {
        &self.candidates
    }

    pub fn pending(&self) -> &VecDeque<String> {
        &self.pending
    }

    /// Interleaves IPv4/IPv6, dedupes, skips v4-mapped and caps the queue.
    /// Prioritized multicast addresses go to the front and move an unused
    /// pending answer with them.
    pub fn enqueue(&mut self, addresses: &[(IpAddr, u32)], prioritize: bool) -> bool {
        let mut families: [VecDeque<String>; 2] = Default::default();
        let mut seen = HashSet::new();
        let mut family = 0usize;
        for (address, scope) in addresses {
            if let IpAddr::V6(v6) = address {
                if v6.to_ipv4_mapped().is_some() {
                    continue;
                }
            }
            let ip = socket_address(*address, *scope);
            if !is_ip_address(&ip) || !seen.insert(ip.clone()) {
                continue;
            }
            if self.candidates.contains(&ip) {
                if !prioritize {
                    continue;
                }
                match self.pending.iter().position(|pending| pending == &ip) {
                    Some(index) => {
                        self.pending.remove(index);
                    }
                    None => continue,
                }
            }
            let index = usize::from(matches!(address, IpAddr::V6(_)));
            if families[0].is_empty() && families[1].is_empty() {
                family = index;
            }
            families[index].push_back(ip);
        }
        let mut queued = Vec::new();
        while (!families[0].is_empty() || !families[1].is_empty()) && queued.len() < MAX_CANDIDATES
        {
            let front = families[family].pop_front();
            if let Some(ip) = front {
                self.candidates.insert(ip.clone());
                queued.push(ip);
            }
            family = 1 - family;
        }
        if prioritize {
            for ip in queued.iter().rev() {
                self.pending.push_front(ip.clone());
            }
        } else {
            self.pending.extend(queued.iter().cloned());
        }
        !queued.is_empty()
    }
}

/// Delay before opening the next candidate once both sockets are in flight.
pub fn stagger_delay(remaining: Duration, pending_addresses: usize, active: usize) -> Duration {
    if active != 2 || pending_addresses == 0 {
        return STAGGER_MIN;
    }
    let share = remaining / (pending_addresses as u32 + 1);
    share.clamp(STAGGER_MIN, STAGGER_MAX)
}

/// Wording used when the whole dial deadline expires.
pub fn dial_deadline_error(
    resolving: bool,
    candidates_empty: bool,
    local_name: bool,
    rank: u8,
) -> Option<&'static str> {
    if rank > 1 {
        return None;
    }
    Some(if resolving && candidates_empty {
        if local_name {
            "LocalNameTimeout"
        } else {
            "DnsTimeout"
        }
    } else {
        "DirectPortUnreachable"
    })
}

pub fn resolve_error(has_error: bool, local_name: bool) -> &'static str {
    match (has_error, local_name) {
        (true, true) => "LocalNameFailed",
        (true, false) => "DnsFailed",
        (false, _) => "DnsNoUsableAddress",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn v4(last: u8) -> (IpAddr, u32) {
        (IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)), 0)
    }

    fn v6(last: u8) -> (IpAddr, u32) {
        let mut octets = [0u8; 16];
        octets[0] = 0x20;
        octets[1] = 0x01;
        octets[2] = 0x0d;
        octets[3] = 0xb8;
        octets[15] = last;
        (IpAddr::V6(Ipv6Addr::from(octets)), 0)
    }

    #[test]
    fn error_rank_matches_the_original_ordering() {
        assert_eq!(error_rank(""), 0);
        assert_eq!(error_rank("ConnectionClosed"), 1);
        assert_eq!(error_rank("IncompatibleProtocol"), 2);
        assert_eq!(error_rank("UnsupportedNetworkPath"), 2);
        assert_eq!(error_rank("FingerprintMissing"), 3);
        assert_eq!(error_rank("InvalidCertificate"), 3);
        assert_eq!(error_rank("HostKeyChanged:abc"), 4);
    }

    #[test]
    fn enqueue_interleaves_families_and_dedupes() {
        let mut queue = AddressQueue::default();
        assert!(queue.enqueue(&[v4(1), v4(2), v6(3), v6(4), v4(1)], false));
        let pending: Vec<_> = queue.pending().iter().cloned().collect();
        assert_eq!(pending.len(), 4);
        assert!(pending[0].starts_with("192.0.2.1"));
        assert!(pending[1].starts_with("2001:db8"));
        assert_eq!(queue.candidates().len(), 4);
        // Active candidates are not queued again.
        assert!(!queue.enqueue(&[v4(1)], false));
    }

    #[test]
    fn prioritized_multicast_moves_an_unused_answer_to_the_front() {
        let mut queue = AddressQueue::default();
        queue.enqueue(&[v4(1), v4(2), v4(3)], false);
        assert!(queue.enqueue(&[v6(9)], true));
        assert!(queue.pending().front().unwrap().starts_with("2001:db8"));
        let pending: Vec<_> = queue.pending().iter().cloned().collect();
        assert_eq!(pending.len(), 4);
    }

    #[test]
    fn enqueue_skips_v4_mapped_and_caps_the_queue() {
        let mut queue = AddressQueue::default();
        let mapped = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 7).to_ipv6_mapped());
        assert!(!queue.enqueue(&[(mapped, 0)], false));
        let many: Vec<_> = (1..=40).map(v4).collect();
        assert!(queue.enqueue(&many, false));
        assert_eq!(queue.pending().len(), MAX_CANDIDATES);
        assert_eq!(queue.candidates().len(), MAX_CANDIDATES);
    }

    #[test]
    fn stagger_and_deadline_wording() {
        assert_eq!(stagger_delay(Duration::from_secs(8), 5, 1), STAGGER_MIN);
        assert_eq!(
            stagger_delay(Duration::from_secs(8), 3, 2),
            Duration::from_secs(2)
        );
        assert_eq!(stagger_delay(Duration::from_secs(1), 3, 2), STAGGER_MIN);
        assert_eq!(
            dial_deadline_error(true, true, true, 1),
            Some("LocalNameTimeout")
        );
        assert_eq!(
            dial_deadline_error(true, true, false, 0),
            Some("DnsTimeout")
        );
        assert_eq!(
            dial_deadline_error(false, false, false, 0),
            Some("DirectPortUnreachable")
        );
        assert_eq!(dial_deadline_error(false, false, false, 2), None);
        assert_eq!(resolve_error(true, true), "LocalNameFailed");
        assert_eq!(resolve_error(true, false), "DnsFailed");
        assert_eq!(resolve_error(false, true), "DnsNoUsableAddress");
    }
}
