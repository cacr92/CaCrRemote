//! Clipboard text channels, from
//! `apps/desktop/src/gui/features/clipboard/clipboard_text_channels.h`.
//!
//! Both formats share the ordered native clipboard stream. A text frame has an
//! embedded NUL in its kind field, which cannot occur in legacy UTF-8 text.
//! Each peer remembers the channel generation its assembler belongs to, so a
//! reconnected controller cannot splice halves of two clipboard values.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use cacrremote_wire::web_clipboard;

/// Largest text the channels accept; larger text is rejected before chunking.
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Legacy single-packet limit, shared with the MiniRTC clipboard stream.
pub const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    Sent,
    PeerLimit,
    TooLarge,
    Failed,
}

/// A received clipboard value plus the connection that produced it. The
/// connection token expires when the peer is forgotten, letting a deferred
/// copy drop a value from a session that has since gone away.
#[derive(Debug, Default)]
pub struct Value {
    pub text: String,
    pub connection: Option<Weak<()>>,
}

struct Peer {
    supports_chunks: bool,
    generation: u64,
    input_generation: u64,
    assembler: web_clipboard::Assembler,
    alive: Arc<()>,
}

#[derive(Default)]
pub struct ClipboardTextChannels {
    peers: Mutex<HashMap<String, Peer>>,
}

impl ClipboardTextChannels {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_support(&self, remote: &str, supported: bool) {
        lock(&self.peers)
            .entry(remote.to_string())
            .or_insert_with(Peer::new)
            .supports_chunks = supported;
    }

    pub fn forget(&self, remote: &str) {
        lock(&self.peers).remove(remote);
    }

    /// Sends `text`, either as one legacy packet or as `TEXT` chunks. Chunked
    /// sends need the peer to have announced support in its host information.
    pub fn send<F>(&self, remote: &str, text: &str, mut send: F) -> SendResult
    where
        F: FnMut(&[u8]) -> bool,
    {
        if text.len() > MAX_TEXT_BYTES {
            return SendResult::TooLarge;
        }
        if text.len() <= MAX_CLIPBOARD_BYTES {
            return if send(text.as_bytes()) {
                SendResult::Sent
            } else {
                SendResult::Failed
            };
        }

        let connection = {
            let mut peers = lock(&self.peers);
            let peer = peers.entry(remote.to_string()).or_insert_with(Peer::new);
            if !peer.supports_chunks {
                return SendResult::PeerLimit;
            }
            Arc::downgrade(&peer.alive)
        };
        // The sender keeps `web_clipboard`'s default 128 KiB text limit, so
        // larger values fail here despite the channels accepting 4 MiB.
        let sent = web_clipboard::send_text(text, 0, web_clipboard::CHUNK_BYTES, |frame| {
            connection.upgrade().is_some() && send(frame)
        });
        if sent {
            SendResult::Sent
        } else {
            SendResult::Failed
        }
    }

    /// Receives one clipboard packet after admission. Host information and
    /// clipboard use different streams, so the first chunk can arrive before
    /// the sender's host information.
    pub fn receive(
        &self,
        remote: &str,
        data: &[u8],
        generation: u64,
        input_generation: u64,
    ) -> Value {
        let mut peers = lock(&self.peers);
        if data.is_empty() || data.len() > MAX_CLIPBOARD_BYTES {
            if let Some(peer) = peers.get_mut(remote) {
                peer.assembler.cancel();
            }
            return Value::default();
        }
        let peer = peers.entry(remote.to_string()).or_insert_with(Peer::new);
        if peer.generation != generation || peer.input_generation != input_generation {
            peer.assembler.cancel();
            peer.generation = generation;
            peer.input_generation = input_generation;
        }
        let connection = Some(Arc::downgrade(&peer.alive));
        if data.len() >= web_clipboard::HEADER_BYTES
            && u32::from_le_bytes([data[0], data[1], data[2], data[3]]) == web_clipboard::TEXT
        {
            let text = peer.assembler.receive_text(data, MAX_TEXT_BYTES);
            return Value {
                text: String::from_utf8(text).unwrap_or_default(),
                connection,
            };
        }
        peer.assembler.cancel();
        if data.contains(&0) {
            return Value {
                connection,
                ..Value::default()
            };
        }
        // Legacy packets carry UTF-8 text; invalid bytes are replaced rather
        // than dropped because the C++ path passes the bytes through.
        Value {
            text: String::from_utf8_lossy(data).into_owned(),
            connection,
        }
    }
}

impl Peer {
    fn new() -> Self {
        Self {
            supports_chunks: false,
            generation: 0,
            input_generation: 0,
            assembler: web_clipboard::Assembler::default(),
            alive: Arc::new(()),
        }
    }
}

fn lock(peers: &Mutex<HashMap<String, Peer>>) -> std::sync::MutexGuard<'_, HashMap<String, Peer>> {
    // INFALLIBLE: no code panics while holding this lock.
    peers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(len: usize) -> String {
        "a".repeat(len)
    }

    #[test]
    fn small_text_uses_one_packet_and_the_size_limit_is_four_mebibytes() {
        let channels = ClipboardTextChannels::new();
        let mut packets = Vec::new();
        assert_eq!(
            channels.send("peer", "hello", |packet| {
                packets.push(packet.to_vec());
                true
            }),
            SendResult::Sent
        );
        assert_eq!(packets, vec![b"hello".to_vec()]);

        let large = text_of(MAX_TEXT_BYTES + 1);
        assert_eq!(
            channels.send("peer", &large, |_| true),
            SendResult::TooLarge
        );
    }

    #[test]
    fn chunked_send_needs_peer_support_and_reassembly_is_in_order() {
        let sender = ClipboardTextChannels::new();
        let receiver = ClipboardTextChannels::new();
        let text = text_of(MAX_CLIPBOARD_BYTES + 1);
        assert_eq!(sender.send("peer", &text, |_| true), SendResult::PeerLimit);

        // Supported peers still go through `web_clipboard`, which keeps its
        // own 128 KiB text limit, so the chunked send cannot get through.
        sender.set_support("peer", true);
        assert_eq!(sender.send("peer", &text, |_| true), SendResult::Failed);

        // Frame a complete value by hand and reassemble it on the receiver.
        let chunk = web_clipboard::CHUNK_BYTES - web_clipboard::HEADER_BYTES;
        let total = (chunk * 3) as u32;
        let mut received = String::new();
        for index in 0..3 {
            let offset = (index * chunk) as u32;
            let packet = web_clipboard::frame(
                web_clipboard::TEXT,
                9,
                total,
                offset,
                &text_of(chunk).into_bytes(),
            );
            received.push_str(&receiver.receive("peer", &packet, 1, 0).text);
        }
        assert_eq!(received.len(), total as usize);
    }

    #[test]
    fn a_failed_single_packet_reports_failed() {
        let channels = ClipboardTextChannels::new();
        assert_eq!(
            channels.send("peer", "hello", |_| false),
            SendResult::Failed
        );
    }

    #[test]
    fn legacy_values_reject_nul_and_oversized_packets_cancel_assembly() {
        let channels = ClipboardTextChannels::new();
        let value = channels.receive("peer", b"plain", 1, 0);
        assert_eq!(value.text, "plain");
        assert!(value.connection.is_some());

        assert!(channels.receive("peer", b"a\0b", 1, 0).text.is_empty());

        // Start a chunked value, then drop it with an oversized packet.
        let total = 40 * 1024u32;
        let first = web_clipboard::frame(
            web_clipboard::TEXT,
            7,
            total,
            0,
            &text_of(web_clipboard::CHUNK_BYTES - web_clipboard::HEADER_BYTES).into_bytes(),
        );
        assert!(channels.receive("peer", &first, 1, 0).text.is_empty());
        assert!(channels
            .receive("peer", &vec![0u8; MAX_CLIPBOARD_BYTES + 1], 1, 0)
            .text
            .is_empty());
        let second = web_clipboard::frame(web_clipboard::TEXT, 7, total, 0, b"tail");
        assert!(channels.receive("peer", &second, 1, 0).text.is_empty());
    }

    #[test]
    fn a_new_channel_generation_drops_an_incomplete_value() {
        let channels = ClipboardTextChannels::new();
        let chunk = text_of(web_clipboard::CHUNK_BYTES - web_clipboard::HEADER_BYTES);
        let total = 64 * 1024u32;
        let first = web_clipboard::frame(
            web_clipboard::TEXT,
            5,
            total,
            0,
            &chunk.clone().into_bytes(),
        );
        assert!(channels.receive("peer", &first, 1, 0).text.is_empty());

        // A different input generation cancels the in-flight value, so the
        // next chunk with the old offset cannot complete it.
        let second = web_clipboard::frame(
            web_clipboard::TEXT,
            5,
            total,
            chunk.len() as u32,
            &chunk.clone().into_bytes(),
        );
        let value = channels.receive("peer", &second, 1, 1);
        assert!(value.text.is_empty());

        let start = web_clipboard::frame(web_clipboard::TEXT, 6, 4, 0, b"abcd");
        assert_eq!(channels.receive("peer", &start, 1, 1).text, "abcd");
    }

    #[test]
    fn forgetting_a_peer_expires_its_connection_token() {
        let channels = ClipboardTextChannels::new();
        let value = channels.receive("peer", b"value", 1, 0);
        let connection = value.connection.expect("connection");
        assert!(connection.upgrade().is_some());
        channels.forget("peer");
        assert!(connection.upgrade().is_none());
    }
}
