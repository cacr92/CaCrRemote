//! Fakes shared by the host-session and trusted-device integration tests.

use std::sync::{Arc, Mutex};

use cacrremote_core::host_session::{
    FrameSource, HostFrame, HostOptions, HostSession, HostTransport,
};
use cacrremote_core::remote_input::{InputBackend, InputOutcome};
use cacrremote_wire::remote_action::{HostDisplay, HostInfo, RemoteAction};

#[derive(Default)]
pub struct RecordingInput {
    pub applied: Vec<(String, RemoteAction)>,
    pub released: Vec<String>,
    pub display: i32,
}

impl InputBackend for RecordingInput {
    fn apply(&mut self, controller: &str, action: &RemoteAction) -> InputOutcome {
        self.applied.push((controller.to_string(), action.clone()));
        InputOutcome::Applied
    }

    fn release(&mut self, controller: &str) -> InputOutcome {
        self.released.push(controller.to_string());
        InputOutcome::Applied
    }

    fn set_display(&mut self, display: i32) {
        self.display = display;
    }
}

pub type ControlMessages = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
pub type VideoFrames = Arc<Mutex<Vec<(String, HostFrame)>>>;

pub struct RecordingTransport {
    pub controls: ControlMessages,
    pub frames: VideoFrames,
}

impl HostTransport for RecordingTransport {
    fn send_video(&self, stream: &str, frame: &HostFrame) -> bool {
        self.frames
            .lock()
            .expect("video frames")
            .push((stream.to_string(), frame.clone()));
        true
    }

    fn send_control(&self, stream: &str, data: &[u8]) -> bool {
        self.controls
            .lock()
            .expect("control messages")
            .push((stream.to_string(), data.to_vec()));
        true
    }
}

pub struct ScriptedSource {
    frames: Vec<Vec<HostFrame>>,
    pub enabled: bool,
}

impl FrameSource for ScriptedSource {
    fn take_frame(&mut self, display: usize) -> Option<HostFrame> {
        self.frames.get_mut(display)?.pop()
    }

    fn set_capture_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
}

pub struct Harness {
    pub host: HostSession<RecordingInput, RecordingTransport, ScriptedSource>,
    pub controls: ControlMessages,
    pub frames: VideoFrames,
}

pub fn harness(displays: usize, fps: u32, frames_per_display: usize) -> Harness {
    let controls: ControlMessages = Arc::new(Mutex::new(Vec::new()));
    let frames: VideoFrames = Arc::new(Mutex::new(Vec::new()));
    let transport = RecordingTransport {
        controls: controls.clone(),
        frames: frames.clone(),
    };
    let source = ScriptedSource {
        frames: (0..displays)
            .map(|display| {
                (0..frames_per_display)
                    .map(|index| HostFrame {
                        display,
                        width: 2,
                        height: 2,
                        nv12: vec![(display * 16 + index) as u8; 6],
                    })
                    .collect()
            })
            .collect(),
        enabled: true,
    };
    Harness {
        host: HostSession::new(
            RecordingInput::default(),
            transport,
            source,
            HostOptions { displays, fps },
        ),
        controls,
        frames,
    }
}

pub fn host_information(displays: usize) -> HostInfo {
    HostInfo {
        host_name: "Integration Desk".into(),
        displays: (0..displays)
            .map(|display| {
                let left = display as i32 * 1920;
                HostDisplay {
                    name: format!("Display {}", display + 1),
                    left,
                    top: 0,
                    right: left + 1920,
                    bottom: 1080,
                }
            })
            .collect(),
        supports_chunked_clipboard_text: true,
        ..HostInfo::default()
    }
}
