//! Clipboard controller, from
//! `gui/features/clipboard/clipboard_controller.{h,cpp}` and
//! `gui/features/clipboard/clipboard_files_controller.cpp`.
//!
//! Transport, sessions and the platform clipboard are traits so the same state
//! machine runs against the Tauri runtime and against fakes in tests. The
//! controller is poll driven: callbacks only enqueue work, and the owner thread
//! calls [`ClipboardController::tick`]. All state generation and revision rules
//! (sync generations, the 250 ms / 2 s poll cadence, web-clipboard handshakes,
//! file offers) follow the C++ implementation.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use cacrremote_controller::file_transfer_core::ReceiveStatus;
use cacrremote_wire::constants::{CLIPBOARD_FILES_STREAM, CLIPBOARD_STREAM};
use cacrremote_wire::web_clipboard;

use crate::clipboard_file_protocol as protocol;
use crate::clipboard_file_transfer::{
    ClipboardFilePromise, ClipboardFileTransfer, ReceiveProgress, TransferHandle,
};
use crate::clipboard_text_channels::{
    ClipboardTextChannels, SendResult, MAX_CLIPBOARD_BYTES, MAX_TEXT_BYTES,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Identity of one peer event handler, matching the C++ shared-pointer compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventToken(pub u64);

/// Point-in-time view of one remote session, refreshed through
/// [`ClipboardHost::find_remote_session`].
#[derive(Clone, Debug)]
pub struct SessionView {
    pub token: u64,
    pub remote_id: String,
    pub device_preference_key: String,
    pub events: Option<EventToken>,
    pub closing: bool,
    pub connected: bool,
    pub peer_present: bool,
    pub input_generation: u64,
    pub clipboard_sync_enabled: bool,
    pub clipboard_focused: bool,
    pub stream_window_open: bool,
    pub last_focused_stream: bool,
    pub control_mouse: bool,
    pub view_only: bool,
    pub clipboard_label: String,
}

impl SessionView {
    pub fn can_sync_clipboard(&self) -> bool {
        self.clipboard_sync_enabled && self.clipboard_focused
    }

    pub fn connected_viewer(&self) -> bool {
        !self.closing && self.peer_present && self.connected
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalUpdate {
    Poll,
    Check,
    ExternalChange,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileOfferError {
    #[default]
    NoError,
    UnavailableRuntime,
    MountFailed,
    PublishFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSyncError {
    pub remote: String,
    pub bytes: usize,
    pub limit: usize,
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u64,
    pub transfer: ReceiveProgress,
    pub started: Instant,
    pub updated: Instant,
    pub offer_error: FileOfferError,
    pub text_error: Option<TextSyncError>,
}

/// Sessions and transports, implemented by the Tauri host.
pub trait ClipboardHost: Send + Sync {
    fn unattended_host(&self) -> bool {
        false
    }

    fn clipboard_label(&self) -> &str {
        CLIPBOARD_STREAM
    }

    /// Reliable controller data. True when the runtime accepted the packet.
    fn send_controller_data(&self, remote_id: &str, stream: &str, data: &[u8]) -> bool;

    /// Reliable viewer data, gated by the session's peer and callback gate.
    fn send_viewer_data(&self, session: &SessionView, stream: &str, data: &[u8]) -> bool;

    fn is_authorized_controller(&self, remote_id: &str) -> bool;
    fn controller_events(&self, remote_id: &str) -> Option<EventToken>;
    fn data_allowed(&self, events: EventToken) -> bool;
    fn connected_controllers(&self) -> Vec<String>;
    fn find_remote_session(&self, remote_id: &str) -> Option<SessionView>;
    fn remote_sessions(&self) -> Vec<SessionView>;
    fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>>;

    /// Sets the sync flag on every session of `device`; disabling also bumps
    /// each session's input generation. Returns the disabled sessions.
    fn set_device_sync_enabled(
        &self,
        device_preference_key: &str,
        enabled: bool,
    ) -> Vec<(String, u64)>;
}

/// The local OS clipboard, implemented by the platform layer.
pub trait ClipboardBackend: Send + Sync {
    /// Monotonic pasteboard change counter; zero when the platform has none.
    fn change_count(&self) -> u64 {
        0
    }

    /// Whether the file-list clipboard is available on this platform.
    fn files_supported(&self) -> bool {
        false
    }

    /// Clipboard file list; `None` when reading failed and the poll should retry.
    fn get_files(&self) -> Option<Vec<String>> {
        None
    }

    /// Clipboard text; `None` when the OS clipboard is unavailable and the
    /// sample must stay unsampled so the next poll can retry.
    fn read_text(&self) -> Option<String>;

    fn set_text(&self, text: &str) -> bool;

    fn owns_file_offer(&self, _offer: &Arc<ClipboardFilePromise>) -> bool {
        false
    }

    fn set_file_offer(&self, _offer: Arc<ClipboardFilePromise>) -> Result<(), FileOfferError> {
        Err(FileOfferError::PublishFailed)
    }

    fn clear_file_offer(&self) {}

    /// One queued platform notification, e.g. an X11 clipboard-owner change.
    fn pending_local_update(&self) -> Option<LocalUpdate> {
        None
    }
}

type CompleteFn = Arc<dyn Fn(bool) + Send + Sync>;
type AllowedFn = Arc<dyn Fn() -> bool + Send + Sync>;
type ReadFn = Arc<dyn Fn(Option<String>) + Send + Sync>;
type SendFrameFn = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

#[derive(Clone)]
struct Deferred {
    remote_id: String,
    token: u64,
}

#[derive(Default)]
struct LocalState {
    last_text: String,
    oversized_text_bytes: usize,
    last_files: Vec<String>,
    local_files: bool,
    sampled_change: Option<u64>,
    next_poll: Option<Instant>,
    deferred_local: Option<Deferred>,
    deferred_file: Option<Deferred>,
    file_offer: Option<PendingFiles>,
}

struct PendingFiles {
    remote: String,
    session: Weak<FileSession>,
    offer: Arc<ClipboardFilePromise>,
    revision: u64,
    token: u32,
}

#[derive(Default)]
struct Pending {
    reads: VecDeque<ReadFn>,
    text: Option<String>,
    remote_id: String,
    session_token: Option<u64>,
    generation: u64,
    complete: Option<CompleteFn>,
    allowed: Option<AllowedFn>,
    files: Option<PendingFiles>,
}

#[derive(Default)]
struct ProgressState {
    dismissed_id: u64,
    file_progress: Option<Notification>,
    text_notice: Option<Notification>,
    text_notice_revision: Option<u64>,
    file_progress_session: Option<Weak<FileSession>>,
}

struct WebSession {
    events: EventToken,
    assembler: Mutex<web_clipboard::Assembler>,
    ready: AtomicBool,
}

struct FileSession {
    events: EventToken,
    viewer_token: Option<u64>,
    controlling: bool,
    handle: TransferHandle,
    transfer: Mutex<ClipboardFileTransfer>,
}

struct Shared {
    host: Arc<dyn ClipboardHost>,
    clipboard: Arc<dyn ClipboardBackend>,
    wake: Arc<dyn Fn() + Send + Sync>,
    events_enabled: AtomicBool,
    sync_generation: AtomicU64,
    next_sync_generation: AtomicU64,
    clipboard_revision: AtomicU64,
    next_file_progress_id: AtomicU64,
    pending: Mutex<Pending>,
    web: Mutex<HashMap<String, Arc<WebSession>>>,
    files: Mutex<HashMap<String, Arc<FileSession>>>,
    progress: Mutex<ProgressState>,
    local: Mutex<LocalState>,
}

impl Shared {
    fn web_session_active(&self, remote_id: &str, session: &Arc<WebSession>) -> bool {
        if !self.events_enabled.load(Ordering::Acquire)
            || !self.host.is_authorized_controller(remote_id)
        {
            return false;
        }
        if self.host.controller_events(remote_id) != Some(session.events)
            || !self.host.data_allowed(session.events)
        {
            return false;
        }
        let map = lock(&self.web);
        map.get(remote_id)
            .is_some_and(|found| Arc::ptr_eq(found, session))
    }

    fn file_session_active(&self, remote: &str, session: Option<&Arc<FileSession>>) -> bool {
        let Some(session) = session else {
            return false;
        };
        if !self.events_enabled.load(Ordering::Acquire) || self.host.unattended_host() {
            return false;
        }
        if !self.host.data_allowed(session.events) {
            return false;
        }
        if session.controlling {
            let viewer = self.host.find_remote_session(remote);
            let live = viewer.as_ref().is_some_and(|viewer| {
                !viewer.closing
                    && Some(viewer.token) == session.viewer_token
                    && viewer.events == Some(session.events)
            });
            if !live {
                return false;
            }
        } else if !self.host.is_authorized_controller(remote)
            || self.host.controller_events(remote) != Some(session.events)
        {
            return false;
        }
        lock(&self.files)
            .get(remote)
            .is_some_and(|found| Arc::ptr_eq(found, session))
    }

    fn wake(&self) {
        (self.wake)();
    }

    fn report_text_error(&self, remote: &str, bytes: usize, limit: usize) {
        let revision = self.clipboard_revision.load(Ordering::Relaxed);
        let mut progress = lock(&self.progress);
        if progress.text_notice_revision == Some(revision) {
            return;
        }
        progress.text_notice_revision = Some(revision);
        crate::log_warn!("Clipboard text not sent: bytes={}, limit={}", bytes, limit);
        let id = self.next_file_progress_id.fetch_add(1, Ordering::Relaxed) + 1;
        let now = Instant::now();
        let mut transfer = empty_transfer();
        transfer.status = ReceiveStatus::Failed;
        progress.text_notice = Some(Notification {
            id,
            transfer,
            started: now,
            updated: now,
            offer_error: FileOfferError::NoError,
            text_error: Some(TextSyncError {
                remote: remote.to_string(),
                bytes,
                limit,
            }),
        });
    }

    fn queue_read(&self, generation: u64, complete: ReadFn) -> bool {
        {
            let mut pending = lock(&self.pending);
            if generation != self.sync_generation.load(Ordering::Relaxed)
                || !self.events_enabled.load(Ordering::Relaxed)
                || pending.reads.len() >= 32
            {
                return false;
            }
            pending.reads.push_back(complete);
        }
        self.wake();
        true
    }

    fn try_queue_remote_text(
        &self,
        generation: u64,
        text: String,
        remote_id: &str,
        complete: Option<CompleteFn>,
        allowed: Option<AllowedFn>,
    ) -> bool {
        if generation == 0
            || !self.events_enabled.load(Ordering::Relaxed)
            || (text.is_empty() && complete.is_none())
        {
            return false;
        }
        let session = if remote_id.is_empty() {
            None
        } else {
            self.host.find_remote_session(remote_id)
        };
        let input_generation = session
            .as_ref()
            .map_or(0, |session| session.input_generation);
        let superseded;
        {
            let mut pending = lock(&self.pending);
            let session_ok = remote_id.is_empty()
                || session.as_ref().is_some_and(|session| {
                    session.can_sync_clipboard() && session.input_generation == input_generation
                });
            if generation != self.sync_generation.load(Ordering::Relaxed)
                || !self.events_enabled.load(Ordering::Relaxed)
                || !session_ok
            {
                return false;
            }
            // Only the newest clipboard value matters. Replacing it also
            // bounds the memory a busy or malicious peer can queue.
            pending.text = Some(text);
            pending.remote_id = remote_id.to_string();
            pending.session_token = session.as_ref().map(|session| session.token);
            pending.generation = input_generation;
            superseded = pending.complete.take();
            pending.complete = complete;
            pending.allowed = allowed;
        }
        if let Some(superseded) = superseded {
            superseded(false);
        }
        self.wake();
        true
    }

    fn clear_file_offer(&self, local: &mut LocalState) {
        let Some(offer) = local.file_offer.take() else {
            return;
        };
        if offer.offer.failed() {
            let mut progress = lock(&self.progress);
            let same_session = progress
                .file_progress_session
                .as_ref()
                .is_some_and(|session| same_session(session, &offer.session));
            let matches = progress
                .file_progress
                .as_ref()
                .is_some_and(|notice| notice.transfer.token == offer.token && same_session);
            if matches {
                if let Some(notice) = progress.file_progress.as_mut() {
                    notice.transfer.status = ReceiveStatus::Failed;
                    notice.updated = Instant::now();
                }
            }
        }
        if let Some(session) = offer.session.upgrade() {
            session.handle.cancel_receive(offer.token);
        }
        offer.offer.cancel();
        self.clipboard.clear_file_offer();
    }
}

fn same_session(weak: &Weak<FileSession>, other: &Weak<FileSession>) -> bool {
    match (weak.upgrade(), other.upgrade()) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(&left, &right),
        _ => false,
    }
}

fn same_session_opt(weak: &Weak<FileSession>, other: Option<&Arc<FileSession>>) -> bool {
    match (weak.upgrade(), other) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(&left, right),
        _ => false,
    }
}

fn empty_transfer() -> ReceiveProgress {
    ReceiveProgress {
        token: 0,
        files: 0,
        completed_files: 0,
        total: 0,
        received: 0,
        name: String::new(),
        status: ReceiveStatus::Receiving,
    }
}

/// Clipboard text, web clipboard and clipboard files for one desktop app.
#[derive(Clone)]
pub struct ClipboardController {
    shared: Arc<Shared>,
}

impl ClipboardController {
    pub fn new(
        host: Arc<dyn ClipboardHost>,
        clipboard: Arc<dyn ClipboardBackend>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                host,
                clipboard,
                wake,
                events_enabled: AtomicBool::new(false),
                sync_generation: AtomicU64::new(0),
                next_sync_generation: AtomicU64::new(0),
                clipboard_revision: AtomicU64::new(0),
                next_file_progress_id: AtomicU64::new(0),
                pending: Mutex::new(Pending::default()),
                web: Mutex::new(HashMap::new()),
                files: Mutex::new(HashMap::new()),
                progress: Mutex::new(ProgressState::default()),
                local: Mutex::new(LocalState::default()),
            }),
        }
    }

    pub fn initialize(&self, sync_enabled: bool) {
        {
            let mut local = lock(&self.shared.local);
            local.sampled_change = None;
            local.next_poll = None;
            local.last_text.clear();
            local.deferred_local = None;
            local.last_files.clear();
            local.local_files = false;
            local.deferred_file = None;
        }
        let generation = if sync_enabled {
            self.shared
                .next_sync_generation
                .fetch_add(1, Ordering::Relaxed)
                + 1
        } else {
            0
        };
        self.shared
            .sync_generation
            .store(generation, Ordering::Relaxed);
        self.shared.events_enabled.store(true, Ordering::Release);
    }

    pub fn set_sync_enabled(&self, enabled: bool, now: Instant) {
        if enabled == (self.shared.sync_generation.load(Ordering::Relaxed) != 0) {
            return;
        }
        {
            let mut local = lock(&self.shared.local);
            local.sampled_change = None;
            local.last_text.clear();
            local.last_files.clear();
            local.local_files = false;
            local.deferred_local = None;
            local.deferred_file = None;
        }
        if enabled {
            let update = self
                .shared
                .clipboard
                .pending_local_update()
                .unwrap_or(LocalUpdate::Check);
            let generation = self
                .shared
                .next_sync_generation
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            self.shared
                .sync_generation
                .store(generation, Ordering::Relaxed);
            self.handle_local_update(update, now);
            return;
        }

        self.shared.sync_generation.store(0, Ordering::Relaxed);
        self.shared
            .clipboard_revision
            .fetch_add(1, Ordering::Relaxed);
        let (write, reads) = {
            let mut pending = lock(&self.shared.pending);
            pending.text = None;
            pending.allowed = None;
            let write = pending.complete.take();
            let reads = std::mem::take(&mut pending.reads);
            pending.files = None;
            (write, reads)
        };
        if let Some(write) = write {
            write(false);
        }
        for read in reads {
            read(None);
        }

        // Keep the negotiated channels, but finish outstanding requests and
        // discard partially assembled writes before the next generation starts.
        let interrupted: Vec<(String, Arc<WebSession>, u32)> = {
            let map = lock(&self.shared.web);
            let mut interrupted = Vec::new();
            for (remote, session) in map.iter() {
                let request = lock(&session.assembler).cancel();
                if request != 0 {
                    interrupted.push((remote.clone(), session.clone(), request));
                }
            }
            interrupted
        };
        for (remote, session, request) in interrupted {
            if self.shared.web_session_active(&remote, &session) {
                let reply = web_clipboard::frame(web_clipboard::REJECTED, request, 0, 0, &[]);
                self.shared
                    .host
                    .send_controller_data(&remote, web_clipboard::STREAM, &reply);
            }
        }
        self.revoke_file_offers();
    }

    pub fn set_device_sync_enabled(&self, device: &str, enabled: bool, now: Instant) {
        if enabled {
            let update = self
                .shared
                .clipboard
                .pending_local_update()
                .unwrap_or(LocalUpdate::Check);
            self.handle_local_update(update, now);
        }
        let revoked = self.shared.host.set_device_sync_enabled(device, enabled);
        {
            let mut local = lock(&self.shared.local);
            for (remote, token) in &revoked {
                if local.deferred_local.as_ref().is_some_and(|deferred| {
                    deferred.remote_id == *remote && deferred.token == *token
                }) {
                    local.deferred_local = None;
                }
                if local.deferred_file.as_ref().is_some_and(|deferred| {
                    deferred.remote_id == *remote && deferred.token == *token
                }) {
                    local.deferred_file = None;
                }
            }
        }
        for (remote, _) in revoked {
            self.revoke_session_file_offers(&remote);
        }
        if enabled {
            self.handle_local_update(LocalUpdate::Check, now);
        }
    }

    pub fn shutdown(&self) {
        self.shared.sync_generation.store(0, Ordering::Relaxed);
        self.shared.events_enabled.store(false, Ordering::Release);
        self.stop_files();
        lock(&self.shared.local).deferred_local = None;
        lock(&self.shared.web).clear();
        let mut pending = lock(&self.shared.pending);
        pending.text = None;
        pending.complete = None;
        pending.allowed = None;
        pending.reads.clear();
    }

    pub fn forget_web(&self, remote_id: &str) {
        lock(&self.shared.web).remove(remote_id);
    }

    pub fn receive_web(&self, data: &[u8], remote_id: &str, source: EventToken) {
        if !self.shared.events_enabled.load(Ordering::Acquire)
            || self.shared.host.unattended_host()
            || !self.shared.host.is_authorized_controller(remote_id)
            || data.len() < web_clipboard::HEADER_BYTES
            || data.len() > web_clipboard::HEADER_BYTES + web_clipboard::CHUNK_BYTES
        {
            return;
        }
        let Some(events) = self.shared.host.controller_events(remote_id) else {
            return;
        };
        if events != source || !self.shared.host.data_allowed(events) {
            return;
        }
        let kind = read_u32(data, 0);
        let request = read_u32(data, 4);
        let hello = kind == web_clipboard::HELLO
            && request == 0
            && data.len() == web_clipboard::HEADER_BYTES
            && read_u32(data, 8) == web_clipboard::VERSION
            && read_u32(data, 12) == 0;
        let generation = self.shared.sync_generation.load(Ordering::Relaxed);
        let mut message = Vec::new();
        let session;
        {
            let mut map = lock(&self.shared.web);
            if !self.shared.events_enabled.load(Ordering::Relaxed) {
                return;
            }
            if hello {
                // A new handshake also invalidates unfinished writes from an
                // earlier channel on the same controller connection.
                session = Arc::new(WebSession {
                    events,
                    assembler: Mutex::new(web_clipboard::Assembler::default()),
                    ready: AtomicBool::new(false),
                });
                map.insert(remote_id.to_string(), session.clone());
            } else {
                let Some(found) = map.get(remote_id) else {
                    return;
                };
                if found.events != events {
                    return;
                }
                session = found.clone();
                if kind != web_clipboard::READ && kind != web_clipboard::CLEAR {
                    if !session.ready.load(Ordering::Acquire)
                        || kind != web_clipboard::TEXT
                        || request == 0
                    {
                        return;
                    }
                    if generation != 0
                        && generation == self.shared.sync_generation.load(Ordering::Relaxed)
                    {
                        message = lock(&session.assembler).receive(data);
                    }
                }
            }
        }
        if hello {
            if !self.shared.web_session_active(remote_id, &session) {
                return;
            }
            let ready =
                web_clipboard::frame(web_clipboard::READY, 0, web_clipboard::VERSION, 0, &[]);
            if self
                .shared
                .host
                .send_controller_data(remote_id, web_clipboard::STREAM, &ready)
            {
                session.ready.store(true, Ordering::Release);
            }
            return;
        }
        if (kind == web_clipboard::READ || kind == web_clipboard::CLEAR)
            && (!session.ready.load(Ordering::Acquire)
                || request == 0
                || data.len() != web_clipboard::HEADER_BYTES)
        {
            return;
        }
        if generation == 0 || generation != self.shared.sync_generation.load(Ordering::Relaxed) {
            // One rejection per write even if it spans multiple transport frames.
            let continuation = read_u32(data, 12) != 0;
            if (kind != web_clipboard::TEXT || continuation || !message.is_empty())
                && self.shared.web_session_active(remote_id, &session)
            {
                let rejected = web_clipboard::frame(web_clipboard::REJECTED, request, 0, 0, &[]);
                self.shared
                    .host
                    .send_controller_data(remote_id, web_clipboard::STREAM, &rejected);
            }
            return;
        }
        if kind == web_clipboard::READ {
            let shared = Arc::downgrade(&self.shared);
            let remote = remote_id.to_string();
            let session_weak = Arc::downgrade(&session);
            let send: SendFrameFn = {
                let shared = shared.clone();
                let remote = remote.clone();
                let session_weak = session_weak.clone();
                Arc::new(move |frame: &[u8]| {
                    let Some(shared) = shared.upgrade() else {
                        return false;
                    };
                    let Some(session) = session_weak.upgrade() else {
                        return false;
                    };
                    shared.web_session_active(&remote, &session)
                        && shared
                            .host
                            .send_controller_data(&remote, web_clipboard::STREAM, frame)
                })
            };
            let complete: ReadFn = {
                let send = send.clone();
                Arc::new(move |text: Option<String>| match text {
                    None => {
                        send(&web_clipboard::frame(
                            web_clipboard::REJECTED,
                            request,
                            0,
                            0,
                            &[],
                        ));
                    }
                    Some(text) if text.is_empty() => {
                        send(&web_clipboard::frame(
                            web_clipboard::EMPTY,
                            request,
                            0,
                            0,
                            &[],
                        ));
                    }
                    Some(text) => {
                        if !web_clipboard::send_text(&text, request, 16 * 1024, |frame| send(frame))
                        {
                            send(&web_clipboard::frame(
                                web_clipboard::REJECTED,
                                request,
                                0,
                                0,
                                &[],
                            ));
                        }
                    }
                })
            };
            if !self.shared.queue_read(generation, complete) {
                let rejected = web_clipboard::frame(web_clipboard::REJECTED, request, 0, 0, &[]);
                send(&rejected);
            }
            return;
        }
        if kind == web_clipboard::CLEAR {
            message = web_clipboard::frame(web_clipboard::TEXT, request, 0, 0, &[]);
        }
        if message.is_empty() {
            return;
        }
        let text =
            String::from_utf8(message[web_clipboard::HEADER_BYTES..].to_vec()).unwrap_or_default();
        let shared = Arc::downgrade(&self.shared);
        let remote = remote_id.to_string();
        let session_weak = Arc::downgrade(&session);
        let allowed: AllowedFn = {
            let shared = shared.clone();
            let remote = remote.clone();
            let session_weak = session_weak.clone();
            Arc::new(move || {
                let Some(shared) = shared.upgrade() else {
                    return false;
                };
                let Some(session) = session_weak.upgrade() else {
                    return false;
                };
                shared.web_session_active(&remote, &session)
            })
        };
        let complete: CompleteFn = {
            let shared = shared.clone();
            let remote = remote.clone();
            let session_weak = session_weak.clone();
            Arc::new(move |applied: bool| {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let Some(session) = session_weak.upgrade() else {
                    return;
                };
                if !shared.web_session_active(&remote, &session) {
                    return;
                }
                let kind = if applied {
                    web_clipboard::APPLIED
                } else {
                    web_clipboard::REJECTED
                };
                let ack = web_clipboard::frame(kind, request, 0, 0, &[]);
                shared
                    .host
                    .send_controller_data(&remote, web_clipboard::STREAM, &ack);
            })
        };
        if !self.shared.try_queue_remote_text(
            generation,
            text,
            "",
            Some(complete.clone()),
            Some(allowed),
        ) {
            complete(false);
        }
    }

    pub fn receive_native_text(
        &self,
        data: &[u8],
        remote: &str,
        source: EventToken,
        viewer: Option<&SessionView>,
    ) {
        let generation = self.shared.sync_generation.load(Ordering::Relaxed);
        if generation == 0 || data.is_empty() {
            return;
        }
        if let Some(viewer) = viewer {
            if !viewer.can_sync_clipboard() {
                return;
            }
        } else if !self.shared.host.is_authorized_controller(remote) {
            return;
        }
        let input = viewer.map_or(0, |viewer| viewer.input_generation);
        let Some(channels) = self.shared.host.clipboard_text(source) else {
            return;
        };
        let value = channels.receive(remote, data, generation, input);
        if value.text.is_empty() {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        let remote_id = remote.to_string();
        let connection = value.connection.clone();
        let viewer_token = viewer.map(|viewer| viewer.token);
        let allowed: AllowedFn = Arc::new(move || {
            if connection
                .as_ref()
                .map_or(true, |connection| connection.upgrade().is_none())
            {
                return false;
            }
            let Some(shared) = shared.upgrade() else {
                return false;
            };
            match viewer_token {
                Some(token) => shared
                    .host
                    .find_remote_session(&remote_id)
                    .is_some_and(|viewer| {
                        viewer.token == token && viewer.input_generation == input
                    }),
                None => shared.host.is_authorized_controller(&remote_id),
            }
        });
        self.shared.try_queue_remote_text(
            generation,
            value.text,
            if viewer.is_some() { remote } else { "" },
            None,
            Some(allowed),
        );
    }

    pub fn apply_pending_remote_text(&self, now: Instant) {
        if self.shared.sync_generation.load(Ordering::Relaxed) == 0 {
            return;
        }
        self.apply_pending_write();
        self.apply_pending_files(now);
        let reads: Vec<ReadFn> = {
            let mut pending = lock(&self.shared.pending);
            pending.reads.drain(..).collect()
        };
        if reads.is_empty() {
            return;
        }
        let text = self.shared.clipboard.read_text();
        for read in reads {
            read(text.clone());
        }
    }

    fn apply_pending_write(&self) {
        let (text, source_id, source_token, generation, complete, allowed) = {
            let mut pending = lock(&self.shared.pending);
            (
                pending.text.take(),
                std::mem::take(&mut pending.remote_id),
                pending.session_token.take(),
                pending.generation,
                pending.complete.take(),
                pending.allowed.take(),
            )
        };
        if !source_id.is_empty() {
            let props = self.shared.host.find_remote_session(&source_id);
            let live = props.as_ref().is_some_and(|props| {
                Some(props.token) == source_token
                    && props.can_sync_clipboard()
                    && props.input_generation == generation
            });
            if !live {
                if let Some(complete) = complete {
                    complete(false);
                }
                return;
            }
        }
        let Some(text) = text else {
            if let Some(complete) = complete {
                complete(false);
            }
            return;
        };
        if allowed.as_ref().is_some_and(|allowed| !allowed()) {
            if let Some(complete) = complete {
                complete(false);
            }
            return;
        }
        // Always apply remote writes: the local clipboard may have changed
        // since the last poll, even when the received text matches last_text.
        let written = self.set_local_text_without_sync(text);
        if let Some(complete) = complete {
            complete(written);
        }
    }

    pub fn set_local_text_without_sync(&self, text: String) -> bool {
        let mut local = lock(&self.shared.local);
        self.shared.clear_file_offer(&mut local);
        if !self.shared.clipboard.set_text(&text) {
            crate::log_error!("Failed to write clipboard text");
            return false;
        }
        // Record the write before the platform delivers its own update event.
        local.last_text = text;
        self.shared
            .clipboard_revision
            .fetch_add(1, Ordering::Relaxed);
        local.last_files.clear();
        local.local_files = false;
        local.deferred_file = None;
        self.send_local_files(&mut local, true);
        local.deferred_local = None;
        true
    }

    pub fn handle_local_update(&self, update: LocalUpdate, now: Instant) {
        if self.shared.sync_generation.load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut local = lock(&self.shared.local);
        if !self.has_local_recipient(&local) {
            if local.sampled_change.is_some() {
                local.sampled_change = None;
                local.last_files.clear();
                local.last_text.clear();
                local.local_files = false;
                local.deferred_file = None;
                local.deferred_local = None;
                self.send_local_files(&mut local, true);
            }
            local.next_poll = None;
            return;
        }
        if update == LocalUpdate::Poll && local.next_poll.is_some_and(|next| now < next) {
            return;
        }
        let change = self.shared.clipboard.change_count();
        // Notifications and focus changes bypass the fallback delay. Backends
        // without a sequence number only resample occasionally.
        let poll_interval = if change != 0 {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(2)
        };
        local.next_poll = Some(now + poll_interval);
        if change != 0 && local.sampled_change == Some(change) {
            if local.local_files {
                self.send_local_files(&mut local, false);
            } else {
                self.send_deferred_local_text(&mut local);
            }
            return;
        }
        let baseline = local.sampled_change.is_none();
        if self.shared.clipboard.files_supported() {
            let mut stale = false;
            if let Some(offer) = &local.file_offer {
                if self.shared.clipboard.owns_file_offer(&offer.offer) {
                    local.sampled_change = Some(change);
                    return;
                }
                stale = true;
            }
            if stale {
                self.shared.clear_file_offer(&mut local);
                self.shared
                    .clipboard_revision
                    .fetch_add(1, Ordering::Relaxed);
            }
            let Some(files) = self.shared.clipboard.get_files() else {
                return;
            };
            if !files.is_empty() {
                local.oversized_text_bytes = 0;
                let changed = files != local.last_files
                    || Some(change) != local.sampled_change
                    || (change == 0 && update == LocalUpdate::ExternalChange);
                local.sampled_change = Some(change);
                if changed {
                    if !baseline {
                        self.shared
                            .clipboard_revision
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    local.last_files = files;
                    local.last_text.clear();
                    local.local_files = !baseline;
                    local.deferred_local = None;
                    local.deferred_file = None;
                }
                if !baseline {
                    self.send_local_files(&mut local, changed);
                }
                return;
            }
        }
        if !local.last_files.is_empty() {
            self.shared
                .clipboard_revision
                .fetch_add(1, Ordering::Relaxed);
            local.last_files.clear();
            local.local_files = false;
            local.deferred_file = None;
            self.send_local_files(&mut local, true);
        }
        let Some(text) = self.shared.clipboard.read_text() else {
            return;
        };
        if text.is_empty() {
            local.oversized_text_bytes = 0;
            local.sampled_change = Some(change);
            if !local.last_text.is_empty() {
                self.shared
                    .clipboard_revision
                    .fetch_add(1, Ordering::Relaxed);
            }
            local.last_text.clear();
            local.deferred_local = None;
            return;
        }
        let bytes = text.len();
        let new_copy = if change != 0 {
            Some(change) != local.sampled_change
        } else {
            update == LocalUpdate::ExternalChange
        };
        local.sampled_change = Some(change);
        if bytes > MAX_TEXT_BYTES {
            if !baseline && (new_copy || bytes != local.oversized_text_bytes) {
                self.shared
                    .clipboard_revision
                    .fetch_add(1, Ordering::Relaxed);
                self.shared.report_text_error("", bytes, MAX_TEXT_BYTES);
            }
            local.oversized_text_bytes = bytes;
            local.last_text.clear();
            local.deferred_local = None;
            return;
        }
        local.oversized_text_bytes = 0;
        let revision = self.shared.clipboard_revision.load(Ordering::Relaxed);
        let retry = new_copy && lock(&self.shared.progress).text_notice_revision == Some(revision);
        if text == local.last_text && !retry {
            self.send_deferred_local_text(&mut local);
            return;
        }
        // Record the value before sending. Duplicate notifications and a
        // remote write of the same value must not create a feedback loop.
        local.last_text = text;
        local.deferred_local = None;
        if baseline {
            return;
        }
        self.shared
            .clipboard_revision
            .fetch_add(1, Ordering::Relaxed);
        if local.last_text.is_empty() {
            return;
        }
        let text = local.last_text.clone();
        self.send_to_peers(&mut local, &text);
    }

    fn has_local_recipient(&self, local: &LocalState) -> bool {
        for session in self.shared.host.remote_sessions() {
            if !session.clipboard_sync_enabled || !session.connected_viewer() {
                continue;
            }
            // A file offer can still be pasted after focus or control moves away.
            if local.local_files || local.file_offer.is_some() || session.clipboard_focused {
                return true;
            }
            if session.stream_window_open && session.last_focused_stream && session.control_mouse {
                return true;
            }
        }
        self.shared
            .host
            .connected_controllers()
            .iter()
            .any(|id| self.shared.host.is_authorized_controller(id))
    }

    fn send_deferred_local_text(&self, local: &mut LocalState) {
        let Some(deferred) = local.deferred_local.clone() else {
            return;
        };
        let Some(viewer) = self.shared.host.find_remote_session(&deferred.remote_id) else {
            local.deferred_local = None;
            return;
        };
        if viewer.token != deferred.token
            || !viewer.connected_viewer()
            || !viewer.clipboard_sync_enabled
            || !viewer.stream_window_open
            || !viewer.last_focused_stream
            || !viewer.control_mouse
        {
            local.deferred_local = None;
            return;
        }
        if !viewer.clipboard_focused {
            return;
        }
        let text = local.last_text.clone();
        if self.send_to_viewer(&viewer, &text) != 0 {
            self.shared
                .report_text_error(&viewer.remote_id, text.len(), 0);
            return;
        }
        local.deferred_local = None;
    }

    fn send_native_text(
        &self,
        remote: &str,
        events: Option<EventToken>,
        text: &str,
        send: &dyn Fn(&[u8]) -> bool,
    ) -> i32 {
        let Some(events) = events else {
            return -1;
        };
        let Some(channels) = self.shared.host.clipboard_text(events) else {
            return -1;
        };
        match channels.send(remote, text, |packet| send(packet)) {
            SendResult::Sent => 0,
            SendResult::PeerLimit => {
                self.shared
                    .report_text_error(remote, text.len(), MAX_CLIPBOARD_BYTES);
                0
            }
            SendResult::TooLarge => {
                self.shared
                    .report_text_error("", text.len(), MAX_TEXT_BYTES);
                0
            }
            SendResult::Failed => -1,
        }
    }

    fn send_to_viewer(&self, viewer: &SessionView, text: &str) -> i32 {
        self.send_native_text(&viewer.remote_id, viewer.events, text, &|packet| {
            self.shared
                .host
                .send_viewer_data(viewer, &viewer.clipboard_label, packet)
        })
    }

    fn send_to_controller(&self, remote_id: &str, text: &str) -> i32 {
        let session = lock(&self.shared.web).get(remote_id).cloned();
        let Some(session) = session else {
            let events = self.shared.host.controller_events(remote_id);
            return self.send_native_text(remote_id, events, text, &|packet| {
                self.shared.host.send_controller_data(
                    remote_id,
                    self.shared.host.clipboard_label(),
                    packet,
                )
            });
        };
        if text.len() > web_clipboard::MAX_TEXT_BYTES {
            self.shared
                .report_text_error(remote_id, text.len(), web_clipboard::MAX_TEXT_BYTES);
            return 0;
        }
        if !session.ready.load(Ordering::Acquire) {
            return 0;
        }
        // Framing belongs to CaCrRemote. Keep each complete packet within 16 KiB.
        let sent = web_clipboard::send_text(text, 0, 16 * 1024, |frame| {
            self.shared.web_session_active(remote_id, &session)
                && self
                    .shared
                    .host
                    .send_controller_data(remote_id, web_clipboard::STREAM, frame)
        });
        if sent {
            0
        } else {
            -1
        }
    }

    fn send_to_peers(&self, local: &mut LocalState, text: &str) {
        for session in self.shared.host.remote_sessions() {
            if !session.clipboard_sync_enabled || !session.connected_viewer() {
                continue;
            }
            if !session.clipboard_focused {
                // Copying in another local app temporarily releases keyboard
                // control. Keep this copy for the same selected stream, without
                // sharing it with background windows or previews.
                if session.stream_window_open
                    && session.last_focused_stream
                    && session.control_mouse
                {
                    local.deferred_local = Some(Deferred {
                        remote_id: session.remote_id.clone(),
                        token: session.token,
                    });
                }
                continue;
            }
            if self.send_to_viewer(&session, text) != 0 {
                self.shared
                    .report_text_error(&session.remote_id, text.len(), 0);
            }
        }
        for id in self.shared.host.connected_controllers() {
            if self.shared.host.is_authorized_controller(&id)
                && self.send_to_controller(&id, text) != 0
            {
                self.shared.report_text_error(&id, text.len(), 0);
            }
        }
    }

    pub fn receive_files(&self, data: &[u8], remote: &str, source: EventToken) {
        let generation = self.shared.sync_generation.load(Ordering::Relaxed);
        if generation == 0 {
            return;
        }
        let session = lock(&self.shared.files).get(remote).cloned();
        let Some(session) = session else {
            return;
        };
        if !self.shared.file_session_active(remote, Some(&session)) || session.events != source {
            return;
        }
        if session.controlling {
            let viewer = self.shared.host.find_remote_session(remote);
            if viewer.map_or(true, |viewer| !viewer.clipboard_sync_enabled) {
                return;
            }
        }
        if self.shared.sync_generation.load(Ordering::Relaxed) == generation {
            session.handle.receive(data);
        }
    }

    pub fn set_file_support(&self, remote: &str, source: EventToken, supported: bool) {
        if !self.shared.events_enabled.load(Ordering::Relaxed) || self.shared.host.unattended_host()
        {
            return;
        }
        let viewer = self.shared.host.find_remote_session(remote);
        let events = match &viewer {
            Some(viewer) => viewer.events,
            None => self.shared.host.controller_events(remote),
        };
        let Some(events) = events else {
            return;
        };
        if events != source || !self.shared.host.data_allowed(events) {
            return;
        }
        let previous;
        {
            let mut map = lock(&self.shared.files);
            if !self.shared.events_enabled.load(Ordering::Relaxed) {
                return;
            }
            if supported {
                if let Some(slot) = map.get(remote) {
                    if slot.events == events {
                        return;
                    }
                }
            }
            previous = map.remove(remote);
            if supported {
                let session = Self::new_file_session(
                    &self.shared,
                    remote.to_string(),
                    events,
                    viewer.as_ref().map(|viewer| viewer.token),
                );
                map.insert(remote.to_string(), session);
            }
        }
        if let Some(previous) = previous {
            lock(&previous.transfer).stop();
        }
    }

    fn new_file_session(
        shared: &Arc<Shared>,
        remote: String,
        events: EventToken,
        viewer_token: Option<u64>,
    ) -> Arc<FileSession> {
        let shared = Arc::downgrade(shared);
        Arc::new_cyclic(|session: &Weak<FileSession>| {
            let send = {
                let shared = shared.clone();
                let session = session.clone();
                let remote = remote.clone();
                Arc::new(move |packet: &[u8]| {
                    let Some(shared) = shared.upgrade() else {
                        return false;
                    };
                    if shared.sync_generation.load(Ordering::Relaxed) == 0
                        && !protocol::is_revocation(packet)
                    {
                        return false;
                    }
                    let Some(session) = session.upgrade() else {
                        return false;
                    };
                    if !shared.file_session_active(&remote, Some(&session)) {
                        return false;
                    }
                    if !shared.host.data_allowed(session.events) {
                        return false;
                    }
                    if !session.controlling {
                        return shared.host.send_controller_data(
                            &remote,
                            CLIPBOARD_FILES_STREAM,
                            packet,
                        );
                    }
                    let Some(viewer) = shared.host.find_remote_session(&remote) else {
                        return false;
                    };
                    let revocation = protocol::is_revocation(packet);
                    if viewer.closing || !viewer.peer_present {
                        return false;
                    }
                    if !((!viewer.view_only && viewer.clipboard_sync_enabled) || revocation) {
                        return false;
                    }
                    shared
                        .host
                        .send_viewer_data(&viewer, CLIPBOARD_FILES_STREAM, packet)
                })
            };
            let begin = {
                let shared = shared.clone();
                let session = session.clone();
                let remote = remote.clone();
                Arc::new(move || {
                    let shared = shared.upgrade()?;
                    let session = session.upgrade()?;
                    if !shared.file_session_active(&remote, Some(&session)) {
                        return None;
                    }
                    if session.controlling {
                        let viewer = shared.host.find_remote_session(&remote)?;
                        if !viewer.can_sync_clipboard() {
                            return None;
                        }
                    }
                    let _pending = lock(&shared.pending);
                    if shared.sync_generation.load(Ordering::Relaxed) == 0 {
                        return None;
                    }
                    Some(shared.clipboard_revision.load(Ordering::Relaxed))
                })
            };
            let offer = {
                let shared = shared.clone();
                let session = session.clone();
                let remote = remote.clone();
                Arc::new(
                    move |offer: Arc<ClipboardFilePromise>, revision: u64, token: u32| {
                        let Some(shared) = shared.upgrade() else {
                            offer.cancel();
                            return;
                        };
                        let Some(session) = session.upgrade() else {
                            offer.cancel();
                            return;
                        };
                        if !shared.file_session_active(&remote, Some(&session)) {
                            offer.cancel();
                            return;
                        }
                        let pending_offer = Arc::downgrade(&offer);
                        let request_session = Arc::downgrade(&session);
                        offer.set_request(Box::new(move || match request_session.upgrade() {
                            Some(session) if session.handle.current(token) => {
                                session.handle.paste(token);
                            }
                            _ => {
                                if let Some(offer) = pending_offer.upgrade() {
                                    offer.cancel();
                                }
                            }
                        }));
                        let previous = {
                            let mut pending = lock(&shared.pending);
                            if shared.sync_generation.load(Ordering::Relaxed) == 0
                                || !session.handle.current(token)
                            {
                                offer.cancel();
                                return;
                            }
                            pending.files.replace(PendingFiles {
                                remote: remote.clone(),
                                session: Arc::downgrade(&session),
                                offer,
                                revision,
                                token,
                            })
                        };
                        if let Some(previous) = previous {
                            if let Some(old) = previous.session.upgrade() {
                                old.handle.cancel_receive(previous.token);
                            }
                        }
                    },
                )
            };
            let token_state = Arc::new(AtomicU32::new(0));
            let id_state = Arc::new(AtomicU64::new(0));
            let receive_progress = {
                let shared = shared.clone();
                let session = session.clone();
                Arc::new(move |progress: &ReceiveProgress| {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    if token_state.load(Ordering::Relaxed) != progress.token {
                        token_state.store(progress.token, Ordering::Relaxed);
                        id_state.store(
                            shared.next_file_progress_id.fetch_add(1, Ordering::Relaxed) + 1,
                            Ordering::Relaxed,
                        );
                    }
                    let id = id_state.load(Ordering::Relaxed);
                    let mut state = lock(&shared.progress);
                    if id <= state.dismissed_id
                        || state
                            .file_progress
                            .as_ref()
                            .is_some_and(|notice| notice.id > id)
                    {
                        return;
                    }
                    let now = Instant::now();
                    match state.file_progress.as_mut() {
                        Some(notice) if notice.id == id => {
                            if notice.transfer.status != progress.status {
                                notice.updated = now;
                            }
                            notice.transfer = progress.clone();
                        }
                        _ => {
                            state.file_progress = Some(Notification {
                                id,
                                transfer: progress.clone(),
                                started: now,
                                updated: now,
                                offer_error: FileOfferError::NoError,
                                text_error: None,
                            });
                        }
                    }
                    state.file_progress_session = Some(Arc::downgrade(&session));
                })
            };
            let transfer =
                ClipboardFileTransfer::new(send, begin, offer, None, Some(receive_progress));
            let handle = transfer.handle();
            FileSession {
                events,
                viewer_token,
                controlling: viewer_token.is_some(),
                handle,
                transfer: Mutex::new(transfer),
            }
        })
    }

    fn send_local_files(&self, local: &mut LocalState, changed: bool) {
        if self.shared.sync_generation.load(Ordering::Relaxed) == 0 {
            return;
        }
        let sessions: Vec<(String, Arc<FileSession>)> = {
            let map = lock(&self.shared.files);
            map.iter()
                .map(|(remote, session)| (remote.clone(), session.clone()))
                .collect()
        };
        for (remote, session) in sessions {
            if !self.shared.file_session_active(&remote, Some(&session)) {
                {
                    let mut map = lock(&self.shared.files);
                    if map
                        .get(&remote)
                        .is_some_and(|found| Arc::ptr_eq(found, &session))
                    {
                        map.remove(&remote);
                    }
                }
                lock(&session.transfer).stop();
                continue;
            }
            let viewer = if session.controlling {
                self.shared.host.find_remote_session(&remote)
            } else {
                None
            };
            if session.controlling
                && viewer
                    .as_ref()
                    .map_or(true, |viewer| !viewer.clipboard_sync_enabled)
            {
                continue;
            }
            if changed {
                session.handle.copy(Vec::new());
            }
            if !local.local_files || local.last_files.is_empty() {
                continue;
            }
            if let Some(viewer) = &viewer {
                if !viewer.stream_window_open
                    || !viewer.last_focused_stream
                    || !viewer.control_mouse
                {
                    if local
                        .deferred_file
                        .as_ref()
                        .is_some_and(|deferred| deferred.token == viewer.token)
                    {
                        local.deferred_file = None;
                    }
                    continue;
                }
                if !viewer.clipboard_focused {
                    if changed
                        && viewer.stream_window_open
                        && viewer.last_focused_stream
                        && viewer.control_mouse
                    {
                        local.deferred_file = Some(Deferred {
                            remote_id: remote.clone(),
                            token: viewer.token,
                        });
                    }
                    continue;
                }
                if !changed
                    && local.deferred_file.as_ref().map(|deferred| deferred.token)
                        != Some(viewer.token)
                {
                    continue;
                }
                session.handle.copy(local.last_files.clone());
                local.deferred_file = None;
            } else if changed {
                session.handle.copy(local.last_files.clone());
            }
        }
    }

    pub fn apply_pending_files(&self, now: Instant) {
        {
            let mut local = lock(&self.shared.local);
            let stale = match &local.file_offer {
                Some(offer) => {
                    let session = offer.session.upgrade();
                    !offer.offer.valid()
                        || !self
                            .shared
                            .file_session_active(&offer.remote, session.as_ref())
                }
                None => false,
            };
            if stale {
                self.shared.clear_file_offer(&mut local);
            }
        }
        let pending = {
            let mut pending = lock(&self.shared.pending);
            pending.files.take()
        };
        let Some(pending) = pending else {
            return;
        };
        // Observe a local copy even when the platform has not delivered its
        // notification yet. The captured session stays valid across the update.
        let session = pending.session.upgrade();
        self.handle_local_update(LocalUpdate::Check, now);
        let Some(session) = session else {
            return;
        };
        if !self
            .shared
            .file_session_active(&pending.remote, Some(&session))
        {
            session.handle.cancel_receive(pending.token);
            return;
        }
        if session.controlling {
            let viewer = self.shared.host.find_remote_session(&pending.remote);
            let focused = viewer.as_ref().is_some_and(|viewer| {
                viewer.clipboard_sync_enabled
                    && viewer.stream_window_open
                    && viewer.last_focused_stream
                    && viewer.control_mouse
            });
            if !focused {
                session.handle.cancel_receive(pending.token);
                return;
            }
        }
        let pending_lock = lock(&self.shared.pending);
        if pending.revision != self.shared.clipboard_revision.load(Ordering::Relaxed)
            || !session.handle.current(pending.token)
        {
            drop(pending_lock);
            session.handle.cancel_receive(pending.token);
            return;
        }
        let mut local = lock(&self.shared.local);
        self.shared.clear_file_offer(&mut local);
        match self.shared.clipboard.set_file_offer(pending.offer.clone()) {
            Ok(()) => {
                self.shared
                    .clipboard_revision
                    .fetch_add(1, Ordering::Relaxed);
                local.last_files.clear();
                local.last_text.clear();
                local.local_files = false;
                local.deferred_file = None;
                local.deferred_local = None;
                local.file_offer = Some(pending);
            }
            Err(error) => {
                crate::log_warn!("Failed to publish clipboard file offer");
                // Reject metadata without starting a download, but explain why
                // this receiver cannot paste instead of a silent failure.
                pending.offer.cancel();
                {
                    let mut progress = lock(&self.shared.progress);
                    let id = self
                        .shared
                        .next_file_progress_id
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    let now = Instant::now();
                    let mut transfer = empty_transfer();
                    transfer.token = pending.token;
                    transfer.status = ReceiveStatus::Failed;
                    progress.file_progress = Some(Notification {
                        id,
                        transfer,
                        started: now,
                        updated: now,
                        offer_error: error,
                        text_error: None,
                    });
                    progress.file_progress_session = Some(Arc::downgrade(&session));
                }
                session.handle.cancel_receive(pending.token);
            }
        }
    }

    pub fn revoke_session_file_offers(&self, remote: &str) {
        let session = lock(&self.shared.files).get(remote).cloned();
        if let Some(session) = session {
            session.handle.revoke();
        }
        let mut local = lock(&self.shared.local);
        if local
            .file_offer
            .as_ref()
            .is_some_and(|offer| offer.remote == remote)
        {
            self.shared.clear_file_offer(&mut local);
        }
    }

    pub fn revoke_file_offers(&self) {
        let sessions: Vec<Arc<FileSession>> = lock(&self.shared.files).values().cloned().collect();
        for session in sessions {
            session.handle.revoke();
        }
        let mut local = lock(&self.shared.local);
        self.shared.clear_file_offer(&mut local);
    }

    pub fn stop_files(&self) {
        {
            let mut local = lock(&self.shared.local);
            self.shared.clear_file_offer(&mut local);
        }
        let sessions = {
            let mut map = lock(&self.shared.files);
            std::mem::take(&mut *map)
        };
        for (_, session) in sessions {
            lock(&session.transfer).stop();
        }
        lock(&self.shared.pending).files = None;
        let mut progress = lock(&self.shared.progress);
        progress.file_progress = None;
        progress.text_notice = None;
        progress.file_progress_session = None;
    }

    pub fn cancel_file_receive(&self, id: u64) {
        let (session, token) = {
            let progress = lock(&self.shared.progress);
            let Some(notice) = &progress.file_progress else {
                return;
            };
            if notice.id != id || notice.transfer.status != ReceiveStatus::Receiving {
                return;
            }
            (
                progress
                    .file_progress_session
                    .as_ref()
                    .and_then(|session| session.upgrade()),
                notice.transfer.token,
            )
        };
        {
            let local = lock(&self.shared.local);
            if let Some(offer) = &local.file_offer {
                if offer.token == token && same_session_opt(&offer.session, session.as_ref()) {
                    offer.offer.cancel();
                }
            }
        }
        if let Some(session) = session {
            session.handle.cancel_receive(token);
        }
    }

    pub fn notification_snapshot(&self) -> Option<Notification> {
        let progress = lock(&self.shared.progress);
        progress
            .text_notice
            .clone()
            .or_else(|| progress.file_progress.clone())
    }

    pub fn dismiss_notification(&self, id: u64) {
        let mut progress = lock(&self.shared.progress);
        if progress
            .text_notice
            .as_ref()
            .is_some_and(|notice| notice.id == id)
        {
            progress.text_notice = None;
            return;
        }
        if !progress
            .file_progress
            .as_ref()
            .is_some_and(|notice| notice.id == id)
        {
            return;
        }
        progress.dismissed_id = id;
        progress.file_progress = None;
        progress.file_progress_session = None;
    }

    /// Runs one file-transfer worker iteration for every live session.
    pub fn poll_files(&self, now: Instant) {
        let sessions: Vec<Arc<FileSession>> = lock(&self.shared.files).values().cloned().collect();
        for session in sessions {
            lock(&session.transfer).poll(now);
        }
    }

    /// One owner-thread iteration: apply remote writes, resample the local
    /// clipboard and drive the file engines.
    pub fn tick(&self, now: Instant) {
        self.apply_pending_remote_text(now);
        self.handle_local_update(LocalUpdate::Poll, now);
        self.poll_files(now);
    }
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex as StdMutex;

    use cacrremote_wire::web_clipboard::{APPLIED, EMPTY, HELLO, READ, READY, REJECTED, TEXT};

    #[derive(Default)]
    struct FakeHost {
        sessions: StdMutex<Vec<SessionView>>,
        controllers: StdMutex<Vec<String>>,
        authorized: StdMutex<Vec<String>>,
        events: StdMutex<HashMap<String, EventToken>>,
        allowed: StdMutex<HashMap<u64, bool>>,
        texts: StdMutex<HashMap<u64, Arc<ClipboardTextChannels>>>,
        controller_sends: StdMutex<Vec<(String, String, Vec<u8>)>>,
        viewer_sends: StdMutex<Vec<(u64, String, Vec<u8>)>>,
    }

    impl ClipboardHost for FakeHost {
        fn send_controller_data(&self, remote: &str, stream: &str, data: &[u8]) -> bool {
            self.controller_sends.lock().unwrap().push((
                remote.to_string(),
                stream.to_string(),
                data.to_vec(),
            ));
            true
        }

        fn send_viewer_data(&self, session: &SessionView, stream: &str, data: &[u8]) -> bool {
            self.viewer_sends.lock().unwrap().push((
                session.token,
                stream.to_string(),
                data.to_vec(),
            ));
            true
        }

        fn is_authorized_controller(&self, remote: &str) -> bool {
            self.authorized
                .lock()
                .unwrap()
                .iter()
                .any(|id| id == remote)
        }

        fn controller_events(&self, remote: &str) -> Option<EventToken> {
            self.events.lock().unwrap().get(remote).copied()
        }

        fn data_allowed(&self, events: EventToken) -> bool {
            self.allowed
                .lock()
                .unwrap()
                .get(&events.0)
                .copied()
                .unwrap_or(true)
        }

        fn connected_controllers(&self) -> Vec<String> {
            self.controllers.lock().unwrap().clone()
        }

        fn find_remote_session(&self, remote: &str) -> Option<SessionView> {
            self.sessions
                .lock()
                .unwrap()
                .iter()
                .find(|session| session.remote_id == remote)
                .cloned()
        }

        fn remote_sessions(&self) -> Vec<SessionView> {
            self.sessions.lock().unwrap().clone()
        }

        fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>> {
            self.texts.lock().unwrap().get(&events.0).cloned()
        }

        fn set_device_sync_enabled(&self, device: &str, enabled: bool) -> Vec<(String, u64)> {
            let mut revoked = Vec::new();
            for session in self.sessions.lock().unwrap().iter_mut() {
                if session.device_preference_key != device {
                    continue;
                }
                session.clipboard_sync_enabled = enabled;
                if !enabled {
                    session.input_generation += 1;
                    revoked.push((session.remote_id.clone(), session.token));
                }
            }
            revoked
        }
    }

    struct FakeBackend {
        text: StdMutex<Option<String>>,
        files_supported: bool,
        files: StdMutex<Option<Vec<String>>>,
        set_texts: StdMutex<Vec<String>>,
        offers: StdMutex<Vec<Arc<ClipboardFilePromise>>>,
        cleared: AtomicUsize,
        pending: StdMutex<Option<LocalUpdate>>,
    }

    impl Default for FakeBackend {
        fn default() -> Self {
            Self {
                text: StdMutex::new(Some(String::new())),
                files_supported: false,
                files: StdMutex::new(None),
                set_texts: StdMutex::new(Vec::new()),
                offers: StdMutex::new(Vec::new()),
                cleared: AtomicUsize::new(0),
                pending: StdMutex::new(None),
            }
        }
    }

    impl ClipboardBackend for FakeBackend {
        fn files_supported(&self) -> bool {
            self.files_supported
        }

        fn get_files(&self) -> Option<Vec<String>> {
            self.files.lock().unwrap().clone()
        }

        fn read_text(&self) -> Option<String> {
            self.text.lock().unwrap().clone()
        }

        fn set_text(&self, text: &str) -> bool {
            self.set_texts.lock().unwrap().push(text.to_string());
            true
        }

        fn set_file_offer(&self, offer: Arc<ClipboardFilePromise>) -> Result<(), FileOfferError> {
            self.offers.lock().unwrap().push(offer);
            Ok(())
        }

        fn clear_file_offer(&self) {
            self.cleared.fetch_add(1, Ordering::Relaxed);
        }

        fn pending_local_update(&self) -> Option<LocalUpdate> {
            self.pending.lock().unwrap().take()
        }
    }

    fn new_controller() -> (Arc<FakeHost>, Arc<FakeBackend>, ClipboardController) {
        let host = Arc::new(FakeHost::default());
        let backend = Arc::new(FakeBackend::default());
        let controller = ClipboardController::new(host.clone(), backend.clone(), Arc::new(|| {}));
        (host, backend, controller)
    }

    fn viewer(remote: &str, token: u64) -> SessionView {
        SessionView {
            token,
            remote_id: remote.to_string(),
            device_preference_key: "device".to_string(),
            events: Some(EventToken(100 + token)),
            closing: false,
            connected: true,
            peer_present: true,
            input_generation: 0,
            clipboard_sync_enabled: true,
            clipboard_focused: true,
            stream_window_open: true,
            last_focused_stream: true,
            control_mouse: true,
            view_only: false,
            clipboard_label: CLIPBOARD_STREAM.to_string(),
        }
    }

    fn attach_viewer(host: &FakeHost, session: &SessionView) {
        host.sessions.lock().unwrap().push(session.clone());
        let events = session.events.expect("event token");
        host.texts
            .lock()
            .unwrap()
            .insert(events.0, Arc::new(ClipboardTextChannels::new()));
    }

    fn attach_controller(host: &FakeHost, remote: &str, token: u64) -> EventToken {
        let events = EventToken(token);
        host.authorized.lock().unwrap().push(remote.to_string());
        host.events
            .lock()
            .unwrap()
            .insert(remote.to_string(), events);
        host.controllers.lock().unwrap().push(remote.to_string());
        host.texts
            .lock()
            .unwrap()
            .insert(token, Arc::new(ClipboardTextChannels::new()));
        events
    }

    fn web_kind(frame: &[u8]) -> u32 {
        read_u32(frame, 0)
    }

    fn web_request(frame: &[u8]) -> u32 {
        read_u32(frame, 4)
    }

    fn controller_frames(host: &FakeHost) -> Vec<(String, String, Vec<u8>)> {
        host.controller_sends.lock().unwrap().clone()
    }

    #[test]
    fn local_copy_reaches_a_focused_viewer_once() {
        let (host, backend, controller) = new_controller();
        let session = viewer("peer", 1);
        attach_viewer(&host, &session);
        controller.initialize(true);

        *backend.text.lock().unwrap() = Some("first".to_string());
        let now = Instant::now();
        controller.handle_local_update(LocalUpdate::Check, now);
        assert!(host.viewer_sends.lock().unwrap().is_empty());

        *backend.text.lock().unwrap() = Some("second".to_string());
        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(1));
        let sends = host.viewer_sends.lock().unwrap();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].0, session.token);
        assert_eq!(sends[0].1, CLIPBOARD_STREAM);
        assert_eq!(sends[0].2, b"second");
        drop(sends);

        // Polling the same value again must not resend it.
        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(2));
        assert_eq!(host.viewer_sends.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_unfocused_viewer_receives_the_copy_after_focus_returns() {
        let (host, backend, controller) = new_controller();
        let mut session = viewer("peer", 1);
        session.clipboard_focused = false;
        attach_viewer(&host, &session);
        controller.initialize(true);

        *backend.text.lock().unwrap() = Some("first".to_string());
        let now = Instant::now();
        controller.handle_local_update(LocalUpdate::Check, now);
        *backend.text.lock().unwrap() = Some("second".to_string());
        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(1));
        // Keyboard control is elsewhere, so the copy is deferred.
        assert!(host.viewer_sends.lock().unwrap().is_empty());

        host.sessions.lock().unwrap()[0].clipboard_focused = true;
        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(2));
        let sends = host.viewer_sends.lock().unwrap();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].2, b"second");
    }

    #[test]
    fn web_handshake_then_read_returns_the_local_text() {
        let (host, backend, controller) = new_controller();
        let events = attach_controller(&host, "web", 7);
        controller.initialize(true);

        let hello = web_clipboard::frame(HELLO, 0, web_clipboard::VERSION, 0, &[]);
        controller.receive_web(&hello, "web", events);
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, web_clipboard::STREAM);
        assert_eq!(web_kind(&frames[0].2), READY);

        *backend.text.lock().unwrap() = Some("payload".to_string());
        let read = web_clipboard::frame(READ, 11, 0, 0, &[]);
        controller.receive_web(&read, "web", events);
        // The read is queued for the owner thread.
        assert_eq!(controller_frames(&host).len(), 1);

        controller.apply_pending_remote_text(Instant::now());
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 2);
        assert_eq!(web_kind(&frames[1].2), TEXT);
        assert_eq!(web_request(&frames[1].2), 11);
        assert_eq!(&frames[1].2[web_clipboard::HEADER_BYTES..], b"payload");

        *backend.text.lock().unwrap() = Some(String::new());
        let read = web_clipboard::frame(READ, 12, 0, 0, &[]);
        controller.receive_web(&read, "web", events);
        controller.apply_pending_remote_text(Instant::now());
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 3);
        assert_eq!(web_kind(&frames[2].2), EMPTY);
        assert_eq!(web_request(&frames[2].2), 12);
    }

    #[test]
    fn web_write_is_applied_and_acknowledged() {
        let (host, backend, controller) = new_controller();
        let events = attach_controller(&host, "web", 7);
        controller.initialize(true);
        let hello = web_clipboard::frame(HELLO, 0, web_clipboard::VERSION, 0, &[]);
        controller.receive_web(&hello, "web", events);

        let write = web_clipboard::frame(TEXT, 9, 5, 0, b"hello");
        controller.receive_web(&write, "web", events);
        // Queued, not applied inline.
        assert!(backend.set_texts.lock().unwrap().is_empty());
        controller.apply_pending_remote_text(Instant::now());

        assert_eq!(
            *backend.set_texts.lock().unwrap(),
            vec!["hello".to_string()]
        );
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 2);
        assert_eq!(web_kind(&frames[1].2), APPLIED);
        assert_eq!(web_request(&frames[1].2), 9);
    }

    #[test]
    fn a_superseded_web_write_is_rejected_and_only_the_newest_applies() {
        let (host, backend, controller) = new_controller();
        let events = attach_controller(&host, "web", 7);
        controller.initialize(true);
        let hello = web_clipboard::frame(HELLO, 0, web_clipboard::VERSION, 0, &[]);
        controller.receive_web(&hello, "web", events);

        controller.receive_web(&web_clipboard::frame(TEXT, 1, 3, 0, b"one"), "web", events);
        controller.receive_web(&web_clipboard::frame(TEXT, 2, 3, 0, b"two"), "web", events);
        // The first write is answered as soon as it is superseded.
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 2);
        assert_eq!(web_kind(&frames[1].2), REJECTED);
        assert_eq!(web_request(&frames[1].2), 1);

        controller.apply_pending_remote_text(Instant::now());
        assert_eq!(*backend.set_texts.lock().unwrap(), vec!["two".to_string()]);
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), 3);
        assert_eq!(web_kind(&frames[2].2), APPLIED);
        assert_eq!(web_request(&frames[2].2), 2);
    }

    #[test]
    fn disabling_sync_rejects_web_reads_without_applying_writes() {
        let (host, backend, controller) = new_controller();
        let events = attach_controller(&host, "web", 7);
        controller.initialize(true);
        let hello = web_clipboard::frame(HELLO, 0, web_clipboard::VERSION, 0, &[]);
        controller.receive_web(&hello, "web", events);
        let now = Instant::now();
        controller.set_sync_enabled(false, now);

        let read = web_clipboard::frame(READ, 13, 0, 0, &[]);
        controller.receive_web(&read, "web", events);
        controller.apply_pending_remote_text(now);
        let frames = controller_frames(&host);
        assert_eq!(web_kind(&frames.last().unwrap().2), REJECTED);
        assert_eq!(web_request(&frames.last().unwrap().2), 13);
        assert!(backend.set_texts.lock().unwrap().is_empty());

        // A first TEXT chunk (offset zero) is dropped without a rejection;
        // a continuation chunk is rejected because its write is incomplete.
        let before = controller_frames(&host).len();
        controller.receive_web(
            &web_clipboard::frame(TEXT, 14, 8, 0, b"half"),
            "web",
            events,
        );
        assert_eq!(controller_frames(&host).len(), before);
        controller.receive_web(
            &web_clipboard::frame(TEXT, 14, 8, 4, b"half"),
            "web",
            events,
        );
        let frames = controller_frames(&host);
        assert_eq!(frames.len(), before + 1);
        assert_eq!(web_kind(&frames.last().unwrap().2), REJECTED);
        assert_eq!(web_request(&frames.last().unwrap().2), 14);
    }

    #[test]
    fn an_oversized_local_copy_reports_one_notice() {
        let (host, backend, controller) = new_controller();
        attach_viewer(&host, &viewer("peer", 1));
        controller.initialize(true);
        *backend.text.lock().unwrap() = Some("small".to_string());
        let now = Instant::now();
        controller.handle_local_update(LocalUpdate::Check, now);

        *backend.text.lock().unwrap() = Some("a".repeat(MAX_TEXT_BYTES + 1));
        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(1));
        let notice = controller.notification_snapshot().expect("text notice");
        let error = notice.text_error.expect("text error");
        assert_eq!(error.limit, MAX_TEXT_BYTES);
        assert_eq!(error.bytes, MAX_TEXT_BYTES + 1);
        assert_eq!(error.remote, "");

        controller.handle_local_update(LocalUpdate::Check, now + Duration::from_millis(2));
        let again = controller.notification_snapshot().expect("text notice");
        assert_eq!(again.id, notice.id);
        controller.dismiss_notification(notice.id);
        assert!(controller.notification_snapshot().is_none());
    }

    #[test]
    fn a_file_offer_is_published_and_revoked() {
        let (host, backend, controller) = new_controller();
        let events = attach_controller(&host, "web", 7);
        controller.initialize(true);
        controller.set_file_support("web", events, true);

        let entries = serde_json::json!([
            {"id": 1, "name": "a.txt", "size": 4},
        ]);
        let offer = protocol::encode(protocol::OFFER, 5, entries.to_string().as_bytes());
        controller.receive_files(&offer, "web", events);
        let now = Instant::now();
        controller.poll_files(now);
        // The offer waits for the owner thread to commit it.
        assert!(backend.offers.lock().unwrap().is_empty());
        controller.apply_pending_files(now);

        let offers = backend.offers.lock().unwrap();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].entries().len(), 1);
        assert_eq!(offers[0].entries()[0].name, "a.txt");
        assert!(offers[0].valid());
        drop(offers);

        controller.revoke_file_offers();
        assert_eq!(backend.cleared.load(Ordering::Relaxed), 1);
    }
}
