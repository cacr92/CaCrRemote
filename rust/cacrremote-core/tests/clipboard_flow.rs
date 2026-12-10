//! Clipboard integration tests: the real controller state machine runs
//! against a fake host adapter and a fake local clipboard.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cacrremote_core::clipboard_controller::{
    ClipboardBackend, ClipboardController, ClipboardHost, EventToken, LocalUpdate, SessionView,
};
use cacrremote_core::clipboard_text_channels::ClipboardTextChannels;
use cacrremote_wire::constants::CLIPBOARD_STREAM;
use cacrremote_wire::web_clipboard;

#[derive(Default)]
struct FakeHost {
    connected: Mutex<Vec<String>>,
    authorized: Mutex<Vec<String>>,
    events: Mutex<HashMap<String, EventToken>>,
    texts: Mutex<HashMap<u64, Arc<ClipboardTextChannels>>>,
    controller_sends: Mutex<Vec<(String, String, Vec<u8>)>>,
}

impl ClipboardHost for FakeHost {
    fn send_controller_data(&self, remote_id: &str, stream: &str, data: &[u8]) -> bool {
        self.controller_sends.lock().unwrap().push((
            remote_id.to_string(),
            stream.to_string(),
            data.to_vec(),
        ));
        true
    }

    fn send_viewer_data(&self, _session: &SessionView, _stream: &str, _data: &[u8]) -> bool {
        false
    }

    fn is_authorized_controller(&self, remote_id: &str) -> bool {
        self.authorized
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == remote_id)
    }

    fn controller_events(&self, remote_id: &str) -> Option<EventToken> {
        self.events.lock().unwrap().get(remote_id).copied()
    }

    fn data_allowed(&self, _events: EventToken) -> bool {
        true
    }

    fn connected_controllers(&self) -> Vec<String> {
        self.connected.lock().unwrap().clone()
    }

    fn find_remote_session(&self, _remote_id: &str) -> Option<SessionView> {
        None
    }

    fn remote_sessions(&self) -> Vec<SessionView> {
        Vec::new()
    }

    fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>> {
        self.texts.lock().unwrap().get(&events.0).cloned()
    }

    fn set_device_sync_enabled(&self, _device: &str, _enabled: bool) -> Vec<(String, u64)> {
        Vec::new()
    }
}

#[derive(Default)]
struct FakeClipboard {
    text: Mutex<String>,
    written: Mutex<Vec<String>>,
}

impl ClipboardBackend for FakeClipboard {
    fn read_text(&self) -> Option<String> {
        Some(self.text.lock().unwrap().clone())
    }

    fn set_text(&self, text: &str) -> bool {
        self.written.lock().unwrap().push(text.to_string());
        *self.text.lock().unwrap() = text.to_string();
        true
    }
}

struct Fixture {
    host: Arc<FakeHost>,
    clipboard: Arc<FakeClipboard>,
    controller: ClipboardController,
    events: EventToken,
}

fn fixture(authorized: bool) -> Fixture {
    let host = Arc::new(FakeHost::default());
    let clipboard = Arc::new(FakeClipboard::default());
    let controller = ClipboardController::new(host.clone(), clipboard.clone(), Arc::new(|| {}));
    let events = EventToken(7);
    host.connected.lock().unwrap().push("controller".into());
    host.events
        .lock()
        .unwrap()
        .insert("controller".into(), events);
    host.texts
        .lock()
        .unwrap()
        .insert(events.0, Arc::new(ClipboardTextChannels::new()));
    if authorized {
        host.authorized.lock().unwrap().push("controller".into());
    }
    Fixture {
        host,
        clipboard,
        controller,
        events,
    }
}

#[test]
fn native_clipboard_text_round_trips_without_echoing() {
    let fixture = fixture(true);
    fixture.controller.initialize(true);
    let now = Instant::now();

    // Controller to host: queued during the callback, applied by the owner.
    fixture
        .controller
        .receive_native_text(b"from-controller", "controller", fixture.events, None);
    assert!(fixture.clipboard.written.lock().unwrap().is_empty());
    fixture.controller.apply_pending_remote_text(now);
    assert_eq!(
        *fixture.clipboard.written.lock().unwrap(),
        vec!["from-controller".to_string()]
    );
    assert!(fixture.host.controller_sends.lock().unwrap().is_empty());

    // Sampling the same local value must not send the remote text back.
    fixture
        .controller
        .handle_local_update(LocalUpdate::Check, now + Duration::from_millis(1));
    assert!(fixture.host.controller_sends.lock().unwrap().is_empty());

    // Host to controller: a new local copy reaches the clipboard stream.
    *fixture.clipboard.text.lock().unwrap() = "from-host".to_string();
    fixture
        .controller
        .handle_local_update(LocalUpdate::Check, now + Duration::from_millis(2));
    let sends = fixture.host.controller_sends.lock().unwrap();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].0, "controller");
    assert_eq!(sends[0].1, CLIPBOARD_STREAM);
    assert_eq!(sends[0].2, b"from-host");
}

#[test]
fn unauthorized_controller_neither_sends_nor_receives_text() {
    let fixture = fixture(false);
    fixture.controller.initialize(true);
    let now = Instant::now();

    fixture
        .controller
        .receive_native_text(b"untrusted", "controller", fixture.events, None);
    fixture.controller.apply_pending_remote_text(now);
    assert!(fixture.clipboard.written.lock().unwrap().is_empty());

    *fixture.clipboard.text.lock().unwrap() = "host-copy".to_string();
    fixture
        .controller
        .handle_local_update(LocalUpdate::Check, now + Duration::from_millis(1));
    assert!(fixture.host.controller_sends.lock().unwrap().is_empty());
}

#[test]
fn web_clipboard_handshake_then_read_and_write_are_answered() {
    let fixture = fixture(true);
    fixture.controller.initialize(true);
    let now = Instant::now();

    let hello = web_clipboard::frame(web_clipboard::HELLO, 0, web_clipboard::VERSION, 0, &[]);
    fixture
        .controller
        .receive_web(&hello, "controller", fixture.events);
    let sends = fixture.host.controller_sends.lock().unwrap();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].1, web_clipboard::STREAM);
    assert_eq!(kind(&sends[0].2), web_clipboard::READY);
    drop(sends);

    let write = web_clipboard::frame(web_clipboard::TEXT, 9, 5, 0, b"hello");
    fixture
        .controller
        .receive_web(&write, "controller", fixture.events);
    fixture.controller.apply_pending_remote_text(now);
    assert_eq!(
        *fixture.clipboard.written.lock().unwrap(),
        vec!["hello".to_string()]
    );
    let sends = fixture.host.controller_sends.lock().unwrap();
    assert_eq!(sends.len(), 2);
    assert_eq!(kind(&sends[1].2), web_clipboard::APPLIED);
    assert_eq!(request(&sends[1].2), 9);
}

fn kind(frame: &[u8]) -> u32 {
    u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]])
}

fn request(frame: &[u8]) -> u32 {
    u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]])
}
