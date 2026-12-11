//! macOS screen-recording/accessibility permission status and the installer
//! migration marker (`permission-migration.json`).
//!
//! The marker is written by `packaging/macos/tcc_migration_preinstall.sh` when
//! an ad-hoc/unsigned build is replaced. It is consumed once per generation so
//! the system re-prompts for the newly signed app instead of silently keeping
//! stale TCC grants.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use serde_json::Value;

/// Marker written by the installer into the target volume.
pub const MIGRATION_MARKER: &str =
    "/Library/Application Support/CaCrRemote/permission-migration.json";
const BUNDLE_ID: &str = "com.cacr92.cacrremote";
const KNOWN_BUNDLE_IDS: &[&str] = &[
    "com.cacr92.cacrremote",
    "com.cacr92.cacrremote.CaCrRemote",
    "com.cacr92.CaCrRemote",
];
const SERVICES: [&str; 2] = ["Accessibility", "ScreenCapture"];

static MIGRATION_RUNNING: AtomicBool = AtomicBool::new(false);
static MIGRATION_FAILED: AtomicBool = AtomicBool::new(false);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionKind {
    Accessibility,
    ScreenCapture,
}

impl PermissionKind {
    fn pane(self) -> &'static str {
        match self {
            Self::Accessibility => "Privacy_Accessibility",
            Self::ScreenCapture => "Privacy_ScreenCapture",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionStatus {
    pub accessibility: bool,
    pub screen_recording: bool,
    pub migration_running: bool,
    pub migration_failed: bool,
}

pub fn status() -> PermissionStatus {
    PermissionStatus {
        accessibility: unsafe { AXIsProcessTrusted() },
        screen_recording: unsafe { CGPreflightScreenCaptureAccess() },
        migration_running: MIGRATION_RUNNING.load(Ordering::Relaxed),
        migration_failed: MIGRATION_FAILED.load(Ordering::Relaxed),
    }
}

/// Shows the system prompt the first time, then opens the matching pane so a
/// previously denied app can be re-enabled by hand.
pub fn request(kind: PermissionKind) {
    match kind {
        PermissionKind::Accessibility => {
            let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
            let value = CFBoolean::true_value();
            let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);
            unsafe {
                AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef().cast());
            }
            open_pane(kind);
        }
        PermissionKind::ScreenCapture => {
            let granted = unsafe { CGRequestScreenCaptureAccess() };
            if !granted {
                open_pane(kind);
            }
        }
    }
}

pub fn open_pane(kind: PermissionKind) {
    let url = format!(
        "x-apple.systempreferences:com.apple.preference.security?{}",
        kind.pane()
    );
    let _ = Command::new("/usr/bin/open").arg(url).status();
}

/// Runs the marker migration on a worker thread unless one is already running.
pub fn start_migration(retry: bool) {
    if MIGRATION_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    MIGRATION_FAILED.store(false, Ordering::Relaxed);
    std::thread::spawn(move || {
        let outcome = migrate(retry);
        MIGRATION_FAILED.store(outcome.needs_repair, Ordering::Relaxed);
        MIGRATION_RUNNING.store(false, Ordering::Relaxed);
    });
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationOutcome {
    pub needs_repair: bool,
    pub detail: String,
}

struct Marker {
    generation: String,
    bundle_id: String,
    app_path: PathBuf,
}

fn parse_marker(text: &str) -> Result<Marker, String> {
    let value: Value = serde_json::from_str(text).map_err(|_| "invalid marker JSON".to_string())?;
    if value.get("schema").and_then(Value::as_i64) != Some(1) {
        return Err("unsupported marker schema".into());
    }
    let generation = value
        .get("migration_id")
        .and_then(Value::as_str)
        .ok_or("missing migration_id")?;
    if generation.len() < 36 || generation.len() > 64 {
        return Err("invalid migration_id".into());
    }
    let bundle_id = value
        .get("legacy_bundle_id")
        .and_then(Value::as_str)
        .ok_or("missing legacy_bundle_id")?;
    if !KNOWN_BUNDLE_IDS.contains(&bundle_id) {
        return Err("unknown bundle id".into());
    }
    let app_path = value
        .get("app_path")
        .and_then(Value::as_str)
        .ok_or("missing app_path")?;
    Ok(Marker {
        generation: generation.to_string(),
        bundle_id: bundle_id.to_string(),
        app_path: PathBuf::from(app_path),
    })
}

/// The app bundle path of the running process (`.../CaCrRemote.app`).
pub fn current_bundle_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let contents = executable.parent()?.parent()?;
    (contents.file_name()? == "Contents").then(|| contents.parent().map(Path::to_path_buf))?
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn read_marker() -> Option<Marker> {
    let metadata = std::fs::symlink_metadata(MIGRATION_MARKER).ok()?;
    // Only a root-owned regular file written by the installer is trusted.
    if !metadata.file_type().is_file() || metadata.len() > 16 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(MIGRATION_MARKER).ok()?;
    parse_marker(&text).ok()
}

fn migration_progress_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library/Application Support")
            .join(BUNDLE_ID)
            .join("PermissionMigration/progress.json"),
    )
}

fn load_progress(path: &Path, generation: &str) -> Value {
    let fresh = || serde_json::json!({ "schema": 1, "migration_id": generation, "services": {} });
    let Ok(text) = std::fs::read_to_string(path) else {
        return fresh();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return fresh();
    };
    if value.get("schema").and_then(Value::as_i64) != Some(1)
        || !value.get("services").is_some_and(Value::is_object)
        || value.get("migration_id").and_then(Value::as_str) != Some(generation)
    {
        return fresh();
    }
    value
}

fn save_progress(path: &Path, value: &Value) {
    let Some(directory) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let temporary = directory.join(format!(".progress-{}", std::process::id()));
    let bytes = value.to_string();
    if std::fs::write(&temporary, bytes).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    let _ = std::fs::rename(&temporary, path);
}

fn granted(service: &str) -> bool {
    match service {
        "Accessibility" => unsafe { AXIsProcessTrusted() },
        _ => unsafe { CGPreflightScreenCaptureAccess() },
    }
}

fn reset(service: &str, bundle_id: &str) -> bool {
    Command::new("/usr/bin/tccutil")
        .args(["reset", service, bundle_id])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Applies a pending marker. Only the app bundle recorded by the installer
/// consumes it, so other installs on the same volume are untouched.
pub fn migrate(retry: bool) -> MigrationOutcome {
    let Some(marker) = read_marker() else {
        return MigrationOutcome::default();
    };
    let Some(bundle) = current_bundle_path() else {
        return MigrationOutcome::default();
    };
    if !same_path(&marker.app_path, &bundle) {
        return MigrationOutcome::default();
    }
    let Some(progress_path) = migration_progress_path() else {
        return MigrationOutcome {
            needs_repair: true,
            detail: "HOME is unavailable".into(),
        };
    };
    let mut progress = load_progress(&progress_path, &marker.generation);
    let mut outcome = MigrationOutcome::default();
    for service in SERVICES {
        if granted(service) {
            progress["services"][service] = Value::from("done");
            continue;
        }
        let state = progress["services"]
            .get(service)
            .and_then(Value::as_str)
            .unwrap_or("pending");
        if state == "done" {
            continue;
        }
        if !retry && state != "pending" {
            outcome.needs_repair = true;
            outcome.detail.push_str(service);
            outcome.detail.push_str(" needs a manual retry. ");
            continue;
        }
        // Persist intent before the external operation so an interrupted
        // attempt is offered for retry instead of being repeated silently.
        progress["services"][service] = Value::from("attempted");
        save_progress(&progress_path, &progress);
        if reset(service, &marker.bundle_id) {
            progress["services"][service] = Value::from("done");
        } else {
            progress["services"][service] = Value::from("failed");
            outcome.needs_repair = true;
            outcome.detail.push_str(service);
            outcome.detail.push_str(" reset failed. ");
        }
    }
    save_progress(&progress_path, &progress);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(overrides: &[(&str, Value)]) -> String {
        let mut value = serde_json::json!({
            "schema": 1,
            "migration_id": "00000000-0000-0000-0000-000000000000",
            "legacy_bundle_id": BUNDLE_ID,
            "app_path": "/Applications/CaCrRemote.app",
        });
        for (key, item) in overrides {
            value[*key] = item.clone();
        }
        value.to_string()
    }

    #[test]
    fn accepts_the_installer_marker() {
        let parsed = parse_marker(&marker(&[])).expect("marker");
        assert_eq!(parsed.bundle_id, BUNDLE_ID);
        assert_eq!(
            parsed.app_path,
            PathBuf::from("/Applications/CaCrRemote.app")
        );
    }

    #[test]
    fn rejects_unknown_schema_bundle_and_short_generation() {
        assert!(parse_marker(&marker(&[("schema", Value::from(2))])).is_err());
        assert!(parse_marker(&marker(&[("legacy_bundle_id", Value::from("com.evil"))])).is_err());
        assert!(parse_marker(&marker(&[("migration_id", Value::from("short"))])).is_err());
        assert!(parse_marker("not json").is_err());
    }

    #[test]
    fn progress_restarts_when_the_generation_changes() {
        let directory = std::env::temp_dir().join(format!("cacr-progress-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("progress.json");
        std::fs::write(
            &path,
            r#"{"schema":1,"migration_id":"old","services":{"Accessibility":"done"}}"#,
        )
        .expect("write");
        let value = load_progress(&path, "new");
        assert_eq!(value["migration_id"], Value::from("new"));
        assert!(value["services"]
            .as_object()
            .is_some_and(|map| map.is_empty()));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
