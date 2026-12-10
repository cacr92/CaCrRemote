//! Portable Windows capture policy, from `apps/desktop/src/platform/windows`.
//!
//! These decisions (backend order, display presence, DXGI pacing, headless
//! recovery and cursor visibility) are plain data policy, so they compile and
//! are tested on every host. The Win32 probe that fills `DisplayPresenceProbe`
//! stays in the Windows backend.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Backend identifiers from `screen_capture_method.h`. `Auto` selects through
/// `windows_capture_backend_order`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ScreenCaptureMethod {
    Auto = 0,
    Dxgi = 1,
    Wgc = 2,
    Gdi = 3,
}

impl ScreenCaptureMethod {
    pub fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Auto),
            1 => Some(Self::Dxgi),
            2 => Some(Self::Wgc),
            3 => Some(Self::Gdi),
            _ => None,
        }
    }

    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// `WindowsCaptureBackendOrder`: GDI moves first when the host prefers it.
pub fn windows_capture_backend_order(prefer_gdi: bool) -> [ScreenCaptureMethod; 3] {
    use ScreenCaptureMethod::*;
    if prefer_gdi {
        [Gdi, Dxgi, Wgc]
    } else {
        [Dxgi, Wgc, Gdi]
    }
}

/// `ScreenCapturer` control-only frame callbacks.
pub const BACKEND_RESET: i32 = -1;
pub const DISPLAY_TOPOLOGY_CHANGED: i32 = -2;
/// Offer the last change once after a 15 fps viewer's sampling interval.
pub const FINAL_FRAME_REFRESH_DELAY: Duration = Duration::from_millis(67);
/// Give joining or recovering viewers another copy of a still desktop.
pub const IDLE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
pub const SUPPORTS_HIGH_FRAME_RATE: bool = true;

/// `DisplayInfo` from `common/display_info.h`. The handle is the platform
/// pointer stored as an address; equality compares it like the C++ class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub handle: usize,
    pub name: String,
    pub is_primary: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
}

pub const CACRREMOTE_VIRTUAL_DISPLAY_NAME: &str = "CaCrRemote Virtual Display";

impl DisplayInfo {
    pub fn new(name: impl Into<String>, left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self::with_primary(0, name, false, left, top, right, bottom)
    }

    pub fn with_primary(
        handle: usize,
        name: impl Into<String>,
        is_primary: bool,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    ) -> Self {
        Self {
            handle,
            name: name.into(),
            is_primary,
            left,
            top,
            right,
            bottom,
            width: right - left,
            height: bottom - top,
        }
    }
}

/// `GetDisplayLabel`: `\\.\DISPLAY1` becomes `DISPLAY1`.
pub fn display_label(wide_name: &str) -> &str {
    wide_name.strip_prefix("\\\\.\\").unwrap_or(wide_name)
}

/// `DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY` values used by the policy.
pub mod output_technology {
    pub const LVDS: u32 = 6;
    pub const DISPLAYPORT_EMBEDDED: u32 = 11;
    pub const UDI_EMBEDDED: u32 = 13;
    pub const MIRACAST: u32 = 15;
    pub const INDIRECT_WIRED: u32 = 16;
    pub const INDIRECT_VIRTUAL: u32 = 17;
    pub const INTERNAL: u32 = 0x8000_0000;
}

pub fn is_internal_panel_target(technology: u32) -> bool {
    use output_technology::*;
    matches!(
        technology,
        INTERNAL | LVDS | DISPLAYPORT_EMBEDDED | UDI_EMBEDDED
    )
}

pub fn is_embedded_or_virtual_target(technology: u32) -> bool {
    is_internal_panel_target(technology)
        || matches!(
            technology,
            output_technology::MIRACAST
                | output_technology::INDIRECT_WIRED
                | output_technology::INDIRECT_VIRTUAL
        )
}

/// ASCII case-insensitive search; the source `towlower` only matters for the
/// fixed ASCII needle `Default_Monitor`.
pub fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// One active display path resolved by Win32; filled by the Windows backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayPresenceProbe {
    pub query_succeeded: bool,
    pub active_paths: usize,
    pub available_targets: usize,
    pub desktop_devices: usize,
    pub attached_monitors: usize,
    pub identified_targets: usize,
    pub unidentified_targets: usize,
    pub target_query_failures: usize,
    pub embedded_or_virtual_targets: usize,
    pub internal_panel_targets: usize,
    pub edid_targets: usize,
    pub monitor_path_targets: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayPresence {
    Present,
    Headless,
    Unknown,
}

/// `ClassifyDisplayPresence`.
pub fn classify_display_presence(
    probe: &DisplayPresenceProbe,
    capture_stalled: bool,
) -> DisplayPresence {
    if probe.query_succeeded {
        if probe.available_targets > 0 {
            let unidentified_only = probe.identified_targets == 0
                && probe.unidentified_targets == probe.available_targets;
            if (unidentified_only || capture_stalled)
                && probe.desktop_devices > 0
                && probe.attached_monitors == 0
                && probe.embedded_or_virtual_targets == 0
                && probe.target_query_failures == 0
            {
                return DisplayPresence::Headless;
            }
            return DisplayPresence::Present;
        }
        return DisplayPresence::Headless;
    }
    if probe.attached_monitors > 0 {
        return DisplayPresence::Present;
    }
    if probe.desktop_devices > 0 {
        return DisplayPresence::Headless;
    }
    DisplayPresence::Unknown
}

/// `PreferGdiForClosedPanel`.
pub fn prefer_gdi_for_closed_panel(
    probe: &DisplayPresenceProbe,
    lid_closed: bool,
    previously_preferred: bool,
) -> bool {
    if !probe.query_succeeded || probe.target_query_failures != 0 {
        return previously_preferred;
    }
    (lid_closed || previously_preferred)
        && probe.active_paths == 1
        && probe.available_targets == 1
        && probe.internal_panel_targets == 1
        && probe.monitor_path_targets == 0
        && probe.desktop_devices == 1
        && probe.attached_monitors == 0
}

/// `HasDisplayTargetIdentity`, taking the target name fields the C++ reads.
pub fn has_display_target_identity(
    technology: u32,
    edid_ids_valid: bool,
    monitor_device_path: &str,
) -> bool {
    is_embedded_or_virtual_target(technology)
        || edid_ids_valid
        || (!monitor_device_path.is_empty()
            && !contains_case_insensitive(monitor_device_path, "Default_Monitor"))
}

/// `HeadlessRecovery`: debounce headless detection and bound install retries.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeadlessRecovery {
    suspected: bool,
    attempted: bool,
    since: u64,
    last_attempt: u64,
}

impl HeadlessRecovery {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Times are milliseconds from the caller's monotonic clock.
    pub fn should_provision(&mut self, now: u64, headless: bool, busy: bool, active: bool) -> bool {
        if !headless {
            self.suspected = false;
            return false;
        }
        if !self.suspected {
            self.suspected = true;
            self.since = now;
        }
        !busy
            && !active
            && now.saturating_sub(self.since) >= 1000
            && (!self.attempted || now.saturating_sub(self.last_attempt) >= 15000)
    }

    pub fn attempted(&mut self, now: u64) {
        self.attempted = true;
        self.last_attempt = now;
    }
}

/// `DxgiCursorState`: desktop-wide cursor suppression shared by the capture
/// threads; the revision changes only when the effective hidden state flips.
#[derive(Default)]
pub struct DxgiCursorState {
    inner: Mutex<DxgiCursorStateInner>,
}

#[derive(Default)]
struct DxgiCursorStateInner {
    privacy_cursor_hidden: bool,
    external_cursor_hidden: bool,
    external_controller_available: bool,
    visibility_revision: u64,
}

impl DxgiCursorStateInner {
    fn hidden(&self) -> bool {
        self.privacy_cursor_hidden || self.external_cursor_hidden
    }
}

impl DxgiCursorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_privacy_cursor_hidden(&self, hidden: bool) {
        let mut inner = self.lock();
        if inner.privacy_cursor_hidden == hidden {
            return;
        }
        let previous = inner.hidden();
        inner.privacy_cursor_hidden = hidden;
        if previous != inner.hidden() {
            inner.visibility_revision += 1;
        }
    }

    pub fn set_external_cursor_hidden(&self, hidden: bool) {
        let mut inner = self.lock();
        if inner.external_cursor_hidden == hidden {
            return;
        }
        let previous = inner.hidden();
        inner.external_cursor_hidden = hidden;
        if previous != inner.hidden() {
            inner.visibility_revision += 1;
        }
    }

    pub fn local_privacy_cursor_hidden(&self) -> bool {
        self.lock().privacy_cursor_hidden
    }

    pub fn external_cursor_hidden(&self) -> bool {
        self.lock().external_cursor_hidden
    }

    pub fn set_external_controller_available(&self, available: bool) {
        self.lock().external_controller_available = available;
    }

    pub fn external_controller_available(&self) -> bool {
        self.lock().external_controller_available
    }

    pub fn cursor_visibility_revision(&self) -> u64 {
        self.lock().visibility_revision
    }

    pub fn privacy_cursor_hidden(&self) -> bool {
        self.lock().hidden()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DxgiCursorStateInner> {
        // INFALLIBLE: no code panics while holding this lock.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Fixed-width IPC metadata; cursor handles never cross the process boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct SecureDesktopCursorSnapshot {
    pub valid: u32,
    pub visible: u32,
    pub shape: u32,
    pub x: i32,
    pub y: i32,
    pub render_mode: u32,
    pub hidden_reason: u32,
}

const _: () = assert!(std::mem::size_of::<SecureDesktopCursorSnapshot>() == 28);

const SECURE_CURSOR_STALE: Duration = Duration::from_millis(1500);

/// `SecureDesktopCursorState`: helper samples published to the GUI thread.
#[derive(Default)]
pub struct SecureDesktopCursorState {
    inner: Mutex<SecureDesktopCursorStateInner>,
}

#[derive(Default)]
struct SecureDesktopCursorStateInner {
    active: bool,
    snapshot: SecureDesktopCursorSnapshot,
    updated_at: Option<Instant>,
}

impl SecureDesktopCursorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active(&self, active: bool) {
        let mut inner = self.lock();
        if inner.active != active {
            inner.snapshot = SecureDesktopCursorSnapshot::default();
        }
        inner.active = active;
    }

    pub fn update(&self, snapshot: SecureDesktopCursorSnapshot) {
        let mut inner = self.lock();
        if inner.active {
            inner.snapshot = snapshot;
            inner.updated_at = Some(Instant::now());
        }
    }

    pub fn get(&self) -> Option<SecureDesktopCursorSnapshot> {
        self.get_at(Instant::now())
    }

    /// Stale samples lose `valid` instead of falling back to the ordinary
    /// desktop while secure capture is active.
    pub fn get_at(&self, now: Instant) -> Option<SecureDesktopCursorSnapshot> {
        let inner = self.lock();
        if !inner.active {
            return None;
        }
        let mut snapshot = inner.snapshot;
        let stale = inner.updated_at.map_or(true, |updated| {
            now.duration_since(updated) >= SECURE_CURSOR_STALE
        });
        if stale {
            snapshot.valid = 0;
        }
        Some(snapshot)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SecureDesktopCursorStateInner> {
        // INFALLIBLE: no code panics while holding this lock.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DxgiAcquireOutcome {
    /// Initial iteration, after pause, or after duplication rebuild.
    None,
    /// Desktop present acquired.
    Presented,
    /// `DXGI_ERROR_WAIT_TIMEOUT` (desktop unchanged).
    Timeout,
    /// Cached pixels published for a cursor change.
    CursorFrame,
    /// Pointer-only update that did not publish a new frame.
    CursorOnly,
    /// Acquire failure or backend recovery.
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DxgiPaceMode {
    /// Enter AcquireNextFrame immediately (event-driven wake).
    #[default]
    None,
    /// Wait until last_sample + min_interval, then block in acquire.
    MinInterval,
    /// Rate-limit via a full frame-period wait.
    FullFrame,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DxgiPacePlan {
    pub mode: DxgiPaceMode,
    pub min_interval: Duration,
}

pub const DXGI_MAX_ACQUIRE_TIMEOUT_MS: u32 = 16;
pub const DXGI_PENDING_READBACK_RETRY_MS: u32 = 2;

/// `ComputeDxgiPacePlan`.
pub fn compute_dxgi_pace_plan(
    last_outcome: DxgiAcquireOutcome,
    target_fps: i32,
    display_refresh_hz: i32,
) -> DxgiPacePlan {
    let clamped_fps = if target_fps > 0 { target_fps } else { 30 }.clamp(1, 1000) as u64;
    let frame_interval = Duration::from_nanos(1_000_000_000 / clamped_fps);

    match last_outcome {
        DxgiAcquireOutcome::None | DxgiAcquireOutcome::Timeout | DxgiAcquireOutcome::Error => {
            DxgiPacePlan::default()
        }
        DxgiAcquireOutcome::CursorFrame => DxgiPacePlan {
            mode: DxgiPaceMode::FullFrame,
            min_interval: frame_interval,
        },
        DxgiAcquireOutcome::CursorOnly => DxgiPacePlan {
            mode: DxgiPaceMode::MinInterval,
            min_interval: (frame_interval / 2).min(Duration::from_millis(4)),
        },
        DxgiAcquireOutcome::Presented => {
            if display_refresh_hz > 0 && clamped_fps >= display_refresh_hz as u64 {
                DxgiPacePlan {
                    mode: DxgiPaceMode::MinInterval,
                    min_interval: Duration::from_nanos(frame_interval.as_nanos() as u64 * 85 / 100),
                }
            } else {
                DxgiPacePlan {
                    mode: DxgiPaceMode::FullFrame,
                    min_interval: frame_interval,
                }
            }
        }
    }
}

/// Inputs of `ComputeDxgiAcquireTimeoutMs`; unset times are `None`.
#[derive(Clone, Copy, Debug)]
pub struct DxgiAcquireTimeoutInput {
    pub last_outcome: DxgiAcquireOutcome,
    pub has_pending_readback: bool,
    pub cached_frame_valid: bool,
    pub final_refresh_pending: bool,
    pub now: Instant,
    pub next_topology_check: Option<Instant>,
    pub last_delivery: Option<Instant>,
    pub final_refresh_delay: Duration,
    pub idle_refresh_interval: Duration,
}

impl DxgiAcquireTimeoutInput {
    pub fn at(now: Instant) -> Self {
        Self {
            last_outcome: DxgiAcquireOutcome::None,
            has_pending_readback: false,
            cached_frame_valid: false,
            final_refresh_pending: false,
            now,
            next_topology_check: None,
            last_delivery: None,
            final_refresh_delay: FINAL_FRAME_REFRESH_DELAY,
            idle_refresh_interval: IDLE_REFRESH_INTERVAL,
        }
    }
}

fn ceil_duration_to_ms(remaining: Duration) -> u32 {
    let nanos = remaining.as_nanos();
    if nanos == 0 {
        return 0;
    }
    let ms = nanos.div_ceil(1_000_000);
    ms.min(u32::MAX as u128) as u32
}

/// `ComputeDxgiAcquireTimeoutMs`.
pub fn compute_dxgi_acquire_timeout_ms(input: &DxgiAcquireTimeoutInput) -> u32 {
    // A cursor redraw already waited a full period; poll now.
    if input.last_outcome == DxgiAcquireOutcome::CursorFrame {
        return 0;
    }

    if input.has_pending_readback {
        if input.last_outcome == DxgiAcquireOutcome::Presented {
            return 0;
        }
        return DXGI_PENDING_READBACK_RETRY_MS;
    }

    let mut timeout_ms = DXGI_MAX_ACQUIRE_TIMEOUT_MS;

    if let Some(next) = input.next_topology_check {
        if next <= input.now {
            timeout_ms = timeout_ms.min(1);
        } else {
            timeout_ms = timeout_ms.min(ceil_duration_to_ms(next - input.now));
        }
    }

    if input.cached_frame_valid {
        if let Some(last_delivery) = input.last_delivery {
            let refresh_interval = if input.final_refresh_pending {
                input.final_refresh_delay
            } else {
                input.idle_refresh_interval
            };
            let next_refresh = last_delivery + refresh_interval;
            if next_refresh <= input.now {
                // Bound to at least 1 ms so a transient failure cannot spin.
                timeout_ms = timeout_ms.min(1);
            } else {
                timeout_ms = timeout_ms.min(ceil_duration_to_ms(next_refresh - input.now));
            }
        }
    }

    timeout_ms.max(1)
}

/// `capture_frame_pacer.h`: fractional frame periods without bursting old
/// frames after a slow one. Only the wait itself is platform-specific.
#[derive(Debug, Default)]
pub struct CaptureFramePacer {
    deadline: Option<Instant>,
}

impl CaptureFramePacer {
    pub fn reset(&mut self) {
        self.deadline = None;
    }

    /// The deadline for one frame that started at `frame_started`; callers
    /// sleep until it.
    pub fn deadline_for(&mut self, frame_started: Instant, fps: i32, now: Instant) -> Instant {
        let fps = if fps > 0 { fps } else { 30 }.clamp(1, 1000) as u64;
        let interval = Duration::from_nanos(1_000_000_000 / fps);
        if self
            .deadline
            .map_or(true, |deadline| frame_started >= deadline + interval)
        {
            self.deadline = Some(frame_started);
        }
        let deadline = (self.deadline.unwrap_or(frame_started) + interval).max(now);
        self.deadline = Some(deadline);
        deadline
    }

    pub fn wait_for(&mut self, frame_started: Instant, fps: i32) {
        let deadline = self.deadline_for(frame_started, fps, Instant::now());
        let now = Instant::now();
        if deadline > now {
            std::thread::sleep(deadline - now);
        }
    }
}

/// `stable_display_slots.h`: a logical DisplayN slot lives for one capture
/// session, so a missing monitor cannot hand its slot to a new output.
#[derive(Debug, Default)]
pub struct StableDisplaySlots {
    identities: Vec<String>,
}

impl StableDisplaySlots {
    pub fn reset(&mut self) {
        self.identities.clear();
    }

    /// Rebinds a session that negotiated only one output to its replacement.
    pub fn bind_sole_output(&mut self, identity: &str) -> bool {
        if self.identities.len() == 1 && self.identities[0] == identity {
            return false;
        }
        self.identities = vec![identity.to_string()];
        true
    }

    /// Returns each slot's index in `current`, or -1 while it is absent.
    pub fn update(&mut self, current: &[String]) -> Vec<i32> {
        for identity in current {
            if !self.identities.contains(identity) {
                self.identities.push(identity.clone());
            }
        }
        self.identities
            .iter()
            .map(|identity| {
                current
                    .iter()
                    .position(|entry| entry == identity)
                    .map(|index| index as i32)
                    .unwrap_or(-1)
            })
            .collect()
    }
}

pub const SECURE_FRAME_STALL_MS: u64 = 1000;
pub const SECURE_START_RETRY_MS: u64 = 1000;

/// A written command whose response was lost is still pending, not failed.
pub fn is_pending_secure_capture_start(error: &str) -> bool {
    error.starts_with("pipe_read_failed:") || error.starts_with("pipe_write_failed:")
}

pub fn is_pending_secure_desktop_frame(error: &str) -> bool {
    matches!(
        error,
        "frame_wait_timeout"
            | "shared_frame_write_in_progress"
            | "shared_frame_changed_during_read"
    )
}

/// `secure_desktop_frame_schedule.h`: do not screenshot again while the shared
/// producer is healthy, and retry a failed start no sooner than one second.
#[derive(Debug, Default)]
pub struct SecureDesktopFrameSchedule {
    last_shared_frame: u64,
    next_start_attempt: u64,
}

impl SecureDesktopFrameSchedule {
    pub fn reset(&mut self, now: u64) {
        self.last_shared_frame = now;
        self.next_start_attempt = 0;
    }

    pub fn on_shared_frame(&mut self, now: u64) {
        self.last_shared_frame = now;
    }

    pub fn shared_capture_stalled(&self, now: u64) -> bool {
        now.saturating_sub(self.last_shared_frame) >= SECURE_FRAME_STALL_MS
    }

    pub fn can_start(&self, now: u64) -> bool {
        now >= self.next_start_attempt
    }

    pub fn on_start_failure(&mut self, now: u64) {
        self.next_start_attempt = now + SECURE_START_RETRY_MS;
    }

    pub fn remaining_frame_delay(interval_ms: i32, elapsed_ms: u64) -> i32 {
        if elapsed_ms >= interval_ms as u64 {
            0
        } else {
            interval_ms - elapsed_ms as i32
        }
    }
}

/// `captured_cursor_state.h`: cursor metadata belongs to the frame callback,
/// not to the requested capture mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapturedFrameMetadata {
    pub cursor_embedded: bool,
    pub repeated: bool,
}

thread_local! {
    static CURRENT_CAPTURE_FRAME: std::cell::Cell<CapturedFrameMetadata> =
        const { std::cell::Cell::new(CapturedFrameMetadata {
            cursor_embedded: false,
            repeated: false,
        }) };
}

pub fn current_capture_frame() -> CapturedFrameMetadata {
    CURRENT_CAPTURE_FRAME.with(std::cell::Cell::get)
}

/// Restores the previous metadata when the frame callback returns.
pub struct CapturedFrameScope(CapturedFrameMetadata);

impl CapturedFrameScope {
    pub fn enter(metadata: CapturedFrameMetadata) -> Self {
        let previous = CURRENT_CAPTURE_FRAME.replace(metadata);
        Self(previous)
    }
}

impl Drop for CapturedFrameScope {
    fn drop(&mut self) {
        CURRENT_CAPTURE_FRAME.set(self.0);
    }
}

#[derive(Debug, Default)]
pub struct CapturedCursorState {
    embedded_monitor: std::sync::atomic::AtomicUsize,
    independent: Mutex<std::collections::BTreeSet<usize>>,
}

impl CapturedCursorState {
    pub fn update(&self, embedded: bool, monitor: usize) {
        self.embedded_monitor.store(
            if embedded { monitor } else { 0 },
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub fn reset(&self) {
        self.update(false, 0);
    }

    pub fn update_independent(&self, embedded: bool, monitor: usize) {
        if let Ok(mut independent) = self.independent.lock() {
            if embedded {
                independent.insert(monitor);
            } else {
                independent.remove(&monitor);
            }
        }
    }

    pub fn is_embedded(&self, monitor: usize) -> bool {
        if monitor == 0 {
            return false;
        }
        if self
            .embedded_monitor
            .load(std::sync::atomic::Ordering::Relaxed)
            == monitor
        {
            return true;
        }
        self.independent
            .lock()
            .map(|independent| independent.contains(&monitor))
            .unwrap_or(false)
    }
}

pub fn shared_captured_cursor_state() -> &'static CapturedCursorState {
    static SHARED: std::sync::OnceLock<CapturedCursorState> = std::sync::OnceLock::new();
    SHARED.get_or_init(CapturedCursorState::default)
}

/// `ARGBRotate`'s modes; the desktop capturer reports them from
/// `DXGI_OUTDUPL_DESC::Rotation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgraRotation {
    None,
    Clockwise90,
    Clockwise180,
    Clockwise270,
}

/// The dimensions after a clockwise rotation.
pub fn rotated_size(width: usize, height: usize, rotation: BgraRotation) -> (usize, usize) {
    match rotation {
        BgraRotation::Clockwise90 | BgraRotation::Clockwise270 => (height, width),
        BgraRotation::None | BgraRotation::Clockwise180 => (width, height),
    }
}

/// Rotates top-down BGRA rows clockwise, like libyuv's `ARGBRotate`. Returns
/// false for a short buffer; `out` is only valid then when the call succeeds.
pub fn rotate_bgra(
    source: &[u8],
    width: usize,
    height: usize,
    rotation: BgraRotation,
    out: &mut Vec<u8>,
) -> bool {
    let Some(size) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if width == 0 || height == 0 || source.len() < size {
        return false;
    }
    let (out_width, out_height) = rotated_size(width, height, rotation);
    out.clear();
    out.resize(size, 0);
    if rotation == BgraRotation::None {
        out.copy_from_slice(&source[..size]);
        return true;
    }
    for y in 0..out_height {
        for x in 0..out_width {
            let (source_x, source_y) = match rotation {
                BgraRotation::Clockwise90 => (y, height - 1 - x),
                BgraRotation::Clockwise180 => (width - 1 - x, height - 1 - y),
                BgraRotation::Clockwise270 => (width - 1 - y, x),
                BgraRotation::None => unreachable!(),
            };
            let from = (source_y * width + source_x) * 4;
            let to = (y * out_width + x) * 4;
            out[to..to + 4].copy_from_slice(&source[from..from + 4]);
        }
    }
    true
}

/// `ARGBToNV12` from libyuv: BT.601 limited range, chroma averaged over each
/// 2x2 block. `bgra` is top-down 32-bit `B,G,R,A` memory, as `BitBlt` writes
/// into a top-down DIB section. Odd dimensions are rejected like the GDI
/// backend's `width & ~1` crop.
pub fn bgra_to_nv12(bgra: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    bgra_to_nv12_strided(bgra, width, height, width.checked_mul(4)?)
}

/// The same conversion for a D3D staging texture, whose rows are
/// `row_pitch` apart and may carry padding past `width * 4`.
pub fn bgra_to_nv12_strided(
    bgra: &[u8],
    width: usize,
    height: usize,
    row_pitch: usize,
) -> Option<Vec<u8>> {
    if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    if row_pitch < width.checked_mul(4)? || bgra.len() < row_pitch.checked_mul(height)? {
        return None;
    }
    let pixels = width.checked_mul(height)?;
    let luma_size = pixels;
    let chroma_size = pixels / 2;
    let mut nv12 = vec![0u8; luma_size + chroma_size];
    let (luma, chroma) = nv12.split_at_mut(luma_size);
    let sample = |row: usize, column: usize| {
        let offset = row * row_pitch + column * 4;
        let pixel = &bgra[offset..offset + 4];
        (
            i32::from(pixel[2]),
            i32::from(pixel[1]),
            i32::from(pixel[0]),
        )
    };
    for row in (0..height).step_by(2) {
        for column in (0..width).step_by(2) {
            let (r0, g0, b0) = sample(row, column);
            let (r1, g1, b1) = sample(row, column + 1);
            let (r2, g2, b2) = sample(row + 1, column);
            let (r3, g3, b3) = sample(row + 1, column + 1);
            for (index, (r, g, b)) in [(r0, g0, b0), (r1, g1, b1), (r2, g2, b2), (r3, g3, b3)]
                .into_iter()
                .enumerate()
            {
                let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                let start = row * width + column;
                luma[start + index % 2 + (index / 2) * width] = y.clamp(0, 255) as u8;
            }
            let r = (r0 + r1 + r2 + r3 + 2) / 4;
            let g = (g0 + g1 + g2 + g3 + 2) / 4;
            let b = (b0 + b1 + b2 + b3 + 2) / 4;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            let offset = (row / 2) * width + column;
            chroma[offset] = u.clamp(0, 255) as u8;
            chroma[offset + 1] = v.clamp(0, 255) as u8;
        }
    }
    Some(nv12)
}

/// The fields of `CURSORINFO` that decide whether the cursor image changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorInfo {
    pub flags: u32,
    pub handle: usize,
    pub x: i32,
    pub y: i32,
}

pub const CURSOR_SHOWING: u32 = 0x0000_0001;

/// `CursorImageChanged`.
pub fn cursor_image_changed(previous: &CursorInfo, current: &CursorInfo) -> bool {
    previous.flags != current.flags
        || previous.handle != current.handle
        || previous.x != current.x
        || previous.y != current.y
}

/// Where the cursor bitmap lands when `ptScreenPos` is its input hotspot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// `CursorIntersectsCapture` without the Win32 icon lookup: `size` and
/// `hotspot` come from the cursor icon.
pub fn cursor_in_capture(
    cursor: &CursorInfo,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    hotspot: (i32, i32),
    size: (i32, i32),
) -> Option<CursorPlacement> {
    if cursor.flags & CURSOR_SHOWING == 0 || cursor.handle == 0 {
        return None;
    }
    let x = i64::from(cursor.x) - i64::from(left) - i64::from(hotspot.0);
    let y = i64::from(cursor.y) - i64::from(top) - i64::from(hotspot.1);
    if x >= i64::from(width)
        || y >= i64::from(height)
        || x + i64::from(size.0) <= 0
        || y + i64::from(size.1) <= 0
    {
        return None;
    }
    Some(CursorPlacement {
        x: x as i32,
        y: y as i32,
        width: size.0,
        height: size.1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> DisplayPresenceProbe {
        DisplayPresenceProbe {
            query_succeeded: true,
            desktop_devices: 1,
            ..Default::default()
        }
    }

    #[test]
    fn bgra_converts_to_limited_range_nv12() {
        // A 2x2 black block is BT.601 limited black; white is limited white.
        let black = bgra_to_nv12(&[0; 16], 2, 2).expect("black frame");
        assert_eq!(&black[..4], &[16, 16, 16, 16]);
        assert_eq!(&black[4..], &[128, 128]);

        let white = bgra_to_nv12(&[255; 16], 2, 2).expect("white frame");
        assert_eq!(&white[..4], &[235, 235, 235, 235]);
        assert_eq!(&white[4..], &[128, 128]);

        // The chroma plane averages each 2x2 block: left black, right white.
        let mut row = Vec::new();
        for _ in 0..2 {
            row.extend_from_slice(&[0, 0, 0, 255]);
            row.extend_from_slice(&[0, 0, 0, 255]);
            row.extend_from_slice(&[255, 255, 255, 255]);
            row.extend_from_slice(&[255, 255, 255, 255]);
        }
        let frame = bgra_to_nv12(&row, 4, 2).expect("two-tone frame");
        assert_eq!(&frame[..8], &[16, 16, 235, 235, 16, 16, 235, 235]);
        assert_eq!(frame[8], 128, "black keeps neutral chroma");
        assert_eq!(frame[10], 128, "white keeps neutral chroma");
    }

    #[test]
    fn bgra_rejects_odd_or_short_buffers() {
        assert!(bgra_to_nv12(&[0; 4], 1, 1).is_none());
        assert!(bgra_to_nv12(&[0; 16], 2, 4).is_none());
        assert!(bgra_to_nv12(&[0; 15], 2, 2).is_none());
        assert!(bgra_to_nv12(&[], 2, 2).is_none());
    }

    fn pixel_grid(width: usize, height: usize) -> Vec<u8> {
        let mut pixels = Vec::new();
        for value in 0..(width * height) as u8 {
            pixels.extend_from_slice(&[value, value, value, 255]);
        }
        pixels
    }

    fn pixel_values(frame: &[u8]) -> Vec<u8> {
        frame.chunks_exact(4).map(|pixel| pixel[0]).collect()
    }

    #[test]
    fn bgra_rotation_matches_a_clockwise_turn() {
        let source = pixel_grid(2, 3);
        let mut out = Vec::new();
        // 0 1      4 2 0
        // 2 3  ->  5 3 1
        // 4 5
        assert!(rotate_bgra(
            &source,
            2,
            3,
            BgraRotation::Clockwise90,
            &mut out
        ));
        assert_eq!(rotated_size(2, 3, BgraRotation::Clockwise90), (3, 2));
        assert_eq!(pixel_values(&out), vec![4, 2, 0, 5, 3, 1]);
        // 0 1      5 4
        // 2 3  ->  3 2
        // 4 5      1 0
        assert!(rotate_bgra(
            &source,
            2,
            3,
            BgraRotation::Clockwise180,
            &mut out
        ));
        assert_eq!(rotated_size(2, 3, BgraRotation::Clockwise180), (2, 3));
        assert_eq!(pixel_values(&out), vec![5, 4, 3, 2, 1, 0]);
        // 0 1      1 3 5
        // 2 3  ->  0 2 4
        // 4 5
        assert!(rotate_bgra(
            &source,
            2,
            3,
            BgraRotation::Clockwise270,
            &mut out
        ));
        assert_eq!(rotated_size(2, 3, BgraRotation::Clockwise270), (3, 2));
        assert_eq!(pixel_values(&out), vec![1, 3, 5, 0, 2, 4]);
        assert!(rotate_bgra(&source, 2, 3, BgraRotation::None, &mut out));
        assert_eq!(pixel_values(&out), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn bgra_rotation_rejects_short_buffers() {
        let mut out = Vec::new();
        assert!(!rotate_bgra(
            &[0; 15],
            2,
            2,
            BgraRotation::Clockwise90,
            &mut out
        ));
        assert!(!rotate_bgra(&[], 0, 0, BgraRotation::Clockwise90, &mut out));
    }

    #[test]
    fn a_padded_staging_row_converts_like_a_packed_one() {
        // Two 4x2 frames: BGRA pixels with a 4-byte pad after each row.
        let packed: Vec<u8> = (0..32).map(|value| value as u8).collect();
        let mut padded = Vec::new();
        for row in packed.chunks(16) {
            padded.extend_from_slice(row);
            padded.extend_from_slice(&[0xAA; 4]);
        }
        assert_eq!(
            bgra_to_nv12_strided(&padded, 4, 2, 20),
            bgra_to_nv12(&packed, 4, 2)
        );
        // A pitch narrower than the image, or a short buffer, is rejected.
        assert!(bgra_to_nv12_strided(&padded, 4, 2, 12).is_none());
        assert!(bgra_to_nv12_strided(&padded[..20], 4, 2, 20).is_none());
    }

    #[test]
    fn backend_order_matches_the_windows_policy() {
        assert_eq!(
            windows_capture_backend_order(false),
            [
                ScreenCaptureMethod::Dxgi,
                ScreenCaptureMethod::Wgc,
                ScreenCaptureMethod::Gdi
            ]
        );
        assert_eq!(
            windows_capture_backend_order(true),
            [
                ScreenCaptureMethod::Gdi,
                ScreenCaptureMethod::Dxgi,
                ScreenCaptureMethod::Wgc
            ]
        );
        for (raw, method) in [
            (0, ScreenCaptureMethod::Auto),
            (1, ScreenCaptureMethod::Dxgi),
            (2, ScreenCaptureMethod::Wgc),
            (3, ScreenCaptureMethod::Gdi),
        ] {
            assert_eq!(ScreenCaptureMethod::from_i32(raw), Some(method));
            assert_eq!(method.as_i32(), raw);
        }
        assert_eq!(ScreenCaptureMethod::from_i32(-1), None);
        assert_eq!(ScreenCaptureMethod::from_i32(4), None);
    }

    #[test]
    fn display_info_geometry_and_label() {
        let info = DisplayInfo::with_primary(0x1234, "DISPLAY1", true, -1920, 0, 0, 1080);
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
        assert_eq!(info, info.clone());
        assert_ne!(info, DisplayInfo::new("DISPLAY1", -1920, 0, 0, 1080));
        assert_eq!(display_label("\\\\.\\DISPLAY2"), "DISPLAY2");
        assert_eq!(display_label("DISPLAY2"), "DISPLAY2");
        assert_eq!(display_label("\\\\.\\"), "");
    }

    #[test]
    fn presence_classification_covers_the_probe_matrix() {
        use DisplayPresence::*;

        assert_eq!(classify_display_presence(&probe(), false), Headless);
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    query_succeeded: false,
                    desktop_devices: 0,
                    ..Default::default()
                },
                false
            ),
            Unknown
        );
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    query_succeeded: false,
                    attached_monitors: 1,
                    ..Default::default()
                },
                false
            ),
            Present
        );
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    query_succeeded: false,
                    desktop_devices: 1,
                    ..Default::default()
                },
                false
            ),
            Headless
        );

        let with_target = DisplayPresenceProbe {
            available_targets: 1,
            identified_targets: 1,
            ..probe()
        };
        assert_eq!(classify_display_presence(&with_target, false), Present);

        // KVMs can leave an available phantom target with no monitor identity.
        let phantom = DisplayPresenceProbe {
            available_targets: 1,
            unidentified_targets: 1,
            ..probe()
        };
        assert_eq!(classify_display_presence(&phantom, false), Headless);
        // A stalled capture makes an identified target ambiguous, but only
        // when no monitor, embedded target or failed query is present.
        assert_eq!(classify_display_presence(&with_target, true), Headless);
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    embedded_or_virtual_targets: 1,
                    ..with_target
                },
                true
            ),
            Present
        );
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    attached_monitors: 1,
                    ..with_target
                },
                true
            ),
            Present
        );
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    target_query_failures: 1,
                    ..with_target
                },
                true
            ),
            Present
        );
        // A present monitor keeps the desktop present even when capture stalls.
        assert_eq!(
            classify_display_presence(
                &DisplayPresenceProbe {
                    available_targets: 1,
                    attached_monitors: 1,
                    ..probe()
                },
                true
            ),
            Present
        );
    }

    #[test]
    fn closed_panel_prefers_gdi_only_for_a_single_internal_path() {
        let closed = DisplayPresenceProbe {
            active_paths: 1,
            available_targets: 1,
            internal_panel_targets: 1,
            ..probe()
        };
        assert!(prefer_gdi_for_closed_panel(&closed, true, false));
        assert!(prefer_gdi_for_closed_panel(&closed, false, true));
        assert!(!prefer_gdi_for_closed_panel(&closed, false, false));
        assert!(!prefer_gdi_for_closed_panel(
            &DisplayPresenceProbe {
                monitor_path_targets: 1,
                ..closed
            },
            true,
            false
        ));
        assert!(!prefer_gdi_for_closed_panel(
            &DisplayPresenceProbe {
                attached_monitors: 1,
                ..closed
            },
            true,
            false
        ));
        assert!(!prefer_gdi_for_closed_panel(
            &DisplayPresenceProbe {
                target_query_failures: 1,
                ..closed
            },
            true,
            false
        ));
        assert!(prefer_gdi_for_closed_panel(
            &DisplayPresenceProbe {
                target_query_failures: 1,
                ..closed
            },
            true,
            true
        ));
    }

    #[test]
    fn display_target_identity_recognises_panels_and_rejects_placeholders() {
        assert!(has_display_target_identity(
            output_technology::INTERNAL,
            false,
            ""
        ));
        assert!(has_display_target_identity(0, true, ""));
        assert!(has_display_target_identity(
            0,
            false,
            "\\\\?\\DISPLAY#DEL1234#5&1&0"
        ));
        assert!(!has_display_target_identity(0, false, ""));
        assert!(!has_display_target_identity(
            0,
            false,
            "\\\\?\\DISPLAY#Default_Monitor#1"
        ));
    }

    #[test]
    fn headless_recovery_debounces_and_bounds_retries() {
        let mut recovery = HeadlessRecovery::default();
        assert!(!recovery.should_provision(0, false, false, false));
        assert!(!recovery.should_provision(500, true, false, false));
        assert!(!recovery.should_provision(1499, true, false, false));
        assert!(recovery.should_provision(1500, true, false, false));
        assert!(!recovery.should_provision(1500, true, true, false));
        assert!(!recovery.should_provision(1500, true, false, true));
        recovery.attempted(1500);
        assert!(!recovery.should_provision(16_499, true, false, false));
        assert!(recovery.should_provision(16_500, true, false, false));
        // Losing the headless state re-arms the debounce.
        assert!(!recovery.should_provision(16_500, false, false, false));
        assert!(!recovery.should_provision(17_000, true, false, false));
        assert!(recovery.should_provision(18_000, true, false, false));
        recovery.reset();
        assert!(!recovery.should_provision(18_000, true, false, false));
    }

    #[test]
    fn cursor_revision_tracks_the_effective_hidden_state() {
        let state = DxgiCursorState::new();
        assert!(!state.privacy_cursor_hidden());
        assert_eq!(state.cursor_visibility_revision(), 0);

        state.set_privacy_cursor_hidden(true);
        assert!(state.local_privacy_cursor_hidden());
        assert!(state.privacy_cursor_hidden());
        assert_eq!(state.cursor_visibility_revision(), 1);
        // Redundant updates do not bump the revision.
        state.set_privacy_cursor_hidden(true);
        assert_eq!(state.cursor_visibility_revision(), 1);

        // Still hidden through the external flag, so no revision change.
        state.set_external_cursor_hidden(true);
        assert_eq!(state.cursor_visibility_revision(), 1);
        state.set_privacy_cursor_hidden(false);
        assert!(state.privacy_cursor_hidden());
        assert_eq!(state.cursor_visibility_revision(), 1);
        state.set_external_cursor_hidden(false);
        assert!(!state.privacy_cursor_hidden());
        assert_eq!(state.cursor_visibility_revision(), 2);

        state.set_external_controller_available(true);
        assert!(state.external_controller_available());
    }

    #[test]
    fn secure_desktop_samples_expire_without_falling_back() {
        let state = SecureDesktopCursorState::new();
        assert_eq!(state.get(), None);

        state.set_active(true);
        let fresh = state.get().expect("active without a sample");
        assert_eq!(fresh, SecureDesktopCursorSnapshot::default());

        let sample = SecureDesktopCursorSnapshot {
            valid: 1,
            visible: 1,
            shape: 3,
            x: 10,
            y: -4,
            render_mode: 2,
            hidden_reason: 0,
        };
        state.update(sample);
        assert_eq!(state.get(), Some(sample));

        let later = Instant::now() + Duration::from_millis(1500);
        let stale = state.get_at(later).expect("active");
        assert_eq!(stale.valid, 0);
        assert_eq!(stale.x, 10);

        state.set_active(false);
        assert_eq!(state.get_at(later), None);
    }

    #[test]
    fn dxgi_pacing_plans_match_the_source() {
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::Timeout, 60, 60);
        assert_eq!(plan.mode, DxgiPaceMode::None);
        assert_eq!(plan.min_interval, Duration::ZERO);

        // Native-refresh streaming lets VSync pace, with an 85% guard.
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::Presented, 60, 60);
        assert_eq!(plan.mode, DxgiPaceMode::MinInterval);
        assert_eq!(
            plan.min_interval,
            Duration::from_nanos(16_666_666 * 85 / 100)
        );

        // A faster panel capped to a lower stream fps waits a full frame.
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::Presented, 60, 144);
        assert_eq!(plan.mode, DxgiPaceMode::FullFrame);
        assert_eq!(plan.min_interval, Duration::from_nanos(16_666_666));

        // An unknown refresh rate also waits a full frame.
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::Presented, 60, 0);
        assert_eq!(plan.mode, DxgiPaceMode::FullFrame);

        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::CursorFrame, 60, 60);
        assert_eq!(plan.mode, DxgiPaceMode::FullFrame);

        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::CursorOnly, 60, 60);
        assert_eq!(plan.mode, DxgiPaceMode::MinInterval);
        assert_eq!(plan.min_interval, Duration::from_millis(4));

        // A slow target makes half a frame larger than the 4 ms floor.
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::CursorOnly, 10, 60);
        assert_eq!(plan.min_interval, Duration::from_millis(4));

        // Zero fps falls back to 30, and never divides by zero.
        let plan = compute_dxgi_pace_plan(DxgiAcquireOutcome::CursorFrame, 0, 60);
        assert_eq!(plan.min_interval, Duration::from_nanos(33_333_333));
    }

    #[test]
    fn dxgi_acquire_timeout_honours_readback_and_deadlines() {
        let now = Instant::now();
        let mut input = DxgiAcquireTimeoutInput::at(now);
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 16);

        input.last_outcome = DxgiAcquireOutcome::CursorFrame;
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 0);

        input.last_outcome = DxgiAcquireOutcome::Presented;
        input.has_pending_readback = true;
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 0);

        input.last_outcome = DxgiAcquireOutcome::Timeout;
        assert_eq!(
            compute_dxgi_acquire_timeout_ms(&input),
            DXGI_PENDING_READBACK_RETRY_MS
        );

        input.has_pending_readback = false;
        input.next_topology_check = Some(now);
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 1);
        input.next_topology_check = Some(now + Duration::from_millis(5));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 5);
        input.next_topology_check = Some(now + Duration::from_nanos(5_000_001));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 6);
        input.next_topology_check = Some(now + Duration::from_secs(9));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 16);

        input.next_topology_check = None;
        input.cached_frame_valid = true;
        input.last_delivery = Some(now - Duration::from_secs(1));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 1);
        input.last_delivery = Some(now - Duration::from_millis(990));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 10);

        input.final_refresh_pending = true;
        input.last_delivery = Some(now - Duration::from_millis(60));
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 7);

        // Invalid cached state never yields zero.
        input.cached_frame_valid = false;
        input.last_delivery = None;
        assert_eq!(compute_dxgi_acquire_timeout_ms(&input), 16);
    }

    #[test]
    fn frame_pacer_keeps_fractional_periods_and_drops_a_burst() {
        let start = Instant::now();
        let interval = Duration::from_nanos(1_000_000_000 / 60);
        let mut pacer = CaptureFramePacer::default();
        assert_eq!(pacer.deadline_for(start, 60, start), start + interval);

        // The next frame starts on the previous deadline: no drift.
        let second = pacer.deadline_for(start + interval, 60, start + interval);
        assert_eq!(second, start + interval * 2);

        // A late frame resumes now instead of replaying missed slots.
        let late = start + interval * 4;
        let resumed = pacer.deadline_for(late, 60, late);
        assert_eq!(resumed, late + interval);

        // A non-positive rate means 30 fps.
        let mut pacer = CaptureFramePacer::default();
        assert_eq!(
            pacer.deadline_for(start, 0, start),
            start + Duration::from_nanos(1_000_000_000 / 30)
        );
    }

    #[test]
    fn a_missing_output_keeps_its_slot() {
        let mut slots = StableDisplaySlots::default();
        let first = vec!["a".to_string(), "b".to_string()];
        assert_eq!(slots.update(&first), vec![0, 1]);
        // A detaches; b keeps slot 1 and c appends.
        let next = vec!["b".to_string(), "c".to_string()];
        assert_eq!(slots.update(&next), vec![-1, 0, 1]);
        // b returns and reclaims its slot.
        assert_eq!(slots.update(&first), vec![0, 1, -1]);
        assert!(slots.bind_sole_output("z"));
        assert!(!slots.bind_sole_output("z"));
        assert_eq!(slots.update(&["z".to_string()]), vec![0]);
        slots.reset();
        assert_eq!(slots.update(&["z".to_string()]), vec![0]);
    }

    #[test]
    fn a_secure_capture_start_waits_out_its_retry_window() {
        let mut schedule = SecureDesktopFrameSchedule::default();
        schedule.reset(10_000);
        assert!(!schedule.shared_capture_stalled(10_999));
        assert!(schedule.shared_capture_stalled(11_000));
        schedule.on_shared_frame(11_000);
        assert!(!schedule.shared_capture_stalled(11_500));

        assert!(schedule.can_start(11_000));
        schedule.on_start_failure(11_000);
        assert!(!schedule.can_start(11_999));
        assert!(schedule.can_start(12_000));

        assert_eq!(SecureDesktopFrameSchedule::remaining_frame_delay(16, 10), 6);
        assert_eq!(SecureDesktopFrameSchedule::remaining_frame_delay(16, 16), 0);
        assert_eq!(SecureDesktopFrameSchedule::remaining_frame_delay(16, 40), 0);

        assert!(is_pending_secure_capture_start("pipe_write_failed:none"));
        assert!(!is_pending_secure_capture_start("frame_wait_timeout"));
        assert!(is_pending_secure_desktop_frame("frame_wait_timeout"));
        assert!(is_pending_secure_desktop_frame(
            "shared_frame_changed_during_read"
        ));
        assert!(!is_pending_secure_desktop_frame("other"));
    }

    #[test]
    fn captured_cursor_metadata_is_scoped_to_the_frame() {
        assert_eq!(current_capture_frame(), CapturedFrameMetadata::default());
        {
            let _scope = CapturedFrameScope::enter(CapturedFrameMetadata {
                cursor_embedded: true,
                repeated: false,
            });
            assert!(current_capture_frame().cursor_embedded);
            {
                let _inner = CapturedFrameScope::enter(CapturedFrameMetadata {
                    cursor_embedded: false,
                    repeated: true,
                });
                assert!(current_capture_frame().repeated);
            }
            assert!(current_capture_frame().cursor_embedded);
        }
        assert_eq!(current_capture_frame(), CapturedFrameMetadata::default());
    }

    #[test]
    fn captured_cursor_tracks_one_monitor_and_independent_monitors() {
        let state = CapturedCursorState::default();
        assert!(!state.is_embedded(0));
        assert!(!state.is_embedded(7));
        state.update(true, 7);
        assert!(state.is_embedded(7));
        state.update_independent(true, 9);
        assert!(state.is_embedded(9));
        state.update_independent(false, 9);
        assert!(!state.is_embedded(9));
        state.reset();
        assert!(!state.is_embedded(7));
        // The process-wide instance is stable.
        assert!(std::ptr::eq(
            shared_captured_cursor_state(),
            shared_captured_cursor_state()
        ));
    }

    #[test]
    fn cursor_changes_and_placement_follow_the_capture_rectangle() {
        let base = CursorInfo {
            flags: CURSOR_SHOWING,
            handle: 3,
            x: 20,
            y: 30,
        };
        assert!(!cursor_image_changed(&base, &base));
        assert!(cursor_image_changed(&base, &CursorInfo { x: 21, ..base }));
        assert!(cursor_image_changed(
            &base,
            &CursorInfo { flags: 0, ..base }
        ));

        let placement =
            cursor_in_capture(&base, 0, 0, 100, 100, (2, 3), (12, 16)).expect("visible cursor");
        assert_eq!(
            placement,
            CursorPlacement {
                x: 18,
                y: 27,
                width: 12,
                height: 16
            }
        );
        // Fully outside to the right or left.
        assert!(cursor_in_capture(&base, 0, 0, 19, 100, (0, 0), (12, 16)).is_none());
        assert!(cursor_in_capture(
            &CursorInfo { x: -5, ..base },
            0,
            0,
            100,
            100,
            (0, 0),
            (12, 16)
        )
        .is_some());
        assert!(cursor_in_capture(
            &CursorInfo { x: -13, ..base },
            0,
            0,
            100,
            100,
            (0, 0),
            (12, 16)
        )
        .is_none());
        // Hidden cursors and missing handles never draw.
        assert!(cursor_in_capture(
            &CursorInfo { flags: 0, ..base },
            0,
            0,
            100,
            100,
            (0, 0),
            (12, 16)
        )
        .is_none());
        assert!(cursor_in_capture(
            &CursorInfo { handle: 0, ..base },
            0,
            0,
            100,
            100,
            (0, 0),
            (12, 16)
        )
        .is_none());
    }
}
