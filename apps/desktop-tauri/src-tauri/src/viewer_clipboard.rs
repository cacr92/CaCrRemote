//! Clipboard glue for the desktop window's viewer (controller) session.
//!
//! The window hosts one remote session, so [`ViewerClipboard`] presents that
//! session as the single [`SessionView`] of the ported [`ClipboardController`]:
//! local copies go out on the legacy `clipboard` stream, remote packets are
//! drained by the ticker and reassembled through the shared text channels.
//! Focus and control come from the window and the session, not from a native
//! viewport.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cacrremote_controller::controller_session::ControllerSession;
use cacrremote_core::clipboard_controller::{
    ClipboardController, ClipboardHost, EventToken, SessionView,
};
use cacrremote_core::clipboard_text_channels::ClipboardTextChannels;
use cacrremote_wire::constants::CLIPBOARD_STREAM;

/// Live session identity and the bits the clipboard view needs each tick.
pub struct ViewerState {
    session: Arc<Mutex<ControllerSession>>,
    channels: Arc<ClipboardTextChannels>,
    identity: Mutex<Identity>,
    connected: AtomicBool,
    control: AtomicBool,
    chunked: AtomicBool,
    focused: AtomicBool,
    sync_enabled: AtomicBool,
}

#[derive(Default)]
struct Identity {
    remote: String,
    token: u64,
}

impl ViewerState {
    pub fn new(session: Arc<Mutex<ControllerSession>>) -> Self {
        Self {
            session,
            channels: Arc::new(ClipboardTextChannels::new()),
            identity: Mutex::new(Identity::default()),
            connected: AtomicBool::new(false),
            control: AtomicBool::new(false),
            chunked: AtomicBool::new(false),
            focused: AtomicBool::new(false),
            sync_enabled: AtomicBool::new(false),
        }
    }

    /// Registers the joined device; `token` identifies this run so stale
    /// callbacks from a previous session are rejected.
    pub fn started(&self, remote: &str, token: u64) {
        let previous = match self.identity.lock() {
            Ok(mut identity) => {
                let previous = identity.remote.clone();
                identity.remote = remote.to_string();
                identity.token = token;
                previous
            }
            Err(_) => return,
        };
        if !previous.is_empty() && previous != remote {
            self.channels.forget(&previous);
        }
        self.connected.store(false, Ordering::Relaxed);
        self.chunked.store(false, Ordering::Relaxed);
    }

    pub fn stopped(&self) {
        let remote = match self.identity.lock() {
            Ok(mut identity) => {
                identity.token = 0;
                std::mem::take(&mut identity.remote)
            }
            Err(_) => return,
        };
        if !remote.is_empty() {
            self.channels.forget(&remote);
        }
        self.connected.store(false, Ordering::Relaxed);
        self.chunked.store(false, Ordering::Relaxed);
    }

    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
    }

    pub fn set_sync_enabled(&self, enabled: bool) {
        self.sync_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Session facts refreshed by the ticker before the clipboard steps.
    pub fn update(&self, connected: bool, control: bool, chunked: bool) {
        self.connected.store(connected, Ordering::Relaxed);
        self.control.store(control, Ordering::Relaxed);
        self.chunked.store(chunked, Ordering::Relaxed);
    }

    /// Feeds one tick's native packets to the clipboard controller, then lets
    /// it resample the local clipboard. Runs outside the session lock, so the
    /// host may send through the session again.
    pub fn pump(
        &self,
        controller: &ClipboardController,
        packets: &[Vec<u8>],
        chunked: bool,
        now: Instant,
    ) {
        if let Some(view) = self.view() {
            self.channels.set_support(&view.remote_id, chunked);
            for packet in packets {
                controller.receive_native_text(
                    packet,
                    &view.remote_id,
                    EventToken(view.token),
                    Some(&view),
                );
            }
        }
        controller.tick(now);
    }

    fn view(&self) -> Option<SessionView> {
        let identity = self.identity.lock().ok()?;
        if identity.token == 0 || identity.remote.is_empty() {
            return None;
        }
        let connected = self.connected.load(Ordering::Relaxed);
        let control = self.control.load(Ordering::Relaxed);
        Some(SessionView {
            token: identity.token,
            remote_id: identity.remote.clone(),
            device_preference_key: identity.remote.clone(),
            events: Some(EventToken(identity.token)),
            closing: false,
            connected,
            peer_present: connected,
            input_generation: 0,
            clipboard_sync_enabled: self.sync_enabled.load(Ordering::Relaxed),
            clipboard_focused: self.focused.load(Ordering::Relaxed) && control,
            stream_window_open: true,
            last_focused_stream: true,
            control_mouse: control,
            view_only: !control,
            clipboard_label: CLIPBOARD_STREAM.to_string(),
        })
    }
}

pub struct ViewerClipboard {
    state: Arc<ViewerState>,
}

impl ViewerClipboard {
    pub fn new(state: Arc<ViewerState>) -> Self {
        Self { state }
    }
}

impl ClipboardHost for ViewerClipboard {
    fn send_controller_data(&self, _remote_id: &str, _stream: &str, _data: &[u8]) -> bool {
        // The desktop window only views; it has no connected controllers.
        false
    }

    fn send_viewer_data(&self, session: &SessionView, stream: &str, data: &[u8]) -> bool {
        if stream != CLIPBOARD_STREAM || session.remote_id.is_empty() {
            return false;
        }
        let Some(view) = self.state.view() else {
            return false;
        };
        if view.token != session.token {
            return false;
        }
        self.state
            .session
            .lock()
            .map(|session| session.send_native_clipboard(data))
            .unwrap_or(false)
    }

    fn is_authorized_controller(&self, _remote_id: &str) -> bool {
        false
    }

    fn controller_events(&self, _remote_id: &str) -> Option<EventToken> {
        None
    }

    fn data_allowed(&self, _events: EventToken) -> bool {
        true
    }

    fn connected_controllers(&self) -> Vec<String> {
        Vec::new()
    }

    fn find_remote_session(&self, remote_id: &str) -> Option<SessionView> {
        self.state.view().filter(|view| view.remote_id == remote_id)
    }

    fn remote_sessions(&self) -> Vec<SessionView> {
        self.state.view().into_iter().collect()
    }

    fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>> {
        let identity = self.state.identity.lock().ok()?;
        (identity.token != 0 && events == EventToken(identity.token))
            .then(|| Arc::clone(&self.state.channels))
    }

    fn set_device_sync_enabled(
        &self,
        _device_preference_key: &str,
        _enabled: bool,
    ) -> Vec<(String, u64)> {
        // Clipboard sync is a global setting in the desktop window.
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (Arc<ViewerState>, ViewerClipboard) {
        let state = Arc::new(ViewerState::new(Arc::new(Mutex::new(
            ControllerSession::new(),
        ))));
        (Arc::clone(&state), ViewerClipboard::new(state))
    }

    #[test]
    fn the_view_tracks_focus_control_and_connection() {
        let (state, host) = host();
        assert!(host.remote_sessions().is_empty());

        state.started("123456789", 7);
        state.set_sync_enabled(true);
        state.update(false, false, false);
        let view = host.find_remote_session("123456789").expect("view");
        assert_eq!(view.token, 7);
        assert!(view.events.is_some());
        assert!(!view.connected_viewer());
        assert!(!view.can_sync_clipboard());

        state.update(true, true, true);
        state.set_focused(true);
        let view = host.find_remote_session("123456789").expect("view");
        assert!(view.connected_viewer());
        assert!(view.can_sync_clipboard());
        assert!(view.control_mouse);
        assert!(!view.view_only);

        state.stopped();
        assert!(host.remote_sessions().is_empty());
    }

    #[test]
    fn clipboard_text_is_only_granted_to_the_current_token() {
        let (state, host) = host();
        state.started("123456789", 7);
        assert!(host.clipboard_text(EventToken(7)).is_some());
        assert!(host.clipboard_text(EventToken(8)).is_none());
        state.stopped();
        assert!(host.clipboard_text(EventToken(7)).is_none());
    }

    #[test]
    fn viewer_data_requires_the_active_session() {
        let (state, host) = host();
        state.started("123456789", 7);
        let view = host.find_remote_session("123456789").expect("view");
        // The session is not connected, so it refuses to send.
        assert!(!host.send_viewer_data(&view, CLIPBOARD_STREAM, b"x"));
        assert!(!host.send_viewer_data(&view, "other", b"x"));
        state.stopped();
        assert!(!host.send_viewer_data(&view, CLIPBOARD_STREAM, b"x"));
    }

    #[test]
    fn controller_side_hooks_are_inert() {
        let (_, host) = host();
        assert!(!host.is_authorized_controller("peer"));
        assert!(host.connected_controllers().is_empty());
        assert!(!host.send_controller_data("peer", "control", b"x"));
        assert!(host.controller_events("peer").is_none());
    }
}
