//! File-transfer wire framing, from `file_transfer_format.h` / `file_transfer.cpp`.
//!
//! All multi-byte fields are little-endian. The chunk header is 31 bytes and the
//! acknowledgement is 28 bytes; both layouts must stay byte-identical to the C++
//! implementation.

/// Chunk magic, `'JNTM'`.
pub const FILE_CHUNK_MAGIC: u32 = 0x4A4E_544D;
/// Ack magic, `'JNTC'`.
pub const FILE_ACK_MAGIC: u32 = 0x4A4E_5443;
/// Flag marking a header-only cancellation.
pub const FILE_CANCEL_FLAG: u8 = 0x04;
/// First chunk of a file (carries the name).
pub const FILE_FLAG_FIRST: u8 = 0x01;
/// Last chunk of a file.
pub const FILE_FLAG_LAST: u8 = 0x02;

/// Serialized size of [`FileChunkHeader`].
pub const FILE_CHUNK_HEADER_SIZE: usize = 31;
/// Serialized size of [`FileTransferAck`].
pub const FILE_TRANSFER_ACK_SIZE: usize = 28;

/// A decoded file-chunk header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileChunkHeader {
    pub magic: u32,
    pub file_id: u32,
    pub offset: u64,
    pub total_size: u64,
    pub chunk_size: u32,
    pub name_len: u16,
    pub flags: u8,
}

/// A decoded file-transfer acknowledgement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileTransferAck {
    pub magic: u32,
    pub file_id: u32,
    pub acked_offset: u64,
    pub total_size: u64,
    pub flags: u32,
}

/// A decoded chunk borrowing its payload from the input buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileChunkView<'a> {
    pub header: FileChunkHeader,
    /// Raw name bytes; file names are not guaranteed to be UTF-8.
    pub file_name: &'a [u8],
    pub payload: &'a [u8],
}

fn write_u32(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(buf: &mut [u8], at: usize, value: u64) {
    buf[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn write_u16(buf: &mut [u8], at: usize, value: u16) {
    buf[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn read_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

fn read_u64(buf: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[at..at + 8]);
    u64::from_le_bytes(bytes)
}

fn read_u16(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

fn encode_chunk_header(header: &FileChunkHeader) -> [u8; FILE_CHUNK_HEADER_SIZE] {
    let mut out = [0u8; FILE_CHUNK_HEADER_SIZE];
    write_u32(&mut out, 0, header.magic);
    write_u32(&mut out, 4, header.file_id);
    write_u64(&mut out, 8, header.offset);
    write_u64(&mut out, 16, header.total_size);
    write_u32(&mut out, 24, header.chunk_size);
    write_u16(&mut out, 28, header.name_len);
    out[30] = header.flags;
    out
}

fn decode_chunk_header(buf: &[u8]) -> FileChunkHeader {
    FileChunkHeader {
        magic: read_u32(buf, 0),
        file_id: read_u32(buf, 4),
        offset: read_u64(buf, 8),
        total_size: read_u64(buf, 16),
        chunk_size: read_u32(buf, 24),
        name_len: read_u16(buf, 28),
        flags: buf[30],
    }
}

/// Encodes one chunk. Returns an empty buffer when the arguments are invalid.
pub fn encode_file_chunk(
    file_id: u32,
    offset: u64,
    total_size: u64,
    data: &[u8],
    file_name: Option<&str>,
    is_first: bool,
    is_last: bool,
) -> Vec<u8> {
    let name_bytes = match (file_name, is_first) {
        (Some(name), true) => name.as_bytes(),
        _ => &[],
    };
    let data_size = data.len() as u64;
    if name_bytes.len() > u16::MAX as usize
        || offset > total_size
        || data_size > total_size - offset
    {
        return Vec::new();
    }

    let header = FileChunkHeader {
        magic: FILE_CHUNK_MAGIC,
        file_id,
        offset,
        total_size,
        chunk_size: data.len() as u32,
        name_len: name_bytes.len() as u16,
        flags: (if is_first { FILE_FLAG_FIRST } else { 0 })
            | (if is_last { FILE_FLAG_LAST } else { 0 }),
    };

    let mut out = Vec::with_capacity(FILE_CHUNK_HEADER_SIZE + name_bytes.len() + data.len());
    out.extend_from_slice(&encode_chunk_header(&header));
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);
    out
}

/// Encodes a header-only cancellation on the reliable stream.
pub fn encode_file_cancel(file_id: u32, total_size: u64) -> Vec<u8> {
    let header = FileChunkHeader {
        magic: FILE_CHUNK_MAGIC,
        file_id,
        offset: 0,
        total_size,
        chunk_size: 0,
        name_len: 0,
        flags: FILE_CANCEL_FLAG,
    };
    encode_chunk_header(&header).to_vec()
}

/// Decodes a chunk. Returns `None` on any framing violation.
pub fn decode_file_chunk(data: &[u8]) -> Option<FileChunkView<'_>> {
    if data.len() < FILE_CHUNK_HEADER_SIZE {
        return None;
    }
    let header = decode_chunk_header(data);
    if header.magic != FILE_CHUNK_MAGIC {
        return None;
    }
    let name_size = header.name_len as usize;
    let payload_size = header.chunk_size as usize;
    if name_size > data.len() - FILE_CHUNK_HEADER_SIZE {
        return None;
    }
    let payload_offset = FILE_CHUNK_HEADER_SIZE + name_size;
    if payload_size > data.len() - payload_offset
        || header.offset > header.total_size
        || payload_size as u64 > header.total_size - header.offset
    {
        return None;
    }
    let name_bytes = &data[FILE_CHUNK_HEADER_SIZE..payload_offset];
    Some(FileChunkView {
        header,
        file_name: name_bytes,
        payload: &data[payload_offset..payload_offset + payload_size],
    })
}

/// Encodes an acknowledgement.
pub fn encode_file_transfer_ack(ack: &FileTransferAck) -> [u8; FILE_TRANSFER_ACK_SIZE] {
    let mut out = [0u8; FILE_TRANSFER_ACK_SIZE];
    write_u32(&mut out, 0, ack.magic);
    write_u32(&mut out, 4, ack.file_id);
    write_u64(&mut out, 8, ack.acked_offset);
    write_u64(&mut out, 16, ack.total_size);
    write_u32(&mut out, 24, ack.flags);
    out
}

/// Decodes an acknowledgement; requires the exact size, magic and offset bound.
pub fn decode_file_transfer_ack(data: &[u8]) -> Option<FileTransferAck> {
    if data.len() != FILE_TRANSFER_ACK_SIZE {
        return None;
    }
    let ack = FileTransferAck {
        magic: read_u32(data, 0),
        file_id: read_u32(data, 4),
        acked_offset: read_u64(data, 8),
        total_size: read_u64(data, 16),
        flags: read_u32(data, 24),
    };
    if ack.magic == FILE_ACK_MAGIC && ack.acked_offset <= ack.total_size {
        Some(ack)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_sizes_are_stable() {
        assert_eq!(FILE_CHUNK_HEADER_SIZE, 31);
        assert_eq!(FILE_TRANSFER_ACK_SIZE, 28);
    }

    #[test]
    fn chunk_round_trip() {
        let payload = b"CaCrRemote wire";
        let encoded = encode_file_chunk(
            17,
            0,
            payload.len() as u64,
            payload,
            Some("example.txt"),
            true,
            true,
        );
        let chunk = decode_file_chunk(&encoded).expect("decodes");
        assert_eq!(chunk.header.file_id, 17);
        assert_eq!(chunk.file_name, b"example.txt");
        assert_eq!(chunk.payload, payload);
        assert_eq!(chunk.header.flags, FILE_FLAG_FIRST | FILE_FLAG_LAST);
    }

    #[test]
    fn truncated_chunk_is_rejected() {
        let payload = b"CaCrRemote wire";
        let encoded = encode_file_chunk(
            17,
            0,
            payload.len() as u64,
            payload,
            Some("example.txt"),
            true,
            true,
        );
        assert!(decode_file_chunk(&encoded[..encoded.len() - 1]).is_none());
    }

    #[test]
    fn encode_rejects_bad_bounds() {
        let payload = b"CaCrRemote wire";
        let total = payload.len() as u64;
        assert!(encode_file_chunk(17, total + 1, total, &[], None, false, false).is_empty());
        assert!(encode_file_chunk(17, total, total, &payload[..1], None, false, false).is_empty());
        let oversized = "x".repeat(u16::MAX as usize + 1);
        assert!(encode_file_chunk(17, 0, 0, &[], Some(&oversized), true, true).is_empty());
    }

    #[test]
    fn cancel_header() {
        let cancel = encode_file_cancel(5, 1234);
        assert_eq!(cancel.len(), FILE_CHUNK_HEADER_SIZE);
        let view = decode_file_chunk(&cancel).expect("cancel decodes");
        assert_eq!(view.header.flags, FILE_CANCEL_FLAG);
        assert_eq!(view.header.file_id, 5);
        assert_eq!(view.header.total_size, 1234);
        assert!(view.payload.is_empty());
    }

    #[test]
    fn ack_round_trip_and_bounds() {
        let ack = FileTransferAck {
            magic: FILE_ACK_MAGIC,
            file_id: 17,
            acked_offset: 13,
            total_size: 13,
            flags: 1,
        };
        let encoded = encode_file_transfer_ack(&ack);
        let decoded = decode_file_transfer_ack(&encoded).expect("decodes");
        assert_eq!(decoded, ack);
        assert!(decode_file_transfer_ack(&encoded[..encoded.len() - 1]).is_none());
        let bad = FileTransferAck {
            acked_offset: 14,
            ..ack
        };
        assert!(decode_file_transfer_ack(&encode_file_transfer_ack(&bad)).is_none());
    }

    #[test]
    fn decode_rejects_bad_magic_and_oversized_header_fields() {
        let payload = b"data";
        let encoded = encode_file_chunk(1, 0, payload.len() as u64, payload, None, true, true);
        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xff;
        assert!(decode_file_chunk(&bad_magic).is_none());

        let header = |name_len: u16, chunk_size: u32, offset: u64, total: u64| {
            encode_chunk_header(&FileChunkHeader {
                magic: FILE_CHUNK_MAGIC,
                file_id: 1,
                offset,
                total_size: total,
                chunk_size,
                name_len,
                flags: FILE_FLAG_FIRST,
            })
            .to_vec()
        };
        // name_len beyond the available buffer
        assert!(decode_file_chunk(&header(100, 0, 0, 0)).is_none());
        // chunk_size beyond the declared total
        assert!(decode_file_chunk(&header(0, 8, 0, 4)).is_none());
        // chunk_size beyond the payload actually present
        let mut oversized = header(0, 100, 0, 100);
        oversized.extend_from_slice(payload);
        assert!(decode_file_chunk(&oversized).is_none());
        // offset beyond total_size
        assert!(decode_file_chunk(&header(0, 0, 5, 4)).is_none());
    }

    #[test]
    fn decode_accepts_header_only_chunk_at_end_offset() {
        let encoded = encode_file_chunk(1, 8, 8, &[], None, false, false);
        let view = decode_file_chunk(&encoded).expect("decodes");
        assert_eq!(view.header.offset, 8);
        assert_eq!(view.header.total_size, 8);
        assert!(view.payload.is_empty());
        assert!(view.file_name.is_empty());
    }

    #[test]
    fn encode_ignores_name_without_first_flag() {
        let encoded = encode_file_chunk(3, 0, 5, b"hello", Some("name.txt"), false, false);
        let view = decode_file_chunk(&encoded).expect("decodes");
        assert_eq!(view.header.name_len, 0);
        assert!(view.file_name.is_empty());
        assert_eq!(view.header.flags, 0);
        assert_eq!(view.payload, b"hello");
    }

    #[test]
    fn ack_rejects_wrong_magic() {
        let ack = FileTransferAck {
            magic: FILE_CHUNK_MAGIC,
            file_id: 1,
            acked_offset: 0,
            total_size: 10,
            flags: 0,
        };
        assert!(decode_file_transfer_ack(&encode_file_transfer_ack(&ack)).is_none());
    }
}
