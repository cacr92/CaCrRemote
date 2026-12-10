//! macOS privacy screen backend, from
//! `macos/privacy/{privacy_backend_mac,privacy_cover_view,privacy_cursor_mac}.mm`.
//!
//! Covers every display with a non-activating panel, hides the local cursor
//! and blocks physical input through a HID event tap on the controller thread's
//! run loop. AppKit work is handed to the process main thread through
//! [`MainThreadDispatcher`]; the controller thread only reads plain state.
//!
//! The cover layout and capture exclusion follow the ScreenCaptureKit path:
//! the panel list is published to the shared [`MacPrivacyCapture`], and the
//! capture side applies the new filter revision. The capture loop checks the
//! revision per frame (the original posts a notification instead), which is
//! equivalent while a privacy stream is delivering frames.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{
    define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message,
};
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing, NSAttributedStringNSStringDrawing,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor, NSCompositingOperation,
    NSCursor, NSEvent, NSFont, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageHintInterpolation, NSImageInterpolation, NSImageScaling, NSImageView, NSLineBreakMode,
    NSMutableParagraphStyle, NSPanel, NSParagraphStyleAttributeName, NSScreen,
    NSStringDrawingOptions, NSTextAlignment, NSView, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{
    kCFBooleanTrue, kCFRunLoopDefaultMode, CFBoolean, CFDictionary, CFMachPort, CFRunLoop,
    CFRunLoopSource, CFRunLoopSourceContext, CFString, CGPoint, CGRect, CGSize,
};
#[expect(
    deprecated,
    reason = "CGCursorIsVisible is the probe the native backend uses"
)]
use objc2_core_graphics::CGCursorIsVisible;
use objc2_core_graphics::{
    kCGWindowIsOnscreen, CGDirectDisplayID, CGDisplayBounds, CGDisplayHideCursor,
    CGDisplayShowCursor, CGError, CGEvent, CGEventField, CGEventFlags, CGEventMask,
    CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
    CGGetActiveDisplayList, CGMainDisplayID, CGPreflightScreenCaptureAccess, CGWindowLevelForKey,
    CGWindowLevelKey, CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::{
    NSBundle, NSDictionary, NSFileManager, NSNumber, NSOperatingSystemVersion, NSProcessInfo,
    NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSZeroRect,
};

use crate::privacy_controller::{
    PrivacyBackend, PrivacyCapabilities, PrivacyHealth, PrivacyScreenText,
};

use crate::macos_input::INJECTED_EVENT_MARKER;
use crate::macos_privacy_capture::MacPrivacyCapture;
use crate::macos_privacy_display::{session_on_console, MacPrivacyDisplayOff};

/// Keycode of Escape; Control+Option+Shift+Escape unlocks locally.
const ESCAPE_KEYCODE: i64 = 53;
const MEDIA_KEY_EVENT_TYPE: u32 = 14; // NX_SYSDEFINED.

// SAFETY: ApplicationServices always provides this; it reads the process's
// accessibility TCC state and has no arguments.
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

// SAFETY: CoreFoundation is linked by every AppKit process.
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(value: *const c_void);
}

/// Runs a task on the AppKit main thread (the Tauri event loop). Tasks must
/// not block waiting for the controller thread.
pub trait MainThreadDispatcher: Send + Sync {
    fn run_on_main(&self, task: Box<dyn FnOnce() + Send>);
}

/// AppKit handles; only ever touched inside main-thread tasks.
struct MainThreadOnlyState<T>(T);

// SAFETY: the wrapped value is created, used and dropped exclusively inside
// tasks the dispatcher runs on the AppKit main thread. The surrounding mutex
// serializes those tasks with the controller thread, which never looks inside.
unsafe impl<T> Send for MainThreadOnlyState<T> {}

define_class!(
    // Covers and the cursor sprite never take keyboard focus.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "CaCrRemotePrivacyPanel"]
    struct PrivacyPanel;

    impl PrivacyPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

impl PrivacyPanel {
    fn make(
        mtm: MainThreadMarker,
        frame: CGRect,
        level: objc2_app_kit::NSWindowLevel,
        opaque: bool,
        background: &NSColor,
    ) -> Retained<Self> {
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: allocating and initializing a fresh panel on the main thread.
        let panel: Retained<Self> = unsafe {
            msg_send![
                Self::alloc(mtm),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        // SAFETY: the panel setting cannot invalidate the object.
        unsafe {
            panel.setReleasedWhenClosed(false);
        }
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(opaque);
        panel.setBackgroundColor(Some(background));
        panel.setHasShadow(false);
        panel.setIgnoresMouseEvents(true);
        panel.setLevel(level);
        panel.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::None);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // Exclusion is explicit in ScreenCaptureKit; SharingNone can also hide
        // the window from discovery.
        panel.setSharingType(NSWindowSharingType::ReadOnly);
        panel
    }
}

struct CoverIvars {
    logo: Mutex<Option<Retained<NSImage>>>,
    hint: Mutex<Retained<NSString>>,
    allow_local_unlock: AtomicBool,
    black_screen: AtomicBool,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CaCrRemotePrivacyCoverView"]
    #[ivars = CoverIvars]
    struct PrivacyCoverView;

    impl PrivacyCoverView {
        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: CGRect) {
            self.draw();
        }
    }
);

impl PrivacyCoverView {
    fn new(
        mtm: MainThreadMarker,
        frame: CGRect,
        hint: &NSString,
        allow_local_unlock: bool,
        black_screen: bool,
    ) -> Option<Retained<Self>> {
        let this = Self::alloc(mtm).set_ivars(CoverIvars {
            logo: Mutex::new(None),
            hint: Mutex::new(hint.retain()),
            allow_local_unlock: AtomicBool::new(allow_local_unlock),
            black_screen: AtomicBool::new(black_screen),
        });
        // SAFETY: fresh allocation initialized with its ivars.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        if !view.update(hint, allow_local_unlock, black_screen) {
            return None;
        }
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        Some(view)
    }

    fn update(&self, hint: &NSString, allow_local_unlock: bool, black_screen: bool) -> bool {
        let ivars = self.ivars();
        if !black_screen {
            let mut logo = ivars
                .logo
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if logo.is_none() {
                *logo = load_privacy_logo();
                if logo.is_none() {
                    return false;
                }
            }
        }
        *ivars
            .hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hint.retain();
        ivars
            .allow_local_unlock
            .store(allow_local_unlock, Ordering::Relaxed);
        ivars.black_screen.store(black_screen, Ordering::Relaxed);
        self.setNeedsDisplay(true);
        true
    }

    fn draw(&self) {
        let bounds = self.bounds();
        NSColor::blackColor().setFill();
        objc2_app_kit::NSRectFill(bounds);
        let ivars = self.ivars();
        if ivars.black_screen.load(Ordering::Relaxed) {
            return;
        }
        let width = bounds.size.width;
        let height = bounds.size.height;
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        // Match the Windows cover's sizes, colors and bottom-left alignment.
        let scale = 1.0f64.min(width / 960.0).min(height / 280.0);
        let margin = 32.0 * scale;
        let brand_gap = 8.0 * scale;
        let brand = attributed_text(
            &NSString::from_str(" CaCrRemote 远程控制中"),
            29.0 * scale,
            // SAFETY: font weight constants are immutable framework globals.
            unsafe { NSFontWeightSemibold },
            &NSColor::whiteColor(),
            NSTextAlignment(2),
        );
        let logo_size = 60.0 * scale;
        let brand_text_width = brand.size().width.ceil();
        let brand_text_height = brand.size().height.ceil();
        // Keep the corner branding fixed when local unlocking is toggled.
        let brand_bottom = height - margin;
        let logo_top = brand_bottom - logo_size;
        if let Some(logo) = ivars
            .logo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let number = NSNumber::numberWithUnsignedInteger(NSImageInterpolation::High.0);
            let number: &AnyObject = &number;
            let hints = NSDictionary::from_slices(
                // SAFETY: immutable framework constant.
                &[unsafe { NSImageHintInterpolation }],
                &[number],
            );
            // SAFETY: the destination rect and image are valid on this thread,
            // and NSZeroRect is an immutable framework constant.
            unsafe {
                logo.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                    CGRect::new(
                        CGPoint::new(margin, logo_top),
                        CGSize::new(logo_size, logo_size),
                    ),
                    NSZeroRect,
                    NSCompositingOperation::SourceOver,
                    1.0,
                    true,
                    Some(&hints),
                );
            }
        }
        let text_left = margin + logo_size + brand_gap;
        brand.drawWithRect_options_context(
            CGRect::new(
                CGPoint::new(text_left, brand_bottom - brand_text_height),
                CGSize::new(brand_text_width, brand_text_height),
            ),
            TEXT_OPTIONS,
            None,
        );
        if !ivars.allow_local_unlock.load(Ordering::Relaxed) {
            return;
        }
        let hint = ivars
            .hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        draw_unlock_instructions(
            &hint,
            bounds.size,
            scale,
            brand_bottom - logo_size.max(brand_text_height),
        );
    }
}

const TEXT_OPTIONS: NSStringDrawingOptions = NSStringDrawingOptions(
    NSStringDrawingOptions::UsesLineFragmentOrigin.0 | NSStringDrawingOptions::UsesFontLeading.0,
);

fn attributed_text(
    value: &NSString,
    size: f64,
    weight: f64,
    color: &NSColor,
    alignment: NSTextAlignment,
) -> Retained<objc2_foundation::NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    paragraph.setAlignment(alignment);
    let font = NSFont::systemFontOfSize_weight(size, weight);
    let font: &AnyObject = &font;
    let color: &AnyObject = color;
    let paragraph: &AnyObject = &paragraph;
    let attributes = NSDictionary::from_slices(
        // SAFETY: immutable AppKit attribute keys.
        &unsafe {
            [
                objc2_app_kit::NSFontAttributeName,
                objc2_app_kit::NSForegroundColorAttributeName,
                NSParagraphStyleAttributeName,
            ]
        },
        &[font, color, paragraph],
    );
    // SAFETY: a fresh attributed string with a valid attributes dictionary.
    unsafe {
        objc2_foundation::NSAttributedString::initWithString_attributes(
            objc2_foundation::NSAttributedString::alloc(),
            value,
            Some(&attributes),
        )
    }
}

fn text_height(text: &objc2_foundation::NSAttributedString, width: f64) -> f64 {
    text.boundingRectWithSize_options_context(CGSize::new(width, f64::MAX), TEXT_OPTIONS, None)
        .size
        .height
        .ceil()
}

fn draw_unlock_instructions(value: &NSString, size: CGSize, scale: f64, brand_top: f64) {
    let foreground = NSColor::colorWithSRGBRed_green_blue_alpha(
        229.0 / 255.0,
        233.0 / 255.0,
        240.0 / 255.0,
        1.0,
    );
    let muted = NSColor::colorWithSRGBRed_green_blue_alpha(
        166.0 / 255.0,
        174.0 / 255.0,
        186.0 / 255.0,
        1.0,
    );
    let hint = attributed_text(
        value,
        17.0 * scale,
        unsafe {
            // SAFETY: immutable framework constant.
            NSFontWeightRegular
        },
        &muted,
        NSTextAlignment(2),
    );
    let plus = attributed_text(
        &NSString::from_str("+"),
        16.0 * scale,
        unsafe { NSFontWeightRegular },
        &muted,
        NSTextAlignment::Left,
    );
    let text_width = 420.0 * scale;
    let hint_height = text_height(&hint, text_width);
    let key_height = 44.0 * scale;
    let key_gap = 28.0 * scale;
    let line_gap = 16.0 * scale;
    let keys = ["Control", "Option", "Shift", "Esc"];
    let mut labels = Vec::new();
    let mut widths = [0.0f64; 4];
    let mut row_width = key_gap * (keys.len() as f64 - 1.0);
    for (index, key) in keys.iter().enumerate() {
        let label = attributed_text(
            &NSString::from_str(key),
            16.0 * scale,
            unsafe { NSFontWeightSemibold },
            &foreground,
            NSTextAlignment::Left,
        );
        widths[index] = (48.0 * scale).max(label.size().width.ceil() + 28.0 * scale);
        row_width += widths[index];
        labels.push(label);
    }
    let content_height = hint_height + line_gap + key_height;
    // Center independently of the footer, leaving room on short displays.
    let top = (32.0 * scale)
        .max(((size.height - content_height) / 2.0).min(brand_top - 32.0 * scale - content_height));
    hint.drawWithRect_options_context(
        CGRect::new(
            CGPoint::new((size.width - text_width) / 2.0, top),
            CGSize::new(text_width, hint_height),
        ),
        TEXT_OPTIONS,
        None,
    );
    let key_top = top + hint_height + line_gap;
    let mut left = (size.width - row_width) / 2.0;
    for (index, label) in labels.iter().enumerate() {
        let bounds = CGRect::new(
            CGPoint::new(left, key_top),
            CGSize::new(widths[index], key_height),
        );
        let key = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            objc2_foundation::NSInsetRect(bounds, scale / 2.0, scale / 2.0),
            8.0 * scale,
            8.0 * scale,
        );
        NSColor::colorWithSRGBRed_green_blue_alpha(16.0 / 255.0, 19.0 / 255.0, 24.0 / 255.0, 1.0)
            .setFill();
        key.fill();
        NSColor::colorWithSRGBRed_green_blue_alpha(52.0 / 255.0, 58.0 / 255.0, 68.0 / 255.0, 1.0)
            .setStroke();
        key.setLineWidth(scale);
        key.stroke();
        label.drawAtPoint(CGPoint::new(
            left + (widths[index] - label.size().width) / 2.0,
            key_top + (key_height - label.size().height) / 2.0,
        ));
        left += widths[index];
        if index + 1 < keys.len() {
            plus.drawAtPoint(CGPoint::new(
                left + (key_gap - plus.size().width) / 2.0,
                key_top + (key_height - plus.size().height) / 2.0,
            ));
            left += key_gap;
        }
    }
}

fn load_privacy_logo() -> Option<Retained<NSImage>> {
    let bundle = NSBundle::mainBundle();
    // The macOS installer currently packages the icon as "crossedesk.icns".
    for name in ["cacrremote", "crossedesk"] {
        let path = bundle.pathForResource_ofType(
            Some(&NSString::from_str(name)),
            Some(&NSString::from_str("icns")),
        );
        if let Some(path) = path {
            if let Some(image) = NSImage::initWithContentsOfFile(NSImage::alloc(), &path) {
                if image.isValid() {
                    return Some(image);
                }
            }
        }
    }
    // Support unbundled development builds without embedding a source path.
    let resource = NSString::from_str("apps/desktop/resources/macos/cacrremote.icns");
    let mut paths = vec![NSFileManager::defaultManager()
        .currentDirectoryPath()
        .stringByAppendingPathComponent(&resource)];
    let mut directory = bundle
        .executablePath()
        .map(|path| path.stringByDeletingLastPathComponent());
    for _ in 0..=4 {
        let Some(current) = directory else {
            break;
        };
        if current.is_empty() {
            break;
        }
        paths.push(current.stringByAppendingPathComponent(&resource));
        directory = Some(current.stringByDeletingLastPathComponent());
    }
    for path in &paths {
        let path = path.stringByStandardizingPath();
        if let Some(image) = NSImage::initWithContentsOfFile(NSImage::alloc(), &path) {
            if image.isValid() {
                return Some(image);
            }
        }
    }
    None
}

type CgsConnection = unsafe extern "C" fn() -> i32;
type CgsCopy = unsafe extern "C" fn(i32, i32, *const CFString, *mut *const c_void) -> CGError;
type CgsSet = unsafe extern "C" fn(i32, i32, *const CFString, *const c_void) -> CGError;

struct CursorApi {
    connection: CgsConnection,
    copy: CgsCopy,
    set: CgsSet,
}

fn cursor_api() -> Option<&'static CursorApi> {
    use std::sync::OnceLock;
    static API: OnceLock<Option<CursorApi>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: these private WindowServer entry points have these shapes.
        unsafe {
            let connection = libc::dlsym(libc::RTLD_DEFAULT, c"CGSMainConnectionID".as_ptr());
            let copy = libc::dlsym(libc::RTLD_DEFAULT, c"CGSCopyConnectionProperty".as_ptr());
            let set = libc::dlsym(libc::RTLD_DEFAULT, c"CGSConfigureDisplayEnabled".as_ptr());
            let _ = set;
            let set = libc::dlsym(libc::RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr());
            if connection.is_null() || copy.is_null() || set.is_null() {
                return None;
            }
            Some(CursorApi {
                connection: std::mem::transmute::<*mut c_void, CgsConnection>(connection),
                copy: std::mem::transmute::<*mut c_void, CgsCopy>(copy),
                set: std::mem::transmute::<*mut c_void, CgsSet>(set),
            })
        }
    })
    .as_ref()
}

static HIDDEN_BY_PRIVACY: AtomicBool = AtomicBool::new(false);

pub fn is_mac_privacy_cursor_hidden() -> bool {
    HIDDEN_BY_PRIVACY.load(Ordering::Relaxed)
}

#[derive(Default)]
struct PrivacyCursor {
    connection: i32,
    previous_background: bool,
    background_changed: bool,
    hide_outstanding: bool,
    visible_ticks: u32,
    healthy: bool,
    timer: Option<Retained<NSTimer>>,
    panel: Option<Retained<PrivacyPanel>>,
    view: Option<Retained<NSImageView>>,
}

impl PrivacyCursor {
    fn supported() -> bool {
        cursor_api().is_some()
    }

    fn prepare(&mut self, mtm: MainThreadMarker) -> bool {
        if self.panel.is_some() {
            return true;
        }
        if !Self::supported() {
            return false;
        }
        let level = CGWindowLevelForKey(CGWindowLevelKey::ScreenSaverWindowLevelKey) as isize;
        let panel = PrivacyPanel::make(
            mtm,
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(32.0, 32.0)),
            level,
            false,
            &NSColor::clearColor(),
        );
        let Some(content) = panel.contentView() else {
            return false;
        };
        // SAFETY: a fresh image view initialized on the main thread.
        let view: Retained<NSImageView> =
            unsafe { msg_send![NSImageView::alloc(mtm), initWithFrame: content.bounds()] };
        view.setImageScaling(NSImageScaling::ScaleNone);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        panel.setContentView(Some(&view));
        panel.setAlphaValue(0.0);
        self.view = Some(view);
        self.panel = Some(panel);
        self.update_image();
        if let Some(panel) = &self.panel {
            panel.orderFrontRegardless();
            if panel.windowNumber() > 0 {
                return true;
            }
        }
        self.restore();
        false
    }

    fn hide(&mut self, mtm: MainThreadMarker, state: Weak<Mutex<WindowState>>) -> bool {
        if self.timer.is_some() {
            return true;
        }
        if !self.prepare(mtm) {
            return false;
        }
        let Some(api) = cursor_api() else {
            return false;
        };
        let key = CFString::from_str("SetsCursorInBackground");
        // SAFETY: the connection API returns a process-global connection.
        self.connection = unsafe { (api.connection)() };
        self.previous_background = false;
        let mut previous: *const c_void = ptr::null();
        // SAFETY: the key and out pointer are valid for the call.
        if unsafe {
            (api.copy)(
                self.connection,
                self.connection,
                cfstring_ptr(&key),
                &mut previous,
            )
        } == CGError::Success
            && !previous.is_null()
        {
            // SAFETY: kCFBooleanTrue is the immortal boolean the framework emits.
            self.previous_background = unsafe { kCFBooleanTrue }
                .is_some_and(|value| previous == value as *const CFBoolean as *const c_void);
            // SAFETY: the copied value is owned by this process.
            unsafe { CFRelease(previous) };
        }
        // This connection-scoped property is also used by Deskflow.
        // SAFETY: kCFBooleanTrue is the immortal boolean the framework emits.
        let true_value = unsafe { kCFBooleanTrue }
            .map(|value| value as *const CFBoolean as *const c_void)
            .unwrap_or(ptr::null());
        if unsafe {
            (api.set)(
                self.connection,
                self.connection,
                cfstring_ptr(&key),
                true_value,
            )
        } != CGError::Success
        {
            return false;
        }
        self.background_changed = true;
        self.healthy = true;
        self.visible_ticks = 0;
        HIDDEN_BY_PRIVACY.store(true, Ordering::Relaxed);
        if !self.keep_hidden() {
            self.restore();
            return false;
        }
        self.update_image();
        if let Some(panel) = &self.panel {
            panel.setAlphaValue(1.0);
        }
        let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.cursor.0.healthy {
                state.cursor.0.healthy = state.cursor.0.keep_hidden();
            }
            state.cursor.0.update_image();
        });
        // SAFETY: the block only captures a weak handle to the state.
        let timer =
            unsafe { NSTimer::timerWithTimeInterval_repeats_block(1.0 / 60.0, true, &block) };
        // SAFETY: NSRunLoopCommonModes is an immutable framework constant.
        unsafe {
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
        self.timer = Some(timer);
        true
    }

    fn healthy(&self) -> bool {
        self.timer.is_some() && self.healthy
    }

    fn window_id(&self) -> u32 {
        self.panel
            .as_ref()
            .map(|panel| panel.windowNumber() as u32)
            .unwrap_or(0)
    }

    #[expect(
        deprecated,
        reason = "the native backend follows the system cursor sprite"
    )]
    fn update_image(&self) {
        let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
        let image = cursor.image();
        let size = image.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let (Some(panel), Some(view)) = (&self.panel, &self.view) else {
            return;
        };
        let point = NSEvent::mouseLocation();
        let hot_spot = cursor.hotSpot();
        panel.setFrame_display(
            CGRect::new(
                CGPoint::new(point.x - hot_spot.x, point.y - size.height + hot_spot.y),
                size,
            ),
            false,
        );
        view.setImage(Some(&image));
        panel.displayIfNeeded();
    }

    fn release_hide(&mut self) -> bool {
        if !self.hide_outstanding {
            return true;
        }
        if CGDisplayShowCursor(CGMainDisplayID()) != CGError::Success {
            return false;
        }
        self.hide_outstanding = false;
        true
    }

    #[expect(
        deprecated,
        reason = "CGCursorIsVisible is the probe the native backend uses"
    )]
    fn keep_hidden(&mut self) -> bool {
        if self.hide_outstanding && !CGCursorIsVisible() {
            self.visible_ticks = 0;
            return true;
        }
        // The Dock, menu bar and other system UI own the cursor while the
        // pointer is over them. Keep asking, less often after the first
        // attempts, until ownership returns; only a rejected request is a
        // fault.
        let previous_ticks = self.visible_ticks;
        self.visible_ticks = self.visible_ticks.wrapping_add(1);
        if previous_ticks >= 6 && self.visible_ticks % 6 != 0 {
            return true;
        }
        if !self.release_hide() {
            return false;
        }
        if CGDisplayHideCursor(CGMainDisplayID()) != CGError::Success {
            return false;
        }
        self.hide_outstanding = true;
        true
    }

    fn restore(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        if let Some(panel) = self.panel.take() {
            panel.orderOut(None);
            panel.close();
        }
        self.view = None;
        self.release_hide();
        HIDDEN_BY_PRIVACY.store(false, Ordering::Relaxed);
        if self.background_changed {
            if let Some(api) = cursor_api() {
                let key = CFString::from_str("SetsCursorInBackground");
                // SAFETY: kCFBoolean{True,False} are immortal framework values.
                let value = unsafe { kCFBooleanTrue }
                    .map(|value| value as *const CFBoolean as *const c_void)
                    .unwrap_or(ptr::null());
                let value = if self.previous_background {
                    value
                } else {
                    // SAFETY: the false boolean is likewise immortal.
                    unsafe { objc2_core_foundation::kCFBooleanFalse }
                        .map(|value| value as *const CFBoolean as *const c_void)
                        .unwrap_or(ptr::null())
                };
                // SAFETY: restoring the value read before privacy engaged.
                unsafe {
                    (api.set)(self.connection, self.connection, cfstring_ptr(&key), value);
                }
            }
            self.background_changed = false;
        }
    }
}

/// Borrows the CFString pointer for the private CGS APIs.
fn cfstring_ptr(key: &objc2_core_foundation::CFRetained<CFString>) -> *const CFString {
    objc2_core_foundation::CFRetained::as_ptr(key).as_ptr()
}

struct Monitor {
    id: CGDirectDisplayID,
    bounds: CGRect,
    frame: CGRect,
    cover: Retained<PrivacyPanel>,
    content: Retained<PrivacyCoverView>,
}

struct WindowState {
    monitors: MainThreadOnlyState<Vec<Monitor>>,
    recovered: bool,
    recovering: bool,
    covers_shown: bool,
    check_queued: bool,
    text: PrivacyScreenText,
    cursor: MainThreadOnlyState<PrivacyCursor>,
    topology_pending_since: Option<Instant>,
    failure: String,
    checked: Instant,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            monitors: MainThreadOnlyState(Vec::new()),
            recovered: true,
            recovering: false,
            covers_shown: false,
            check_queued: false,
            text: PrivacyScreenText::default(),
            cursor: MainThreadOnlyState(PrivacyCursor::default()),
            topology_pending_since: None,
            failure: String::new(),
            checked: Instant::now(),
        }
    }
}

fn sync_privacy_displays(
    state: &mut WindowState,
    capture: &Mutex<MacPrivacyCapture>,
    mtm: MainThreadMarker,
) {
    // AppKit can briefly have no screens during a mode change. Keep the old
    // panels until the new desktop is known; health checks bound this wait.
    let screens = NSScreen::screens(mtm);
    if screens.count() == 0 {
        return;
    }
    let mut windows_changed = false;
    let mut ids: Vec<CGDirectDisplayID> = Vec::new();
    for screen in screens.iter() {
        let description = screen.deviceDescription();
        let key = NSString::from_str("NSScreenNumber");
        // SAFETY: NSScreenNumber is documented to hold an NSNumber.
        let Some(number) = (unsafe { description.objectForKey_unchecked(&key) }) else {
            continue;
        };
        // SAFETY: the description value for NSScreenNumber is an NSNumber.
        let id: u32 = unsafe { msg_send![number, unsignedIntValue] };
        ids.push(id);
        let bounds = CGDisplayBounds(id);
        let frame = screen.frame();
        if let Some(existing) = state.monitors.0.iter_mut().find(|monitor| monitor.id == id) {
            if !objc2_foundation::NSEqualRects(existing.frame, frame) || existing.bounds != bounds {
                existing.cover.setFrame_display(frame, true);
                existing.frame = frame;
                existing.bounds = bounds;
            }
            continue;
        }
        let text = &state.text;
        let hint = if text.allow_local_unlock {
            &text.unlock_hint
        } else {
            &text.locked_hint
        };
        let hint = NSString::from_str(hint);
        let frame_size = frame.size;
        let Some(content) = PrivacyCoverView::new(
            mtm,
            CGRect::new(CGPoint::new(0.0, 0.0), frame_size),
            &hint,
            text.allow_local_unlock,
            text.black_screen,
        ) else {
            state.failure = "Could not load the CaCrRemote privacy screen logo".into();
            return;
        };
        // Cover high-level input method panels while keeping the system
        // cursor plane above the cover.
        let level = CGWindowLevelForKey(CGWindowLevelKey::CursorWindowLevelKey) as isize - 1;
        let cover = PrivacyPanel::make(mtm, frame, level, true, &NSColor::blackColor());
        cover.setContentView(Some(&content));
        cover.setAlphaValue(if state.covers_shown { 1.0 } else { 0.0 });
        cover.orderFrontRegardless();
        state.monitors.0.push(Monitor {
            id,
            bounds,
            frame,
            cover,
            content,
        });
        windows_changed = true;
    }
    let before = state.monitors.0.len();
    state.monitors.0.retain(|monitor| {
        if ids.contains(&monitor.id) {
            true
        } else {
            monitor.cover.orderOut(None);
            monitor.cover.close();
            false
        }
    });
    if windows_changed || state.monitors.0.len() != before {
        let covers = state
            .monitors
            .0
            .iter()
            .map(|monitor| monitor.cover.windowNumber() as u32)
            .collect();
        if let Ok(mut capture) = capture.lock() {
            capture.publish_covers(covers, state.cursor.0.window_id(), 0, Instant::now());
        }
    }
}

fn coverage_failure(state: &mut WindowState) -> String {
    if !session_on_console() {
        return "macOS session is not on console; privacy screen unavailable".into();
    }
    let mut count = 0u32;
    // SAFETY: a null buffer asks only for the count.
    if unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) } != CGError::Success {
        return "No active macOS desktop; privacy screen unavailable".into();
    }
    let mut displays = vec![0u32; count as usize];
    if count > 0
        // SAFETY: the buffer has room for `count` displays.
        && unsafe { CGGetActiveDisplayList(count, displays.as_mut_ptr(), &mut count) }
            != CGError::Success
    {
        return "Cannot enumerate active macOS displays".into();
    }
    displays.truncate(count as usize);
    let settled = count > 0
        && state.monitors.0.len() == displays.len()
        && state.monitors.0.iter().all(|monitor| {
            displays.contains(&monitor.id) && CGDisplayBounds(monitor.id) == monitor.bounds
        });
    if !settled {
        // CoreGraphics and AppKit can report the same hotplug on different
        // ticks. Keep protecting the known displays while layouts converge.
        let now = Instant::now();
        let since = *state.topology_pending_since.get_or_insert(now);
        if now.duration_since(since) >= Duration::from_secs(3) {
            return "Privacy cover topology did not settle after a display change".into();
        }
        return String::new();
    }
    state.topology_pending_since = None;
    for monitor in &state.monitors.0 {
        if !monitor.cover.isVisible()
            || !monitor.cover.isOnActiveSpace()
            || !objc2_foundation::NSEqualRects(monitor.cover.frame(), monitor.frame)
            || monitor.cover.alphaValue() != 1.0
        {
            return "Privacy cover is not visible across the display".into();
        }
        // WindowServer must still have the cover on screen, even if another
        // window is in front of it.
        let window_number = monitor.cover.windowNumber() as u32;
        let windows =
            CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window_number);
        let onscreen = windows.is_some_and(|windows| {
            if windows.count() == 0 {
                return false;
            }
            // SAFETY: the first entry is a window info dictionary.
            let Some(dictionary) =
                (unsafe { (windows.value_at_index(0) as *const CFDictionary).as_ref() })
            else {
                return false;
            };
            // SAFETY: immutable CoreGraphics window keys and values.
            unsafe {
                let key = kCGWindowIsOnscreen as *const CFString as *const c_void;
                let value = dictionary.value(key);
                kCFBooleanTrue.is_some_and(|true_value| {
                    value == true_value as *const CFBoolean as *const c_void
                })
            }
        });
        if !onscreen {
            return "Privacy cover disappeared; privacy screen unavailable".into();
        }
    }
    String::new()
}

struct InputState {
    block_input: AtomicBool,
    allow_local_unlock: AtomicBool,
    emergency: AtomicBool,
    tap_failed: AtomicBool,
    tap: AtomicPtr<c_void>,
}

impl InputState {
    fn new() -> Self {
        Self {
            block_input: AtomicBool::new(false),
            allow_local_unlock: AtomicBool::new(true),
            emergency: AtomicBool::new(false),
            tap_failed: AtomicBool::new(false),
            tap: AtomicPtr::new(ptr::null_mut()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapAction {
    Pass,
    Block,
    Emergency,
}

struct TapFields {
    event_type: u32,
    flags: u64,
    keycode: i64,
    user_data: i64,
    source_pid: i32,
}

fn tap_decision(
    fields: &TapFields,
    own_pid: i32,
    injected_marker: i64,
    allow_local_unlock: bool,
    block_input: bool,
) -> TapAction {
    // Remote-injected events must reach the system; they are handled by the
    // remote session, not by the local user.
    if fields.user_data == injected_marker && fields.source_pid == own_pid {
        return TapAction::Pass;
    }
    let chord =
        CGEventFlags::MaskControl.0 | CGEventFlags::MaskAlternate.0 | CGEventFlags::MaskShift.0;
    if allow_local_unlock
        && fields.event_type == CGEventType::KeyDown.0
        && fields.flags & chord == chord
        && fields.keycode == ESCAPE_KEYCODE
    {
        return TapAction::Emergency;
    }
    if block_input {
        TapAction::Block
    } else {
        TapAction::Pass
    }
}

// SAFETY: called by CoreGraphics on the controller thread's run loop with the
// InputState pointer the backend keeps alive while the tap is installed.
unsafe extern "C-unwind" fn privacy_input_callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: NonNull<CGEvent>,
    context: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: the backend passes a live InputState for the tap's lifetime.
    let state = unsafe { &*(context as *const InputState) };
    if event_type == CGEventType::TapDisabledByTimeout
        || event_type == CGEventType::TapDisabledByUserInput
    {
        state.tap_failed.store(true, Ordering::Relaxed);
        // Keep the local recovery chord usable.
        let tap = state.tap.load(Ordering::Relaxed);
        if !tap.is_null() {
            // SAFETY: the backend keeps the mach port alive while the tap.
            CGEvent::tap_enable(unsafe { &*(tap as *const CFMachPort) }, true);
        }
        return event.as_ptr();
    }
    let fields = TapFields {
        event_type: event_type.0,
        // SAFETY: CoreGraphics passes a valid event for non-disabled types.
        flags: unsafe { CGEvent::flags(Some(event.as_ref())) }.0,
        keycode: unsafe {
            CGEvent::integer_value_field(Some(event.as_ref()), CGEventField::KeyboardEventKeycode)
        },
        user_data: unsafe {
            CGEvent::integer_value_field(Some(event.as_ref()), CGEventField::EventSourceUserData)
        },
        source_pid: unsafe {
            CGEvent::integer_value_field(
                Some(event.as_ref()),
                CGEventField::EventSourceUnixProcessID,
            ) as i32
        },
    };
    let action = tap_decision(
        &fields,
        std::process::id() as i32,
        INJECTED_EVENT_MARKER,
        state.allow_local_unlock.load(Ordering::Relaxed),
        state.block_input.load(Ordering::Relaxed),
    );
    match action {
        TapAction::Pass => event.as_ptr(),
        TapAction::Block => ptr::null_mut(),
        TapAction::Emergency => {
            state.emergency.store(true, Ordering::Relaxed);
            ptr::null_mut()
        }
    }
}

fn privacy_event_mask() -> CGEventMask {
    let types = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType(MEDIA_KEY_EVENT_TYPE), // NX_SYSDEFINED: media/brightness keys.
    ];
    types
        .iter()
        .fold(0, |mask, event_type| mask | (1u64 << event_type.0))
}

struct TapState {
    tap: Option<objc2_core_foundation::CFRetained<CFMachPort>>,
    source: Option<objc2_core_foundation::CFRetained<CFRunLoopSource>>,
}

// SAFETY: the tap and its run loop source are created, used and dropped on the
// controller thread; the mutex only provides interior mutability for `&self`.
unsafe impl Send for TapState {}

struct SharedWake {
    run_loop: objc2_core_foundation::CFRetained<CFRunLoop>,
    source: objc2_core_foundation::CFRetained<CFRunLoopSource>,
}

// SAFETY: CFRunLoopSourceSignal and CFRunLoopWakeUp are documented to be
// callable from any thread for a run loop owned elsewhere.
unsafe impl Send for SharedWake {}
unsafe impl Sync for SharedWake {}

pub struct MacPrivacyBackend {
    state: Arc<Mutex<WindowState>>,
    capture: Arc<Mutex<MacPrivacyCapture>>,
    dispatcher: Arc<dyn MainThreadDispatcher>,
    display_off: MacPrivacyDisplayOff,
    next_isolation_check: Mutex<Instant>,
    wake: SharedWake,
    tap: Mutex<TapState>,
    input: Arc<InputState>,
}

impl MacPrivacyBackend {
    pub fn new(
        capture: Arc<Mutex<MacPrivacyCapture>>,
        dispatcher: Arc<dyn MainThreadDispatcher>,
    ) -> Option<Arc<Self>> {
        let run_loop = CFRunLoop::current()?;
        // SAFETY: an all-zero context is the documented "no callbacks" source;
        // it only exists so wake() can interrupt wait_for_events.
        let mut context: CFRunLoopSourceContext = unsafe { std::mem::zeroed() };
        let source = unsafe { CFRunLoopSource::new(None, 0, &mut context) }?;
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        Some(Arc::new(Self {
            state: Arc::new(Mutex::new(WindowState::default())),
            capture,
            dispatcher,
            display_off: MacPrivacyDisplayOff::default(),
            next_isolation_check: Mutex::new(Instant::now()),
            wake: SharedWake { run_loop, source },
            tap: Mutex::new(TapState {
                tap: None,
                source: None,
            }),
            input: Arc::new(InputState::new()),
        }))
    }

    fn publish_covers(&self, windows: Vec<u32>, cursor_window: u32, target: u32) {
        self.capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .publish_covers(windows, cursor_window, target, Instant::now());
    }
}

fn text_hint(text: &PrivacyScreenText) -> Retained<NSString> {
    NSString::from_str(if text.allow_local_unlock {
        &text.unlock_hint
    } else {
        &text.locked_hint
    })
}

impl PrivacyBackend for MacPrivacyBackend {
    fn query_for_mode(&self, display_off: bool) -> PrivacyCapabilities {
        let supported = NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(
            NSOperatingSystemVersion {
                majorVersion: 14,
                minorVersion: 0,
                patchVersion: 0,
            },
        );
        if !supported {
            return PrivacyCapabilities {
                overlay: false,
                block_input: false,
                reason: "Privacy screen requires macOS 14 or newer".into(),
            };
        }
        if !CGPreflightScreenCaptureAccess() {
            return PrivacyCapabilities {
                overlay: false,
                block_input: false,
                reason: "Grant Screen Recording permission to use privacy screen".into(),
            };
        }
        // SAFETY: reads this process's accessibility TCC state.
        if !unsafe { AXIsProcessTrusted() } {
            return PrivacyCapabilities {
                overlay: false,
                block_input: false,
                reason: "Grant Accessibility permission to protect local input and enable local recovery".into(),
            };
        }
        if !display_off && !PrivacyCursor::supported() {
            return PrivacyCapabilities {
                overlay: false,
                block_input: false,
                reason: "Background cursor control unavailable on this macOS version".into(),
            };
        }
        PrivacyCapabilities {
            overlay: true,
            block_input: true,
            reason: "macOS privacy screen available (ScreenCaptureKit)".into(),
        }
    }

    fn enable(&self, block_input: bool, text: &PrivacyScreenText) -> Result<(), String> {
        let caps = self.query_for_mode(text.display_off);
        if !caps.overlay {
            return Err(caps.reason);
        }
        self.input.block_input.store(block_input, Ordering::Relaxed);
        self.input
            .allow_local_unlock
            .store(text.allow_local_unlock, Ordering::Relaxed);
        self.input.emergency.store(false, Ordering::Relaxed);
        self.input.tap_failed.store(false, Ordering::Relaxed);
        // SAFETY: the callback and context stay alive until the tap is
        // invalidated in recover(), and the context pointer is the Arc's.
        let tap = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::HIDEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                privacy_event_mask(),
                Some(privacy_input_callback),
                Arc::as_ptr(&self.input) as *mut c_void,
            )
        };
        let Some(tap) = tap else {
            return Err("Cannot install macOS privacy input tap".into());
        };
        let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0);
        let tap_pointer = objc2_core_foundation::CFRetained::as_ptr(&tap).as_ptr() as *mut c_void;
        self.input.tap.store(tap_pointer, Ordering::Relaxed);
        {
            let mut tap_state = self
                .tap
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tap_state.tap = Some(tap);
        }
        let Some(source) = source else {
            return Err("Cannot create macOS privacy input run loop".into());
        };
        self.wake
            .run_loop
            .add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        {
            let mut tap_state = self
                .tap
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tap_state.source = Some(source);
            if let Some(tap) = &tap_state.tap {
                CGEvent::tap_enable(tap, true);
            }
        }
        if text.display_off {
            self.display_off.start()?;
            self.publish_covers(Vec::new(), 0, self.display_off.target());
            return Ok(());
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.recovered = false;
            state.failure.clear();
            state.checked = Instant::now();
        }
        let state = self.state.clone();
        let capture = self.capture.clone();
        let text = text.clone();
        self.dispatcher.run_on_main(Box::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !state.cursor.0.prepare(mtm) {
                state.failure = "Cannot prepare the privacy cursor".into();
                return;
            }
            state.text = text;
            sync_privacy_displays(&mut state, &capture, mtm);
            state.checked = Instant::now();
        }));
        Ok(())
    }

    fn update_text(&self, text: &PrivacyScreenText) {
        self.input
            .allow_local_unlock
            .store(text.allow_local_unlock, Ordering::Relaxed);
        let state = self.state.clone();
        let text = text.clone();
        self.dispatcher.run_on_main(Box::new(move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.text = text.clone();
            let hint = text_hint(&text);
            for monitor in &state.monitors.0 {
                if !monitor
                    .content
                    .update(&hint, text.allow_local_unlock, text.black_screen)
                {
                    state.failure = "Could not load the CaCrRemote privacy screen logo".into();
                    break;
                }
            }
        }));
    }

    fn recover(&self) {
        if self.display_off.target() != 0 {
            self.display_off.stop();
            self.publish_covers(Vec::new(), 0, 0);
        }
        {
            let mut tap_state = self
                .tap
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(tap) = tap_state.tap.take() {
                CGEvent::tap_enable(&tap, false);
                tap.invalidate();
            }
            if let Some(source) = tap_state.source.take() {
                self.wake
                    .run_loop
                    .remove_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            }
            self.input.tap.store(ptr::null_mut(), Ordering::Relaxed);
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.recovered || state.recovering {
                return;
            }
            state.recovering = true;
        }
        let state = self.state.clone();
        let capture = self.capture.clone();
        self.dispatcher.run_on_main(Box::new(move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for monitor in state.monitors.0.drain(..) {
                monitor.cover.orderOut(None);
                monitor.cover.close();
            }
            state.covers_shown = false;
            state.topology_pending_since = None;
            state.cursor.0.restore();
            capture
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .publish_covers(Vec::new(), 0, 0, Instant::now());
            state.failure.clear();
            state.recovering = false;
            state.recovered = true;
        }));
    }

    fn is_recovered(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tap = self
            .tap
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.recovered && tap.tap.is_none() && self.display_off.target() == 0
    }

    fn recovery_pending(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recovering
    }

    fn poll(&self) -> PrivacyHealth {
        if self.input.emergency.swap(false, Ordering::Relaxed) {
            return PrivacyHealth {
                failure: String::new(),
                emergency_exit: true,
                ready: true,
            };
        }
        let tap_failed = self.input.tap_failed.load(Ordering::Relaxed);
        let tap_enabled = {
            let tap_state = self
                .tap
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tap_state
                .tap
                .as_ref()
                .map(|tap| CGEvent::tap_is_enabled(tap))
        };
        // SAFETY: reads this process's accessibility TCC state.
        if let Some(enabled) = tap_enabled {
            if tap_failed || !enabled || !unsafe { AXIsProcessTrusted() } {
                return PrivacyHealth {
                    failure: "Local input protection interrupted; privacy screen unavailable"
                        .into(),
                    emergency_exit: false,
                    ready: true,
                };
            }
        }
        if self.display_off.target() != 0 {
            let now = Instant::now();
            let mut next = self
                .next_isolation_check
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if now >= *next {
                *next = now + Duration::from_millis(100);
                if !self.display_off.healthy() {
                    return PrivacyHealth {
                        failure: "Physical display isolation was lost".into(),
                        emergency_exit: false,
                        ready: true,
                    };
                }
            }
            drop(next);
            let capture = self
                .capture
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .snapshot();
            let ready = capture.applied_revision == capture.revision;
            if !ready
                && capture
                    .filter_deadline
                    .is_some_and(|deadline| now > deadline + Duration::from_secs(7))
            {
                return PrivacyHealth {
                    failure: "ScreenCaptureKit could not capture the privacy display".into(),
                    emergency_exit: false,
                    ready: true,
                };
            }
            return PrivacyHealth {
                failure: String::new(),
                emergency_exit: false,
                ready,
            };
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.recovered || state.recovering {
            return PrivacyHealth::default();
        }
        if !state.failure.is_empty() {
            return PrivacyHealth {
                failure: state.failure.clone(),
                emergency_exit: false,
                ready: true,
            };
        }
        let age = state.checked.elapsed();
        if age > Duration::from_secs(1) {
            return PrivacyHealth {
                failure:
                    "macOS privacy window checks stopped responding; privacy screen unavailable"
                        .into(),
                emergency_exit: false,
                ready: true,
            };
        }
        if !state.check_queued && age > Duration::from_millis(100) {
            state.check_queued = true;
            let state_arc = self.state.clone();
            let capture = self.capture.clone();
            self.dispatcher.run_on_main(Box::new(move || {
                let mut state = state_arc
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(mtm) = MainThreadMarker::new() else {
                    state.checked = Instant::now();
                    state.check_queued = false;
                    return;
                };
                if !state.recovered && !state.recovering && state.failure.is_empty() {
                    sync_privacy_displays(&mut state, &capture, mtm);
                    let snapshot = capture
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .snapshot();
                    if !state.covers_shown
                        && !state.monitors.0.is_empty()
                        && snapshot.revision == snapshot.applied_revision
                    {
                        if !state.cursor.0.hide(mtm, Arc::downgrade(&state_arc)) {
                            state.failure = "Cannot hide the local privacy cursor".into();
                            state.checked = Instant::now();
                            state.check_queued = false;
                            return;
                        }
                        for monitor in &state.monitors.0 {
                            monitor.cover.setAlphaValue(1.0);
                            monitor.cover.displayIfNeeded();
                            monitor.cover.orderFrontRegardless();
                        }
                        state.covers_shown = true;
                    }
                    let stale = snapshot.revision != snapshot.applied_revision
                        && snapshot
                            .filter_deadline
                            .is_some_and(|deadline| Instant::now() >= deadline);
                    if state.failure.is_empty() && state.covers_shown && stale {
                        state.failure =
                            "ScreenCaptureKit did not update the privacy cover filter".into();
                    }
                    if state.failure.is_empty() && state.covers_shown {
                        state.failure = if state.cursor.0.healthy() {
                            coverage_failure(&mut state)
                        } else {
                            "Cannot keep the local privacy cursor hidden".into()
                        };
                    }
                }
                state.checked = Instant::now();
                state.check_queued = false;
            }));
        }
        let snapshot = self
            .capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot();
        PrivacyHealth {
            failure: String::new(),
            emergency_exit: false,
            ready: state.covers_shown
                && state.topology_pending_since.is_none()
                && snapshot.revision == snapshot.applied_revision,
        }
    }

    fn wait_for_events(&self, timeout: Duration) {
        CFRunLoop::run_in_mode(
            unsafe { kCFRunLoopDefaultMode },
            timeout.as_secs_f64(),
            true,
        );
    }

    fn wake(&self) {
        self.wake.source.signal();
        self.wake.run_loop.wake_up();
    }
}

impl Drop for MacPrivacyBackend {
    fn drop(&mut self) {
        self.recover();
        self.wake
            .run_loop
            .remove_source(Some(&self.wake.source), unsafe { kCFRunLoopDefaultMode });
    }
}

/// The privacy backend factory handed to `PrivacyController`.
pub fn create_mac_privacy_backend(
    capture: Arc<Mutex<MacPrivacyCapture>>,
    dispatcher: Arc<dyn MainThreadDispatcher>,
) -> Option<Arc<dyn PrivacyBackend>> {
    let backend: Arc<dyn PrivacyBackend> = MacPrivacyBackend::new(capture, dispatcher)?;
    Some(backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(event_type: u32, flags: u64, keycode: i64, user_data: i64, pid: i32) -> TapFields {
        TapFields {
            event_type,
            flags,
            keycode,
            user_data,
            source_pid: pid,
        }
    }

    #[test]
    fn injected_remote_events_reach_the_system() {
        let event = fields(
            CGEventType::KeyDown.0,
            0,
            0,
            INJECTED_EVENT_MARKER,
            std::process::id() as i32,
        );
        assert_eq!(
            tap_decision(
                &event,
                std::process::id() as i32,
                INJECTED_EVENT_MARKER,
                true,
                true
            ),
            TapAction::Pass
        );
        // The same marker from another process is a physical event.
        assert_eq!(
            tap_decision(&event, 1, INJECTED_EVENT_MARKER, true, true),
            TapAction::Block
        );
    }

    #[test]
    fn the_local_unlock_chord_exits_privacy() {
        let chord =
            CGEventFlags::MaskControl.0 | CGEventFlags::MaskAlternate.0 | CGEventFlags::MaskShift.0;
        let event = fields(CGEventType::KeyDown.0, chord, ESCAPE_KEYCODE, 0, 0);
        assert_eq!(
            tap_decision(&event, 2, INJECTED_EVENT_MARKER, true, true),
            TapAction::Emergency
        );
        // Local unlocking disabled: the chord stays blocked with other input.
        assert_eq!(
            tap_decision(&event, 2, INJECTED_EVENT_MARKER, false, true),
            TapAction::Block
        );
    }

    #[test]
    fn events_pass_when_input_is_not_blocked() {
        let event = fields(CGEventType::MouseMoved.0, 0, 0, 0, 0);
        assert_eq!(
            tap_decision(&event, 2, INJECTED_EVENT_MARKER, true, false),
            TapAction::Pass
        );
        assert_eq!(
            tap_decision(&event, 2, INJECTED_EVENT_MARKER, true, true),
            TapAction::Block
        );
    }

    #[test]
    fn the_tap_mask_covers_keyboard_mouse_and_media_keys() {
        let mask = privacy_event_mask();
        for event_type in [
            CGEventType::KeyDown,
            CGEventType::FlagsChanged,
            CGEventType::ScrollWheel,
            CGEventType::OtherMouseDragged,
            CGEventType(MEDIA_KEY_EVENT_TYPE),
        ] {
            assert_ne!(mask & (1u64 << event_type.0), 0);
        }
    }
}
