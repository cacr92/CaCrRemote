//! Port of `libs/controller/include/file_transfer_core.h`.
//!
//! One peer's file send/receive state machine: chunking, acknowledgements,
//! cancellation tombstones, timeouts and atomic publication of received files.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cacrremote_wire::file_transfer::{
    decode_file_chunk, decode_file_transfer_ack, encode_file_cancel, encode_file_chunk,
    encode_file_transfer_ack, FileChunkHeader, FileChunkView, FileTransferAck, FILE_ACK_MAGIC,
    FILE_CANCEL_FLAG, FILE_CHUNK_HEADER_SIZE,
};

pub const FILE_CHUNK_SIZE: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const UNACKNOWLEDGED_LIMIT: u64 = 1024 * 1024;
const MAX_RANGES: usize = 1024;
const MAX_DESTINATIONS: usize = 8192;
const MAX_NAME: usize = 240;
const DEFAULT_RECEIVED_NAME: &[u8] = b"received_file";

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub remove_source: bool,
    pub receive_subdirectory: bool,
    pub max_incoming: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Sending,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendState {
    pub id: u32,
    pub total: u64,
    pub acknowledged: u64,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveStatus {
    Receiving,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiveState {
    pub id: u32,
    pub name: Vec<u8>,
    pub total: u64,
    pub received: u64,
    pub status: ReceiveStatus,
}

pub type SendFn = Arc<dyn Fn(&str, &[u8]) -> i32 + Send + Sync>;
pub type ProgressFn = Arc<dyn Fn(&[u8], f64, bool, &Path) + Send + Sync>;
pub type ReceiveProgressFn = Arc<dyn Fn(&ReceiveState) + Send + Sync>;

struct Callbacks {
    send: Option<SendFn>,
    progress: Option<ProgressFn>,
    receive_progress: Option<ReceiveProgressFn>,
}

struct Outgoing {
    id: u32,
    name: Vec<u8>,
    path: PathBuf,
    input: File,
    total: u64,
    sent: u64,
    acked: u64,
    last: bool,
    percent: i32,
    updated: Instant,
}

struct Incoming {
    name: Vec<u8>,
    path: PathBuf,
    partial: PathBuf,
    folder: PathBuf,
    directory: PathBuf,
    output: Option<File>,
    total: u64,
    received: u64,
    first: bool,
    last: bool,
    ranges: BTreeMap<u64, u64>,
    percent: i32,
    updated: Instant,
}

struct Inner {
    closed: bool,
    state: SendState,
    directory: PathBuf,
    outgoing: Option<Outgoing>,
    incoming: BTreeMap<u32, Incoming>,
    destinations: BTreeMap<u32, PathBuf>,
    cancelled_incoming: BTreeMap<u32, Instant>,
    pending_chunk: Vec<u8>,
}

enum SendStep {
    Idle,
    Failed,
    Chunk { id: u32 },
}

pub struct Session {
    inner: Mutex<Inner>,
    callbacks: Callbacks,
    options: Options,
}

impl Session {
    pub fn new(
        send: Option<SendFn>,
        progress: Option<ProgressFn>,
        receive_progress: Option<ReceiveProgressFn>,
        options: Options,
    ) -> Self {
        Self {
            inner: Mutex::new(Inner {
                closed: false,
                state: SendState::default(),
                directory: PathBuf::new(),
                outgoing: None,
                incoming: BTreeMap::new(),
                destinations: BTreeMap::new(),
                cancelled_incoming: BTreeMap::new(),
                pending_chunk: Vec::new(),
            }),
            callbacks: Callbacks {
                send,
                progress,
                receive_progress,
            },
            options,
        }
    }

    pub fn next_file_id() -> u32 {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    pub fn set_directory(&self, directory: PathBuf) {
        self.lock().directory = directory;
    }

    /// Reserves a browser destination for one wire ID until it is consumed.
    pub fn reserve_directory(&self, id: u32, directory: PathBuf) -> bool {
        let mut inner = self.lock();
        if inner.closed
            || id == 0
            || inner.incoming.contains_key(&id)
            || inner.cancelled_incoming.contains_key(&id)
            || inner.destinations.len() >= MAX_DESTINATIONS
        {
            return false;
        }
        inner.destinations.insert(id, directory).is_none()
    }

    pub fn start(&self, path: &Path, name: &[u8], now: Instant) -> bool {
        self.start_with_id(path, name, now, 0)
    }

    pub fn start_with_id(&self, path: &Path, name: &[u8], now: Instant, id: u32) -> bool {
        let mut inner = self.lock();
        if inner.closed
            || inner.outgoing.is_some()
            || self.callbacks.send.is_none()
            || name.is_empty()
            || name.len() > u16::MAX as usize
        {
            return false;
        }
        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        if !metadata.is_file() {
            return false;
        }
        let size = metadata.len();
        if size > i64::MAX as u64 {
            return false;
        }
        let Ok(input) = File::open(path) else {
            return false;
        };
        let id = if id != 0 { id } else { Self::next_file_id() };
        inner.state = SendState {
            id,
            total: size,
            acknowledged: 0,
            status: Status::Sending,
        };
        inner.outgoing = Some(Outgoing {
            id,
            name: name.to_vec(),
            path: path.to_path_buf(),
            input,
            total: size,
            sent: 0,
            acked: 0,
            last: false,
            percent: -1,
            updated: now,
        });
        notify(&self.callbacks, name, 0.0, true, Path::new(""));
        true
    }

    /// Sends at most one chunk; queued unacknowledged bytes stay below 1 MiB.
    pub fn pump(&self, now: Instant) -> bool {
        let mut expired = Vec::new();
        let mut chunk = Vec::new();
        let mut chunk_id = 0;
        {
            let mut inner = self.lock();
            if inner.closed {
                return false;
            }
            inner
                .cancelled_incoming
                .retain(|_, at| now.saturating_duration_since(*at) < TIMEOUT);

            let stale: Vec<u32> = inner
                .incoming
                .iter()
                .filter(|(_, file)| now.saturating_duration_since(file.updated) >= TIMEOUT)
                .map(|(id, _)| *id)
                .collect();
            for id in stale {
                let Some(file) = inner.incoming.remove(&id) else {
                    continue; // INFALLIBLE: collected from this map above.
                };
                expired.push(FileTransferAck {
                    magic: FILE_ACK_MAGIC,
                    file_id: id,
                    acked_offset: file.received,
                    total_size: file.total,
                    flags: 2,
                });
                notify_receive(&self.callbacks, id, &file, ReceiveStatus::Failed);
                notify(&self.callbacks, &file.name, -1.0, false, Path::new(""));
                remove_incoming(&file);
            }

            match pump_send(&mut inner, now) {
                SendStep::Idle => {}
                SendStep::Failed => {
                    finish_send(&mut inner, &self.callbacks, &self.options, false, false)
                }
                SendStep::Chunk { id } => {
                    chunk_id = id;
                    chunk = std::mem::take(&mut inner.pending_chunk);
                }
            }
        }
        for ack in expired {
            self.send_ack(&ack);
        }
        if !chunk.is_empty() {
            let failed = self
                .callbacks
                .send
                .as_ref()
                .map_or(true, |send| send("file", &chunk) != 0);
            if failed {
                let mut inner = self.lock();
                let same = inner
                    .outgoing
                    .as_ref()
                    .is_some_and(|file| file.id == chunk_id);
                if same {
                    finish_send(&mut inner, &self.callbacks, &self.options, false, false);
                }
            }
        }
        !chunk.is_empty()
    }

    pub fn ack(&self, data: &[u8], now: Instant) {
        let Some(ack) = decode_file_transfer_ack(data) else {
            return;
        };
        let mut inner = self.lock();
        let inner: &mut Inner = &mut inner;
        let Some(file) = inner.outgoing.as_ref() else {
            return;
        };
        if ack.file_id != file.id
            || ack.total_size != file.total
            || ack.acked_offset > file.sent
            || (ack.flags & !3) != 0
        {
            return;
        }
        if ack.flags & 2 != 0 {
            finish_send(inner, &self.callbacks, &self.options, false, false);
            return;
        }
        if ack.flags & 1 != 0 {
            let finished = file.last && ack.acked_offset == file.total;
            let total = file.total;
            if finished {
                inner.state.acknowledged = total;
                finish_send(inner, &self.callbacks, &self.options, true, false);
            }
            return;
        }
        let file = match inner.outgoing.as_mut() {
            Some(file) => file,
            None => return, // INFALLIBLE: checked above with no reentrant call.
        };
        if ack.acked_offset <= file.acked {
            return;
        }
        file.acked = ack.acked_offset;
        file.updated = now;
        let (name, acknowledged, total, percent) =
            (file.name.clone(), file.acked, file.total, &mut file.percent);
        inner.state.acknowledged = acknowledged;
        report(&self.callbacks, &name, acknowledged, total, true, percent);
    }

    pub fn receive(&self, data: &[u8], now: Instant) -> bool {
        let Some(chunk) = decode_file_chunk(data) else {
            return false;
        };
        let ack = {
            let mut inner = self.lock();
            if inner.closed {
                return false;
            }
            inner.receive_locked(&chunk, data.len(), now, &self.callbacks, &self.options)
        };
        self.send_ack(&ack);
        ack.flags & 2 == 0
    }

    pub fn sending(&self) -> bool {
        self.snapshot().status == Status::Sending
    }

    pub fn snapshot(&self) -> SendState {
        self.lock().state
    }

    /// Stops only the outgoing file, keeping the peer usable for later sends.
    pub fn cancel_send(&self) -> bool {
        let packet = {
            let mut inner = self.lock();
            let Some(packet) = inner
                .outgoing
                .as_ref()
                .map(|file| encode_file_cancel(file.id, file.total))
            else {
                return false;
            };
            finish_send(&mut inner, &self.callbacks, &self.options, false, true);
            packet
        };
        if let Some(send) = &self.callbacks.send {
            send("file", &packet);
        }
        true
    }

    pub fn cancel_receive(&self, id: u32) {
        let total = self.lock().incoming.get(&id).map_or(0, |file| file.total);
        let packet = encode_file_cancel(id, total);
        self.receive(&packet, Instant::now());
    }

    /// A cancelled connection cannot be restarted by a late data callback.
    pub fn cancel(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        if inner.outgoing.is_some() {
            finish_send(&mut inner, &self.callbacks, &self.options, false, false);
        }
        let incoming = std::mem::take(&mut inner.incoming);
        for (id, file) in &incoming {
            notify_receive(&self.callbacks, *id, file, ReceiveStatus::Failed);
        }
        for file in incoming.into_values() {
            remove_incoming(&file);
        }
        inner.cancelled_incoming.clear();
        inner.destinations.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // INFALLIBLE: no code panics while holding this mutex.
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn send_ack(&self, ack: &FileTransferAck) {
        let Some(send) = &self.callbacks.send else {
            return;
        };
        let packet = encode_file_transfer_ack(ack);
        send("file_feedback", &packet);
    }
}

fn pump_send(inner: &mut Inner, now: Instant) -> SendStep {
    let Some(file) = inner.outgoing.as_mut() else {
        return SendStep::Idle;
    };
    if now.saturating_duration_since(file.updated) >= TIMEOUT {
        return SendStep::Failed;
    }
    if file.last || file.sent.saturating_sub(file.acked) >= UNACKNOWLEDGED_LIMIT {
        return SendStep::Idle;
    }
    let size = std::cmp::min(FILE_CHUNK_SIZE as u64, file.total - file.sent) as usize;
    let mut payload = vec![0u8; size];
    if size != 0 && file.input.read_exact(&mut payload).is_err() {
        return SendStep::Failed;
    }
    let first = file.sent == 0;
    let last = file.sent + size as u64 == file.total;
    let name = if first {
        Some(String::from_utf8_lossy(&file.name).into_owned())
    } else {
        None
    };
    let chunk = encode_file_chunk(
        file.id,
        file.sent,
        file.total,
        &payload,
        name.as_deref(),
        first,
        last,
    );
    if chunk.is_empty() {
        return SendStep::Failed;
    }
    let id = file.id;
    // Reserve before calling transport: an ACK can arrive before send returns.
    file.sent += size as u64;
    file.last = last;
    inner.pending_chunk = chunk;
    SendStep::Chunk { id }
}

impl Inner {
    fn receive_locked(
        &mut self,
        chunk: &FileChunkView<'_>,
        size: usize,
        now: Instant,
        callbacks: &Callbacks,
        options: &Options,
    ) -> FileTransferAck {
        let header = chunk.header;
        let payload_size = chunk.payload.len();
        let existing_total = self.incoming.get(&header.file_id).map(|file| file.total);

        if header.flags == FILE_CANCEL_FLAG {
            let ack = failed_ack(header, 0);
            if size != FILE_CHUNK_HEADER_SIZE
                || header.offset != 0
                || header.name_len != 0
                || header.chunk_size != 0
                || header.total_size > i64::MAX as u64
                || existing_total.is_some_and(|total| header.total_size != total)
            {
                return ack;
            }
            self.cancelled_incoming.insert(header.file_id, now);
            let reserved = self.destinations.remove(&header.file_id).is_some();
            if reserved && existing_total.is_none() {
                if let Some(report) = &callbacks.receive_progress {
                    report(&ReceiveState {
                        id: header.file_id,
                        name: Vec::new(),
                        total: header.total_size,
                        received: 0,
                        status: ReceiveStatus::Cancelled,
                    });
                }
            }
            if let Some(file) = self.incoming.remove(&header.file_id) {
                notify_receive(callbacks, header.file_id, &file, ReceiveStatus::Cancelled);
                notify(callbacks, &file.name, -1.0, false, Path::new(""));
                remove_incoming(&file);
            }
            return ack;
        }
        // KCP callbacks can be reordered: do not recreate a cancelled staging file.
        if self.cancelled_incoming.contains_key(&header.file_id) {
            return failed_ack(header, 0);
        }

        let first = header.flags & 1 != 0;
        let last = header.flags & 2 != 0;
        let invalid = (header.flags & !3) != 0
            || header.total_size > i64::MAX as u64
            || (first && header.offset != 0)
            || payload_size > FILE_CHUNK_SIZE
            || size != FILE_CHUNK_HEADER_SIZE + header.name_len as usize + payload_size
            || (!first && header.name_len != 0)
            || (payload_size == 0 && !last)
            || last != (header.offset.wrapping_add(payload_size as u64) == header.total_size)
            || (existing_total.is_none()
                && options.max_incoming != 0
                && self.incoming.len() >= options.max_incoming);
        if invalid {
            return self.reject(chunk, callbacks);
        }

        if existing_total.is_none() {
            let mut file = Incoming {
                name: safe_name(chunk.file_name),
                path: PathBuf::new(),
                partial: PathBuf::new(),
                folder: PathBuf::new(),
                directory: if self.directory.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    self.directory.clone()
                },
                output: None,
                total: header.total_size,
                received: 0,
                first: false,
                last: false,
                ranges: BTreeMap::new(),
                percent: -1,
                updated: now,
            };
            if let Some(destination) = self.destinations.remove(&header.file_id) {
                file.directory = destination;
            }
            if fs::create_dir_all(&file.directory).is_err()
                || (self.directory.as_os_str().is_empty() && options.receive_subdirectory)
            {
                return self.reject(chunk, callbacks);
            }
            let mut created = false;
            for attempt in 0..100 {
                let token = format!("{}-{}", header.file_id, next_serial());
                file.folder = if options.receive_subdirectory {
                    file.directory.join(token)
                } else {
                    file.directory.join(format!(".cacrremote-{token}"))
                };
                match fs::create_dir(&file.folder) {
                    Ok(()) => {
                        created = true;
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if attempt == 99 {
                            return self.reject(chunk, callbacks);
                        }
                    }
                    Err(_) => return self.reject(chunk, callbacks),
                }
            }
            if !created {
                return self.reject(chunk, callbacks);
            }
            file.path = file.folder.join(name_path(&file.name));
            file.partial = file.folder.join(".partial");
            let Ok(output) = File::create(&file.partial) else {
                remove_incoming(&file);
                return self.reject(chunk, callbacks);
            };
            file.output = Some(output);
            self.incoming.insert(header.file_id, file);
        }

        let ranges_ok = {
            let Some(file) = self.incoming.get_mut(&header.file_id) else {
                return self.reject(chunk, callbacks);
            };
            if header.total_size != file.total || (first && file.first) {
                false
            } else {
                add_range(
                    file,
                    header.offset,
                    header.offset.wrapping_add(payload_size as u64),
                )
            }
        };
        if !ranges_ok {
            return self.reject(chunk, callbacks);
        }

        let Some(file) = self.incoming.get_mut(&header.file_id) else {
            return self.reject(chunk, callbacks);
        };
        if first {
            file.first = true;
            file.name = safe_name(chunk.file_name);
            file.path = file.folder.join(name_path(&file.name));
        }
        file.last |= last;
        file.received = match file.ranges.first_key_value() {
            Some((start, end)) if *start == 0 => *end,
            _ => 0,
        };
        let complete = file.first && file.last && file.received == file.total;
        let written = file.output.as_mut().is_some_and(|output| {
            output
                .seek(SeekFrom::Start(header.offset))
                .and_then(|_| output.write_all(chunk.payload))
                .is_ok()
        });
        if complete {
            if let Some(output) = &mut file.output {
                let _ = output.flush();
            }
        }
        if !written || (complete && !publish(file, options)) {
            return self.reject(chunk, callbacks);
        }
        file.updated = now;

        let ack = FileTransferAck {
            magic: FILE_ACK_MAGIC,
            file_id: header.file_id,
            acked_offset: file.received,
            total_size: file.total,
            flags: if complete { 1 } else { 0 },
        };
        notify_receive(
            callbacks,
            header.file_id,
            file,
            if complete {
                ReceiveStatus::Completed
            } else {
                ReceiveStatus::Receiving
            },
        );
        if complete {
            let path = file.path.clone();
            let name = file.name.clone();
            notify(callbacks, &name, 1.0, false, &path);
            self.incoming.remove(&header.file_id);
        } else {
            report(
                callbacks,
                &file.name,
                file.received,
                file.total,
                false,
                &mut file.percent,
            );
        }
        ack
    }

    fn reject(&mut self, chunk: &FileChunkView<'_>, callbacks: &Callbacks) -> FileTransferAck {
        let header = chunk.header;
        self.destinations.remove(&header.file_id);
        if let Some(file) = self.incoming.remove(&header.file_id) {
            notify_receive(callbacks, header.file_id, &file, ReceiveStatus::Failed);
            notify(callbacks, &file.name, -1.0, false, Path::new(""));
            remove_incoming(&file);
        } else {
            let name = safe_name(chunk.file_name);
            if let Some(report) = &callbacks.receive_progress {
                report(&ReceiveState {
                    id: header.file_id,
                    name: name.clone(),
                    total: header.total_size,
                    received: 0,
                    status: ReceiveStatus::Failed,
                });
            }
            notify(callbacks, &name, -1.0, false, Path::new(""));
        }
        failed_ack(header, header.offset)
    }
}

fn failed_ack(header: FileChunkHeader, offset: u64) -> FileTransferAck {
    FileTransferAck {
        magic: FILE_ACK_MAGIC,
        file_id: header.file_id,
        acked_offset: offset,
        total_size: header.total_size,
        flags: 2,
    }
}

fn next_serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    SERIAL.fetch_add(1, Ordering::Relaxed) + 1
}

fn notify(callbacks: &Callbacks, name: &[u8], value: f64, sending: bool, path: &Path) {
    if let Some(progress) = &callbacks.progress {
        progress(name, value, sending, path);
    }
}

fn notify_receive(callbacks: &Callbacks, id: u32, file: &Incoming, status: ReceiveStatus) {
    if let Some(report) = &callbacks.receive_progress {
        report(&ReceiveState {
            id,
            name: file.name.clone(),
            total: file.total,
            received: file.received,
            status,
        });
    }
}

fn report(
    callbacks: &Callbacks,
    name: &[u8],
    offset: u64,
    total: u64,
    sending: bool,
    previous: &mut i32,
) {
    let progress = if total == 0 {
        0.0
    } else {
        offset as f64 / total as f64
    };
    let percent = (progress * 100.0) as i32;
    if percent != *previous {
        *previous = percent;
        notify(callbacks, name, progress.min(0.99), sending, Path::new(""));
    }
}

fn finish_send(
    inner: &mut Inner,
    callbacks: &Callbacks,
    options: &Options,
    success: bool,
    cancelled: bool,
) {
    let Some(file) = inner.outgoing.take() else {
        return;
    };
    inner.state.status = if success {
        Status::Completed
    } else if cancelled {
        Status::Cancelled
    } else {
        Status::Failed
    };
    notify(
        callbacks,
        &file.name,
        if success { 1.0 } else { -1.0 },
        true,
        Path::new(""),
    );
    drop(file.input);
    if options.remove_source {
        let _ = fs::remove_file(&file.path);
    }
}

fn add_range(file: &mut Incoming, mut start: u64, mut end: u64) -> bool {
    if start == end {
        return true;
    }
    let next = file
        .ranges
        .range(start..)
        .next()
        .map(|(key, value)| (*key, *value));
    if let Some((next_start, _)) = next {
        if next_start < end {
            return false;
        }
    }
    let previous = file
        .ranges
        .range(..start)
        .next_back()
        .map(|(key, value)| (*key, *value));
    if let Some((previous_start, previous_end)) = previous {
        if previous_end > start {
            return false;
        }
        if previous_end == start {
            start = previous_start;
            file.ranges.remove(&start);
        }
    }
    let next = file
        .ranges
        .range(end..)
        .next()
        .map(|(key, value)| (*key, *value));
    if let Some((next_start, next_end)) = next {
        if next_start == end {
            end = next_end;
            file.ranges.remove(&next_start);
        }
    }
    file.ranges.insert(start, end);
    file.ranges.len() <= MAX_RANGES
}

fn remove_incoming(file: &Incoming) {
    let _ = fs::remove_file(&file.partial);
    let _ = fs::remove_dir(&file.folder);
}

fn safe_name(name: &[u8]) -> Vec<u8> {
    let start = name
        .iter()
        .rposition(|byte| *byte == b'/' || *byte == b'\\')
        .map_or(0, |index| index + 1);
    let mut name: Vec<u8> = name[start..]
        .iter()
        .map(|byte| {
            if *byte < 32 || b":*?\"<>|".contains(byte) {
                b'_'
            } else {
                *byte
            }
        })
        .collect();
    while name
        .last()
        .is_some_and(|byte| *byte == b'.' || *byte == b' ')
    {
        name.pop();
    }
    if name.is_empty() || name.as_slice() == b".partial" || name.len() > MAX_NAME {
        return DEFAULT_RECEIVED_NAME.to_vec();
    }
    name
}

#[cfg(unix)]
fn name_path(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(name))
}

#[cfg(not(unix))]
fn name_path(name: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(name).into_owned())
}

/// Publishes the staging file without overwriting another peer's file.
fn publish(file: &mut Incoming, options: &Options) -> bool {
    if options.receive_subdirectory {
        return fs::rename(&file.partial, &file.path).is_ok();
    }
    let original = name_path(&safe_name(&file.name));
    let stem = original.file_stem().map(OsString::from).unwrap_or_default();
    let extension = original
        .extension()
        .map(|extension| {
            let mut value = OsString::from(".");
            value.push(extension);
            value
        })
        .unwrap_or_default();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64);
    for attempt in 0..1000 {
        let name = if attempt == 0 {
            original.file_name().map(OsString::from).unwrap_or_default()
        } else {
            let mut name = stem.clone();
            name.push(format!("_{stamp}"));
            if attempt > 1 {
                name.push(format!("_{attempt}"));
            }
            name.push(&extension);
            name
        };
        file.path = file.directory.join(name);
        match fs::hard_link(&file.partial, &file.path) {
            Ok(()) => {
                remove_incoming(file);
                return true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file.path);
        let mut output = match output {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        };
        let Ok(mut input) = File::open(&file.partial) else {
            return false;
        };
        let mut buffer = [0u8; FILE_CHUNK_SIZE];
        let mut ok = true;
        loop {
            match input.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if output.write_all(&buffer[..count]).is_err() {
                        ok = false;
                        break;
                    }
                }
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        drop(input);
        if output.flush().is_err() {
            ok = false;
        }
        if !ok {
            let _ = fs::remove_file(&file.path);
            return false;
        }
        remove_incoming(file);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn tmp_root(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "cacrremote-ft-{}-{tag}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("temp root");
        root
    }

    type Packets = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
    type Events = Arc<Mutex<Vec<(Vec<u8>, f64, bool, PathBuf)>>>;
    type Receives = Arc<Mutex<Vec<ReceiveState>>>;

    struct Harness {
        packets: Packets,
        events: Events,
        receives: Receives,
    }

    impl Harness {
        fn new() -> (Self, Session) {
            let packets: Packets = Arc::new(Mutex::new(Vec::new()));
            let events: Events = Arc::new(Mutex::new(Vec::new()));
            let receives: Receives = Arc::new(Mutex::new(Vec::new()));
            let session = session(
                packets.clone(),
                events.clone(),
                receives.clone(),
                Options::default(),
            );
            (
                Self {
                    packets,
                    events,
                    receives,
                },
                session,
            )
        }

        fn packets(&self) -> Vec<(String, Vec<u8>)> {
            self.packets.lock().unwrap().clone()
        }

        fn events(&self) -> Vec<(Vec<u8>, f64, bool, PathBuf)> {
            self.events.lock().unwrap().clone()
        }

        fn receives(&self) -> Vec<ReceiveState> {
            self.receives.lock().unwrap().clone()
        }
    }

    fn session(packets: Packets, events: Events, receives: Receives, options: Options) -> Session {
        Session::new(
            Some(Arc::new(move |stream: &str, bytes: &[u8]| {
                packets
                    .lock()
                    .unwrap()
                    .push((stream.to_string(), bytes.to_vec()));
                0
            })),
            Some(Arc::new(
                move |name: &[u8], value: f64, sending: bool, path: &Path| {
                    events.lock().unwrap().push((
                        name.to_vec(),
                        value,
                        sending,
                        path.to_path_buf(),
                    ));
                },
            )),
            Some(Arc::new(move |state: &ReceiveState| {
                receives.lock().unwrap().push(state.clone());
            })),
            options,
        )
    }

    fn ack(total: u64, offset: u64, flags: u32) -> Vec<u8> {
        ack_for(7, total, offset, flags)
    }

    fn ack_for(file_id: u32, total: u64, offset: u64, flags: u32) -> Vec<u8> {
        encode_file_transfer_ack(&FileTransferAck {
            magic: FILE_ACK_MAGIC,
            file_id,
            acked_offset: offset,
            total_size: total,
            flags,
        })
        .to_vec()
    }

    fn ack_of(bytes: &[u8]) -> FileTransferAck {
        decode_file_transfer_ack(bytes).expect("ack")
    }

    #[test]
    fn sends_a_small_file_and_completes() {
        let root = tmp_root("send");
        let source = root.join("a.txt");
        fs::write(&source, b"hello").unwrap();
        let (harness, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.txt", t0, 7));
        assert!(session.sending());
        assert_eq!(session.snapshot().id, 7);

        assert!(session.pump(t0));
        let packets = harness.packets();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, "file");
        let chunk = decode_file_chunk(&packets[0].1).expect("chunk");
        assert_eq!(chunk.header.file_id, 7);
        assert_eq!(chunk.header.offset, 0);
        assert_eq!(chunk.header.total_size, 5);
        assert_eq!(chunk.header.flags, 3);
        assert_eq!(chunk.file_name, b"a.txt");
        assert_eq!(chunk.payload, b"hello");

        session.ack(&ack(5, 5, 1), t0);
        let state = session.snapshot();
        assert_eq!(state.status, Status::Completed);
        assert_eq!(state.acknowledged, 5);
        assert!(harness
            .events()
            .iter()
            .any(|(name, value, sending, _)| name == b"a.txt" && *value == 1.0 && *sending));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stops_after_a_megabyte_of_unacknowledged_data() {
        let root = tmp_root("window");
        let source = root.join("big.bin");
        fs::write(&source, vec![7u8; 3 * 1024 * 1024]).unwrap();
        let (harness, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"big.bin", t0, 1));
        let mut pumps = 0;
        while session.pump(t0) {
            pumps += 1;
        }
        assert_eq!(pumps, 16);
        assert_eq!(harness.packets().len(), 16);
        assert!(session.sending());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn receives_a_complete_file() {
        let root = tmp_root("recv");
        let out = root.join("out");
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(7, 0, 5, b"hello", Some("a.txt"), true, true);
        assert!(session.receive(&chunk, t0));
        let packets = harness.packets();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, "file_feedback");
        let received = ack_of(&packets[0].1);
        assert_eq!(received.flags, 1);
        assert_eq!(received.acked_offset, 5);
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"hello");
        assert!(harness
            .receives()
            .iter()
            .any(|state| state.status == ReceiveStatus::Completed));
        assert_eq!(harness.events().last().unwrap().3, out.join("a.txt"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn out_of_order_chunks_complete_once_contiguous() {
        let root = tmp_root("order");
        let out = root.join("out");
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let tail = encode_file_chunk(9, 5, 10, b"world", None, false, true);
        assert!(session.receive(&tail, t0));
        let first_ack = ack_of(&harness.packets()[0].1);
        assert_eq!(first_ack.flags, 0);
        assert_eq!(first_ack.acked_offset, 0);
        let head = encode_file_chunk(9, 0, 10, b"hello", Some("a.txt"), true, false);
        assert!(session.receive(&head, t0));
        let last_ack = ack_of(&harness.packets()[1].1);
        assert_eq!(last_ack.flags, 1);
        assert_eq!(last_ack.acked_offset, 10);
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"helloworld");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn overlapping_ranges_are_rejected() {
        let root = tmp_root("overlap");
        let out = root.join("out");
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(3, 0, 10, b"hello", Some("a.txt"), true, false);
        assert!(session.receive(&chunk, t0));
        assert!(!session.receive(&chunk, t0));
        let duplicate = ack_of(&harness.packets()[1].1);
        assert_eq!(duplicate.flags, 2);
        assert!(harness
            .receives()
            .iter()
            .any(|state| state.status == ReceiveStatus::Failed));
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelled_ids_reject_late_chunks() {
        let root = tmp_root("cancel-recv");
        let out = root.join("out");
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(4, 0, 10, b"hello", Some("a.txt"), true, false);
        assert!(session.receive(&chunk, t0));
        session.cancel_receive(4);
        assert_eq!(ack_of(&harness.packets().last().unwrap().1).flags, 2);
        assert!(!session.receive(&chunk, t0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn timed_out_incoming_files_fail_and_clean_up() {
        let root = tmp_root("timeout");
        let out = root.join("out");
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(5, 0, 10, b"hello", Some("a.txt"), true, false);
        assert!(session.receive(&chunk, t0));
        assert!(!session.pump(t0 + Duration::from_secs(31)));
        let expired = ack_of(&harness.packets().last().unwrap().1);
        assert_eq!(expired.flags, 2);
        assert_eq!(expired.acked_offset, 5);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_names_strip_paths_and_reserved_characters() {
        assert_eq!(safe_name(b"a/b.txt"), b"b.txt");
        assert_eq!(safe_name(b"a\\b.txt"), b"b.txt");
        assert_eq!(safe_name(b"x:y?.txt"), b"x_y_.txt");
        assert_eq!(safe_name(b"name..."), b"name");
        assert_eq!(safe_name(b" . "), b"received_file");
        assert_eq!(safe_name(b".partial"), b"received_file");
        assert_eq!(safe_name(&[b'a'; 241]), b"received_file");
        assert_eq!(safe_name("café.txt".as_bytes()), "café.txt".as_bytes());
    }

    #[test]
    fn publishing_keeps_an_existing_file() {
        let root = tmp_root("publish");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("report.txt"), b"old").unwrap();
        let (_, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(6, 0, 3, b"new", Some("report.txt"), true, true);
        assert!(session.receive(&chunk, t0));
        assert_eq!(fs::read(out.join("report.txt")).unwrap(), b"old");
        let received: Vec<PathBuf> = fs::read_dir(&out)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().is_some_and(|name| name != "report.txt"))
            .collect();
        assert_eq!(received.len(), 1);
        assert_eq!(fs::read(&received[0]).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_send_stops_and_notifies() {
        let root = tmp_root("cancel-send");
        let source = root.join("a.bin");
        fs::write(&source, vec![1u8; 100]).unwrap();
        let (harness, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.bin", t0, 8));
        assert!(session.cancel_send());
        assert_eq!(session.snapshot().status, Status::Cancelled);
        let packets = harness.packets();
        let cancel = decode_file_chunk(&packets[0].1).expect("cancel");
        assert_eq!(cancel.header.flags, FILE_CANCEL_FLAG);
        assert_eq!(cancel.header.total_size, 100);
        assert!(!session.cancel_send());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reserved_destinations_and_subdirectories_are_used() {
        let root = tmp_root("dest");
        let out = root.join("out");
        let picked = root.join("picked");
        let (_, session) = Harness::new();
        session.set_directory(out.clone());
        assert!(session.reserve_directory(11, picked.clone()));
        assert!(!session.reserve_directory(11, picked.clone()));
        let t0 = Instant::now();
        let chunk = encode_file_chunk(11, 0, 2, b"hi", Some("a.txt"), true, true);
        assert!(session.receive(&chunk, t0));
        assert_eq!(fs::read(picked.join("a.txt")).unwrap(), b"hi");

        let subdir = root.join("subdir");
        session.set_directory(subdir.clone());
        let mut options = Options {
            receive_subdirectory: true,
            ..Options::default()
        };
        let session_with_subdir = Session::new(
            Some(Arc::new(|_: &str, _: &[u8]| 0)),
            None,
            None,
            std::mem::take(&mut options),
        );
        session_with_subdir.set_directory(subdir.clone());
        let chunk = encode_file_chunk(12, 0, 2, b"yo", Some("b.txt"), true, true);
        assert!(session_with_subdir.receive(&chunk, t0));
        let folder = fs::read_dir(&subdir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(folder.is_dir());
        assert_eq!(fs::read(folder.join("b.txt")).unwrap(), b"yo");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subdirectories_need_a_directory() {
        let (_, _unused) = Harness::new();
        let options = Options {
            receive_subdirectory: true,
            ..Options::default()
        };
        let session = Session::new(Some(Arc::new(|_: &str, _: &[u8]| 0)), None, None, options);
        let t0 = Instant::now();
        let chunk = encode_file_chunk(13, 0, 2, b"hi", Some("a.txt"), true, true);
        assert!(!session.receive(&chunk, t0));
    }

    #[test]
    fn max_incoming_limits_concurrent_files() {
        let root = tmp_root("limit");
        let out = root.join("out");
        let (_, _unused) = Harness::new();
        let options = Options {
            max_incoming: 1,
            ..Options::default()
        };
        let session = Session::new(Some(Arc::new(|_: &str, _: &[u8]| 0)), None, None, options);
        session.set_directory(out.clone());
        let t0 = Instant::now();
        assert!(session.receive(
            &encode_file_chunk(1, 0, 4, b"aa", Some("a.txt"), true, false),
            t0
        ));
        assert!(!session.receive(
            &encode_file_chunk(2, 0, 4, b"bb", Some("b.txt"), true, false),
            t0
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_source_deletes_the_sent_file() {
        let root = tmp_root("remove");
        let source = root.join("a.txt");
        fs::write(&source, b"x").unwrap();
        let (_, session) = Harness::new_with_options(Options {
            remove_source: true,
            ..Options::default()
        });
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.txt", t0, 7));
        assert!(session.pump(t0));
        session.ack(&ack(1, 1, 1), t0);
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&root);
    }

    impl Harness {
        fn new_with_options(options: Options) -> (Self, Session) {
            let packets: Packets = Arc::new(Mutex::new(Vec::new()));
            let events: Events = Arc::new(Mutex::new(Vec::new()));
            let receives: Receives = Arc::new(Mutex::new(Vec::new()));
            let session = session(packets.clone(), events.clone(), receives.clone(), options);
            (
                Self {
                    packets,
                    events,
                    receives,
                },
                session,
            )
        }
    }

    #[test]
    fn stalled_outgoing_transfer_fails() {
        let root = tmp_root("stall");
        let source = root.join("a.bin");
        fs::write(&source, vec![1u8; 10]).unwrap();
        let (harness, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.bin", t0, 26));
        assert!(session.pump(t0));
        assert!(session.sending());
        assert!(!session.pump(t0 + Duration::from_secs(31)));
        assert_eq!(session.snapshot().status, Status::Failed);
        assert!(harness
            .events()
            .iter()
            .any(|(name, value, sending, _)| name == b"a.bin" && *value == -1.0 && *sending));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failing_transport_fails_the_send() {
        let root = tmp_root("send-fail");
        let source = root.join("a.bin");
        fs::write(&source, b"data").unwrap();
        let events: Events = Arc::new(Mutex::new(Vec::new()));
        let recorded = events.clone();
        let session = Session::new(
            Some(Arc::new(|_: &str, _: &[u8]| -1)),
            Some(Arc::new(
                move |name: &[u8], value: f64, sending: bool, _: &Path| {
                    recorded
                        .lock()
                        .unwrap()
                        .push((name.to_vec(), value, sending, PathBuf::new()));
                },
            )),
            None,
            Options::default(),
        );
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.bin", t0, 27));
        assert!(session.pump(t0));
        assert_eq!(session.snapshot().status, Status::Failed);
        assert!(!session.sending());
        assert!(!session.pump(t0));
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|(name, value, sending, _)| name == b"a.bin" && *value == -1.0 && *sending));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn error_ack_fails_the_send() {
        let root = tmp_root("error-ack");
        let source = root.join("a.txt");
        fs::write(&source, b"hello").unwrap();
        let (_, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"a.txt", t0, 7));
        assert!(session.pump(t0));
        session.ack(&ack(5, 5, 2), t0);
        assert_eq!(session.snapshot().status, Status::Failed);
        assert!(!session.sending());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_acks_are_ignored() {
        let root = tmp_root("bad-ack");
        let source = root.join("big.bin");
        let total = 100_000u64;
        fs::write(&source, vec![2u8; total as usize]).unwrap();
        let (harness, session) = Harness::new();
        let t0 = Instant::now();
        assert!(session.start_with_id(&source, b"big.bin", t0, 7));
        assert!(session.pump(t0));
        // Wrong file id, wrong total, an offset beyond the bytes sent, unknown
        // flag bits, and a completion flag before the last chunk was sent.
        session.ack(&ack_for(8, total, 65_536, 0), t0);
        session.ack(&ack(total - 1, 65_536, 0), t0);
        session.ack(&ack(total, 70_000, 0), t0);
        session.ack(&ack(total, 65_536, 4), t0);
        session.ack(&ack(total, 65_536, 1), t0);
        assert!(session.sending());
        assert_eq!(session.snapshot().acknowledged, 0);

        session.ack(&ack(total, 65_536, 0), t0);
        assert_eq!(session.snapshot().acknowledged, 65_536);
        let reported = harness.events().len();
        // A duplicate acknowledgement does not report progress again.
        session.ack(&ack(total, 65_536, 0), t0);
        assert_eq!(session.snapshot().acknowledged, 65_536);
        assert_eq!(harness.events().len(), reported);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn oversized_total_size_is_rejected() {
        let root = tmp_root("huge");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(
            22,
            0,
            i64::MAX as u64 + 1,
            b"x",
            Some("big.bin"),
            true,
            true,
        );
        assert!(!chunk.is_empty());
        assert!(!session.receive(&chunk, t0));
        let ack = ack_of(&harness.packets().last().unwrap().1);
        assert_eq!(ack.flags, 2);
        assert_eq!(ack.file_id, 22);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_header_flags_are_rejected() {
        let root = tmp_root("bad-flags");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let mut chunk = encode_file_chunk(23, 0, 5, b"hello", Some("a.txt"), true, true);
        chunk[30] = 0x08; // unknown flag bits outside FIRST/LAST
        assert!(!session.receive(&chunk, t0));
        let ack = ack_of(&harness.packets().last().unwrap().1);
        assert_eq!(ack.flags, 2);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn first_chunk_with_nonzero_offset_is_rejected() {
        let root = tmp_root("first-offset");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(24, 5, 10, b"hello", Some("a.txt"), true, false);
        assert!(!session.receive(&chunk, t0));
        assert_eq!(ack_of(&harness.packets().last().unwrap().1).flags, 2);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_non_last_chunk_is_rejected() {
        let root = tmp_root("empty");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let chunk = encode_file_chunk(25, 0, 10, b"", Some("a.txt"), true, false);
        assert!(!session.receive(&chunk, t0));
        assert_eq!(ack_of(&harness.packets().last().unwrap().1).flags, 2);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn padded_chunk_size_mismatch_is_rejected() {
        let root = tmp_root("padded");
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        let (harness, session) = Harness::new();
        session.set_directory(out.clone());
        let t0 = Instant::now();
        let mut chunk = encode_file_chunk(26, 0, 5, b"hello", Some("a.txt"), true, true);
        chunk.push(0);
        assert!(!session.receive(&chunk, t0));
        assert_eq!(ack_of(&harness.packets().last().unwrap().1).flags, 2);
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
