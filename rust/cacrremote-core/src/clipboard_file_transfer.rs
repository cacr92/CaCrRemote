//! Clipboard file-transfer session engine, from
//! `gui/features/clipboard/clipboard_file_transfer.cpp` and
//! `tools/clipboard_file_promise.cpp`.
//!
//! One negotiated desktop connection. The engine is poll driven: the owner
//! thread calls [`ClipboardFileTransfer::poll`], and every transport callback,
//! disk write and file chunk happens there, never on a UI or data callback.
//! Peer metadata is validated before a byte is written, and paths are never
//! accepted from peers.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cacrremote_controller::file_transfer_core::{
    Options as TransferOptions, ReceiveState, ReceiveStatus, Session, Status,
};
use cacrremote_wire::file_transfer::decode_file_chunk;

use crate::clipboard_file_protocol as protocol;

pub const TIMEOUT: Duration = Duration::from_millis(protocol::TIMEOUT_MS);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Temporary directory holding received files. Dropping the last handle
/// removes it, matching `ClipboardFilePromise::Files`.
#[derive(Debug)]
pub struct PromiseFiles {
    directory: PathBuf,
    paths: Mutex<Vec<String>>,
}

impl PromiseFiles {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn paths(&self) -> Vec<String> {
        lock(&self.paths).clone()
    }
}

impl Drop for PromiseFiles {
    fn drop(&mut self) {
        if !self.directory.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

struct PromiseInner {
    request: Option<Box<dyn FnOnce() + Send>>,
    files: Option<Arc<PromiseFiles>>,
    requested: bool,
    cancelled: bool,
    failed: bool,
}

/// Metadata can be queried freely; only [`ClipboardFilePromise::request`] and
/// [`ClipboardFilePromise::wait`] may fetch file contents. A native clipboard
/// provider retains this object, never the engine or the connection.
pub struct ClipboardFilePromise {
    entries: Vec<protocol::OfferEntry>,
    inner: Mutex<PromiseInner>,
    wake: Condvar,
}

impl ClipboardFilePromise {
    pub fn new(entries: Vec<protocol::OfferEntry>) -> Self {
        Self {
            entries,
            inner: Mutex::new(PromiseInner {
                request: None,
                files: None,
                requested: false,
                cancelled: false,
                failed: false,
            }),
            wake: Condvar::new(),
        }
    }

    pub fn entries(&self) -> &[protocol::OfferEntry] {
        &self.entries
    }

    /// Installs the paste action; the first one wins.
    pub fn set_request(&self, request: Box<dyn FnOnce() + Send>) {
        let mut inner = lock(&self.inner);
        if !inner.cancelled && !inner.requested {
            inner.request = Some(request);
        }
    }

    /// Runs the paste request once. False when the offer is gone or unarmed.
    pub fn request(&self) -> bool {
        let request = {
            let mut inner = lock(&self.inner);
            if inner.cancelled {
                return false;
            }
            if inner.requested {
                return true;
            }
            let Some(request) = inner.request.take() else {
                return false;
            };
            inner.requested = true;
            request
        };
        request();
        self.valid()
    }

    /// Blocks until the files are written or the offer is cancelled. Native
    /// transfer threads only.
    pub fn wait(&self) -> Option<Arc<PromiseFiles>> {
        if !self.request() {
            return None;
        }
        let mut inner = lock(&self.inner);
        while !inner.cancelled && inner.files.is_none() {
            inner = self
                .wake
                .wait(inner)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        if inner.cancelled {
            None
        } else {
            inner.files.clone()
        }
    }

    /// Stores the completed batch; ignored unless a paste was requested.
    pub fn resolve(&self, files: Arc<PromiseFiles>) {
        {
            let mut inner = lock(&self.inner);
            if inner.cancelled || !inner.requested {
                return;
            }
            inner.files = Some(files);
        }
        self.wake.notify_all();
    }

    pub fn cancel(&self) {
        {
            let mut inner = lock(&self.inner);
            inner.cancelled = true;
            inner.request = None;
            inner.files = None;
        }
        self.wake.notify_all();
    }

    pub fn fail(&self) {
        lock(&self.inner).failed = true;
        self.cancel();
    }

    pub fn failed(&self) -> bool {
        lock(&self.inner).failed
    }

    pub fn valid(&self) -> bool {
        !lock(&self.inner).cancelled
    }
}

pub type SendFn = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;
pub type BeginFn = Arc<dyn Fn() -> Option<u64> + Send + Sync>;
pub type OfferFn = Arc<dyn Fn(Arc<ClipboardFilePromise>, u64, u32) + Send + Sync>;
pub type ProgressFn = Arc<dyn Fn(u32, &str, u64, u64, Status) + Send + Sync>;
pub type ReceiveProgressFn = Arc<dyn Fn(&ReceiveProgress) + Send + Sync>;

/// Aggregate state of one incoming batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiveProgress {
    pub token: u32,
    pub files: usize,
    pub completed_files: usize,
    pub total: u64,
    pub received: u64,
    pub name: String,
    pub status: ReceiveStatus,
}

struct Shared {
    stopping: bool,
    copy: Option<Vec<String>>,
    paste: u32,
    cancellations: VecDeque<u32>,
    packets: protocol::PacketQueue,
}

/// Handle usable from transport, clipboard and native threads.
#[derive(Clone)]
pub struct TransferHandle {
    shared: Arc<Mutex<Shared>>,
    generation: Arc<AtomicU64>,
    worker_generation: Arc<AtomicU64>,
    current_receive_token: Arc<AtomicU32>,
}

impl TransferHandle {
    /// The offer is live only while it belongs to the current batch.
    pub fn current(&self, token: u32) -> bool {
        self.current_receive_token.load(Ordering::Relaxed) == token
            && self.worker_generation.load(Ordering::Relaxed)
                == self.generation.load(Ordering::Relaxed)
    }

    /// Queues a local file batch for the worker. Empty paths withdraw the offer.
    pub fn copy(&self, paths: Vec<String>) {
        let mut shared = lock(&self.shared);
        if shared.stopping {
            return;
        }
        shared.copy = Some(paths);
    }

    /// Queues one packet from the peer. False when malformed or over budget.
    pub fn receive(&self, packet: &[u8]) -> bool {
        if !protocol::accept_incoming(packet.len()) {
            return false;
        }
        let mut shared = lock(&self.shared);
        if shared.stopping {
            return false;
        }
        shared.packets.push(packet)
    }

    /// Starts a paste for a live offer, e.g. from the native clipboard thread.
    pub fn paste(&self, token: u32) {
        if !self.current(token) {
            return;
        }
        let mut shared = lock(&self.shared);
        if shared.stopping {
            return;
        }
        shared.paste = token;
    }

    /// Invalidates the offer immediately so a queued paste cannot start.
    pub fn cancel_receive(&self, token: u32) {
        let _ = self.current_receive_token.compare_exchange(
            token,
            0,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        let mut shared = lock(&self.shared);
        if shared.stopping || shared.cancellations.len() >= protocol::MAX_CANCELLATIONS {
            return;
        }
        shared.cancellations.push_back(token);
    }

    /// Withdraws advertised files and pending pastes without closing the channel.
    pub fn revoke(&self) {
        let mut shared = lock(&self.shared);
        if shared.stopping {
            return;
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.current_receive_token.store(0, Ordering::Relaxed);
        shared.copy = None;
        shared.packets.drain();
        shared.paste = 0;
    }
}

#[derive(Clone, Debug)]
struct Item {
    id: u32,
    path: String,
    name: String,
    size: u64,
    status: Status,
}

/// Worker-only state, reset with the generation.
struct Worker {
    outgoing: Option<Session>,
    incoming: Option<Session>,
    items: Vec<Item>,
    next: usize,
    send_token: u32,
    receive_token: u32,
    offered_send_token: u32,
    latest_receive_token: u32,
    offered_token: u32,
    ready: bool,
    applied: bool,
    expected: BTreeMap<u32, u64>,
    received: Arc<Mutex<BTreeMap<u32, String>>>,
    received_bytes: BTreeMap<u32, u64>,
    receiving: Option<ReceiveProgress>,
    order: Vec<u32>,
    completed_id: Arc<AtomicU32>,
    files: Option<Arc<PromiseFiles>>,
    offered: Option<Arc<ClipboardFilePromise>>,
    events: Arc<Mutex<Option<ReceiveState>>>,
    send_activity: Instant,
    receive_activity: Instant,
}

impl Worker {
    fn new(now: Instant) -> Self {
        Self {
            outgoing: None,
            incoming: None,
            items: Vec::new(),
            next: 0,
            send_token: 0,
            receive_token: 0,
            offered_send_token: 0,
            latest_receive_token: 0,
            offered_token: 0,
            ready: false,
            applied: false,
            expected: BTreeMap::new(),
            received: Arc::new(Mutex::new(BTreeMap::new())),
            received_bytes: BTreeMap::new(),
            receiving: None,
            order: Vec::new(),
            completed_id: Arc::new(AtomicU32::new(0)),
            files: None,
            offered: None,
            events: Arc::new(Mutex::new(None)),
            send_activity: now,
            receive_activity: now,
        }
    }
}

pub struct ClipboardFileTransfer {
    send: SendFn,
    begin: BeginFn,
    offer: OfferFn,
    progress: Option<ProgressFn>,
    receive_progress: Option<ReceiveProgressFn>,
    handle: TransferHandle,
    worker: Worker,
}

fn send_packet(handle: &TransferHandle, send: &SendFn, kind: u8, token: u32, data: &[u8]) -> bool {
    let live = handle.worker_generation.load(Ordering::Relaxed)
        == handle.generation.load(Ordering::Relaxed);
    if !live && kind != protocol::CANCEL && kind != protocol::REJECT {
        return false;
    }
    send(&protocol::encode(kind, token, data))
}

fn make_cache() -> Option<PathBuf> {
    let temp = std::env::temp_dir();
    let mut bytes = [0u8; 16];
    for _ in 0..20 {
        if getrandom::getrandom(&mut bytes).is_err() {
            return None;
        }
        let first = u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default());
        let second = u64::from_le_bytes(bytes[8..].try_into().unwrap_or_default());
        let path = temp.join(format!("cacrremote-clipboard-{first}-{second}"));
        if fs::create_dir(&path).is_err() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).is_err() {
                let _ = fs::remove_dir(&path);
                continue;
            }
        }
        return Some(path);
    }
    None
}

impl ClipboardFileTransfer {
    pub fn new(
        send: SendFn,
        begin: BeginFn,
        offer: OfferFn,
        progress: Option<ProgressFn>,
        receive_progress: Option<ReceiveProgressFn>,
    ) -> Self {
        Self {
            send,
            begin,
            offer,
            progress,
            receive_progress,
            handle: TransferHandle {
                shared: Arc::new(Mutex::new(Shared {
                    stopping: false,
                    copy: None,
                    paste: 0,
                    cancellations: VecDeque::new(),
                    packets: protocol::PacketQueue::default(),
                })),
                generation: Arc::new(AtomicU64::new(0)),
                worker_generation: Arc::new(AtomicU64::new(0)),
                current_receive_token: Arc::new(AtomicU32::new(0)),
            },
            worker: Worker::new(Instant::now()),
        }
    }

    pub fn handle(&self) -> TransferHandle {
        self.handle.clone()
    }

    fn send_packet(&self, kind: u8, token: u32, data: &[u8]) -> bool {
        send_packet(&self.handle, &self.send, kind, token, data)
    }

    fn current(&self, token: u32) -> bool {
        self.handle.current(token)
    }

    /// Runs one worker iteration: queued packets, copies, pastes and pumps.
    pub fn poll(&mut self, now: Instant) {
        let (generation, packets, copy, cancellations, paste) = {
            let mut shared = lock(&self.handle.shared);
            if shared.stopping {
                return;
            }
            (
                self.handle.generation.load(Ordering::Relaxed),
                shared.packets.drain(),
                shared.copy.take(),
                std::mem::take(&mut shared.cancellations),
                std::mem::take(&mut shared.paste),
            )
        };

        if generation != self.handle.worker_generation.load(Ordering::Relaxed) {
            self.start_copy(Vec::new(), now);
            if self.worker.offered_token != 0 {
                self.send_packet(protocol::REJECT, self.worker.offered_token, &[]);
            }
            self.finish_receive(ReceiveStatus::Cancelled);
            self.reset_incoming();
            self.worker.offered = None;
            self.worker.offered_token = 0;
            self.handle
                .current_receive_token
                .store(0, Ordering::Relaxed);
            self.handle
                .worker_generation
                .store(generation, Ordering::Relaxed);
        }

        if let Some(paths) = copy {
            self.start_copy(paths, now);
        }
        for token in cancellations {
            self.send_packet(protocol::REJECT, token, &[]);
            if token == self.worker.offered_token {
                self.finish_receive(ReceiveStatus::Cancelled);
                self.reset_incoming();
            }
        }
        for packet in &packets {
            self.handle_packet(packet, now);
        }
        if paste != 0 {
            self.start_receive(paste, now);
        }
        if let Some(incoming) = &self.worker.incoming {
            incoming.pump(now);
        }
        self.drain_receive_event();

        if self.worker.outgoing.is_some() {
            // Fill the engine's bounded ACK window without limiting throughput
            // to one 64 KiB chunk per UI tick.
            for _ in 0..16 {
                let Some(outgoing) = &self.worker.outgoing else {
                    break;
                };
                if !outgoing.pump(now) {
                    break;
                }
            }
            let status = self
                .worker
                .outgoing
                .as_ref()
                .map(|out| out.snapshot().status);
            self.report_outgoing();
            match status {
                Some(Status::Completed) => self.start_next(now),
                Some(Status::Sending) | None => {}
                Some(_) => {
                    self.send_packet(protocol::FAILED, self.worker.send_token, &[]);
                    self.reset_outgoing(Status::Failed);
                }
            }
        }

        if self.worker.send_token != 0
            && self.worker.ready
            && now.saturating_duration_since(self.worker.send_activity) > TIMEOUT
        {
            self.send_packet(protocol::FAILED, self.worker.send_token, &[]);
            self.reset_outgoing(Status::Failed);
        }
        if let Some(receiving) = &self.worker.receiving {
            if now.saturating_duration_since(self.worker.receive_activity) > TIMEOUT {
                let token = receiving.token;
                self.send_packet(protocol::REJECT, token, &[]);
                self.finish_receive(ReceiveStatus::Failed);
                self.reset_incoming();
            }
        }
    }

    /// Stops the engine and drops every session and staging file.
    pub fn stop(&mut self) {
        lock(&self.handle.shared).stopping = true;
        self.finish_receive(ReceiveStatus::Cancelled);
        self.reset_outgoing(Status::Cancelled);
        self.reset_incoming();
        self.worker.offered = None;
        self.worker.offered_token = 0;
        self.handle
            .current_receive_token
            .store(0, Ordering::Relaxed);
    }

    fn start_copy(&mut self, paths: Vec<String>, now: Instant) {
        if self.worker.offered_send_token != 0 {
            self.send_packet(protocol::CANCEL, self.worker.offered_send_token, &[]);
        }
        self.worker.offered_send_token = 0;
        self.reset_outgoing(Status::Cancelled);
        if paths.is_empty() || paths.len() > protocol::MAX_FILES {
            return;
        }
        let mut list = Vec::with_capacity(paths.len());
        let mut items = Vec::with_capacity(paths.len());
        for value in &paths {
            let path = Path::new(value);
            if !path.is_absolute() {
                return;
            }
            let Ok(metadata) = fs::metadata(path) else {
                return;
            };
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return;
            };
            if !metadata.is_file() || metadata.len() > i64::MAX as u64 {
                return;
            }
            if name.is_empty() || name.len() > 240 {
                return;
            }
            let id = Session::next_file_id();
            list.push(serde_json::json!({"id": id, "name": name, "size": metadata.len()}));
            items.push(Item {
                id,
                path: value.clone(),
                name: name.to_string(),
                size: metadata.len(),
                status: Status::Idle,
            });
        }
        let offer = serde_json::Value::Array(list).to_string();
        if offer.len() > protocol::MAX_OFFER_BYTES {
            return;
        }
        self.worker.send_token = Session::next_file_id();
        self.worker.offered_send_token = self.worker.send_token;
        self.worker.items = items;
        if let Some(progress) = &self.progress {
            for item in &self.worker.items {
                progress(item.id, &item.name, item.size, 0, Status::Idle);
            }
        }
        self.worker.send_activity = now;
        if !self.send_packet(protocol::OFFER, self.worker.send_token, offer.as_bytes()) {
            self.reset_outgoing(Status::Failed);
        }
    }

    fn start_next(&mut self, now: Instant) {
        if self.worker.next == self.worker.items.len() {
            self.worker.outgoing = None;
            self.worker.send_activity = now;
            if self.worker.applied {
                self.finish_applied();
            }
            return;
        }
        let item = self.worker.items[self.worker.next].clone();
        self.worker.next += 1;
        let handle = self.handle.clone();
        let send = self.send.clone();
        let token = self.worker.send_token;
        let session = Session::new(
            Some(Arc::new(move |_stream: &str, data: &[u8]| {
                if send_packet(&handle, &send, protocol::CHUNK, token, data) {
                    0
                } else {
                    -1
                }
            })),
            None,
            None,
            TransferOptions::default(),
        );
        if !session.start_with_id(Path::new(&item.path), item.name.as_bytes(), now, item.id)
            || session.snapshot().total != item.size
        {
            self.send_packet(protocol::FAILED, self.worker.send_token, &[]);
            self.reset_outgoing(Status::Failed);
            return;
        }
        self.worker.outgoing = Some(session);
    }

    fn report_outgoing(&mut self) {
        if self.worker.next == 0 {
            return;
        }
        let Some(outgoing) = &self.worker.outgoing else {
            return;
        };
        let index = self.worker.next - 1;
        let state = outgoing.snapshot();
        // Native paste consumers wait for the complete batch.
        let status = if state.status == Status::Completed {
            Status::Sending
        } else {
            state.status
        };
        let item = &mut self.worker.items[index];
        item.status = status;
        if let Some(progress) = &self.progress {
            progress(item.id, &item.name, state.total, state.acknowledged, status);
        }
    }

    fn finish_applied(&mut self) {
        if self.worker.items.is_empty() {
            return;
        }
        for item in &mut self.worker.items {
            item.status = Status::Completed;
            if let Some(progress) = &self.progress {
                progress(item.id, &item.name, item.size, item.size, item.status);
            }
        }
        self.reset_outgoing(Status::Cancelled);
    }

    fn reset_outgoing(&mut self, status: Status) {
        self.worker.outgoing = None;
        for item in &self.worker.items {
            if item.status != Status::Completed {
                if let Some(progress) = &self.progress {
                    progress(item.id, &item.name, item.size, 0, status);
                }
            }
        }
        self.worker.items.clear();
        self.worker.next = 0;
        self.worker.ready = false;
        self.worker.applied = false;
        self.worker.send_token = 0;
    }

    fn reset_incoming(&mut self) {
        self.worker.incoming = None;
        self.worker.files = None;
        self.worker.expected.clear();
        lock(&self.worker.received).clear();
        self.worker.order.clear();
        self.worker.received_bytes.clear();
        self.worker.receive_token = 0;
    }

    fn finish_receive(&mut self, status: ReceiveStatus) {
        if status != ReceiveStatus::Completed {
            if let Some(offered) = &self.worker.offered {
                offered.cancel();
            }
        }
        let Some(receiving) = self.worker.receiving.as_mut() else {
            return;
        };
        receiving.status = status;
        if status != ReceiveStatus::Completed {
            let token = receiving.token;
            let _ = self.handle.current_receive_token.compare_exchange(
                token,
                0,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        if let Some(report) = &self.receive_progress {
            report(receiving);
        }
        self.worker.receiving = None;
    }

    fn start_receive(&mut self, token: u32, now: Instant) {
        let Some(offered) = self.worker.offered.clone() else {
            return;
        };
        if !self.current(token)
            || token != self.worker.receive_token
            || self.worker.incoming.is_some()
            || !offered.valid()
        {
            return;
        }
        let total = offered.entries().iter().map(|entry| entry.size).sum();
        self.worker.receiving = Some(ReceiveProgress {
            token,
            files: self.worker.expected.len(),
            completed_files: 0,
            total,
            received: 0,
            name: String::new(),
            status: ReceiveStatus::Receiving,
        });
        if let (Some(report), Some(receiving)) = (&self.receive_progress, &self.worker.receiving) {
            report(receiving);
        }
        let Some(directory) = make_cache() else {
            self.finish_receive(ReceiveStatus::Failed);
            self.send_packet(protocol::REJECT, token, &[]);
            self.reset_incoming();
            return;
        };
        let files = Arc::new(PromiseFiles {
            directory,
            paths: Mutex::new(Vec::new()),
        });
        self.worker.files = Some(files.clone());

        let handle = self.handle.clone();
        let send = self.send.clone();
        let received = self.worker.received.clone();
        let completed_id = self.worker.completed_id.clone();
        let progress_id = completed_id.clone();
        let events = self.worker.events.clone();
        let session = Session::new(
            Some(Arc::new(move |_stream: &str, bytes: &[u8]| {
                if send_packet(&handle, &send, protocol::ACK, token, bytes) {
                    0
                } else {
                    -1
                }
            })),
            Some(Arc::new(
                move |_name: &[u8], fraction: f64, sending: bool, path: &Path| {
                    if !sending && fraction == 1.0 && !path.as_os_str().is_empty() {
                        lock(&received).insert(
                            progress_id.load(Ordering::Relaxed),
                            path.to_string_lossy().into_owned(),
                        );
                    }
                },
            )),
            Some(Arc::new(move |state: &ReceiveState| {
                completed_id.store(state.id, Ordering::Relaxed);
                *lock(&events) = Some(state.clone());
            })),
            TransferOptions {
                remove_source: false,
                receive_subdirectory: true,
                max_incoming: 1,
            },
        );
        session.set_directory(files.directory.clone());
        self.worker.incoming = Some(session);
        self.worker.receive_activity = now;
        if !self.send_packet(protocol::READY, token, &[]) {
            self.finish_receive(ReceiveStatus::Failed);
            self.reset_incoming();
        }
    }

    /// Applies the receive event recorded during the last session call.
    fn drain_receive_event(&mut self) {
        let Some(state) = lock(&self.worker.events).take() else {
            return;
        };
        self.worker.completed_id.store(state.id, Ordering::Relaxed);
        if let Some(receiving) = self.worker.receiving.as_mut() {
            self.worker.received_bytes.insert(state.id, state.received);
            receiving.received = self.worker.received_bytes.values().sum();
            receiving.name = String::from_utf8_lossy(&state.name).into_owned();
            receiving.completed_files = lock(&self.worker.received).len()
                + usize::from(state.status == ReceiveStatus::Completed);
        }
        if matches!(
            state.status,
            ReceiveStatus::Failed | ReceiveStatus::Cancelled
        ) {
            self.finish_receive(state.status);
        } else if let (Some(report), Some(receiving)) =
            (&self.receive_progress, &self.worker.receiving)
        {
            report(receiving);
        }
    }

    fn handle_packet(&mut self, packet: &[u8], now: Instant) {
        let Some(decoded) = protocol::decode(packet) else {
            return;
        };
        let (kind, token, data) = (decoded.kind, decoded.token, decoded.data);
        if token == 0 {
            return;
        }
        match kind {
            protocol::OFFER => self.handle_offer(token, data),
            protocol::READY => {
                if data.is_empty() && token == self.worker.send_token && !self.worker.ready {
                    self.worker.ready = true;
                    self.worker.send_activity = now;
                    self.start_next(now);
                }
            }
            protocol::CHUNK => self.handle_chunk(token, data, now),
            protocol::ACK => {
                if self.worker.outgoing.is_some() && token == self.worker.send_token {
                    if let Some(outgoing) = &self.worker.outgoing {
                        outgoing.ack(data, now);
                    }
                    self.worker.send_activity = now;
                }
            }
            protocol::CANCEL | protocol::FAILED if data.is_empty() => {
                if self.worker.latest_receive_token == 0
                    || protocol::is_newer_token(token, self.worker.latest_receive_token)
                {
                    self.worker.latest_receive_token = token;
                }
                if token == self.worker.receive_token {
                    self.reset_incoming();
                }
                if self
                    .worker
                    .receiving
                    .as_ref()
                    .is_some_and(|receiving| receiving.token == token)
                {
                    let status = if kind == protocol::FAILED {
                        ReceiveStatus::Failed
                    } else {
                        ReceiveStatus::Cancelled
                    };
                    self.finish_receive(status);
                }
                if self.handle.current_receive_token.load(Ordering::Relaxed) == token {
                    self.handle
                        .current_receive_token
                        .store(0, Ordering::Relaxed);
                    if let Some(offered) = &self.worker.offered {
                        offered.cancel();
                    }
                }
            }
            protocol::REJECT if data.is_empty() && token == self.worker.send_token => {
                self.reset_outgoing(Status::Failed);
            }
            protocol::APPLIED if data.is_empty() && token == self.worker.send_token => {
                self.worker.applied = true;
                if self.worker.outgoing.is_none()
                    && self.worker.ready
                    && self.worker.next == self.worker.items.len()
                {
                    self.finish_applied();
                }
            }
            _ => {}
        }
    }

    fn handle_offer(&mut self, token: u32, data: &[u8]) {
        if self.worker.latest_receive_token != 0
            && (token.wrapping_sub(self.worker.latest_receive_token) as i32) <= 0
        {
            return;
        }
        self.worker.latest_receive_token = token;
        self.finish_receive(ReceiveStatus::Cancelled);
        self.handle
            .current_receive_token
            .store(token, Ordering::Relaxed);
        self.reset_incoming();
        let revision = (self.begin)();
        let offer = protocol::parse_offer(data);
        let (Some(revision), Some(offer)) = (revision, offer) else {
            self.reject_offer(token);
            return;
        };
        self.worker.receive_token = token;
        self.worker.expected = offer
            .entries
            .iter()
            .map(|entry| (entry.id, entry.size))
            .collect();
        self.worker.order = offer.entries.iter().map(|entry| entry.id).collect();
        self.worker.offered_token = token;
        let promise = Arc::new(ClipboardFilePromise::new(offer.entries));
        self.worker.offered = Some(promise.clone());
        (self.offer)(promise, revision, token);
    }

    fn reject_offer(&mut self, token: u32) {
        self.handle
            .current_receive_token
            .store(0, Ordering::Relaxed);
        self.send_packet(protocol::REJECT, token, &[]);
    }

    fn handle_chunk(&mut self, token: u32, data: &[u8], now: Instant) {
        if self.worker.incoming.is_none() || token != self.worker.receive_token {
            return;
        }
        let Some(chunk) = decode_file_chunk(data) else {
            return;
        };
        let id = chunk.header.file_id;
        let Some(&total) = self.worker.expected.get(&id) else {
            return;
        };
        if total != chunk.header.total_size || lock(&self.worker.received).contains_key(&id) {
            return;
        }
        if chunk.header.flags & 1 != 0 {
            let matches = self.worker.offered.as_ref().is_some_and(|offered| {
                offered
                    .entries()
                    .iter()
                    .find(|entry| entry.id == id)
                    .is_some_and(|entry| chunk.file_name == entry.name.as_bytes())
            });
            if !matches {
                self.finish_receive(ReceiveStatus::Failed);
                self.send_packet(protocol::REJECT, token, &[]);
                self.reset_incoming();
                return;
            }
        }
        self.worker.receive_activity = now;
        let accepted = {
            let Some(incoming) = &self.worker.incoming else {
                return;
            };
            incoming.receive(data, now)
        };
        self.drain_receive_event();
        if !accepted {
            self.finish_receive(ReceiveStatus::Failed);
            self.send_packet(protocol::REJECT, token, &[]);
            self.reset_incoming();
            return;
        }
        let complete = {
            let received = lock(&self.worker.received);
            received.len() == self.worker.expected.len()
        };
        if complete {
            self.finish_incoming_batch(token);
        }
    }

    fn finish_incoming_batch(&mut self, token: u32) {
        let live = self.current(token)
            && self
                .worker
                .offered
                .as_ref()
                .is_some_and(|offered| offered.valid());
        if !live {
            self.finish_receive(ReceiveStatus::Cancelled);
            self.send_packet(protocol::REJECT, token, &[]);
            self.reset_incoming();
            return;
        }
        let (Some(files), Some(offered)) = (&self.worker.files, &self.worker.offered) else {
            return;
        };
        let paths = {
            let received = lock(&self.worker.received);
            self.worker
                .order
                .iter()
                .filter_map(|id| received.get(id).cloned())
                .collect::<Vec<_>>()
        };
        *lock(&files.paths) = paths;
        offered.resolve(files.clone());
        self.send_packet(protocol::APPLIED, token, &[]);
        self.finish_receive(ReceiveStatus::Completed);
        self.reset_incoming();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-clipboard-transfer-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    type Packets = Arc<StdMutex<Vec<Vec<u8>>>>;

    fn recorder() -> (SendFn, Packets) {
        let packets: Packets = Arc::new(StdMutex::new(Vec::new()));
        let sink = packets.clone();
        (
            Arc::new(move |packet: &[u8]| {
                sink.lock().unwrap().push(packet.to_vec());
                true
            }),
            packets,
        )
    }

    fn engine(send: SendFn) -> ClipboardFileTransfer {
        ClipboardFileTransfer::new(
            send,
            Arc::new(|| Some(1)),
            Arc::new(|_promise, _revision, _token| {}),
            None,
            None,
        )
    }

    fn kinds(packets: &Packets) -> Vec<u8> {
        packets
            .lock()
            .unwrap()
            .iter()
            .filter_map(|packet| protocol::decode(packet).map(|decoded| decoded.kind))
            .collect()
    }

    #[test]
    fn incoming_packets_are_bounded() {
        let (send, _packets) = recorder();
        let mut engine = engine(send);
        let handle = engine.handle();
        assert!(!handle.receive(&[protocol::OFFER]));
        assert!(!handle.receive(&vec![0u8; protocol::MAX_QUEUED_BYTES + 1]));
        assert!(handle.receive(&protocol::encode(protocol::READY, 0, b"")));
        engine.poll(Instant::now());
    }

    #[test]
    fn malformed_offer_is_rejected() {
        let (send, packets) = recorder();
        let mut engine = engine(send);
        let handle = engine.handle();
        handle.receive(&protocol::encode(protocol::OFFER, 5, b"[]"));
        engine.poll(Instant::now());
        assert_eq!(kinds(&packets), vec![protocol::REJECT]);
        assert!(!handle.current(5));
    }

    #[test]
    fn copy_requires_absolute_regular_files() {
        let (send, packets) = recorder();
        let mut engine = engine(send);
        let handle = engine.handle();
        handle.copy(vec!["relative.txt".into()]);
        engine.poll(Instant::now());
        handle.copy(vec![std::env::temp_dir().display().to_string()]);
        engine.poll(Instant::now());
        assert!(kinds(&packets).is_empty());
    }

    #[test]
    fn promise_requests_once_and_cancels() {
        let promise = ClipboardFilePromise::new(vec![protocol::OfferEntry {
            id: 1,
            name: "a.txt".into(),
            size: 3,
        }]);
        let calls = Arc::new(AtomicU32::new(0));
        let counter = calls.clone();
        promise.set_request(Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        assert!(promise.request());
        assert!(promise.request());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(promise.valid());
        promise.cancel();
        assert!(!promise.valid());
        assert!(!promise.request());
        assert!(promise.wait().is_none());
    }

    #[test]
    fn unresolved_promise_fails_and_resolved_one_drops_its_cache() {
        let directory = temp_dir("promise-cache");
        let promise = ClipboardFilePromise::new(Vec::new());
        promise.fail();
        assert!(promise.failed());
        assert!(promise.wait().is_none());

        let promise = ClipboardFilePromise::new(Vec::new());
        promise.set_request(Box::new(|| {}));
        assert!(promise.request());
        let files = Arc::new(PromiseFiles {
            directory: directory.clone(),
            paths: Mutex::new(vec!["/tmp/a".into()]),
        });
        promise.resolve(files.clone());
        let resolved = promise.wait().expect("files");
        assert_eq!(resolved.paths(), vec!["/tmp/a".to_string()]);
        assert!(directory.exists());
        drop(resolved);
        drop(files);
        assert!(directory.exists());
        drop(promise);
        assert!(!directory.exists());
    }

    #[test]
    fn revoking_withdraws_the_offer_and_clears_the_queue() {
        let (send, packets) = recorder();
        let mut engine = engine(send);
        let handle = engine.handle();
        handle.receive(&protocol::encode(protocol::OFFER, 9, b"[]"));
        handle.revoke();
        engine.poll(Instant::now());
        assert!(!handle.current(9));
        assert!(kinds(&packets).is_empty());
    }

    /// Two engines wired to each other's packet queues.
    type OfferLog = Arc<StdMutex<Vec<(Arc<ClipboardFilePromise>, u32)>>>;

    struct Pair {
        sender: ClipboardFileTransfer,
        receiver: ClipboardFileTransfer,
        offers: OfferLog,
        progress: Arc<StdMutex<Vec<(u32, Status)>>>,
        receiver_handle: TransferHandle,
    }

    fn pair() -> Pair {
        let to_receiver: Arc<StdMutex<Option<TransferHandle>>> = Arc::new(StdMutex::new(None));
        let to_sender: Arc<StdMutex<Option<TransferHandle>>> = Arc::new(StdMutex::new(None));
        let offers: OfferLog = Arc::new(StdMutex::new(Vec::new()));
        let progress: Arc<StdMutex<Vec<(u32, Status)>>> = Arc::new(StdMutex::new(Vec::new()));

        let sender_sink = to_receiver.clone();
        let receiver_sink = to_sender.clone();
        let sender = ClipboardFileTransfer::new(
            Arc::new(move |packet: &[u8]| {
                sender_sink
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|handle| handle.receive(packet))
            }),
            Arc::new(|| Some(1)),
            Arc::new(|_promise, _revision, _token| {}),
            Some(Arc::new({
                let progress = progress.clone();
                move |id, _name, _total, _done, status| {
                    progress.lock().unwrap().push((id, status));
                }
            })),
            None,
        );
        let offer_sink = offers.clone();
        let receiver = ClipboardFileTransfer::new(
            Arc::new(move |packet: &[u8]| {
                receiver_sink
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|handle| handle.receive(packet))
            }),
            Arc::new(|| Some(1)),
            Arc::new(move |promise, _revision, token| {
                offer_sink.lock().unwrap().push((promise, token));
            }),
            None,
            None,
        );
        *to_receiver.lock().unwrap() = Some(receiver.handle());
        *to_sender.lock().unwrap() = Some(sender.handle());
        let receiver_handle = receiver.handle();
        Pair {
            sender,
            receiver,
            offers,
            progress,
            receiver_handle,
        }
    }

    fn run(pair: &mut Pair, steps: usize) {
        let start = Instant::now();
        for step in 0..steps {
            let now = start + Duration::from_millis(step as u64);
            pair.sender.poll(now);
            pair.receiver.poll(now);
        }
    }

    #[test]
    fn copies_and_pastes_files_between_two_engines() {
        let source = temp_dir("e2e-source");
        let first = source.join("a.txt");
        let second = source.join("b.bin");
        std::fs::write(&first, b"hello").unwrap();
        std::fs::write(&second, vec![7u8; 200_000]).unwrap();

        let mut pair = pair();
        let handle = pair.receiver_handle.clone();
        pair.sender.handle().copy(vec![
            first.display().to_string(),
            second.display().to_string(),
        ]);
        run(&mut pair, 4);
        let (promise, token) = pair.offers.lock().unwrap().first().cloned().expect("offer");
        assert!(handle.current(token));
        promise.set_request(Box::new(move || handle.paste(token)));
        assert!(promise.request());
        run(&mut pair, 400);

        let files = promise.wait().expect("files");
        let paths = files.paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"hello");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), vec![7u8; 200_000]);
        let progress = pair.progress.lock().unwrap();
        assert_eq!(
            progress
                .iter()
                .filter(|(_, status)| *status == Status::Completed)
                .count(),
            2
        );
        drop(progress);
        let _ = std::fs::remove_dir_all(&source);
    }
}
