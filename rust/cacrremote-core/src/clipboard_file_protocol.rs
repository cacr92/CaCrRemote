//! Clipboard file-transfer packets, from
//! `apps/desktop/src/gui/features/clipboard/clipboard_file_transfer.cpp`.
//!
//! Version 2 offers travel on the ordered native clipboard stream: a one-byte
//! kind, a little-endian request token, then the payload. The receiving side
//! validates the offer before any file is written and bounds the queue so a
//! fast sender cannot grow memory without limit.

use std::collections::VecDeque;

use cacrremote_wire::constants::FILE_CHUNK_SIZE;

pub const HEADER_BYTES: usize = 5;
pub const MAX_FILES: usize = 128;
pub const MAX_OFFER_BYTES: usize = 60_000;
pub const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_QUEUED_PACKETS: usize = 256;
pub const MAX_CANCELLATIONS: usize = 128;
pub const TIMEOUT_MS: u64 = 60_000;

pub const OFFER: u8 = 8;
pub const READY: u8 = 2;
pub const CHUNK: u8 = 3;
pub const ACK: u8 = 4;
pub const CANCEL: u8 = 5;
pub const REJECT: u8 = 6;
pub const APPLIED: u8 = 7;
pub const FAILED: u8 = 9;

/// One advertised file. Names are single path components, not paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferEntry {
    pub id: u32,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardOffer {
    pub entries: Vec<OfferEntry>,
}

impl ClipboardOffer {
    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|entry| entry.size).sum()
    }
}

/// A packet's kind, token and payload.
pub struct Packet<'a> {
    pub kind: u8,
    pub token: u32,
    pub data: &'a [u8],
}

/// `SendPacket`: five header bytes followed by the payload.
pub fn encode(kind: u8, token: u32, data: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(HEADER_BYTES + data.len());
    packet.push(kind);
    packet.extend_from_slice(&token.to_le_bytes());
    packet.extend_from_slice(data);
    packet
}

pub fn decode(packet: &[u8]) -> Option<Packet<'_>> {
    if packet.len() < HEADER_BYTES {
        return None;
    }
    let token = u32::from_le_bytes([packet[1], packet[2], packet[3], packet[4]]);
    Some(Packet {
        kind: packet[0],
        token,
        data: &packet[HEADER_BYTES..],
    })
}

/// A bare cancel or reject packet, used to revoke an offer without a payload.
pub fn is_revocation(packet: &[u8]) -> bool {
    packet.len() == HEADER_BYTES && (packet[0] == CANCEL || packet[0] == REJECT)
}

/// Incoming packets are at most one file chunk plus a small header, and the
/// worker only queues frames that still fit its budgets.
pub fn accept_incoming(size: usize) -> bool {
    (HEADER_BYTES..=FILE_CHUNK_SIZE + 1024).contains(&size)
}

/// Token comparison wraps like `int32_t(token - latest) > 0`, so a host that
/// restarts its counter still supersedes the last offer.
pub fn is_newer_token(token: u32, latest: u32) -> bool {
    (token.wrapping_sub(latest) as i32) > 0
}

/// The first offer always wins; later ones must be strictly newer.
pub fn offer_supersedes(token: u32, latest: u32) -> bool {
    latest == 0 || is_newer_token(token, latest)
}

/// Parses and validates an offer payload. Any malformed field rejects the
/// whole offer so a partial batch is never written.
pub fn parse_offer(data: &[u8]) -> Option<ClipboardOffer> {
    if data.len() > MAX_OFFER_BYTES {
        return None;
    }
    let list: Vec<serde_json::Value> = serde_json::from_slice(data).ok()?;
    if list.is_empty() || list.len() > MAX_FILES {
        return None;
    }
    let mut entries = Vec::with_capacity(list.len());
    let mut seen = std::collections::HashSet::with_capacity(list.len());
    let mut _total: u64 = 0;
    for entry in list {
        let object = entry.as_object()?;
        let id = object.get("id")?.as_u64()?;
        let size = object.get("size")?.as_u64()?;
        let name = object.get("name")?.as_str()?;
        if id == 0 || id > u32::MAX.into() || size > i64::MAX as u64 {
            return None;
        }
        _total = _total.checked_add(size)?;
        if !seen.insert(id as u32) {
            return None;
        }
        if name.is_empty()
            || name.len() > 240
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return None;
        }
        entries.push(OfferEntry {
            id: id as u32,
            name: name.to_string(),
            size,
        });
    }
    Some(ClipboardOffer { entries })
}

/// Bounded packet queue between the transport callback and the worker thread.
#[derive(Default)]
pub struct PacketQueue {
    packets: VecDeque<Vec<u8>>,
    bytes: usize,
}

impl PacketQueue {
    /// False when the packet is malformed or either budget is full.
    pub fn push(&mut self, packet: &[u8]) -> bool {
        if !accept_incoming(packet.len())
            || self.bytes + packet.len() > MAX_QUEUED_BYTES
            || self.packets.len() >= MAX_QUEUED_PACKETS
        {
            return false;
        }
        self.bytes += packet.len();
        self.packets.push_back(packet.to_vec());
        true
    }

    /// Takes everything queued and resets the byte budget.
    pub fn drain(&mut self) -> Vec<Vec<u8>> {
        self.bytes = 0;
        self.packets.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip_and_revocations_are_bare() {
        let packet = encode(OFFER, 0x0102_0304, b"[]");
        assert_eq!(packet, [OFFER, 0x04, 0x03, 0x02, 0x01, b'[', b']']);
        let decoded = decode(&packet).expect("header");
        assert_eq!(decoded.kind, OFFER);
        assert_eq!(decoded.token, 0x0102_0304);
        assert_eq!(decoded.data, b"[]");
        assert!(decode(&packet[..4]).is_none());

        assert!(is_revocation(&encode(CANCEL, 7, b"")));
        assert!(is_revocation(&encode(REJECT, 7, b"")));
        assert!(!is_revocation(&encode(CANCEL, 7, b"x")));
        assert!(!is_revocation(&encode(READY, 7, b"")));
    }

    #[test]
    fn incoming_sizes_cover_one_chunk_plus_a_small_header() {
        assert!(!accept_incoming(HEADER_BYTES - 1));
        assert!(accept_incoming(HEADER_BYTES));
        assert!(accept_incoming(FILE_CHUNK_SIZE + 1024));
        assert!(!accept_incoming(FILE_CHUNK_SIZE + 1025));
    }

    #[test]
    fn offer_tokens_wrap_and_only_newer_ones_win() {
        assert!(offer_supersedes(1, 0));
        assert!(offer_supersedes(2, 1));
        assert!(!offer_supersedes(1, 1));
        assert!(!offer_supersedes(1, 2));
        assert!(offer_supersedes(1, u32::MAX));
        assert!(offer_supersedes(0, u32::MAX));
        assert!(!is_newer_token(u32::MAX, 1));
    }

    #[test]
    fn parses_a_valid_offer_in_order() {
        let data = br#"[
            {"id":7,"name":"a.txt","size":10},
            {"id":9,"name":"b.bin","size":20}
        ]"#;
        let offer = parse_offer(data).expect("valid");
        assert_eq!(offer.entries.len(), 2);
        assert_eq!(offer.entries[0].id, 7);
        assert_eq!(offer.entries[0].name, "a.txt");
        assert_eq!(offer.entries[1].size, 20);
        assert_eq!(offer.total_size(), 30);
    }

    #[test]
    fn rejects_malformed_offers() {
        let invalid: &[&[u8]] = &[
            b"[]",
            b"{}",
            b"not json",
            br#"[{"id":0,"name":"a","size":1}]"#,
            br#"[{"id":1,"name":"a"}]"#,
            br#"[{"id":1,"name":"a","size":-1}]"#,
            br#"[{"id":1.5,"name":"a","size":1}]"#,
            br#"[{"id":4294967296,"name":"a","size":1}]"#,
            br#"[{"id":1,"name":"a","size":9223372036854775808}]"#,
            br#"[{"id":1,"name":"a","size":1},{"id":1,"name":"b","size":2}]"#,
            br#"[{"id":1,"name":"","size":1}]"#,
            br#"[{"id":1,"name":".","size":1}]"#,
            br#"[{"id":1,"name":"..","size":1}]"#,
            br#"[{"id":1,"name":"a/b","size":1}]"#,
            br#"[{"id":1,"name":"a\\b","size":1}]"#,
        ];
        for case in invalid {
            assert!(
                parse_offer(case).is_none(),
                "{:?}",
                String::from_utf8_lossy(case)
            );
        }
        let long_name = format!(r#"[{{"id":1,"name":"{}","size":1}}]"#, "a".repeat(241));
        assert!(parse_offer(long_name.as_bytes()).is_none());

        let too_large_total = format!(
            r#"[{},{},{}]"#,
            format_args!(r#"{{"id":1,"name":"a","size":{}}}"#, i64::MAX),
            format_args!(r#"{{"id":2,"name":"b","size":{}}}"#, i64::MAX),
            format_args!(r#"{{"id":3,"name":"c","size":{}}}"#, i64::MAX)
        );
        assert!(parse_offer(too_large_total.as_bytes()).is_none());

        let empty_entries = format!(
            "[{}]",
            ["{\"id\":1,\"name\":\"a\",\"size\":0}"; MAX_FILES + 1].join(",")
        );
        assert!(parse_offer(empty_entries.as_bytes()).is_none());
        assert!(parse_offer(&vec![b' '; MAX_OFFER_BYTES + 1]).is_none());
    }

    #[test]
    fn queue_enforces_the_byte_budget() {
        let mut queue = PacketQueue::default();
        let packet = encode(READY, 1, &vec![0u8; FILE_CHUNK_SIZE]);
        let mut accepted = 0;
        while queue.push(&packet) {
            accepted += 1;
        }
        assert!(accepted > 0);
        assert!(accepted * packet.len() <= MAX_QUEUED_BYTES);
        assert!((accepted + 1) * packet.len() > MAX_QUEUED_BYTES);
    }

    #[test]
    fn queue_enforces_packet_and_byte_budgets() {
        let mut queue = PacketQueue::default();
        assert!(!queue.push(&[OFFER]));
        for _ in 0..MAX_QUEUED_PACKETS {
            assert!(queue.push(&encode(READY, 1, b"")));
        }
        assert!(!queue.push(&encode(READY, 1, b"")));
        assert_eq!(queue.len(), MAX_QUEUED_PACKETS);
        assert_eq!(queue.drain().len(), MAX_QUEUED_PACKETS);
        assert!(queue.is_empty());
        assert!(queue.push(&encode(READY, 1, b"")));
    }
}
