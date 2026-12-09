//! Loopback WebSocket preview channel, from `apps/cli/video_server.cpp`.
//!
//! JSON-RPC carries only grants and diagnostics; encoded and decoded pictures
//! stay in the native process and go over the same loopback socket.

use std::collections::{HashMap, VecDeque};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossdesk_controller::controller_session::AudioFrame;
use crossdesk_controller::latest_frame::DecodedFrame;
use serde_json::{json, Value};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::{accept_hdr, Error as WebSocketError, Message};

const MAX_ENCODED: usize = 4 * 1024 * 1024;
const MAX_QUEUED: usize = 8 * 1024 * 1024;
const MAX_CLIENTS: usize = 16;
const MAX_AUTHORIZED: usize = 8;
const MAX_TICKETS: usize = 32;
const QUEUE_LIMIT: usize = 60;
const READ_TIMEOUT: Duration = Duration::from_millis(50);

/// One preview authorization, minted by the automation owner.
pub struct VideoGrant {
    pub ticket: String,
    pub view: String,
    pub session: String,
    pub origin: String,
    pub view_generation: u64,
    pub apps: bool,
}

/// Encoded picture from the controller's encoder.
#[derive(Clone, Default)]
pub struct EncodedVideoFrame {
    pub generation: u64,
    pub sequence: u64,
    pub timestamp_us: u64,
    pub key: bool,
    pub data: Vec<u8>,
}

fn token(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn app_origin(value: &str) -> bool {
    value == "null"
        || (value.len() > 8
            && value.len() <= 256
            && value.starts_with("https://")
            && !value[8..].bytes().any(|byte| {
                matches!(
                    byte,
                    b'/' | b'?' | b'#' | b'@' | b'\\' | b' ' | b'\t' | b'\r' | b'\n'
                )
            }))
}

fn browser_origin(value: &str) -> bool {
    const PREFIX: &str = "http://127.0.0.1:";
    let Some(port) = value.strip_prefix(PREFIX) else {
        return false;
    };
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port
            .parse::<u32>()
            .is_ok_and(|port| (1..=65535).contains(&port))
}

fn number(out: &mut Vec<u8>, value: u64, bytes: usize) {
    for shift in (0..bytes).rev() {
        out.push((value >> (shift * 8)) as u8);
    }
}

fn epoch_micros(queued: Instant) -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(Instant::now);
    epoch.elapsed().saturating_sub(queued.elapsed()).as_micros() as u64
}

struct Ticket {
    grant: VideoGrant,
    expires: Instant,
}

struct Receipt {
    generation: u32,
    sequence: u32,
    bytes: usize,
    sent: Instant,
}

struct Client {
    origin: Mutex<String>,
    view: Mutex<String>,
    session: Mutex<String>,
    view_generation: Mutex<u64>,
    authorized: AtomicBool,
    waiting_key: AtomicBool,
    cursor_revision: AtomicU64,
    bytes: AtomicUsize,
    opened: Instant,
    pinged: Mutex<Instant>,
    receipts: Mutex<VecDeque<Receipt>>,
    sender: SyncSender<Outgoing>,
    closed: AtomicBool,
}

enum Outgoing {
    Binary(Arc<Vec<u8>>),
    Text(String),
    Ping,
    Close,
}

struct Shared {
    authority: String,
    clients: Mutex<HashMap<u64, Arc<Client>>>,
    tickets: Mutex<HashMap<String, Ticket>>,
    viewers: AtomicUsize,
    outstanding: AtomicUsize,
    dropped: AtomicUsize,
    key_requested: AtomicBool,
    last_key_request: Mutex<Instant>,
    generation: AtomicU64,
    connected: AtomicBool,
    decoded: AtomicBool,
    audio: Mutex<(VecDeque<AudioFrame>, usize)>,
    cursor: Mutex<(Value, u64)>,
    queue: Mutex<(VecDeque<EncodedVideoFrame>, usize)>,
    wait_key: AtomicBool,
    next_client: AtomicU64,
    stop: AtomicBool,
}

impl Shared {
    fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn request_key(&self) {
        let mut last = Self::lock(&self.last_key_request);
        if last.elapsed() < Duration::from_secs(1) {
            return;
        }
        *last = Instant::now();
        self.key_requested.store(true, Ordering::Relaxed);
    }

    fn drop_client(&self, id: u64) {
        let client = Self::lock(&self.clients).remove(&id);
        if let Some(client) = client {
            if client.authorized.load(Ordering::Relaxed) {
                self.viewers.fetch_sub(1, Ordering::Relaxed);
            }
            self.outstanding
                .fetch_sub(client.bytes.load(Ordering::Relaxed), Ordering::Relaxed);
            client.closed.store(true, Ordering::Relaxed);
            let _ = client.sender.try_send(Outgoing::Close);
        }
    }

    fn revoke(&self, view: &str) {
        Self::lock(&self.tickets).retain(|_, ticket| !view.is_empty() && ticket.grant.view != view);
        let ids: Vec<u64> = Self::lock(&self.clients)
            .iter()
            .filter(|(_, client)| view.is_empty() || *Self::lock(&client.view) == view)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.drop_client(id);
        }
    }

    fn publish(&self, packet: &Packet) {
        if !self.connected.load(Ordering::Relaxed)
            || packet.generation() != self.generation.load(Ordering::Relaxed)
            || packet.raw.is_some() != self.decoded.load(Ordering::Relaxed)
        {
            return;
        }
        let decoded = self.decoded.load(Ordering::Relaxed);
        let clients: Vec<Arc<Client>> = Self::lock(&self.clients).values().cloned().collect();
        let message = Arc::new(packet.encode(decoded));
        for client in clients {
            if !client.authorized.load(Ordering::Relaxed) {
                continue;
            }
            let receipts_len = Self::lock(&client.receipts).len();
            let buffered = client.bytes.load(Ordering::Relaxed);
            if decoded {
                if receipts_len > 0 {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            } else if receipts_len >= 8 || buffered >= 1024 * 1024 {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                client.waiting_key.store(true, Ordering::Relaxed);
                self.request_key();
                continue;
            }
            if !decoded && client.waiting_key.load(Ordering::Relaxed) && !packet.key() {
                self.request_key();
                continue;
            }
            // ACKs are hints, not proof a client read the socket; a full send
            // queue also counts as backpressure.
            if client
                .sender
                .try_send(Outgoing::Binary(Arc::clone(&message)))
                .is_err()
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                client.waiting_key.store(true, Ordering::Relaxed);
                if !decoded {
                    self.request_key();
                }
                continue;
            }
            client.waiting_key.store(false, Ordering::Relaxed);
            client.bytes.fetch_add(message.len(), Ordering::Relaxed);
            self.outstanding.fetch_add(message.len(), Ordering::Relaxed);
            Self::lock(&client.receipts).push_back(Receipt {
                generation: packet.generation() as u32,
                sequence: packet.sequence() as u32,
                bytes: message.len(),
                sent: Instant::now(),
            });
        }
    }

    fn maintain(&self) {
        let now = Instant::now();
        let audio = {
            let mut queue = Self::lock(&self.audio);
            queue.1 = 0;
            std::mem::take(&mut queue.0)
        };
        let generation = self.generation.load(Ordering::Relaxed);
        if self.connected.load(Ordering::Relaxed) {
            for frame in audio {
                if frame.generation != generation {
                    continue;
                }
                let mut bytes = Vec::with_capacity(20 + frame.pcm.len());
                number(&mut bytes, 0x4344_4131, 4);
                number(&mut bytes, frame.generation, 4);
                number(&mut bytes, frame.sequence, 4);
                number(&mut bytes, 48_000, 4);
                number(&mut bytes, 1, 2);
                number(&mut bytes, 16, 2);
                bytes.extend_from_slice(&frame.pcm);
                let bytes = Arc::new(bytes);
                for client in Self::lock(&self.clients).values() {
                    if client.authorized.load(Ordering::Relaxed) {
                        let _ = client.sender.try_send(Outgoing::Binary(Arc::clone(&bytes)));
                    }
                }
            }
        }
        let (cursor, revision) = {
            let cursor = Self::lock(&self.cursor);
            (cursor.0.clone(), cursor.1)
        };
        if !cursor.is_null() {
            let text = cursor.to_string();
            for client in Self::lock(&self.clients).values() {
                if client.authorized.load(Ordering::Relaxed)
                    && client.cursor_revision.load(Ordering::Relaxed) != revision
                    && client.sender.try_send(Outgoing::Text(text.clone())).is_ok()
                {
                    client.cursor_revision.store(revision, Ordering::Relaxed);
                }
            }
        }
        Self::lock(&self.tickets).retain(|_, ticket| ticket.expires > now);
        let ids: Vec<u64> = Self::lock(&self.clients)
            .iter()
            .filter_map(|(id, client)| {
                if !client.authorized.load(Ordering::Relaxed) {
                    return (now.duration_since(client.opened) >= Duration::from_secs(3))
                        .then_some(*id);
                }
                let stale = Self::lock(&client.receipts).front().is_some_and(|receipt| {
                    now.duration_since(receipt.sent) >= Duration::from_secs(10)
                });
                if stale {
                    return Some(*id);
                }
                let mut pinged = Self::lock(&client.pinged);
                if now.duration_since(*pinged) >= Duration::from_secs(10) {
                    *pinged = now;
                    if client.sender.try_send(Outgoing::Ping).is_err() {
                        return Some(*id);
                    }
                }
                None
            })
            .collect();
        for id in ids {
            self.drop_client(id);
        }
    }

    fn message(&self, id: u64, text: &str) {
        let Some(client) = Self::lock(&self.clients).get(&id).cloned() else {
            return;
        };
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(text) else {
            self.drop_client(id);
            return;
        };
        if !client.authorized.load(Ordering::Relaxed) {
            if object.len() != 1 {
                self.drop_client(id);
                return;
            }
            let Some(Value::String(ticket)) = object.get("ticket") else {
                self.drop_client(id);
                return;
            };
            let Some(ticket) = Self::lock(&self.tickets).remove(ticket) else {
                self.drop_client(id);
                return;
            };
            let origin = Self::lock(&client.origin).clone();
            let allowed = self.connected.load(Ordering::Relaxed)
                && ticket.expires > Instant::now()
                && self.viewers.load(Ordering::Relaxed) < MAX_AUTHORIZED
                && (origin == ticket.grant.origin || (ticket.grant.apps && app_origin(&origin)));
            if !allowed {
                self.drop_client(id);
                return;
            }
            *Self::lock(&client.view) = ticket.grant.view;
            *Self::lock(&client.session) = ticket.grant.session;
            *Self::lock(&client.view_generation) = ticket.grant.view_generation;
            client.authorized.store(true, Ordering::Relaxed);
            self.viewers.fetch_add(1, Ordering::Relaxed);
            self.key_requested.store(true, Ordering::Relaxed);
            return;
        }
        let message_type = object.get("type").and_then(Value::as_str).unwrap_or("");
        if message_type == "keyframe" && object.len() == 1 && !self.decoded.load(Ordering::Relaxed)
        {
            client.waiting_key.store(true, Ordering::Relaxed);
            self.request_key();
            return;
        }
        let (Some(generation), Some(sequence)) = (
            object.get("generation").and_then(Value::as_u64),
            object.get("sequence").and_then(Value::as_u64),
        ) else {
            self.drop_client(id);
            return;
        };
        if message_type != "ack" || object.len() != 3 {
            self.drop_client(id);
            return;
        }
        let mut receipts = Self::lock(&client.receipts);
        let Some(front) = receipts.front() else {
            drop(receipts);
            self.drop_client(id);
            return;
        };
        if u64::from(front.generation) != generation || u64::from(front.sequence) != sequence {
            drop(receipts);
            self.drop_client(id);
            return;
        }
        let receipt = receipts.pop_front();
        drop(receipts);
        if let Some(receipt) = receipt {
            client.bytes.fetch_sub(receipt.bytes, Ordering::Relaxed);
            self.outstanding.fetch_sub(receipt.bytes, Ordering::Relaxed);
        }
    }
}

struct Packet {
    raw: Option<DecodedFrame>,
    encoded: EncodedVideoFrame,
}

impl Packet {
    fn generation(&self) -> u64 {
        self.raw
            .as_ref()
            .map_or(self.encoded.generation, |frame| frame.generation)
    }

    fn sequence(&self) -> u64 {
        self.raw
            .as_ref()
            .map_or(self.encoded.sequence, |frame| frame.frame_id)
    }

    fn key(&self) -> bool {
        self.raw.is_some() || self.encoded.key
    }

    fn size(&self) -> usize {
        self.raw
            .as_ref()
            .map_or(24 + self.encoded.data.len(), |frame| 32 + frame.nv12.len())
    }

    fn encode(&self, decoded: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.size());
        number(&mut out, if decoded { 0x4344_4e31 } else { 0x4344_5631 }, 4);
        number(&mut out, self.generation(), 4);
        number(&mut out, self.sequence(), 4);
        let time = self
            .raw
            .as_ref()
            .map_or(self.encoded.timestamp_us, |frame| {
                epoch_micros(frame.queued)
            });
        number(&mut out, time, 8);
        number(&mut out, u64::from(self.key()), 4);
        if let Some(frame) = &self.raw {
            number(&mut out, u64::from(frame.width), 4);
            number(&mut out, u64::from(frame.height), 4);
            out.extend_from_slice(&frame.nv12);
        } else {
            out.extend_from_slice(&self.encoded.data);
        }
        out
    }
}

/// Owns the loopback listener and its threads.
pub struct VideoServer {
    shared: Arc<Shared>,
    accept: Mutex<Option<JoinHandle<()>>>,
    maintenance: Mutex<Option<JoinHandle<()>>>,
    wake: String,
}

impl VideoServer {
    pub fn new() -> Result<Self, String> {
        let listener =
            TcpListener::bind(("127.0.0.1", 0)).map_err(|_| "VIDEO_CHANNEL_UNAVAILABLE")?;
        let authority = format!(
            "127.0.0.1:{}",
            listener
                .local_addr()
                .map_err(|_| "VIDEO_CHANNEL_UNAVAILABLE")?
                .port()
        );
        let shared = Arc::new(Shared {
            authority: authority.clone(),
            clients: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
            viewers: AtomicUsize::new(0),
            outstanding: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
            key_requested: AtomicBool::new(false),
            last_key_request: Mutex::new(Instant::now() - Duration::from_secs(1)),
            generation: AtomicU64::new(0),
            connected: AtomicBool::new(false),
            decoded: AtomicBool::new(false),
            audio: Mutex::new((VecDeque::new(), 0)),
            cursor: Mutex::new((Value::Null, 0)),
            queue: Mutex::new((VecDeque::new(), 0)),
            wait_key: AtomicBool::new(true),
            next_client: AtomicU64::new(1),
            stop: AtomicBool::new(false),
        });
        let accept = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || accept_loop(listener, shared))
        };
        let maintenance = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                while !shared.stop.load(Ordering::Relaxed) {
                    shared.maintain();
                    thread::sleep(Duration::from_millis(33));
                }
            })
        };
        Ok(Self {
            shared,
            accept: Mutex::new(Some(accept)),
            maintenance: Mutex::new(Some(maintenance)),
            wake: authority,
        })
    }

    pub fn url(&self) -> String {
        format!("ws://{}/api/video", self.shared.authority)
    }

    pub fn bind(&self, generation: u64, decoded: bool, connected: bool) {
        let shared = &self.shared;
        if shared.generation.load(Ordering::Relaxed) == generation
            && shared.decoded.load(Ordering::Relaxed) == decoded
            && shared.connected.load(Ordering::Relaxed) == connected
        {
            return;
        }
        shared.revoke("");
        shared.generation.store(generation, Ordering::Relaxed);
        shared.decoded.store(decoded, Ordering::Relaxed);
        shared.connected.store(connected, Ordering::Relaxed);
        shared.key_requested.store(false, Ordering::Relaxed);
        let mut audio = Shared::lock(&shared.audio);
        audio.0.clear();
        audio.1 = 0;
        drop(audio);
        let mut queue = Shared::lock(&shared.queue);
        queue.0.clear();
        queue.1 = 0;
        shared.wait_key.store(true, Ordering::Relaxed);
    }

    pub fn grant(&self, grant: VideoGrant) -> Result<(), String> {
        if !token(&grant.ticket)
            || !token(&grant.view)
            || !token(&grant.session)
            || grant.view_generation == 0
            || !browser_origin(&grant.origin)
        {
            return Err("INVALID_VIDEO_GRANT".into());
        }
        let shared = &self.shared;
        if !shared.connected.load(Ordering::Relaxed) {
            return Err("NOT_READY".into());
        }
        let mut tickets = Shared::lock(&shared.tickets);
        let now = Instant::now();
        tickets.retain(|_, ticket| ticket.expires > now);
        if tickets.len() >= MAX_TICKETS {
            return Err("VIDEO_LIMIT".into());
        }
        // A replaced view cannot retain a socket or consume an old grant.
        let changed = {
            let clients = Shared::lock(&shared.clients);
            clients.values().any(|client| {
                let view = Shared::lock(&client.view).clone();
                view == grant.view
                    && (*Shared::lock(&client.view_generation) != grant.view_generation
                        || *Shared::lock(&client.session) != grant.session)
            })
        } || tickets.values().any(|ticket| {
            ticket.grant.view == grant.view
                && (ticket.grant.view_generation != grant.view_generation
                    || ticket.grant.session != grant.session)
        });
        if changed {
            drop(tickets);
            shared.revoke(&grant.view);
            tickets = Shared::lock(&shared.tickets);
        }
        let key = grant.ticket.clone();
        if tickets
            .insert(
                key,
                Ticket {
                    grant,
                    expires: now + Duration::from_secs(15),
                },
            )
            .is_some()
        {
            return Err("INVALID_VIDEO_GRANT".into());
        }
        Ok(())
    }

    pub fn revoke(&self, view: &str) {
        self.shared.revoke(view);
    }

    pub fn enabled(&self) -> bool {
        self.shared.viewers.load(Ordering::Relaxed) > 0
    }

    pub fn take_keyframe_request(&self) -> bool {
        self.shared.key_requested.swap(false, Ordering::Relaxed)
    }

    pub fn submit_decoded(&self, frame: DecodedFrame) -> Result<(), String> {
        if frame.width == 0
            || frame.height == 0
            || frame.width % 2 != 0
            || frame.height % 2 != 0
            || frame.width > 8192
            || frame.height > 8192
            || u64::from(frame.width) * u64::from(frame.height) > 16_777_216
            || frame.nv12.len() as u64 != u64::from(frame.width) * u64::from(frame.height) * 3 / 2
        {
            return Err("INVALID_VIDEO_FRAME".into());
        }
        if self.enabled() {
            self.shared.publish(&Packet {
                raw: Some(frame),
                encoded: EncodedVideoFrame::default(),
            });
        }
        Ok(())
    }

    pub fn submit_encoded(&self, frame: EncodedVideoFrame) -> Result<(), String> {
        if frame.data.is_empty() || frame.data.len() > MAX_ENCODED {
            return Err("INVALID_VIDEO_FRAME".into());
        }
        if !self.enabled() {
            return Ok(());
        }
        let shared = &self.shared;
        let size = 24 + frame.data.len();
        let mut queue = Shared::lock(&shared.queue);
        if queue.0.len() >= QUEUE_LIMIT || queue.1 + size > MAX_QUEUED {
            shared.dropped.fetch_add(queue.0.len(), Ordering::Relaxed);
            queue.0.clear();
            queue.1 = 0;
            shared.wait_key.store(true, Ordering::Relaxed);
            shared.key_requested.store(true, Ordering::Relaxed);
        }
        if shared.wait_key.load(Ordering::Relaxed) && !frame.key {
            shared.dropped.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        shared.wait_key.store(false, Ordering::Relaxed);
        queue.1 += size;
        queue.0.push_back(frame);
        drop(queue);
        loop {
            let frame = {
                let mut queue = Shared::lock(&shared.queue);
                let Some(frame) = queue.0.pop_front() else {
                    break;
                };
                queue.1 = queue.1.saturating_sub(24 + frame.data.len());
                frame
            };
            shared.publish(&Packet {
                raw: None,
                encoded: frame,
            });
        }
        Ok(())
    }

    pub fn submit_audio(&self, frame: AudioFrame) {
        if !self.enabled()
            || frame.pcm.is_empty()
            || frame.pcm.len() > 11_520
            || frame.pcm.len() % 2 != 0
        {
            return;
        }
        let mut queue = Shared::lock(&self.shared.audio);
        while !queue.0.is_empty() && queue.1 + frame.pcm.len() > 48_000 {
            if let Some(front) = queue.0.pop_front() {
                queue.1 = queue.1.saturating_sub(front.pcm.len());
            }
        }
        queue.1 += frame.pcm.len();
        queue.0.push_back(frame);
    }

    pub fn cursor(&self, cursor: Value) {
        let mut stored = Shared::lock(&self.shared.cursor);
        stored.0 = cursor;
        stored.1 = stored.1.wrapping_add(1);
    }

    pub fn status(&self) -> Value {
        let (count, queued) = {
            let queue = Shared::lock(&self.shared.queue);
            (queue.0.len(), queue.1)
        };
        json!({
            "transport": "loopback-websocket/1",
            "viewers": self.shared.viewers.load(Ordering::Relaxed),
            "queued": count,
            "queued_bytes": queued,
            "unacknowledged_bytes": self.shared.outstanding.load(Ordering::Relaxed),
            "dropped": self.shared.dropped.load(Ordering::Relaxed),
        })
    }
}

impl Drop for VideoServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.revoke("");
        if let Some(handle) = Shared::lock(&self.accept).take() {
            // Wake the blocking accept with a loopback connection.
            let _ = TcpStream::connect(&self.wake);
            let _ = handle.join();
        }
        if let Some(handle) = Shared::lock(&self.maintenance).take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(stream) = stream else {
            continue;
        };
        let id = shared.next_client.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = sync_channel(4);
        let client = Arc::new(Client {
            origin: Mutex::new(String::new()),
            view: Mutex::new(String::new()),
            session: Mutex::new(String::new()),
            view_generation: Mutex::new(0),
            authorized: AtomicBool::new(false),
            waiting_key: AtomicBool::new(true),
            cursor_revision: AtomicU64::new(0),
            bytes: AtomicUsize::new(0),
            opened: Instant::now(),
            pinged: Mutex::new(Instant::now()),
            receipts: Mutex::new(VecDeque::new()),
            sender,
            closed: AtomicBool::new(false),
        });
        let shared = Arc::clone(&shared);
        thread::spawn(move || serve(stream, id, client, receiver, shared));
    }
}

fn serve(
    stream: TcpStream,
    id: u64,
    client: Arc<Client>,
    receiver: Receiver<Outgoing>,
    shared: Arc<Shared>,
) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let authority = shared.authority.clone();
    let callback_shared = Arc::clone(&shared);
    let callback_client = Arc::clone(&client);
    let accepted = accept_hdr(stream, move |request: &Request, response: Response| {
        let allowed = validate(request, &authority, &callback_shared);
        let origin = request
            .headers()
            .get("origin")
            .and_then(|value| value.to_str().ok());
        if !allowed {
            return Err(ErrorResponse::new(Some("Forbidden".into())));
        }
        let Some(origin) = origin else {
            return Err(ErrorResponse::new(Some("Forbidden".into())));
        };
        *Shared::lock(&callback_client.origin) = origin.to_string();
        Ok(response)
    });
    let mut socket = match accepted {
        Ok(socket) => socket,
        Err(_) => return,
    };
    Shared::lock(&shared.clients).insert(id, Arc::clone(&client));
    'outer: loop {
        if client.closed.load(Ordering::Relaxed) || shared.stop.load(Ordering::Relaxed) {
            break;
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                shared.message(id, text.as_str());
                if client.closed.load(Ordering::Relaxed) {
                    break;
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(payload)) => {
                if socket.send(Message::Pong(payload)).is_err() {
                    break;
                }
            }
            Ok(_) => {}
            Err(WebSocketError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
        loop {
            match receiver.try_recv() {
                Ok(Outgoing::Binary(bytes)) => {
                    if socket
                        .send(Message::Binary(bytes.as_ref().clone()))
                        .is_err()
                    {
                        break 'outer;
                    }
                }
                Ok(Outgoing::Text(text)) => {
                    if socket.send(Message::Text(text)).is_err() {
                        break 'outer;
                    }
                }
                Ok(Outgoing::Ping) => {
                    if socket.send(Message::Ping(Vec::new())).is_err() {
                        break 'outer;
                    }
                }
                Ok(Outgoing::Close) => break 'outer,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'outer,
            }
        }
    }
    shared.drop_client(id);
}

fn validate(request: &Request, authority: &str, shared: &Shared) -> bool {
    request.uri().path() == "/api/video"
        && request
            .headers()
            .get("host")
            .and_then(|value| value.to_str().ok())
            == Some(authority)
        && request
            .headers()
            .get("sec-websocket-version")
            .and_then(|value| value.to_str().ok())
            == Some("13")
        && request
            .headers()
            .get("origin")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| !origin.is_empty() && origin.len() <= 256)
        && Shared::lock(&shared.clients).len() < MAX_CLIENTS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(ticket: &str, view: &str, session: &str) -> VideoGrant {
        VideoGrant {
            ticket: ticket.into(),
            view: view.into(),
            session: session.into(),
            origin: "http://127.0.0.1:3000".into(),
            view_generation: 1,
            apps: false,
        }
    }

    #[test]
    fn origin_rules_match_the_browser_channel() {
        assert!(browser_origin("http://127.0.0.1:3000"));
        assert!(!browser_origin("http://localhost:3000"));
        assert!(!browser_origin("http://127.0.0.1:0"));
        assert!(!browser_origin("http://127.0.0.1:65536"));
        assert!(!browser_origin("http://127.0.0.1:12a"));
        assert!(app_origin("null"));
        assert!(app_origin("https://app.crossdesk.cn"));
        assert!(!app_origin("https://app.crossdesk.cn/path"));
        assert!(!app_origin("http://app.crossdesk.cn"));
        assert!(token("0123456789abcdefghijklmnopqrstuv"));
        assert!(!token("short"));
        assert!(!token("0123456789abcdefghijklmnopqrstuv!"));
    }

    #[test]
    fn decoded_packets_carry_the_nv12_header() {
        let packet = Packet {
            raw: Some(DecodedFrame {
                width: 2,
                height: 2,
                generation: 3,
                frame_id: 5,
                queued: Instant::now(),
                nv12: vec![1, 2, 3, 4, 5, 6],
            }),
            encoded: EncodedVideoFrame::default(),
        };
        let encoded = packet.encode(true);
        assert_eq!(encoded.len(), 32 + 6);
        assert_eq!(&encoded[..4], &[0x43, 0x44, 0x4e, 0x31]);
        assert_eq!(&encoded[20..24], &[0, 0, 0, 1]);
        assert_eq!(&encoded[24..28], &[0, 0, 0, 2]);
        assert_eq!(&encoded[28..32], &[0, 0, 0, 2]);
    }

    #[test]
    fn encoded_packets_keep_the_access_unit() {
        let packet = Packet {
            raw: None,
            encoded: EncodedVideoFrame {
                generation: 7,
                sequence: 9,
                key: true,
                data: vec![0xaa, 0xbb],
                ..EncodedVideoFrame::default()
            },
        };
        let encoded = packet.encode(false);
        assert_eq!(encoded.len(), 24 + 2);
        assert_eq!(&encoded[..4], &[0x43, 0x44, 0x56, 0x31]);
        assert_eq!(&encoded[4..8], &[0, 0, 0, 7]);
        assert_eq!(&encoded[20..24], &[0, 0, 0, 1]);
    }

    #[test]
    fn an_authorized_viewer_receives_a_decoded_picture() {
        use tungstenite::client::IntoClientRequest;

        let server = VideoServer::new().expect("loopback listener");
        let id = "0123456789abcdefghijklmnopqrstuv";
        server.bind(1, true, true);
        server
            .grant(grant(id, id, "fedcba9876543210vutsrqponmlkjihg"))
            .expect("grant");
        let mut request = server.url().into_client_request().expect("request");
        request
            .headers_mut()
            .insert("Origin", "http://127.0.0.1:3000".parse().expect("origin"));
        let (mut socket, _) = tungstenite::connect(request).expect("handshake");
        socket
            .send(Message::Text(format!("{{\"ticket\":\"{id}\"}}")))
            .expect("authorize");
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .expect("timeout");
        }
        let mut received = false;
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(20));
            server
                .submit_decoded(DecodedFrame {
                    width: 4,
                    height: 4,
                    generation: 1,
                    frame_id: 2,
                    queued: Instant::now(),
                    nv12: vec![7; 4 * 4 * 3 / 2],
                })
                .expect("frame");
            if let Ok(Message::Binary(bytes)) = socket.read() {
                assert_eq!(bytes.len(), 32 + 4 * 4 * 3 / 2);
                assert_eq!(&bytes[..4], &[0x43, 0x44, 0x4e, 0x31]);
                received = true;
                break;
            }
        }
        assert!(received, "authorized viewer got no picture");
        assert_eq!(server.status()["viewers"], 1);
    }

    #[test]
    fn grants_are_validated_before_they_are_stored() {
        let server = VideoServer::new().expect("loopback listener");
        let view = "0123456789abcdefghijklmnopqrstuv";
        let session = "fedcba9876543210vutsrqponmlkjihg";
        assert_eq!(
            server.grant(grant(view, view, session)).unwrap_err(),
            "NOT_READY"
        );
        server.bind(1, false, true);
        assert!(server.grant(grant("bad", view, session)).is_err());
        assert!(server.grant(grant(view, view, session)).is_ok());
        assert_eq!(
            server.grant(grant(view, view, session)).unwrap_err(),
            "INVALID_VIDEO_GRANT"
        );
    }
}
