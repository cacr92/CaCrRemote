//! Controlled-host session core, from `gui/runtime/peer_data_callbacks.cpp`
//! and `gui/features/input/remote_input_dispatcher.cpp`.
//!
//! Transport and capture are traits so the same state machine runs against
//! MiniRTC plus ScreenCaptureKit, and against fakes in tests. Callbacks only
//! enqueue; the owner thread calls [`HostSession::tick`].

use std::collections::HashSet;
use std::time::{Duration, Instant};

use cacrremote_wire::constants::{
    CONTROL_STREAM, KEYBOARD_STREAM, MOUSE_STREAM, WEB_CONTROL_STREAM,
};
use cacrremote_wire::display_resolution::{
    valid_display_resolution, DisplayResolutionChange, DisplayResolutionInfo,
    DisplayResolutionPreference,
};
use cacrremote_wire::display_stream_id::make_display_stream_id;
use cacrremote_wire::remote_action::{
    valid_video_settings, HostInfo, MicrophoneControl, Payload, PrivacyCommand, RemoteAction,
    VideoSettings,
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
    /// Reliable control message, e.g. the host-information announcement.
    fn send_control(&self, _stream: &str, _data: &[u8]) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DataOutcome {
    Input(PushResult),
    PrivacyCommand(PrivacyCommand),
    VideoSettings(VideoSettings),
    AudioCapture(bool),
    MicrophoneRequest(MicrophoneControl),
    DisplaySelected(i32),
    DisplayResolution(DisplayResolutionChange),
    HostInformation {
        info: HostInfo,
        preferred_display_resolutions: Vec<DisplayResolutionPreference>,
    },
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
    host_info: Option<HostInfo>,
    display_resolutions: Vec<DisplayResolutionInfo>,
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
            host_info: None,
            display_resolutions: Vec::new(),
        }
    }

    pub fn input(&self) -> &RemoteInputDispatcher<B> {
        &self.input
    }

    /// Follows a display hot-plug: later ticks address the new count.
    pub fn set_display_count(&mut self, displays: usize) {
        self.options.displays = displays;
        self.last_sent.resize(displays, None);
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
        // The controller cannot lay out video until it has this announcement.
        self.announce_host_information();
    }

    /// Replaces the capability/display description advertised on connect.
    pub fn set_host_information(&mut self, info: HostInfo) {
        self.host_info = Some(info);
    }

    /// The display modes announced with every host-information message.
    pub fn set_display_resolutions(&mut self, displays: Vec<DisplayResolutionInfo>) {
        self.display_resolutions = displays;
    }

    /// Announces to the current controllers after a display or capability change.
    pub fn announce_host_information(&mut self) -> bool {
        let Some(info) = self.host_info.as_ref() else {
            return false;
        };
        let action = RemoteAction {
            payload: Payload::HostInformation(info.clone()),
            display_resolutions: self.display_resolutions.clone(),
            ..RemoteAction::default()
        };
        let message = action.to_json();
        if message.is_empty() {
            return false;
        }
        self.transport
            .send_control(CONTROL_STREAM, message.as_bytes())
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
        // Controllers send pointer and keyboard data on their own streams;
        // the reliable control streams carry the same actions from web peers.
        let input_stream = match &action.payload {
            Payload::Mouse(_) | Payload::TouchFrame => stream == MOUSE_STREAM,
            Payload::Keyboard(_) | Payload::KeyboardState(_) | Payload::TextInput(_) => {
                stream == KEYBOARD_STREAM
            }
            _ => false,
        };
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
            Payload::AudioCapture(enabled) if control => DataOutcome::AudioCapture(enabled),
            Payload::MicrophoneRequest(request) if control => {
                DataOutcome::MicrophoneRequest(request)
            }
            Payload::DisplayId(display) if control => {
                self.selected_display = Some(display);
                self.input.backend_mut().set_display(display);
                DataOutcome::DisplaySelected(display)
            }
            Payload::DisplayResolution(change) if control => {
                if !valid_display_resolution(&change.resolution) {
                    return DataOutcome::Ignored;
                }
                DataOutcome::DisplayResolution(change)
            }
            Payload::HostInformation(info) if control => DataOutcome::HostInformation {
                preferred_display_resolutions: action.preferred_display_resolutions,
                info,
            },
            _ if !control && !input_stream => DataOutcome::Ignored,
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
            if self
                .transport
                .send_video(&make_display_stream_id(display), &frame)
            {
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
    use cacrremote_wire::remote_action::{Key, KeyFlag, MicrophoneState, PrivacyCommandFlag};

    #[derive(Default)]
    struct Input {
        applied: Vec<String>,
        released: Vec<String>,
        display: i32,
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

        fn set_display(&mut self, display: i32) {
            self.display = display;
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
    fn display_count_changes_restart_the_send_window() {
        let start = Instant::now();
        let (mut host, frames) = session(2, 60);
        host.controller_connected("peer");

        host.set_display_count(1);
        assert_eq!(host.last_sent.len(), 1);
        host.tick(start);
        assert_eq!(frames.lock().expect("frames").len(), 1);

        host.set_display_count(3);
        assert_eq!(host.last_sent.len(), 3);
        host.tick(start + Duration::from_millis(20));
        // Display 1 grew a slot; display 2 has no frame yet.
        assert_eq!(frames.lock().expect("frames").len(), 2);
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
    fn controller_host_information_is_surfaced_for_clipboard_support() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        let info = HostInfo {
            host_name: "Controller".into(),
            supports_chunked_clipboard_text: true,
            ..HostInfo::default()
        };
        let text = RemoteAction {
            payload: Payload::HostInformation(info.clone()),
            ..RemoteAction::default()
        }
        .to_json();
        let outcome = host.data("peer", CONTROL_STREAM, text.as_bytes(), start);
        let DataOutcome::HostInformation {
            info,
            preferred_display_resolutions,
        } = outcome
        else {
            panic!("expected host information, got {outcome:?}");
        };
        assert_eq!(info.host_name, "Controller");
        assert!(info.supports_chunked_clipboard_text);
        assert!(preferred_display_resolutions.is_empty());
    }

    #[test]
    fn display_resolution_requests_and_preferences_are_surfaced() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        let change = DisplayResolutionChange {
            display_id: 0,
            display_key: "d0".into(),
            resolution: cacrremote_wire::display_resolution::DisplayResolution {
                width: 1280,
                height: 720,
            },
            request_id: 4,
            accepted: false,
        };
        let text = RemoteAction {
            payload: Payload::DisplayResolution(change.clone()),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::DisplayResolution(change.clone())
        );
        let preference = DisplayResolutionPreference {
            display_key: "d0".into(),
            resolution: cacrremote_wire::display_resolution::DisplayResolution {
                width: 1280,
                height: 720,
            },
            pixel_size: None,
        };
        let text = RemoteAction {
            payload: Payload::HostInformation(HostInfo::default()),
            preferred_display_resolutions: vec![preference.clone()],
            ..RemoteAction::default()
        }
        .to_json();
        let DataOutcome::HostInformation {
            preferred_display_resolutions,
            ..
        } = host.data("peer", CONTROL_STREAM, text.as_bytes(), start)
        else {
            panic!("expected host information");
        };
        assert_eq!(preferred_display_resolutions, vec![preference]);
        let invalid = DisplayResolutionChange {
            resolution: cacrremote_wire::display_resolution::DisplayResolution {
                width: 0,
                height: 720,
            },
            ..change
        };
        let text = RemoteAction {
            payload: Payload::DisplayResolution(invalid),
            ..RemoteAction::default()
        }
        .to_json();
        // The wire encoder rejects an invalid resolution before the session sees it.
        assert_eq!(
            host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
            DataOutcome::Invalid
        );
    }

    #[test]
    fn audio_capture_requests_are_surfaced_only_on_control() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        for enabled in [true, false] {
            let text = RemoteAction {
                payload: Payload::AudioCapture(enabled),
                ..RemoteAction::default()
            }
            .to_json();
            assert_eq!(
                host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
                DataOutcome::AudioCapture(enabled)
            );
        }
        let text = RemoteAction {
            payload: Payload::AudioCapture(true),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", MOUSE_STREAM, text.as_bytes(), start),
            DataOutcome::Ignored
        );
    }

    #[test]
    fn microphone_requests_are_surfaced_only_on_control() {
        let start = Instant::now();
        let (mut host, _frames) = session(1, 60);
        host.controller_connected("peer");
        for state in [MicrophoneState::Ready, MicrophoneState::Off] {
            let request = MicrophoneControl {
                request_id: 7,
                state,
            };
            let text = RemoteAction {
                payload: Payload::MicrophoneRequest(request),
                ..RemoteAction::default()
            }
            .to_json();
            assert_eq!(
                host.data("peer", CONTROL_STREAM, text.as_bytes(), start),
                DataOutcome::MicrophoneRequest(request)
            );
        }
        let text = RemoteAction {
            payload: Payload::MicrophoneRequest(MicrophoneControl {
                request_id: 7,
                state: MicrophoneState::Ready,
            }),
            ..RemoteAction::default()
        }
        .to_json();
        assert_eq!(
            host.data("peer", MOUSE_STREAM, text.as_bytes(), start),
            DataOutcome::Ignored
        );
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
        assert_eq!(host.input().backend().display, 3);
    }

    #[test]
    fn host_information_is_announced_on_connect_and_reannounce() {
        use cacrremote_wire::cursor::HostPlatform;
        use cacrremote_wire::remote_action::{HostDisplay, RemoteAction};

        struct ControlTransport {
            messages: Arc<Mutex<Vec<(String, String)>>>,
        }

        impl HostTransport for ControlTransport {
            fn send_video(&self, _stream: &str, _frame: &HostFrame) -> bool {
                false
            }

            fn send_control(&self, stream: &str, data: &[u8]) -> bool {
                self.messages.lock().expect("messages").push((
                    stream.to_string(),
                    String::from_utf8_lossy(data).into_owned(),
                ));
                true
            }
        }

        let messages = Arc::new(Mutex::new(Vec::new()));
        let mut host = HostSession::new(
            Input::default(),
            ControlTransport {
                messages: messages.clone(),
            },
            Source {
                frames: Vec::new(),
                enabled: true,
            },
            HostOptions::default(),
        );

        // Without an announcement there is nothing to send.
        host.controller_connected("peer");
        assert!(messages.lock().unwrap().is_empty());

        host.set_host_information(HostInfo {
            host_name: "Desk".into(),
            platform: HostPlatform::MacOS,
            displays: vec![HostDisplay {
                name: "Built-in".into(),
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }],
            ..HostInfo::default()
        });
        host.set_display_resolutions(vec![DisplayResolutionInfo {
            display_id: 0,
            display_key: "d0".into(),
            current: cacrremote_wire::display_resolution::DisplayResolution {
                width: 1920,
                height: 1080,
            },
            modes: vec![cacrremote_wire::display_resolution::DisplayResolution {
                width: 1920,
                height: 1080,
            }],
            pixel_size: None,
        }]);
        host.controller_connected("second");
        let sent = messages.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, CONTROL_STREAM);
        let action = RemoteAction::from_json(&sent[0].1).expect("valid action");
        assert_eq!(action.display_resolutions.len(), 1);
        assert_eq!(action.display_resolutions[0].display_key, "d0");
        let Payload::HostInformation(info) = action.payload else {
            panic!("expected host information");
        };
        assert_eq!(info.host_name, "Desk");
        assert_eq!(info.displays.len(), 1);
        assert_eq!(info.displays[0].right, 1920);
        drop(sent);

        assert!(host.announce_host_information());
        assert_eq!(messages.lock().unwrap().len(), 2);
    }

    #[test]
    fn frames_are_paced_per_display_and_pause_with_capture() {
        let start = Instant::now();
        let (mut host, frames) = session(2, 30);
        host.controller_connected("peer");
        assert_eq!(host.tick(start), 2);
        assert_eq!(frames.lock().unwrap().len(), 2);
        assert_eq!(frames.lock().unwrap()[0].0, "Display1");
        assert_eq!(frames.lock().unwrap()[1].0, "Display2");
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
