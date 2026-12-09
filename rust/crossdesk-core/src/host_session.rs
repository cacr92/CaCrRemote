//! Controlled-host session core, from `gui/runtime/peer_data_callbacks.cpp`
//! and `gui/features/input/remote_input_dispatcher.cpp`.
//!
//! Transport and capture are traits so the same state machine runs against
//! MiniRTC plus ScreenCaptureKit, and against fakes in tests. Callbacks only
//! enqueue; the owner thread calls [`HostSession::tick`].

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossdesk_wire::constants::{
    CONTROL_STREAM, KEYBOARD_STREAM, MOUSE_STREAM, WEB_CONTROL_STREAM,
};
use crossdesk_wire::remote_action::{
    valid_video_settings, Payload, PrivacyCommand, RemoteAction, VideoSettings,
};

use crate::remote_input::{InputBackend, PushResult, RemoteInputDispatcher};

/// One captured NV12 frame, tightly packed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostFrame {
    pub display: usize,
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
}

pub trait FrameSource {
    /// Newest frame for `display`, if one arrived since the last call.
    fn take_frame(&mut self, display: usize) -> Option<HostFrame>;
    /// Privacy engagement pauses capture where the backend supports it.
    fn set_capture_enabled(&mut self, _enabled: bool) {}
}

pub trait HostTransport {
    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataOutcome {
    Input(PushResult),
    PrivacyCommand(PrivacyCommand),
    VideoSettings(VideoSettings),
    DisplaySelected(i32),
    Ignored,
    Invalid,
}

#[derive(Clone, Copy, Debug)]
pub struct HostOptions {
    pub displays: usize,
    pub fps: u32,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            displays: 1,
            fps: 60,
        }
    }
}

pub struct HostSession<B: InputBackend, T: HostTransport, F: FrameSource> {
    input: RemoteInputDispatcher<B>,
    transport: T,
    source: F,
    options: HostOptions,
    controllers: HashSet<String>,
    last_sent: Vec<Option<Instant>>,
    capture_enabled: bool,
    pending_privacy: Option<PrivacyCommand>,
    pending_video_settings: Option<VideoSettings>,
    selected_display: Option<i32>,
}

impl<B: InputBackend, T: HostTransport, F: FrameSource> HostSession<B, T, F> {
    pub fn new(input: B, transport: T, source: F, options: HostOptions) -> Self {
        let fps = options.fps.max(1);
        Self {
            input: RemoteInputDispatcher::new(input),
            transport,
            source,
            options: HostOptions { fps, ..options },
            controllers: HashSet::new(),
            last_sent: vec![None; options.displays],
            capture_enabled: true,
            pending_privacy: None,
            pending_video_settings: None,
            selected_display: None,
        }
    }

    pub fn input(&self) -> &RemoteInputDispatcher<B> {
        &self.input
    }

    pub fn input_mut(&mut self) -> &mut RemoteInputDispatcher<B> {
        &mut self.input
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn source_mut(&mut self) -> &mut F {
        &mut self.source
    }

    pub fn selected_display(&self) -> Option<i32> {
        self.selected_display
    }

    pub fn controller_connected(&mut self, controller: &str) {
        if controller.is_empty() {
            return;
        }
        self.controllers.insert(controller.to_string());
        self.input.connect(controller);
    }

    pub fn controller_disconnected(&mut self, controller: &str, now: Instant) {
        if self.controllers.remove(controller) {
            self.input.disconnect(controller, now);
        }
    }

    pub fn controllers(&self) -> impl Iterator<Item = &String> {
        self.controllers.iter()
    }

    pub fn has_pending_work(&self) -> bool {
        self.input.has_pending_work()
    }

    /// Handles one reliable data frame from `controller`.
    pub fn data(
        &mut self,
        controller: &str,
        stream: &str,
        bytes: &[u8],
        now: Instant,
    ) -> DataOutcome {
        if !self.controllers.contains(controller) {
            return DataOutcome::Invalid;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return DataOutcome::Invalid;
        };
        let Some(action) = RemoteAction::from_json(text) else {
            return DataOutcome::Invalid;
        };
        let control = stream == CONTROL_STREAM || stream == WEB_CONTROL_STREAM;
        match action.payload {
            Payload::PrivacyCommand(command) if control => {
                self.pending_privacy = Some(command);
                DataOutcome::PrivacyCommand(command)
            }
            Payload::VideoSettings(settings) if control => {
                if !valid_video_settings(&settings) {
                    return DataOutcome::Ignored;
                }
                self.pending_video_settings = Some(settings);
                DataOutcome::VideoSettings(settings)
            }
            Payload::DisplayId(display) if control => {
                self.selected_display = Some(display);
                DataOutcome::DisplaySelected(display)
            }
            Payload::TextInput(_) if stream != KEYBOARD_STREAM && stream != CONTROL_STREAM => {
                DataOutcome::Ignored
            }
            Payload::TouchFrame if stream != MOUSE_STREAM && !control => DataOutcome::Ignored,
            _ if !control => DataOutcome::Ignored,
            payload => {
                let action = RemoteAction { payload, ..action };
                DataOutcome::Input(self.input.push(controller, action, now))
            }
        }
    }

    pub fn take_privacy_command(&mut self) -> Option<PrivacyCommand> {
        self.pending_privacy.take()
    }

    pub fn take_video_settings(&mut self) -> Option<VideoSettings> {
        self.pending_video_settings.take()
    }

    /// Pauses frame delivery and capture after the privacy screen is engaged.
    pub fn set_capture_enabled(&mut self, enabled: bool) {
        if self.capture_enabled == enabled {
            return;
        }
        self.capture_enabled = enabled;
        self.source.set_capture_enabled(enabled);
        if enabled {
            self.last_sent.iter_mut().for_each(|last| *last = None);
        }
    }

    pub fn capture_enabled(&self) -> bool {
        self.capture_enabled
    }

    /// Drains one queued input action and sends due frames. Returns the number
    /// of backend calls.
    pub fn tick(&mut self, now: Instant) -> usize {
        let mut calls = self.input.tick(now) as usize;
        if !self.capture_enabled || self.controllers.is_empty() {
            return calls;
        }
        let interval = Duration::from_secs_f64(1.0 / f64::from(self.options.fps));
        for display in 0..self.options.displays {
            if self.last_sent[display].is_some_and(|last| now.duration_since(last) < interval) {
                continue;
            }
            let Some(frame) = self.source.take_frame(display) else {
                continue;
            };
            if self.transport.send_video("video", &frame) {
                self.last_sent[display] = Some(now);
                calls += 1;
            }
        }
        calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdesk_wire::remote_action::{Key, KeyFlag, PrivacyCommandFlag};

    #[derive(Default)]
    struct Input {
        applied: Vec<String>,
        released: Vec<String>,
    }

    impl InputBackend for Input {
        fn apply(
            &mut self,
            _controller: &str,
            action: &RemoteAction,
        ) -> crate::remote_input::InputOutcome {
            self.applied.push(action.to_json());
            crate::remote_input::InputOutcome::Applied
        }

        fn release(&mut self, controller: &str) -> crate::remote_input::InputOutcome {
            self.released.push(controller.to_string());
            crate::remote_input::InputOutcome::Applied
        }
    }

    // The trait takes &self, so the recorder needs interior mutability for
    // assertions; tests read through a second shared handle.
    use std::sync::{Arc, Mutex};

    type Frames = Arc<Mutex<Vec<(String, HostFrame)>>>;

    #[derive(Default)]
    struct SharedTransport {
        frames: Frames,
    }

    impl HostTransport for SharedTransport {
        fn send_video(&self, stream: &str, frame: &HostFrame) -> bool {
            self.frames
                .lock()
                .expect("transport")
                .push((stream.to_string(), frame.clone()));
            true
        }
    }

    struct Source {
        frames: Vec<Vec<HostFrame>>,
        enabled: bool,
    }

    impl FrameSource for Source {
        fn take_frame(&mut self, display: usize) -> Option<HostFrame> {
            self.frames.get_mut(display)?.pop()
        }

        fn set_capture_enabled(&mut self, enabled: bool) {
            self.enabled = enabled;
        }
    }

    fn session(displays: usize, fps: u32) -> (HostSession<Input, SharedTransport, Source>, Frames) {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let transport = SharedTransport {
            frames: frames.clone(),
        };
        let source = Source {
            frames: (0..displays)
                .map(|display| {
                    vec![HostFrame {
                        display,
                        width: 2,
                        height: 2,
                        nv12: vec![display as u8; 6],
                    }]
                })
                .collect(),
            enabled: true,
        };
        (
            HostSession::new(
                Input::default(),
                transport,
                source,
                HostOptions { displays, fps },
            ),
            frames,
        )
    }

    #[test]
    fn input_is_routed_only_on_the_control_streams() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        let text = RemoteAction {
            payload: Payload::Keyboard(Key {
                key_value: 0x41,
                scan_code: 0,
                extended: false,
                flag: KeyFlag::KeyDown,
            }),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::Input(PushResult::Queued)
        );
        let text = RemoteAction {
            payload: Payload::Keyboard(Key::default()),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", MOUSE_STREAM, text.as_bytes(), start),
            DataOutcome::Ignored
        );
        assert_eq!(
            host.data("stranger", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::Invalid
        );
        assert!(host.tick(start) > 0);
        assert_eq!(host.tick(start), 0);
        assert_eq!(host.input().backend().applied.len(), 1);
    }

    #[test]
    fn privacy_video_settings_and_display_requests_are_surfaced() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        let command = PrivacyCommand {
            flag: PrivacyCommandFlag::Enable,
            block_local_input: true,
        };
        let text = RemoteAction {
            payload: Payload::PrivacyCommand(command),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::PrivacyCommand(command)
        );
        assert_eq!(host.take_privacy_command(), Some(command));
        assert_eq!(host.take_privacy_command(), None);

        let settings = VideoSettings {
            quality: 1,
            frame_rate: 30,
            preference: 2,
            request_id: 7,
            accepted: false,
        };
        let text = RemoteAction {
            payload: Payload::VideoSettings(settings),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::VideoSettings(settings)
        );
        assert_eq!(host.take_video_settings(), Some(settings));

        let invalid = VideoSettings {
            quality: 5,
            ..settings
        };
        let text = RemoteAction {
            payload: Payload::VideoSettings(invalid),
            ..RemoteAction::default()
        }
        .to_json();
        // Encoding rejects invalid settings before they reach the session.
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::Invalid
        );
        assert_eq!(host.take_video_settings(), None);

        let text = RemoteAction {
            payload: Payload::DisplayId(3),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::DisplaySelected(3)
        );
        assert_eq!(host.selected_display(), Some(3));
    }

    #[test]
    fn frames_are_paced_per_display_and_pause_with_capture() {
        let start = Instant::now();
        let (mut host, frames) = session(2, 30);
        host.controller_connected("peer");
        assert_eq!(host.tick(start), 2);
        assert_eq!(frames.lock().unwrap().len(), 2);
        assert_eq!(frames.lock().unwrap()[0].0, "video");
        assert_eq!(frames.lock().unwrap()[1].1.display, 1);
        // Inside the frame interval nothing new is sent.
        assert_eq!(host.tick(start + Duration::from_millis(10)), 0);
        // After the interval the source has no new frame, so still nothing.
        assert_eq!(host.tick(start + Duration::from_millis(40)), 0);

        host.set_capture_enabled(false);
        assert_eq!(host.tick(start + Duration::from_millis(100)), 0);
        assert!(!host.capture_enabled());
    }

    #[test]
    fn disconnecting_releases_input_and_delivers_nothing() {
        let start = Instant::now();
        let (mut host, frames) = session(1, 60);
        host.controller_connected("peer");
        host.controller_disconnected("peer", start);
        // Cleanup, then the display reset queued for the last controller.
        assert!(host.tick(start) > 0);
        assert!(host.tick(start) > 0);
        assert_eq!(host.tick(start), 0);
        assert_eq!(host.input().backend().released, vec!["peer"]);
        assert!(frames.lock().unwrap().is_empty());
        assert_eq!(host.controllers().count(), 0);
    }
}
