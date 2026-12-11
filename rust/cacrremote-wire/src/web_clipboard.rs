//! Web clipboard framing, from `web_clipboard_protocol.h`.
//!
//! The CaCrRemote application protocol, carried as opaque data by the RTC
//! transport. Four little-endian `u32` header fields: kind, request id, total
//! bytes, offset.

/// Protocol version carried in HELLO/READY.
pub const VERSION: u32 = 1;
/// Stream name.
pub const STREAM: &str = "web-clipboard";
/// Maximum clipboard text in bytes.
pub const MAX_TEXT_BYTES: usize = 128 * 1024;
/// Header size.
pub const HEADER_BYTES: usize = 16;
/// Chunk payload size.
pub const CHUNK_BYTES: usize = 16 * 1024;

pub const TEXT: u32 = 1;
pub const APPLIED: u32 = 2;
pub const REJECTED: u32 = 3;
pub const HELLO: u32 = 4;
pub const READY: u32 = 5;
pub const READ: u32 = 6;
pub const EMPTY: u32 = 7;
pub const CLEAR: u32 = 8;

fn read_u32(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], data[3]])
}

fn write_u32(data: &mut [u8], value: u32) {
    data[..4].copy_from_slice(&value.to_le_bytes());
}

/// Validates UTF-8 text: non-empty, within `limit`, no NUL, no lone surrogates,
/// no overlong encodings, no codepoints above U+10FFFF.
pub fn valid_text(text: &[u8], limit: usize) -> bool {
    if text.is_empty() || text.len() > limit {
        return false;
    }
    let mut i = 0;
    while i < text.len() {
        let first = text[i];
        i += 1;
        if first == 0 {
            return false;
        }
        if first < 0x80 {
            continue;
        }
        let extra: i32 = if (0xc2..=0xdf).contains(&first) {
            1
        } else if (0xe0..=0xef).contains(&first) {
            2
        } else if (0xf0..=0xf4).contains(&first) {
            3
        } else {
            -1
        };
        if extra < 0 || text.len() - i < extra as usize {
            return false;
        }
        let mut code: u32 = u32::from(first) & (0x7f >> (extra + 1));
        for _ in 0..extra {
            let next = text[i];
            i += 1;
            if (next & 0xc0) != 0x80 {
                return false;
            }
            code = (code << 6) | u32::from(next & 0x3f);
        }
        let min = match extra {
            1 => 0x80,
            2 => 0x800,
            _ => 0x10000,
        };
        if code < min || code > 0x10ffff || (0xd800..=0xdfff).contains(&code) {
            return false;
        }
    }
    true
}

/// Builds one frame: 16-byte header followed by `bytes`.
pub fn frame(kind: u32, id: u32, total: u32, offset: u32, bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; HEADER_BYTES];
    write_u32(&mut out[0..], kind);
    write_u32(&mut out[4..], id);
    write_u32(&mut out[8..], total);
    write_u32(&mut out[12..], offset);
    out.extend_from_slice(bytes);
    out
}

/// Sends `text` as `TEXT` frames, chunked to fit `message_limit`. Returns false
/// on invalid text or when `send` reports failure.
pub fn send_text<F>(text: &str, id: u32, message_limit: usize, mut send: F) -> bool
where
    F: FnMut(&[u8]) -> bool,
{
    let bytes = text.as_bytes();
    if !valid_text(bytes, MAX_TEXT_BYTES) || message_limit <= HEADER_BYTES {
        return false;
    }
    let chunk = std::cmp::min(CHUNK_BYTES, message_limit - HEADER_BYTES);
    let total = bytes.len() as u32;
    let mut offset = 0;
    while offset < bytes.len() {
        let end = std::cmp::min(offset + chunk, bytes.len());
        let msg = frame(TEXT, id, total, offset as u32, &bytes[offset..end]);
        if !send(&msg) {
            return false;
        }
        offset = end;
    }
    true
}

/// Reassembles one bounded in-flight value per ordered reliable channel. A new
/// offset-zero frame supersedes an incomplete value, allowing recovery after
/// send failure.
#[derive(Debug, Default)]
pub struct Assembler {
    text: Vec<u8>,
    id: u32,
    total: u32,
}

impl Assembler {
    /// Cancels any in-flight value and returns its request id.
    pub fn cancel(&mut self) -> u32 {
        let request = self.id;
        self.reset();
        request
    }

    /// Reassembles a complete text value, re-framed at offset 0. Empty on error
    /// or when incomplete.
    pub fn receive(&mut self, frame: &[u8]) -> Vec<u8> {
        let text = self.receive_text(frame, MAX_TEXT_BYTES);
        if text.is_empty() {
            return Vec::new();
        }
        let id = read_u32(&frame[4..]);
        frame_bytes(TEXT, id, text.len() as u32, 0, &text)
    }

    /// Reassembles a complete text value; empty until the last chunk arrives.
    pub fn receive_text(&mut self, frame: &[u8], limit: usize) -> Vec<u8> {
        if frame.len() < HEADER_BYTES || frame.len() > HEADER_BYTES + CHUNK_BYTES {
            return self.reset();
        }
        let kind = read_u32(frame);
        let id = read_u32(&frame[4..]);
        let total = read_u32(&frame[8..]);
        let offset = read_u32(&frame[12..]);
        let bytes = &frame[HEADER_BYTES..];
        if kind != TEXT
            || total == 0
            || total as usize > limit
            || bytes.is_empty()
            || offset > total
            || bytes.len() as u64 > u64::from(total - offset)
            || bytes.contains(&0)
        {
            return self.reset();
        }
        if offset == 0 {
            self.text.clear();
            self.id = id;
            self.total = total;
        }
        if id != self.id || total != self.total || offset as usize != self.text.len() {
            return self.reset();
        }
        self.text.extend_from_slice(bytes);
        if self.text.len() as u32 != self.total {
            return Vec::new();
        }
        if !valid_text(&self.text, limit) {
            return self.reset();
        }
        let result = std::mem::take(&mut self.text);
        self.reset();
        result
    }

    fn reset(&mut self) -> Vec<u8> {
        self.text = Vec::new();
        self.total = 0;
        self.id = 0;
        Vec::new()
    }
}

// Re-frame helper used by `receive`; named to avoid shadowing `frame`.
fn frame_bytes(kind: u32, id: u32, total: u32, offset: u32, bytes: &[u8]) -> Vec<u8> {
    frame(kind, id, total, offset, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_text_rules() {
        assert!(valid_text(b"hello", MAX_TEXT_BYTES));
        assert!(!valid_text(b"", MAX_TEXT_BYTES));
        assert!(!valid_text(b"a\0b", MAX_TEXT_BYTES));
        assert!(valid_text("你好".as_bytes(), MAX_TEXT_BYTES));
        assert!(!valid_text(&[0xff], MAX_TEXT_BYTES));
        assert!(!valid_text(&[0xc0, 0x80], MAX_TEXT_BYTES)); // overlong
        assert!(!valid_text(&[0xed, 0xa0, 0x80], MAX_TEXT_BYTES)); // surrogate
        assert!(!valid_text(&[0xf4, 0x90, 0x80, 0x80], MAX_TEXT_BYTES)); // > U+10FFFF
        assert!(!valid_text(b"abcdef", 3));
    }

    #[test]
    fn send_and_receive_round_trip() {
        let mut frames = Vec::new();
        assert!(send_text("hello world", 7, 4096, |f| {
            frames.push(f.to_vec());
            true
        }));
        assert_eq!(frames.len(), 1);
        let mut assembler = Assembler::default();
        let text = assembler.receive_text(&frames[0], MAX_TEXT_BYTES);
        assert_eq!(text, b"hello world");
    }

    #[test]
    fn multi_chunk_reassembly() {
        let payload = "x".repeat(CHUNK_BYTES + 10);
        let mut frames = Vec::new();
        assert!(send_text(&payload, 3, HEADER_BYTES + CHUNK_BYTES, |f| {
            frames.push(f.to_vec());
            true
        }));
        assert_eq!(frames.len(), 2);
        let mut assembler = Assembler::default();
        assert!(assembler
            .receive_text(&frames[0], MAX_TEXT_BYTES)
            .is_empty());
        let text = assembler.receive_text(&frames[1], MAX_TEXT_BYTES);
        assert_eq!(text.len(), CHUNK_BYTES + 10);
    }

    #[test]
    fn receive_reframes_at_offset_zero() {
        let mut frames = Vec::new();
        send_text("hello", 9, 4096, |f| {
            frames.push(f.to_vec());
            true
        });
        let mut assembler = Assembler::default();
        let out = assembler.receive(&frames[0]);
        assert_eq!(out.len(), HEADER_BYTES + 5);
        assert_eq!(read_u32(&out), TEXT);
        assert_eq!(read_u32(&out[4..]), 9);
        assert_eq!(read_u32(&out[8..]), 5);
        assert_eq!(read_u32(&out[12..]), 0);
        assert_eq!(&out[HEADER_BYTES..], b"hello");
    }

    #[test]
    fn send_rejects_invalid() {
        assert!(!send_text("", 1, 4096, |_| true));
        assert!(!send_text("hi", 1, HEADER_BYTES, |_| true));
    }

    #[test]
    fn valid_text_boundary_codepoints() {
        assert!(valid_text(&[0xf4, 0x8f, 0xbf, 0xbf], MAX_TEXT_BYTES)); // U+10FFFF
        assert!(!valid_text(&[0xf5, 0x80, 0x80, 0x80], MAX_TEXT_BYTES)); // lead above U+10FFFF
        assert!(!valid_text(&[0xc2], MAX_TEXT_BYTES)); // truncated 2-byte sequence
        assert!(!valid_text(&[0xe4, 0xa0], MAX_TEXT_BYTES)); // truncated 3-byte sequence
        assert!(!valid_text(&[0xf0, 0x90, 0x80], MAX_TEXT_BYTES)); // truncated 4-byte sequence
        assert!(!valid_text(&[0xe0, 0x80, 0x80], MAX_TEXT_BYTES)); // overlong 3-byte
        assert!(valid_text(&[0xc2, 0x80], MAX_TEXT_BYTES)); // U+0080
        assert!(valid_text(b"abc", 3)); // exactly at the limit
    }

    #[test]
    fn send_text_chunks_to_message_limit() {
        let payload = "x".repeat(20);
        let mut frames = Vec::new();
        assert!(send_text(&payload, 1, HEADER_BYTES + 4, |f| {
            frames.push(f.to_vec());
            true
        }));
        assert_eq!(frames.len(), 5);
        for frame in &frames {
            assert_eq!(frame.len(), HEADER_BYTES + 4);
        }
    }

    #[test]
    fn send_text_stops_on_send_failure() {
        let payload = "x".repeat(CHUNK_BYTES + 10);
        let mut sent = 0;
        assert!(!send_text(&payload, 1, HEADER_BYTES + CHUNK_BYTES, |_| {
            sent += 1;
            sent < 2
        }));
        assert_eq!(sent, 2);
    }

    #[test]
    fn cancel_drops_the_in_flight_value() {
        let payload = "x".repeat(CHUNK_BYTES + 10);
        let mut frames = Vec::new();
        assert!(send_text(&payload, 42, HEADER_BYTES + CHUNK_BYTES, |f| {
            frames.push(f.to_vec());
            true
        }));
        let mut assembler = Assembler::default();
        assert!(assembler
            .receive_text(&frames[0], MAX_TEXT_BYTES)
            .is_empty());
        assert_eq!(assembler.cancel(), 42);
        // A stale continuation chunk of the cancelled value is rejected.
        assert!(assembler
            .receive_text(&frames[1], MAX_TEXT_BYTES)
            .is_empty());

        // The assembler accepts a fresh value afterwards.
        let mut fresh = Vec::new();
        assert!(send_text("hello", 7, 4096, |f| {
            fresh.push(f.to_vec());
            true
        }));
        assert_eq!(assembler.receive_text(&fresh[0], MAX_TEXT_BYTES), b"hello");
    }

    #[test]
    fn offset_zero_frame_supersedes_in_flight_value() {
        let mut old = Vec::new();
        assert!(send_text(
            &"x".repeat(CHUNK_BYTES + 10),
            1,
            HEADER_BYTES + CHUNK_BYTES,
            |f| {
                old.push(f.to_vec());
                true
            }
        ));
        let mut fresh = Vec::new();
        assert!(send_text("replacement", 2, 4096, |f| {
            fresh.push(f.to_vec());
            true
        }));
        let mut assembler = Assembler::default();
        assert!(assembler.receive_text(&old[0], MAX_TEXT_BYTES).is_empty());
        assert_eq!(
            assembler.receive_text(&fresh[0], MAX_TEXT_BYTES),
            b"replacement"
        );
        // The superseded value's continuation is rejected.
        assert!(assembler.receive_text(&old[1], MAX_TEXT_BYTES).is_empty());
    }

    #[test]
    fn assembler_rejects_malformed_frames() {
        let mut assembler = Assembler::default();
        let mut partial = Vec::new();
        assert!(send_text(
            &"x".repeat(CHUNK_BYTES + 10),
            5,
            HEADER_BYTES + CHUNK_BYTES,
            |f| {
                partial.push(f.to_vec());
                true
            }
        ));
        assert!(assembler
            .receive_text(&partial[0], MAX_TEXT_BYTES)
            .is_empty());

        let rejects: [Vec<u8>; 9] = [
            frame(READ, 5, 10, 0, b"0123456789"),               // wrong kind
            frame(TEXT, 5, 0, 0, b"x"),                         // zero total
            frame(TEXT, 5, MAX_TEXT_BYTES as u32 + 1, 0, b"x"), // total above limit
            frame(TEXT, 5, 5, 10, b"x"),                        // offset beyond total
            frame(TEXT, 5, 10, 0, b"a\0b"),                     // NUL in payload
            frame(TEXT, 5, 10, 0, b"0123456789a"),              // payload beyond total
            frame(TEXT, 5, 10, 0, b""),                         // empty payload
            vec![0u8; HEADER_BYTES + CHUNK_BYTES + 1],          // oversized frame
            vec![0u8; 8],                                       // too short
        ];
        for reject in &rejects {
            assert!(assembler.receive_text(reject, MAX_TEXT_BYTES).is_empty());
        }
        // Every rejection reset the in-flight value.
        assert!(assembler
            .receive_text(&partial[1], MAX_TEXT_BYTES)
            .is_empty());
    }

    #[test]
    fn receive_returns_empty_for_malformed_frames() {
        let mut assembler = Assembler::default();
        assert!(assembler
            .receive(&frame(READ, 1, 5, 0, b"hello"))
            .is_empty());
        assert!(assembler.receive(&[0u8; 4]).is_empty());
        // State was reset, so a well-formed frame assembles normally.
        let mut ok = Vec::new();
        assert!(send_text("hello", 2, 4096, |f| {
            ok.push(f.to_vec());
            true
        }));
        assert_eq!(assembler.receive(&ok[0]), frame(TEXT, 2, 5, 0, b"hello"));
    }
}
