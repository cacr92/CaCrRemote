//! Clipboard glue between the Tauri host loop and [`ClipboardController`].
//!
//! The desktop window hosts controllers only (viewer sessions arrive with the
//! remote-control window unit), so [`HostClipboard`] exposes the controller
//! side of the runtime: one event token and one text-channel set per connected
//! controller. The platform clipboard is polled; the macOS pasteboard and
//! Windows clipboard backends live in `cacrremote-platform`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "macos")]
use cacrremote_core::clipboard_controller::FileOfferError;
use cacrremote_core::clipboard_controller::{
    ClipboardBackend, ClipboardHost, EventToken, SessionView,
};
#[cfg(target_os = "macos")]
use cacrremote_core::clipboard_file_transfer::ClipboardFilePromise;
use cacrremote_core::clipboard_text_channels::ClipboardTextChannels;
use cacrremote_minirtc::Peer;

struct ControllerEntry {
    remote: String,
    token: u64,
    channels: Arc<ClipboardTextChannels>,
}

/// Connected controllers and the clipboard channel identities they own.
#[derive(Default)]
pub struct ClipboardState {
    controllers: Mutex<Vec<ControllerEntry>>,
    next_token: AtomicU64,
}

impl ClipboardState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a controller after its connection is established.
    pub fn connected(&self, remote: &str) {
        let Ok(mut controllers) = self.controllers.lock() else {
            return;
        };
        if controllers.iter().any(|entry| entry.remote == remote) {
            return;
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed) + 1;
        controllers.push(ControllerEntry {
            remote: remote.to_string(),
            token,
            channels: Arc::new(ClipboardTextChannels::new()),
        });
    }

    pub fn disconnected(&self, remote: &str) {
        if let Ok(mut controllers) = self.controllers.lock() {
            controllers.retain(|entry| entry.remote != remote);
        }
    }

    pub fn token(&self, remote: &str) -> Option<EventToken> {
        let controllers = self.controllers.lock().ok()?;
        controllers
            .iter()
            .find(|entry| entry.remote == remote)
            .map(|entry| EventToken(entry.token))
    }

    pub fn is_connected(&self, remote: &str) -> bool {
        self.controllers
            .lock()
            .map(|controllers| controllers.iter().any(|entry| entry.remote == remote))
            .unwrap_or(false)
    }

    fn token_connected(&self, token: u64) -> bool {
        self.controllers
            .lock()
            .map(|controllers| controllers.iter().any(|entry| entry.token == token))
            .unwrap_or(false)
    }

    pub fn connected_controllers(&self) -> Vec<String> {
        self.controllers
            .lock()
            .map(|controllers| {
                controllers
                    .iter()
                    .map(|entry| entry.remote.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn channels(&self, token: u64) -> Option<Arc<ClipboardTextChannels>> {
        let controllers = self.controllers.lock().ok()?;
        controllers
            .iter()
            .find(|entry| entry.token == token)
            .map(|entry| Arc::clone(&entry.channels))
    }

    /// Records whether a controller accepts chunked clipboard text, from its
    /// host-information announcement.
    pub fn set_support(&self, remote: &str, supported: bool) {
        let channels = self.controllers.lock().ok().and_then(|controllers| {
            controllers
                .iter()
                .find(|entry| entry.remote == remote)
                .map(|entry| Arc::clone(&entry.channels))
        });
        if let Some(channels) = channels {
            channels.set_support(remote, supported);
        }
    }
}

/// Runtime side of the clipboard controller for a controlled-host session.
pub struct HostClipboard {
    state: Arc<ClipboardState>,
    peer: Arc<Mutex<Option<Peer>>>,
}

impl HostClipboard {
    pub fn new(state: Arc<ClipboardState>, peer: Arc<Mutex<Option<Peer>>>) -> Self {
        Self { state, peer }
    }
}

impl ClipboardHost for HostClipboard {
    fn send_controller_data(&self, remote_id: &str, stream: &str, data: &[u8]) -> bool {
        if !self.state.is_connected(remote_id) {
            return false;
        }
        let Ok(peer) = self.peer.lock() else {
            return false;
        };
        peer.as_ref()
            .is_some_and(|peer| peer.send_reliable(stream, data))
    }

    fn send_viewer_data(&self, _session: &SessionView, _stream: &str, _data: &[u8]) -> bool {
        // Viewer sessions arrive with the remote-control window unit.
        false
    }

    fn is_authorized_controller(&self, remote_id: &str) -> bool {
        self.state.is_connected(remote_id)
    }

    fn controller_events(&self, remote_id: &str) -> Option<EventToken> {
        self.state.token(remote_id)
    }

    fn data_allowed(&self, events: EventToken) -> bool {
        self.state.channels(events.0).is_some() && self.state.token_connected(events.0)
    }

    fn connected_controllers(&self) -> Vec<String> {
        self.state.connected_controllers()
    }

    fn find_remote_session(&self, _remote_id: &str) -> Option<SessionView> {
        None
    }

    fn remote_sessions(&self) -> Vec<SessionView> {
        Vec::new()
    }

    fn clipboard_text(&self, events: EventToken) -> Option<Arc<ClipboardTextChannels>> {
        self.state.channels(events.0)
    }

    fn set_device_sync_enabled(
        &self,
        _device_preference_key: &str,
        _enabled: bool,
    ) -> Vec<(String, u64)> {
        Vec::new()
    }
}

/// The local OS clipboard used by the host loop.
pub struct PlatformClipboard;

/// Adapts the shared file promise to the platform offer traits.
#[cfg(any(target_os = "macos", target_os = "windows"))]
struct PromiseBatch(Arc<cacrremote_core::clipboard_file_transfer::PromiseFiles>);

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl cacrremote_platform::file_offer::FileBatch for PromiseBatch {
    fn paths(&self) -> Vec<String> {
        self.0.paths()
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct PromiseOffer(Arc<cacrremote_core::clipboard_file_transfer::ClipboardFilePromise>);

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl cacrremote_platform::file_offer::FileOfferTarget for PromiseOffer {
    fn fingerprint(&self) -> u64 {
        Arc::as_ptr(&self.0) as u64
    }

    fn valid(&self) -> bool {
        self.0.valid()
    }

    fn request(&self) -> bool {
        self.0.request()
    }

    fn entries(&self) -> Vec<(String, u64)> {
        self.0
            .entries()
            .iter()
            .map(|entry| (entry.name.clone(), entry.size))
            .collect()
    }

    fn wait_files(&self) -> Option<Box<dyn cacrremote_platform::file_offer::FileBatch>> {
        self.0.wait().map(|files| {
            Box::new(PromiseBatch(files)) as Box<dyn cacrremote_platform::file_offer::FileBatch>
        })
    }

    fn fail(&self) {
        self.0.fail();
    }
}

#[cfg(target_os = "macos")]
impl ClipboardBackend for PlatformClipboard {
    fn change_count(&self) -> u64 {
        cacrremote_platform::macos_clipboard::change_count()
    }

    fn files_supported(&self) -> bool {
        true
    }

    fn get_files(&self) -> Option<Vec<String>> {
        cacrremote_platform::macos_clipboard::get_files()
    }

    fn read_text(&self) -> Option<String> {
        Some(cacrremote_platform::macos_clipboard::get_text())
    }

    fn set_text(&self, text: &str) -> bool {
        cacrremote_platform::macos_clipboard::set_text(text)
    }

    fn owns_file_offer(&self, offer: &Arc<ClipboardFilePromise>) -> bool {
        cacrremote_platform::macos_file_offer::owns_file_offer(Arc::as_ptr(offer) as u64)
    }

    fn set_file_offer(&self, offer: Arc<ClipboardFilePromise>) -> Result<(), FileOfferError> {
        if offer.entries().is_empty() {
            return Err(FileOfferError::PublishFailed);
        }
        if cacrremote_platform::macos_file_offer::set_file_offer(Arc::new(PromiseOffer(offer))) {
            Ok(())
        } else {
            Err(FileOfferError::PublishFailed)
        }
    }

    fn clear_file_offer(&self) {
        cacrremote_platform::macos_file_offer::clear_file_offer();
    }
}

#[cfg(target_os = "windows")]
impl ClipboardBackend for PlatformClipboard {
    fn change_count(&self) -> u64 {
        cacrremote_platform::windows_clipboard::change_count()
    }

    fn files_supported(&self) -> bool {
        true
    }

    fn get_files(&self) -> Option<Vec<String>> {
        cacrremote_platform::windows_file_offer::get_files()
    }

    fn read_text(&self) -> Option<String> {
        cacrremote_platform::windows_clipboard::read_text()
    }

    fn set_text(&self, text: &str) -> bool {
        cacrremote_platform::windows_clipboard::set_text(text)
    }

    fn owns_file_offer(&self, offer: &Arc<ClipboardFilePromise>) -> bool {
        cacrremote_platform::windows_file_offer::owns_file_offer(Arc::as_ptr(offer) as u64)
    }

    fn set_file_offer(&self, offer: Arc<ClipboardFilePromise>) -> Result<(), FileOfferError> {
        if offer.entries().is_empty() {
            return Err(FileOfferError::PublishFailed);
        }
        if cacrremote_platform::windows_file_offer::set_file_offer(Arc::new(PromiseOffer(offer))) {
            Ok(())
        } else {
            Err(FileOfferError::PublishFailed)
        }
    }

    fn clear_file_offer(&self) {
        cacrremote_platform::windows_file_offer::clear_file_offer();
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl ClipboardBackend for PlatformClipboard {
    fn read_text(&self) -> Option<String> {
        Some(String::new())
    }

    fn set_text(&self, _text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controllers_get_stable_tokens_until_disconnect() {
        let state = ClipboardState::new();
        state.connected("peer");
        let token = state.token("peer").expect("token");
        assert!(state.is_connected("peer"));
        assert!(state.token_connected(token.0));
        assert_eq!(state.connected_controllers(), vec!["peer".to_string()]);
        assert!(state.channels(token.0).is_some());

        state.disconnected("peer");
        assert!(!state.is_connected("peer"));
        assert!(state.token("peer").is_none());
        assert!(!state.token_connected(token.0));
        assert!(state.connected_controllers().is_empty());

        // A reconnect gets a fresh token, so stale callbacks are rejected.
        state.connected("peer");
        assert_ne!(state.token("peer"), Some(token));
    }

    #[test]
    fn duplicate_connections_keep_one_entry() {
        let state = ClipboardState::new();
        state.connected("peer");
        let token = state.token("peer");
        state.connected("peer");
        assert_eq!(state.token("peer"), token);
        assert_eq!(state.connected_controllers().len(), 1);
    }
}
