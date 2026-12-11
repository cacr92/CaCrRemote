//! Resolves the Finder folder under a remote drop point through the
//! accessibility tree, ported from `platform/macos/drop_directory.mm`.
//!
//! `shortcut: Finder windows without AXDocument/AXURL and unnamed rows return
//! the desktop fallback; add the AppleEvent window-target lookup if such
//! windows become common.`

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null;

use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use objc2_app_kit::NSRunningApplication;

type AXRef = *const c_void;
type CFRef = *const c_void;

const AX_ERROR_SUCCESS: i32 = 0;
const UTF8_ENCODING: u32 = 0x0800_0100;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> AXRef;
    fn AXUIElementCopyElementAtPosition(
        application: AXRef,
        x: f32,
        y: f32,
        element: *mut AXRef,
    ) -> i32;
    fn AXUIElementCopyAttributeValue(element: AXRef, attribute: CFRef, value: *mut CFRef) -> i32;
    fn AXUIElementGetPid(element: AXRef, pid: *mut i32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(value: CFRef);
    fn CFGetTypeID(value: CFRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFURLGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFStringGetLength(value: CFRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(value: CFRef, buffer: *mut i8, size: isize, encoding: u32) -> bool;
    fn CFArrayGetCount(array: CFRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFRef, index: isize) -> CFRef;
}

/// Owns a +1 CF value returned by an AX copy function.
struct Owned(CFRef);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

impl Owned {
    fn type_id(&self) -> usize {
        unsafe { CFGetTypeID(self.0) }
    }
}

fn attribute(element: AXRef, name: &str) -> Option<Owned> {
    let key = CFString::new(name);
    let mut value: CFRef = null();
    let status = unsafe {
        AXUIElementCopyAttributeValue(element, key.as_concrete_TypeRef().cast(), &mut value)
    };
    (status == AX_ERROR_SUCCESS && !value.is_null()).then(|| Owned(value))
}

fn string_value(value: &Owned) -> Option<String> {
    if value.type_id() != unsafe { CFStringGetTypeID() } {
        return None;
    }
    let length = unsafe { CFStringGetLength(value.0) };
    let maximum = unsafe { CFStringGetMaximumSizeForEncoding(length, UTF8_ENCODING) };
    if maximum <= 0 {
        return None;
    }
    let mut buffer = vec![0u8; (maximum as usize).saturating_add(1)];
    let converted = unsafe {
        CFStringGetCString(
            value.0,
            buffer.as_mut_ptr().cast(),
            buffer.len() as isize,
            UTF8_ENCODING,
        )
    };
    if !converted {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).ok()
}

fn role(element: AXRef) -> Option<String> {
    attribute(element, "AXRole").and_then(|value| string_value(&value))
}

fn subrole(element: AXRef) -> Option<String> {
    attribute(element, "AXSubrole").and_then(|value| string_value(&value))
}

fn children(element: AXRef) -> Vec<Owned> {
    let Some(value) = attribute(element, "AXChildren") else {
        return Vec::new();
    };
    if value.type_id() != unsafe { CFArrayGetTypeID() } {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(value.0) }.max(0);
    (0..count)
        .filter_map(|index| {
            let child = unsafe { CFArrayGetValueAtIndex(value.0, index) };
            (!child.is_null()).then(|| {
                // The array owns its items; retain so `Owned` may release it.
                unsafe { CFRetain(child) };
                Owned(child)
            })
        })
        .collect()
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(value: CFRef) -> CFRef;
}

fn string_to_path(text: &str) -> Option<PathBuf> {
    if text.is_empty() {
        return None;
    }
    if text.starts_with('/') {
        return Some(PathBuf::from(text));
    }
    let rest = text.strip_prefix("file://")?;
    let path = rest.split('?').next().unwrap_or(rest);
    let decoded = percent_decode(path);
    decoded.starts_with('/').then(|| PathBuf::from(decoded))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                output.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn directory_of(path: &std::path::Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.is_dir() {
        Some(path.to_path_buf())
    } else if metadata.is_file() {
        path.parent().map(std::path::Path::to_path_buf)
    } else {
        None
    }
}

/// Converts an AX URL/filename value into the containing directory.
fn item_url(element: AXRef) -> Option<PathBuf> {
    for name in ["AXURL", "AXFilename"] {
        let Some(value) = attribute(element, name) else {
            continue;
        };
        let path = if value.type_id() == unsafe { CFURLGetTypeID() } {
            // NSURL is toll-free bridged with CFURL.
            let url = unsafe { &*(value.0 as *const objc2_foundation::NSURL) };
            url.path().map(|path| path.to_string())
        } else {
            string_value(&value)
        };
        if let Some(path) = path.and_then(|text| string_to_path(&text)) {
            if let Some(directory) = directory_of(&path) {
                return Some(directory);
            }
        }
    }
    None
}

fn row_url(element: AXRef) -> Option<PathBuf> {
    for child in children(element) {
        if let Some(directory) = item_url(child.0) {
            return Some(directory);
        }
        for grandchild in children(child.0) {
            if let Some(directory) = item_url(grandchild.0) {
                return Some(directory);
            }
        }
    }
    None
}

fn is_finder(pid: i32) -> bool {
    let application = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
    let Some(application) = application else {
        return false;
    };
    application
        .bundleIdentifier()
        .map(|identifier| identifier.to_string() == "com.apple.finder")
        .unwrap_or(false)
}

fn desktop_directory() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Desktop"))
}

fn resolve(x: i32, y: i32) -> Option<PathBuf> {
    if !unsafe { AXIsProcessTrusted() } {
        return None;
    }
    let system = unsafe { AXUIElementCreateSystemWide() };
    if system.is_null() {
        return None;
    }
    let system = Owned(system);
    let mut hit: AXRef = null();
    let status =
        unsafe { AXUIElementCopyElementAtPosition(system.0, x as f32, y as f32, &mut hit) };
    if status != AX_ERROR_SUCCESS || hit.is_null() {
        return None;
    }
    let mut current = Owned(hit);
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(current.0, &mut pid) } != AX_ERROR_SUCCESS || !is_finder(pid) {
        return None;
    }
    let mut content = false;
    for _ in 0..32 {
        let element = current.0;
        let Some(role) = role(element) else {
            break;
        };
        if role == "AXToolbar" {
            return None;
        }
        if let Some(found) = item_url(element) {
            return Some(found);
        }
        if role == "AXRow" {
            return row_url(element);
        }
        if matches!(role.as_str(), "AXScrollArea" | "AXList" | "AXBrowser") {
            content = true;
        }
        if role == "AXDesktop" || subrole(element).as_deref() == Some("AXDesktop") {
            return desktop_directory();
        }
        if role == "AXWindow" {
            if !content {
                return None;
            }
            return attribute(element, "AXDocument")
                .and_then(|value| string_value(&value))
                .and_then(|text| string_to_path(&text))
                .and_then(|path| directory_of(&path))
                .or_else(|| {
                    let proxy = attribute(element, "AXProxy")?;
                    item_url(proxy.0)
                });
        }
        current = attribute(element, "AXParent")?;
    }
    None
}

/// The folder under `(x, y)` on the host screen, or empty when Finder is not
/// running under the point / accessibility permission is missing.
pub fn drop_directory_at_point(x: i32, y: i32) -> PathBuf {
    resolve(x, y).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_absolute_paths_and_file_urls() {
        assert_eq!(
            string_to_path("/Users/me/Desktop"),
            Some(PathBuf::from("/Users/me/Desktop"))
        );
        assert_eq!(
            string_to_path("file:///Users/me/My%20Folder"),
            Some(PathBuf::from("/Users/me/My Folder"))
        );
        assert_eq!(string_to_path("https://example.com/x"), None);
        assert_eq!(string_to_path("relative/name"), None);
    }

    #[test]
    fn directory_of_file_uses_parent_and_rejects_missing() {
        let root = std::env::temp_dir().join(format!("cacr-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("directory");
        let file = root.join("name.txt");
        std::fs::write(&file, b"x").expect("file");
        assert_eq!(directory_of(&root), Some(root.clone()));
        assert_eq!(directory_of(&file), Some(root.clone()));
        assert_eq!(directory_of(&root.join("missing")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn percent_decoder_keeps_plain_text_and_decodes_utf8() {
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%E4%B8%AD"), "中");
    }
}
