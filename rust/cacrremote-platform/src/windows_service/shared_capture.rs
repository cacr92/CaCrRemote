//! Shared secure-desktop capture state, ported from
//! `platform/windows/screen_capturer/secure_desktop_nv12_cache.h` and
//! `platform/windows/service/{shared_capture_configuration,shared_capture_lifecycle}.h`.
//!
//! The frame producer, the GUI's capture requests and the pipe server all run
//! on different threads; these types keep the hand-over ordered and the frame
//! buffer reusable.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::windows_capture::bgra_to_nv12_strided;

use super::{
    SecureDesktopSharedFrameHeader, SECURE_DESKTOP_FRAME_MAGIC, SECURE_DESKTOP_FRAME_VERSION,
};

/// One cache per capture desktop/resource lifetime. DXGI can report a pointer
/// update or timeout without changing any pixels; keep publishing those
/// frames (and fresh cursor metadata) without converting the desktop again.
#[derive(Default)]
pub struct SecureDesktopNv12Cache {
    valid: bool,
    updated: bool,
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl SecureDesktopNv12Cache {
    /// Returns false only when the frame cannot be published; an unchanged
    /// frame returns true with `updated()` false.
    pub fn convert(
        &mut self,
        bgra: &[u8],
        stride: usize,
        width: usize,
        height: usize,
        pixels_changed: bool,
    ) -> bool {
        self.updated = false;
        if width == 0
            || height == 0
            || width % 2 != 0
            || height % 2 != 0
            || stride < width.saturating_mul(4)
        {
            self.valid = false;
            return false;
        }
        if self.valid && !pixels_changed && width == self.width && height == self.height {
            return true;
        }
        self.valid = false;
        let Some(nv12) = bgra_to_nv12_strided(bgra, width, height, stride) else {
            return false;
        };
        self.pixels = nv12;
        self.width = width;
        self.height = height;
        self.valid = true;
        self.updated = true;
        true
    }

    pub fn updated(&self) -> bool {
        self.updated
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

/// One shared-capture request. Desktop stage/name are hints for the initial
/// binding, not image configuration: the producer follows the actual input
/// desktop without restarting the stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedCaptureConfiguration {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub show_cursor: bool,
    pub fps: i32,
}

impl SharedCaptureConfiguration {
    pub fn same_surface(&self, other: &Self) -> bool {
        self.left == other.left
            && self.top == other.top
            && self.width == other.width
            && self.height == other.height
            && self.show_cursor == other.show_cursor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartResult {
    Started,
    Failed,
    ShuttingDown,
}

#[derive(Default)]
struct ControlState {
    next_ticket: u64,
    serving_ticket: u64,
    producer: Option<std::thread::JoinHandle<()>>,
    cleanup: Option<Box<dyn FnOnce() + Send>>,
}

/// Serializes complete control operations, including joining the old
/// producer. The producer never takes the control mutex: resources are
/// immutable from its launch until its join, and cleanup always runs after
/// the join.
///
/// Admission is ticket-ordered: while a slow join holds up several retries, a
/// queued stop must not be overtaken by a new start and then stop that newer
/// producer.
pub struct SharedCaptureLifecycle {
    control: Mutex<ControlState>,
    ready: Condvar,
    shutting_down: AtomicBool,
    /// Shared with the producer, which polls it without the control lock.
    stop_requested: Arc<AtomicBool>,
    producer_finished: Arc<AtomicBool>,
}

impl Default for SharedCaptureLifecycle {
    fn default() -> Self {
        Self {
            control: Mutex::new(ControlState::default()),
            ready: Condvar::new(),
            shutting_down: AtomicBool::new(false),
            stop_requested: Arc::new(AtomicBool::new(true)),
            producer_finished: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl SharedCaptureLifecycle {
    fn lock(&self) -> MutexGuard<'_, ControlState> {
        // INFALLIBLE: no code panics while holding the control lock.
        self.control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, ControlState>) -> MutexGuard<'a, ControlState> {
        // INFALLIBLE: no code panics while holding the control lock.
        self.ready
            .wait(guard)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn begin(&self) -> (MutexGuard<'_, ControlState>, u64) {
        let mut state = self.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        while state.serving_ticket != ticket {
            state = self.wait(state);
        }
        (state, ticket)
    }

    fn end(&self, mut state: MutexGuard<'_, ControlState>, ticket: u64) {
        state.serving_ticket = ticket + 1;
        drop(state);
        self.ready.notify_all();
    }

    fn stop_locked(&self, state: &mut ControlState) {
        self.stop_requested.store(true, Ordering::SeqCst);
        if let Some(producer) = state.producer.take() {
            let _ = producer.join();
        }
        self.producer_finished.store(true, Ordering::SeqCst);
        if let Some(cleanup) = state.cleanup.take() {
            cleanup();
        }
    }

    fn start_locked<P, C, X, R>(
        &self,
        state: &mut ControlState,
        prepare: P,
        capture: C,
        cleanup: X,
        reuse: Option<R>,
    ) -> StartResult
    where
        P: FnOnce() -> bool,
        C: FnOnce() + Send + 'static,
        X: FnOnce() + Send + 'static,
        R: FnOnce() -> bool,
    {
        if self.shutting_down.load(Ordering::SeqCst) {
            return StartResult::ShuttingDown;
        }
        if !self.producer_finished.load(Ordering::SeqCst) {
            if let Some(reuse) = reuse {
                if reuse() {
                    return StartResult::Started;
                }
            }
        }
        self.stop_locked(state);
        state.cleanup = Some(Box::new(cleanup));
        // Failed allocation/thread creation must leave the prepared handles
        // owned by cleanup, not leak them from an abandoned start request.
        if prepare() {
            self.stop_requested.store(false, Ordering::SeqCst);
            self.producer_finished.store(false, Ordering::SeqCst);
            let finished = Arc::clone(&self.producer_finished);
            let spawned = std::thread::Builder::new().spawn(move || {
                capture();
                finished.store(true, Ordering::SeqCst);
            });
            if let Ok(producer) = spawned {
                state.producer = Some(producer);
                return StartResult::Started;
            }
        }
        self.stop_locked(state);
        StartResult::Failed
    }

    pub fn start<P, C, X, R>(
        &self,
        prepare: P,
        capture: C,
        cleanup: X,
        reuse: Option<R>,
    ) -> StartResult
    where
        P: FnOnce() -> bool,
        C: FnOnce() + Send + 'static,
        X: FnOnce() + Send + 'static,
        R: FnOnce() -> bool,
    {
        if self.shutting_down.load(Ordering::SeqCst) {
            return StartResult::ShuttingDown;
        }
        let (mut state, ticket) = self.begin();
        let result = self.start_locked(&mut state, prepare, capture, cleanup, reuse);
        self.end(state, ticket);
        result
    }

    pub fn stop(&self) {
        let (mut state, ticket) = self.begin();
        self.stop_locked(&mut state);
        self.end(state, ticket);
    }

    /// Publish before waiting for the lock: detached IPC clients already
    /// queued cannot start another producer after server shutdown.
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.stop();
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }
}

impl Drop for SharedCaptureLifecycle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `PrepareSecureDesktopSharedCapture` sizing: the header the mapping starts
/// with and the mapping size, or the error name the helper replies with.
pub fn prepare_shared_frame(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(SecureDesktopSharedFrameHeader, usize), &'static str> {
    let payload = i64::from(width)
        .checked_mul(i64::from(height))
        .and_then(|pixels| pixels.checked_mul(3))
        .map(|bytes| bytes / 2)
        .filter(|&bytes| bytes > 0)
        .ok_or("invalid_capture_size")?;
    let payload = payload as usize;
    let mapping_size = std::mem::size_of::<SecureDesktopSharedFrameHeader>() + payload;
    if mapping_size > u32::MAX as usize {
        return Err("invalid_capture_size");
    }
    Ok((
        SecureDesktopSharedFrameHeader {
            magic: SECURE_DESKTOP_FRAME_MAGIC,
            version: SECURE_DESKTOP_FRAME_VERSION,
            writing: 0,
            sequence: 0,
            left,
            top,
            width: width as u32,
            height: height as u32,
            payload_size: 0,
            buffer_size: payload as u32,
            cursor: Default::default(),
        },
        mapping_size,
    ))
}

fn header_bytes(header: &SecureDesktopSharedFrameHeader) -> &[u8] {
    // SAFETY: the header is `repr(C)`, `Copy` and fully initialized; every
    // field is a plain integer, so every byte pattern is a valid value.
    unsafe {
        std::slice::from_raw_parts(
            (header as *const SecureDesktopSharedFrameHeader).cast(),
            std::mem::size_of::<SecureDesktopSharedFrameHeader>(),
        )
    }
}

/// Publishes frames into the shared mapping. The Win32 owner maps the view
/// and supplies it as bytes; the `writing` flag brackets each publication.
#[derive(Default)]
pub struct SecureDesktopSharedFrameWriter {
    sequence: u32,
}

impl SecureDesktopSharedFrameWriter {
    /// Returns the published sequence, or `None` when the view is too small.
    ///
    // shortcut: plain byte writes; the mapping wrapper must use volatile or
    // atomic access and fences across processes.
    pub fn publish(
        &mut self,
        view: &mut [u8],
        header: &SecureDesktopSharedFrameHeader,
        payload: &[u8],
    ) -> Option<u32> {
        self.publish_inner(view, header, Some(payload))
    }

    /// A pointer-only or unchanged frame: refresh the header (cursor and
    /// sequence) without rewriting the previous payload.
    pub fn publish_meta(
        &mut self,
        view: &mut [u8],
        header: &SecureDesktopSharedFrameHeader,
    ) -> Option<u32> {
        self.publish_inner(view, header, None)
    }

    fn publish_inner(
        &mut self,
        view: &mut [u8],
        header: &SecureDesktopSharedFrameHeader,
        payload: Option<&[u8]>,
    ) -> Option<u32> {
        let header_size = std::mem::size_of::<SecureDesktopSharedFrameHeader>();
        let payload_len = payload.map_or(header.payload_size as usize, <[u8]>::len);
        let total = header_size.checked_add(payload_len)?;
        if view.len() < total {
            return None;
        }
        let mut published = *header;
        published.magic = SECURE_DESKTOP_FRAME_MAGIC;
        published.version = SECURE_DESKTOP_FRAME_VERSION;
        published.writing = 1;
        published.payload_size = payload_len as u32;
        // Publish the writing flag before the mapped bytes become visible.
        std::sync::atomic::fence(Ordering::SeqCst);
        view[..header_size].copy_from_slice(header_bytes(&published));
        if let Some(payload) = payload {
            view[header_size..total].copy_from_slice(payload);
        }
        let sequence = self.sequence.wrapping_add(1);
        self.sequence = sequence;
        published.sequence = sequence;
        published.writing = 0;
        std::sync::atomic::fence(Ordering::SeqCst);
        view[..header_size].copy_from_slice(header_bytes(&published));
        Some(sequence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn frame(pixel: u8) -> Vec<u8> {
        vec![pixel; 2 * 2 * 4]
    }

    #[test]
    fn nv12_cache_reuses_unchanged_frames() {
        let mut cache = SecureDesktopNv12Cache::default();
        assert!(cache.convert(&frame(0x10), 8, 2, 2, false));
        assert!(cache.updated());
        assert_eq!(cache.pixels().len(), 6);

        let previous = cache.pixels().to_vec();
        assert!(cache.convert(&frame(0x20), 8, 2, 2, false));
        assert!(!cache.updated());
        assert_eq!(cache.pixels(), previous.as_slice());

        assert!(cache.convert(&frame(0x20), 8, 2, 2, true));
        assert!(cache.updated());
        assert_ne!(cache.pixels(), previous.as_slice());
    }

    #[test]
    fn nv12_cache_rejects_unpublishable_frames() {
        let mut cache = SecureDesktopNv12Cache::default();
        assert!(!cache.convert(&frame(0), 8, 3, 2, false));
        assert!(!cache.convert(&frame(0), 8, 2, 3, false));
        assert!(!cache.convert(&frame(0), 4, 2, 2, false));
        // A buffer shorter than stride * height is rejected, not read past.
        assert!(!cache.convert(&frame(0)[..8], 8, 2, 2, false));
        assert!(!cache.convert(&[], 8, 0, 0, false));
    }

    #[test]
    fn surface_equality_ignores_only_fps() {
        let base = SharedCaptureConfiguration {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            show_cursor: true,
            fps: 30,
        };
        let mut other = base;
        other.fps = 60;
        assert!(base.same_surface(&other));
        assert_ne!(base, other);
        other.fps = 30;
        other.width = 1280;
        assert!(!base.same_surface(&other));
        other = base;
        other.show_cursor = false;
        assert!(!base.same_surface(&other));
    }

    #[test]
    fn start_runs_capture_then_cleanup() {
        let lifecycle = SharedCaptureLifecycle::default();
        let (sender, receiver) = mpsc::channel();
        let capture_sender = sender.clone();
        let result = lifecycle.start(
            || true,
            move || {
                capture_sender.send("capture").unwrap();
            },
            move || {
                sender.send("cleanup").unwrap();
            },
            None::<fn() -> bool>,
        );
        assert_eq!(result, StartResult::Started);
        assert!(!lifecycle.stop_requested());
        assert_eq!(receiver.recv().unwrap(), "capture");
        lifecycle.stop();
        assert_eq!(receiver.recv().unwrap(), "cleanup");
        assert!(lifecycle.stop_requested());
    }

    #[test]
    fn failed_prepare_runs_cleanup_and_leaves_no_producer() {
        let lifecycle = SharedCaptureLifecycle::default();
        let (sender, receiver) = mpsc::channel();
        let result = lifecycle.start(
            || false,
            || {
                unreachable!("no producer without a prepared request");
            },
            move || {
                sender.send("cleanup").unwrap();
            },
            None::<fn() -> bool>,
        );
        assert_eq!(result, StartResult::Failed);
        assert_eq!(receiver.recv().unwrap(), "cleanup");
        assert!(lifecycle.stop_requested());
    }

    #[test]
    fn reuse_keeps_the_running_producer() {
        let lifecycle = SharedCaptureLifecycle::default();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let capture_gate = Arc::clone(&gate);
        assert_eq!(
            lifecycle.start(
                || true,
                move || {
                    let (lock, ready) = &*capture_gate;
                    // INFALLIBLE: test lock is never poisoned.
                    let mut open = lock.lock().unwrap();
                    while !*open {
                        open = ready.wait(open).unwrap();
                    }
                },
                || {},
                None::<fn() -> bool>,
            ),
            StartResult::Started
        );
        let prepared = AtomicBool::new(false);
        assert_eq!(
            lifecycle.start(
                || {
                    prepared.store(true, Ordering::SeqCst);
                    true
                },
                || {},
                || {},
                Some(|| true),
            ),
            StartResult::Started
        );
        assert!(!prepared.load(Ordering::SeqCst));
        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
        lifecycle.stop();

        // A declined reuse restarts the finished producer.
        assert_eq!(
            lifecycle.start(|| true, || {}, || {}, None::<fn() -> bool>),
            StartResult::Started
        );
        assert_eq!(
            lifecycle.start(|| true, || {}, || {}, Some(|| false)),
            StartResult::Started
        );
        lifecycle.stop();
    }

    #[test]
    fn shutdown_blocks_new_starts() {
        let lifecycle = SharedCaptureLifecycle::default();
        lifecycle.shutdown();
        assert_eq!(
            lifecycle.start(|| true, || {}, || {}, None::<fn() -> bool>),
            StartResult::ShuttingDown
        );
        lifecycle.stop();
    }

    #[test]
    fn shared_frame_sizing_matches_the_packed_header() {
        let (header, size) = prepare_shared_frame(10, 20, 2, 2).unwrap();
        assert_eq!(size, 68 + 6);
        assert_eq!(header.magic, SECURE_DESKTOP_FRAME_MAGIC);
        assert_eq!(header.version, SECURE_DESKTOP_FRAME_VERSION);
        assert_eq!(header.writing, 0);
        assert_eq!(header.sequence, 0);
        assert_eq!(header.buffer_size, 6);
        assert_eq!(header.payload_size, 0);
        assert_eq!(
            (header.left, header.top, header.width, header.height),
            (10, 20, 2, 2)
        );
        assert_eq!(
            prepare_shared_frame(0, 0, 0, 100),
            Err("invalid_capture_size")
        );
        assert_eq!(
            prepare_shared_frame(0, 0, -2, 100),
            Err("invalid_capture_size")
        );
        assert_eq!(
            prepare_shared_frame(0, 0, i32::MAX, i32::MAX),
            Err("invalid_capture_size")
        );
    }

    #[test]
    fn shared_frame_writer_publishes_under_the_writing_flag() {
        let (header, size) = prepare_shared_frame(0, 0, 2, 2).unwrap();
        let mut view = vec![0u8; size];
        let mut writer = SecureDesktopSharedFrameWriter::default();
        let payload = [0x11u8; 6];
        assert_eq!(writer.publish(&mut view, &header, &payload), Some(1));
        fn word(view: &[u8], offset: usize) -> u32 {
            u32::from_ne_bytes(view[offset..offset + 4].try_into().unwrap())
        }
        assert_eq!(word(&view, 0), SECURE_DESKTOP_FRAME_MAGIC);
        assert_eq!(word(&view, 4), SECURE_DESKTOP_FRAME_VERSION);
        assert_eq!(word(&view, 8), 0);
        assert_eq!(word(&view, 12), 1);
        assert_eq!(word(&view, 32), 6);
        assert_eq!(word(&view, 36), 6);
        assert_eq!(&view[68..74], &payload);
        assert_eq!(writer.publish(&mut view, &header, &payload), Some(2));
        assert_eq!(word(&view, 12), 2);
        // A view that cannot hold the payload is rejected.
        let mut short = vec![0u8; 70];
        assert_eq!(writer.publish(&mut short, &header, &payload), None);
    }
}
