//! Host-side display-mode control, from `gui/runtime/display_resolution_runtime.cpp`.
//!
//! Controllers request a mode; the host applies it for the session and restores
//! the original when the last controller leaves. A request is honoured only for
//! the display identity and mode list the host announced, so a replaced or
//! reordered display never inherits a stale choice.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cacrremote_core::gui_state::{DisplayResolutionRestoration, DisplayResolutionStartup};
use cacrremote_wire::display_resolution::{
    DisplayResolution, DisplayResolutionChange, DisplayResolutionInfo, DisplayResolutionPreference,
};
use cacrremote_wire::remote_action::{Payload, RemoteAction};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// One host output: the macOS display id or the Windows monitor handle.
#[derive(Clone, Copy, Debug)]
pub struct NativeDisplay {
    #[cfg(not(target_os = "windows"))]
    pub id: u32,
    #[cfg(target_os = "windows")]
    pub handle: usize,
}

impl NativeDisplay {
    pub fn new(id: u32, handle: usize) -> Self {
        #[cfg(target_os = "windows")]
        {
            let _ = id;
            Self { handle }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = handle;
            Self { id }
        }
    }
}

/// What the host can do with display modes; faked in tests.
pub trait ResolutionBackend {
    fn query(&self, displays: &[NativeDisplay]) -> Vec<DisplayResolutionInfo>;
    fn capture(
        &self,
        displays: &[NativeDisplay],
        change: &DisplayResolutionChange,
    ) -> Option<Box<dyn FnMut() -> bool>>;
    fn apply(
        &self,
        displays: &[NativeDisplay],
        change: &DisplayResolutionChange,
        pixel_size: Option<DisplayResolution>,
    ) -> bool;
}

/// The platform backend, which does nothing where mode control is not ported.
pub struct PlatformResolution;

impl ResolutionBackend for PlatformResolution {
    fn query(&self, displays: &[NativeDisplay]) -> Vec<DisplayResolutionInfo> {
        #[cfg(target_os = "macos")]
        {
            let ids: Vec<_> = displays.iter().map(|display| display.id).collect();
            cacrremote_platform::macos_resolution::query_display_resolutions(&ids)
        }
        #[cfg(target_os = "windows")]
        {
            let monitors: Vec<_> = displays.iter().map(|display| display.handle).collect();
            cacrremote_platform::windows_resolution::query_display_resolutions(&monitors)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = displays;
            Vec::new()
        }
    }

    fn capture(
        &self,
        displays: &[NativeDisplay],
        change: &DisplayResolutionChange,
    ) -> Option<Box<dyn FnMut() -> bool>> {
        #[cfg(target_os = "macos")]
        {
            let display = displays.get(usize::try_from(change.display_id).ok()?)?;
            cacrremote_platform::macos_resolution::capture_display_resolution(
                display.id,
                &change.display_key,
            )
        }
        #[cfg(target_os = "windows")]
        {
            let display = displays.get(usize::try_from(change.display_id).ok()?)?;
            cacrremote_platform::windows_resolution::capture_display_resolution(
                display.handle,
                &change.display_key,
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (displays, change);
            None
        }
    }

    fn apply(
        &self,
        displays: &[NativeDisplay],
        change: &DisplayResolutionChange,
        pixel_size: Option<DisplayResolution>,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Some(display) = usize::try_from(change.display_id)
                .ok()
                .and_then(|index| displays.get(index))
            else {
                return false;
            };
            cacrremote_platform::macos_resolution::apply_display_resolution(
                display.id,
                &change.display_key,
                change.resolution,
                pixel_size,
            )
        }
        #[cfg(target_os = "windows")]
        {
            let _ = pixel_size;
            let Some(display) = usize::try_from(change.display_id)
                .ok()
                .and_then(|index| displays.get(index))
            else {
                return false;
            };
            cacrremote_platform::windows_resolution::apply_display_resolution(
                display.handle,
                &change.display_key,
                change.resolution,
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (displays, change, pixel_size);
            false
        }
    }
}
struct Pending {
    controller: String,
    change: DisplayResolutionChange,
}

/// Reply status and re-advertisement work produced by one tick.
#[derive(Default)]
pub struct ResolutionTick {
    pub replies: Vec<(String, RemoteAction)>,
    /// The announced display list changed; owner re-sends host information.
    pub announce: bool,
}

pub struct HostResolution<B: ResolutionBackend = PlatformResolution> {
    displays: Vec<NativeDisplay>,
    backend: B,
    restoration: DisplayResolutionRestoration,
    startup: BTreeMap<String, DisplayResolutionStartup>,
    pending: Vec<Pending>,
    announced: Vec<DisplayResolutionInfo>,
    next_poll: Instant,
    next_restore: Instant,
}

impl<B: ResolutionBackend> HostResolution<B> {
    pub fn new(displays: Vec<NativeDisplay>, backend: B) -> Self {
        let announced = backend.query(&displays);
        Self {
            displays,
            backend,
            restoration: DisplayResolutionRestoration::default(),
            startup: BTreeMap::new(),
            pending: Vec::new(),
            announced,
            next_poll: Instant::now(),
            next_restore: Instant::now(),
        }
    }

    pub fn announced(&self) -> &[DisplayResolutionInfo] {
        &self.announced
    }

    /// A controller was admitted; remembered preferences may arrive next.
    pub fn connected(&mut self, controller: &str, now_ms: u64) {
        self.startup
            .entry(controller.to_string())
            .or_default()
            .begin(now_ms);
    }

    pub fn receive(&mut self, controller: &str, preferences: Vec<DisplayResolutionPreference>) {
        self.startup
            .entry(controller.to_string())
            .or_default()
            .receive(preferences);
    }

    pub fn forget(&mut self, controller: &str) {
        self.startup.remove(controller);
        self.pending.retain(|item| item.controller != controller);
    }

    /// Queues a controller request; ticks stay cheap and synchronous changes
    /// never run on the transport thread.
    pub fn queue(&mut self, controller: &str, change: DisplayResolutionChange) {
        if self.pending.len() >= 32 {
            return;
        }
        self.pending.push(Pending {
            controller: controller.to_string(),
            change,
        });
    }

    pub fn tick(&mut self, controllers: &[String], now: Instant) -> ResolutionTick {
        let mut tick = ResolutionTick::default();
        self.restore_when_idle(controllers, now);
        if !controllers.is_empty() {
            if self.apply_startup(controllers) {
                self.announced = self.backend.query(&self.displays);
                tick.announce = true;
                self.next_poll = now;
            }
            self.replies(controllers, now, &mut tick);
            if now >= self.next_poll {
                self.next_poll = now + POLL_INTERVAL;
                let current = self.backend.query(&self.displays);
                if current != self.announced {
                    self.announced = current;
                    tick.announce = true;
                }
            }
        }
        tick
    }

    /// Restores every changed mode; used on shutdown after a forced stop.
    pub fn restore_all(&mut self) {
        self.restoration.restore_all();
        self.announced = self.backend.query(&self.displays);
    }

    fn restore_when_idle(&mut self, controllers: &[String], now: Instant) {
        if controllers.is_empty() && !self.restoration.empty() && now >= self.next_restore {
            self.restoration.restore_all();
            self.next_restore = now + POLL_INTERVAL;
            self.next_poll = now;
        }
    }

    fn apply_startup(&mut self, controllers: &[String]) -> bool {
        let mut announced = false;
        for controller in controllers {
            let Some(entry) = self.startup.get_mut(controller) else {
                continue;
            };
            if !entry.needs_apply() {
                continue;
            }
            let preferences = std::mem::take(&mut entry.preferences);
            entry.applied = true;
            for preference in &preferences {
                self.apply_preference(preference);
            }
            if !preferences.is_empty() {
                announced = true;
            }
        }
        announced
    }

    fn apply_preference(&mut self, preference: &DisplayResolutionPreference) {
        let available = self.backend.query(&self.displays);
        let Some(display) = available
            .iter()
            .find(|display| display.display_key == preference.display_key)
        else {
            return;
        };
        let change = DisplayResolutionChange {
            display_id: display.display_id,
            display_key: display.display_key.clone(),
            resolution: preference.resolution,
            request_id: 0,
            accepted: false,
        };
        if self.apply_change(&change, preference.pixel_size) {
            self.announced = self.backend.query(&self.displays);
        }
    }

    fn replies(&mut self, controllers: &[String], now: Instant, tick: &mut ResolutionTick) {
        let pending = std::mem::take(&mut self.pending);
        for item in pending {
            if !controllers.contains(&item.controller) {
                continue;
            }
            let accepted = self.apply_change(&item.change, None);
            let change = DisplayResolutionChange {
                accepted,
                ..item.change
            };
            let displays = self.backend.query(&self.displays);
            // The poll below re-advertises the new list to every controller.
            self.next_poll = now;
            tick.replies.push((
                item.controller,
                RemoteAction {
                    payload: Payload::DisplayResolutionStatus(change),
                    display_resolutions: displays,
                    ..RemoteAction::default()
                },
            ));
        }
    }

    fn apply_change(
        &mut self,
        change: &DisplayResolutionChange,
        pixel_size: Option<DisplayResolution>,
    ) -> bool {
        // Query fresh: the announced copy can lag a local change by one poll.
        let available = self.backend.query(&self.displays);
        let Some(display) = available.iter().find(|display| {
            display.display_id == change.display_id
                && display.display_key == change.display_key
                && display.modes.contains(&change.resolution)
        }) else {
            return false;
        };
        if pixel_size.is_some() && display.pixel_size.is_none() {
            return false;
        }
        if display.current == change.resolution
            && (pixel_size.is_none() || display.pixel_size == pixel_size)
        {
            return true;
        }
        // Split the borrows so the captured/apply closures see only the backend.
        let Self {
            displays,
            backend,
            restoration,
            ..
        } = self;
        restoration.apply(
            &change.display_key,
            || backend.capture(displays, change),
            || backend.apply(displays, change, pixel_size),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct FakeState {
        current: Vec<DisplayResolutionInfo>,
        applied: Vec<DisplayResolutionChange>,
        restores: usize,
        fail: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<FakeState>>);

    impl Fake {
        fn with(display: DisplayResolutionInfo) -> Self {
            Self(Rc::new(RefCell::new(FakeState {
                current: vec![display],
                ..FakeState::default()
            })))
        }
    }

    impl ResolutionBackend for Fake {
        fn query(&self, _displays: &[NativeDisplay]) -> Vec<DisplayResolutionInfo> {
            self.0.borrow().current.clone()
        }

        fn capture(
            &self,
            _displays: &[NativeDisplay],
            _change: &DisplayResolutionChange,
        ) -> Option<Box<dyn FnMut() -> bool>> {
            let state = self.0.clone();
            Some(Box::new(move || {
                state.borrow_mut().restores += 1;
                true
            }))
        }

        fn apply(
            &self,
            _displays: &[NativeDisplay],
            change: &DisplayResolutionChange,
            _pixel_size: Option<DisplayResolution>,
        ) -> bool {
            let mut state = self.0.borrow_mut();
            if state.fail {
                return false;
            }
            state.applied.push(change.clone());
            state.current[0].current = change.resolution;
            true
        }
    }

    fn display() -> DisplayResolutionInfo {
        let resolution = |width, height| DisplayResolution { width, height };
        DisplayResolutionInfo {
            display_id: 0,
            display_key: "d0".into(),
            current: resolution(1920, 1080),
            modes: vec![resolution(1920, 1080), resolution(1280, 720)],
            pixel_size: None,
        }
    }

    fn request(width: i32, height: i32) -> DisplayResolutionChange {
        DisplayResolutionChange {
            display_id: 0,
            display_key: "d0".into(),
            resolution: DisplayResolution { width, height },
            request_id: 3,
            accepted: false,
        }
    }

    fn controller() -> Vec<String> {
        vec!["peer".into()]
    }

    #[test]
    fn an_announced_mode_is_applied_and_reported() {
        let fake = Fake::with(display());
        let mut resolution = HostResolution::new(vec![NativeDisplay::new(1, 0)], fake.clone());
        let now = Instant::now();
        resolution.queue("peer", request(1280, 720));
        let tick = resolution.tick(&controller(), now);
        assert_eq!(tick.replies.len(), 1);
        assert_eq!(fake.0.borrow().applied.len(), 1);
        let (_, reply) = &tick.replies[0];
        let Payload::DisplayResolutionStatus(status) = &reply.payload else {
            panic!("expected status");
        };
        assert!(status.accepted);
        assert_eq!(status.request_id, 3);
        assert_eq!(reply.display_resolutions[0].current.width, 1280);
        // The changed list is re-advertised to every controller.
        assert!(tick.announce);
        assert_eq!(resolution.announced()[0].current.width, 1280);
    }

    #[test]
    fn an_unknown_mode_fails_without_touching_the_display() {
        let fake = Fake::with(display());
        let mut resolution = HostResolution::new(vec![NativeDisplay::new(1, 0)], fake.clone());
        resolution.queue("peer", request(2560, 1440));
        let tick = resolution.tick(&controller(), Instant::now());
        let Payload::DisplayResolutionStatus(status) = &tick.replies[0].1.payload else {
            panic!("expected status");
        };
        assert!(!status.accepted);
        assert!(fake.0.borrow().applied.is_empty());
    }

    #[test]
    fn a_remembered_preference_is_applied_once() {
        let fake = Fake::with(display());
        let mut resolution = HostResolution::new(vec![NativeDisplay::new(1, 0)], fake.clone());
        resolution.connected("peer", 0);
        resolution.receive(
            "peer",
            vec![DisplayResolutionPreference {
                display_key: "d0".into(),
                resolution: DisplayResolution {
                    width: 1280,
                    height: 720,
                },
                pixel_size: None,
            }],
        );
        let tick = resolution.tick(&controller(), Instant::now());
        assert!(tick.announce);
        assert_eq!(fake.0.borrow().applied.len(), 1);
        let tick = resolution.tick(&controller(), Instant::now());
        assert!(!tick.announce);
        assert_eq!(fake.0.borrow().applied.len(), 1);
    }

    #[test]
    fn the_original_mode_returns_after_the_last_controller_leaves() {
        let fake = Fake::with(display());
        let mut resolution = HostResolution::new(vec![NativeDisplay::new(1, 0)], fake.clone());
        resolution.queue("peer", request(1280, 720));
        resolution.tick(&controller(), Instant::now());
        let now = Instant::now() + POLL_INTERVAL;
        let tick = resolution.tick(&[], now);
        assert_eq!(fake.0.borrow().restores, 1);
        assert!(tick.replies.is_empty());
    }

    #[test]
    fn a_failed_request_keeps_the_original_capturable() {
        let fake = Fake::with(display());
        fake.0.borrow_mut().fail = true;
        let mut resolution = HostResolution::new(vec![NativeDisplay::new(1, 0)], fake.clone());
        resolution.queue("peer", request(1280, 720));
        let tick = resolution.tick(&controller(), Instant::now());
        let Payload::DisplayResolutionStatus(status) = &tick.replies[0].1.payload else {
            panic!("expected status");
        };
        assert!(!status.accepted);
        // The rollback restored the baseline and forgot the failed record.
        assert_eq!(fake.0.borrow().restores, 1);
        resolution.tick(&[], Instant::now() + POLL_INTERVAL);
        assert_eq!(fake.0.borrow().restores, 1);
    }
}
