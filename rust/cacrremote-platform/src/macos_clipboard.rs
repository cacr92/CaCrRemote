//! macOS clipboard, from `apps/desktop/src/platform/macos/clipboard.mm`.
//!
//! Poll-based: the clipboard controller samples [`change_count`] (250 ms while
//! the clipboard is live, 2 s otherwise) and reads text or files only when it
//! changed. The original's 0.1 s run-loop monitor (`RunClipboardMonitor` and
//! `WakeClipboardMonitor`) has no callers in `apps/`, so it is not ported.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::ClassType;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSPasteboardURLReadingFileURLsOnlyKey};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL};

/// File lists longer than this are ignored, matching the original.
pub const MAX_FILES: usize = 128;

fn pasteboard() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

/// The general pasteboard's plain text, or an empty string when it holds none.
pub fn get_text() -> String {
    autoreleasepool(|_| {
        let pasteboard = pasteboard();
        pasteboard
            .stringForType(unsafe { NSPasteboardTypeString })
            .map_or_else(String::new, |text| text.to_string())
    })
}

/// Replaces the pasteboard with `text`.
pub fn set_text(text: &str) -> bool {
    autoreleasepool(|_| {
        let pasteboard = pasteboard();
        pasteboard.clearContents();
        // The original fails here only when `stringWithUTF8String:` returns
        // nil, which a `&str` cannot cause.
        pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
    })
}

/// Whether the pasteboard advertises plain text.
pub fn has_text() -> bool {
    autoreleasepool(|_| {
        pasteboard()
            .types()
            .is_some_and(|types| types.containsObject(unsafe { NSPasteboardTypeString }))
    })
}

/// File URLs on the pasteboard as paths, or `None` when the list is longer
/// than [`MAX_FILES`].
pub fn get_files() -> Option<Vec<String>> {
    autoreleasepool(|_| {
        let classes = NSArray::from_slice(&[NSURL::class()]);
        let yes = NSNumber::new_bool(true);
        let yes: &AnyObject = &yes;
        let options =
            NSDictionary::from_slices(&[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }], &[yes]);
        // SAFETY: the class array and options are the pair `NSURL` reading
        // expects, as in the original.
        let Some(urls) =
            (unsafe { pasteboard().readObjectsForClasses_options(&classes, Some(&options)) })
        else {
            return Some(Vec::new());
        };
        if urls.count() > MAX_FILES {
            return None;
        }
        Some(
            urls.iter()
                .filter_map(|object| object.downcast::<NSURL>().ok())
                .filter(|url| url.isFileURL())
                .filter_map(|url| url.path())
                .map(|path| path.to_string())
                .collect(),
        )
    })
}

/// The pasteboard change counter; a new value means new contents.
pub fn change_count() -> u64 {
    autoreleasepool(|_| pasteboard().changeCount() as u64)
}

/// Replaces the pasteboard with file URLs for `paths`. Fails when the list is
/// empty or any path is not absolute.
pub fn set_files(paths: &[String]) -> bool {
    autoreleasepool(|_| {
        if paths.is_empty() {
            return false;
        }
        let mut urls = Vec::with_capacity(paths.len());
        for path in paths {
            let value = NSString::from_str(path);
            if !value.isAbsolutePath() {
                return false;
            }
            urls.push(ProtocolObject::from_retained(NSURL::fileURLWithPath(
                &value,
            )));
        }
        let pasteboard = pasteboard();
        pasteboard.clearContents();
        pasteboard.writeObjects(&NSArray::from_retained_slice(&urls))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reads only: `changeCount` and `types` never prompt for pasteboard
    // access, unlike reading text or files.
    #[test]
    fn the_general_pasteboard_is_reachable() {
        let first = change_count();
        assert_eq!(first, change_count());
        let _ = has_text();
    }
}
