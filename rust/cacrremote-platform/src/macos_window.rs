//! macOS window presentation helpers.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationPresentationOptions};

/// Keeps the menu bar and Dock hidden while a remote session is fullscreen.
/// AppKit requires `FullScreen` to accompany the auto-hide flags; passing
/// `Default` restores the normal reveal-at-edge behaviour.
pub fn set_immersive_fullscreen(immersive: bool) {
    let Some(marker) = MainThreadMarker::new() else {
        return;
    };
    let application = NSApplication::sharedApplication(marker);
    let options = if immersive {
        NSApplicationPresentationOptions::FullScreen
            | NSApplicationPresentationOptions::AutoHideDock
            | NSApplicationPresentationOptions::AutoHideMenuBar
    } else {
        NSApplicationPresentationOptions::Default
    };
    application.setPresentationOptions(options);
}
