//! mDNS A/AAAA probe wire format, from `network/lan/lan_mdns.cpp`.
//!
//! Only the portable half: build one PTR-style A/AAAA question and read the
//! answers of the matching reply. Socket setup and timers stay platform-side.
//! Name matching walks labels, so a dot inside a label never matches a
//! separator, and compression pointers must go backwards into the packet.

use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MdnsAddress {
    V4(Ipv4Addr),
    /// Link-local answers carry the interface scope they were received on.
    V6 {
        address: Ipv6Addr,
        scope: u32,
    },
}

fn word(data: &[u8], index: usize) -> Option<usize> {
    Some(((*data.get(index)? as usize) << 8) | *data.get(index + 1)? as usize)
}

pub fn build_question(host: &str, id: u16, record_type: u8) -> Vec<u8> {
    let mut wire = vec![0u8; 12];
    wire[0] = (id >> 8) as u8;
    wire[1] = id as u8;
    wire[5] = 1; // One question.
    for label in host.split('.') {
        wire.push(label.len() as u8);
        wire.extend_from_slice(label.as_bytes());
    }
    wire.extend_from_slice(&[0, 0, record_type, 0, 1]);
    wire
}

/// Returns `(new_pos, matched)`; `None` is a malformed or looping name.
fn read_name(data: &[u8], pos: &mut usize, host: &[u8]) -> Option<bool> {
    let mut cursor = *pos;
    let mut end = None;
    let mut matched = 0usize;
    let mut matches = true;
    let mut expanded = 0usize;
    for _ in 0..150 {
        let len = *data.get(cursor)?;
        cursor += 1;
        if len == 0 {
            *pos = end.unwrap_or(cursor);
            return Some(matches && matched == host.len());
        }
        if len & 0xc0 == 0xc0 {
            let offset = (((len & 63) as usize) << 8) | *data.get(cursor)? as usize;
            if offset < 12 || offset >= cursor - 1 {
                return None;
            }
            end.get_or_insert(cursor + 1);
            cursor = offset;
            continue;
        }
        let len = len as usize;
        if len > 63 || len > data.len() - cursor {
            return None;
        }
        expanded += len + 1;
        if expanded > 254 {
            return None;
        }
        if matched > 0 {
            matches = matches && matched < host.len() && host[matched] == b'.';
            matched += 1;
        }
        for _ in 0..len {
            let mut byte = *data.get(cursor)?;
            cursor += 1;
            if byte.is_ascii_uppercase() {
                byte += b'a' - b'A';
            }
            matches = matches && matched < host.len() && byte != b'.' && byte == host[matched];
            matched += 1;
        }
    }
    None
}

/// Answers of a reply to the question for `host`; empty when the packet is
/// unrelated or malformed. `scope` is the interface index used for link-local
/// IPv6, which is dropped when the scope is zero.
pub fn parse_answers(data: &[u8], host: &str, id4: u16, scope: u32) -> Vec<MdnsAddress> {
    let mut result = Vec::new();
    if data.len() < 12 || (word(data, 2).unwrap_or(0) & 0xfa0f) != 0x8000 {
        return result;
    }
    if word(data, 4) != Some(1) {
        return result;
    }
    let id = word(data, 0).unwrap_or(0);
    let record_type = if id == id4 as usize {
        1
    } else if id == (id4 ^ 1) as usize {
        28
    } else {
        return result;
    };
    let host = host.as_bytes();
    let mut pos = 12;
    match read_name(data, &mut pos, host) {
        Some(true) => {}
        _ => return result,
    }
    if data.len() - pos < 4
        || word(data, pos) != Some(record_type)
        || word(data, pos + 2) != Some(1)
    {
        return result;
    }
    pos += 4;
    let answers = word(data, 6).unwrap_or(0);
    for _ in 0..answers {
        let matched = match read_name(data, &mut pos, host) {
            Some(matched) => matched,
            None => return result,
        };
        if data.len() - pos < 10 {
            return result;
        }
        let length = word(data, pos + 8).unwrap_or(0);
        if length > data.len() - pos - 10 {
            return result;
        }
        let usable = matched
            && word(data, pos) == Some(record_type)
            && (word(data, pos + 2).unwrap_or(0) & 0x7fff) == 1
            && (word(data, pos + 4) != Some(0) || word(data, pos + 6) != Some(0));
        pos += 10;
        let record = &data[pos..pos + length];
        if usable && record_type == 1 && length == 4 {
            result.push(MdnsAddress::V4(Ipv4Addr::new(
                record[0], record[1], record[2], record[3],
            )));
        } else if usable && record_type == 28 && length == 16 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(record);
            let address = Ipv6Addr::from(octets);
            let link_local = (address.segments()[0] & 0xffc0) == 0xfe80;
            if !link_local || scope != 0 {
                result.push(MdnsAddress::V6 { address, scope });
            }
        }
        pos += length;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "_cacrremote._udp.local";

    fn header(id: u16, answers: u16) -> Vec<u8> {
        let mut wire = vec![0u8; 12];
        wire[0] = (id >> 8) as u8;
        wire[1] = id as u8;
        wire[2] = 0x84; // Response + authoritative.
        wire[5] = 1;
        wire[6] = (answers >> 8) as u8;
        wire[7] = answers as u8;
        wire
    }

    fn name(host: &str) -> Vec<u8> {
        let mut wire = Vec::new();
        for label in host.split('.') {
            wire.push(label.len() as u8);
            wire.extend_from_slice(label.as_bytes());
        }
        wire.push(0);
        wire
    }

    fn answer(host: &str, record_type: u16, ttl: u32, rdata: &[u8]) -> Vec<u8> {
        let mut wire = name(host);
        wire.extend_from_slice(&record_type.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&ttl.to_be_bytes());
        wire.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        wire.extend_from_slice(rdata);
        wire
    }

    fn reply(id: u16, host: &str, record_type: u16, ttl: u32, rdata: &[u8]) -> Vec<u8> {
        let mut wire = header(id, 1);
        wire.extend(name(host));
        wire.extend_from_slice(&[0, record_type as u8, 0, 1]);
        wire.extend(answer(host, record_type, ttl, rdata));
        wire
    }

    #[test]
    fn question_has_one_question_and_label_wire_format() {
        let wire = build_question(HOST, 0x1234, 1);
        assert_eq!(&wire[..2], &[0x12, 0x34]);
        assert_eq!(wire[5], 1);
        assert_eq!(
            &wire[12..],
            b"\x0b_cacrremote\x04_udp\x05local\x00\x00\x01\x00\x01"
        );
    }

    #[test]
    fn reads_a_and_aaaa_answers() {
        // Packet labels are folded to lower case; the host argument is already
        // lower case, as in the original.
        let v4 = reply(0x1234, &HOST.to_uppercase(), 1, 120, &[192, 0, 2, 7]);
        assert_eq!(
            parse_answers(&v4, HOST, 0x1234, 0),
            vec![MdnsAddress::V4(Ipv4Addr::new(192, 0, 2, 7))]
        );
        let mut v6 = [0u8; 16];
        v6[0] = 0x20;
        v6[1] = 0x01;
        v6[15] = 1;
        let reply6 = reply(0x1235, HOST, 28, 120, &v6);
        assert_eq!(
            parse_answers(&reply6, HOST, 0x1234, 3),
            vec![MdnsAddress::V6 {
                address: Ipv6Addr::from(v6),
                scope: 3
            }]
        );
    }

    #[test]
    fn links_local_ipv6_needs_a_scope() {
        let mut link_local = [0u8; 16];
        link_local[0] = 0xfe;
        link_local[1] = 0x80;
        link_local[15] = 1;
        let wire = reply(0x1235, HOST, 28, 120, &link_local);
        assert!(parse_answers(&wire, HOST, 0x1234, 0).is_empty());
        assert_eq!(parse_answers(&wire, HOST, 0x1234, 9).len(), 1);
    }

    #[test]
    fn follows_compression_pointers() {
        let mut wire = header(0x1234, 1);
        let question_name = name(HOST);
        wire.extend_from_slice(&question_name);
        wire.extend_from_slice(&[0, 1, 0, 1]);
        // Answer name is a pointer to the question name at offset 12.
        wire.extend_from_slice(&[0xc0, 12]);
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&60u32.to_be_bytes());
        wire.extend_from_slice(&4u16.to_be_bytes());
        wire.extend_from_slice(&[198, 51, 100, 4]);
        assert_eq!(
            parse_answers(&wire, HOST, 0x1234, 0),
            vec![MdnsAddress::V4(Ipv4Addr::new(198, 51, 100, 4))]
        );
    }

    #[test]
    fn rejects_wrong_id_flags_question_and_types() {
        let good = reply(0x1234, HOST, 1, 120, &[192, 0, 2, 7]);
        assert!(parse_answers(&good, HOST, 0x1236, 0).is_empty());
        let mut query = good.clone();
        query[2] = 0x00;
        assert!(parse_answers(&query, HOST, 0x1234, 0).is_empty());
        let mut two_questions = good.clone();
        two_questions[5] = 2;
        assert!(parse_answers(&two_questions, HOST, 0x1234, 0).is_empty());
        let wrong_host = reply(0x1234, HOST, 1, 120, &[192, 0, 2, 7]);
        assert!(parse_answers(&wrong_host, "_other._udp.local", 0x1234, 0).is_empty());
        // A record for the AAAA id must not satisfy an A question.
        assert!(parse_answers(&good, HOST, 0x1235, 0).is_empty());
    }

    #[test]
    fn rejects_truncation_bad_pointers_and_zero_ttl() {
        let good = reply(0x1234, HOST, 1, 120, &[192, 0, 2, 7]);
        for cut in 0..good.len() {
            let _ = parse_answers(&good[..cut], HOST, 0x1234, 0);
        }
        let mut bad_pointer = good.clone();
        let pointer = bad_pointer.len() - 14;
        bad_pointer[pointer] = 0xc0;
        bad_pointer[pointer + 1] = 20; // Points forward into itself.
        assert!(parse_answers(&bad_pointer, HOST, 0x1234, 0).is_empty());
        let zero_ttl = reply(0x1234, HOST, 1, 0, &[192, 0, 2, 7]);
        assert!(parse_answers(&zero_ttl, HOST, 0x1234, 0).is_empty());
        let short_a = reply(0x1234, HOST, 1, 120, &[192, 0, 2]);
        assert!(parse_answers(&short_a, HOST, 0x1234, 0).is_empty());
    }
}
