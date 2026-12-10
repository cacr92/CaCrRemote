//! macOS login item, from `platform/macos/autostart.mm`.
//!
//! A LaunchAgent plist in `~/Library/LaunchAgents`. Enabling appends
//! `--autostart` to an existing job without losing launchd's own keys, and the
//! legacy migration only marks a job this build owns.

use std::path::{Path, PathBuf};

use plist::{Dictionary, Value};

const MARKER: &str = "--autostart";

pub fn autostart_path(app_name: &str) -> Option<PathBuf> {
    autostart_path_in(std::env::var_os("HOME")?.as_os_str(), app_name)
}

fn autostart_path_in(home: &std::ffi::OsStr, app_name: &str) -> Option<PathBuf> {
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{app_name}.plist")),
    )
}

/// The running executable, resolved through symlinks when possible.
pub fn autostart_executable_path() -> String {
    let Ok(executable) = std::env::current_exe() else {
        return String::new();
    };
    std::fs::canonicalize(&executable)
        .unwrap_or(executable)
        .to_string_lossy()
        .into_owned()
}

pub fn enable_autostart(app_name: &str, executable_path: &str) -> bool {
    configure_launch_agent(app_name, executable_path, true)
}

/// Adds the marker to an existing job; never creates one.
pub fn migrate_legacy_autostart(app_name: &str) -> bool {
    let executable = autostart_executable_path();
    !executable.is_empty() && configure_launch_agent(app_name, &executable, false)
}

pub fn disable_autostart(app_name: &str) -> bool {
    autostart_path(app_name).is_some_and(|path| std::fs::remove_file(path).is_ok())
}

pub fn is_autostart_enabled(app_name: &str) -> bool {
    autostart_path(app_name).is_some_and(|path| path.is_file())
}

fn configure_launch_agent(app_name: &str, executable_path: &str, create: bool) -> bool {
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    autostart_path_in(std::ffi::OsStr::new(&home), app_name)
        .is_some_and(|path| configure_at(&path, app_name, executable_path, create))
}

fn configure_at(path: &Path, app_name: &str, executable_path: &str, create: bool) -> bool {
    let existing = if path.exists() {
        match Value::from_file(path) {
            Ok(Value::Dictionary(dictionary)) => Some(dictionary),
            _ => return false,
        }
    } else {
        None
    };
    let mut agent = Dictionary::new();
    let mut arguments = vec![Value::String(executable_path.to_string())];
    if let Some(existing) = &existing {
        let Some(found_arguments) = existing.get("ProgramArguments").and_then(Value::as_array)
        else {
            return !create;
        };
        let owns_job = existing.get("Label").and_then(Value::as_string) == Some(app_name)
            && found_arguments.first().and_then(Value::as_string) == Some(executable_path);
        if !owns_job {
            return !create;
        }
        if found_arguments
            .iter()
            .any(|argument| argument.as_string() == Some(MARKER))
            || (!create && found_arguments.len() != 1)
        {
            return true;
        }
        agent = existing.clone();
        arguments = found_arguments.clone();
    } else {
        if !create {
            return true;
        }
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        agent.insert("Label".into(), Value::String(app_name.to_string()));
        agent.insert("RunAtLoad".into(), Value::Boolean(true));
    }
    arguments.push(Value::String(MARKER.to_string()));
    agent.insert("ProgramArguments".into(), Value::Array(arguments));
    write_atomic(path, &Value::Dictionary(agent))
}

fn write_atomic(path: &Path, value: &Value) -> bool {
    let mut data = Vec::new();
    if value.to_writer_xml(&mut data).is_err() {
        return false;
    }
    let temporary = path.with_extension(format!("plist.tmp-{}", std::process::id()));
    if std::fs::write(&temporary, data).is_err() {
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    if std::fs::rename(&temporary, path).is_err() {
        let _ = std::fs::remove_file(&temporary);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-autostart-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn agent(path: &Path) -> Dictionary {
        match Value::from_file(path).expect("plist") {
            Value::Dictionary(dictionary) => dictionary,
            other => panic!("not a dictionary: {other:?}"),
        }
    }

    #[test]
    fn enabling_creates_the_launch_agent() {
        let home = home("create");
        let path = home.join("Library/LaunchAgents/CaCrRemote.plist");
        assert!(configure_at(
            &path,
            "CaCrRemote",
            "/Applications/CaCrRemote.app",
            true
        ));
        let plist = agent(&path);
        assert_eq!(
            plist.get("Label").and_then(Value::as_string),
            Some("CaCrRemote")
        );
        assert_eq!(
            plist.get("RunAtLoad").and_then(Value::as_boolean),
            Some(true)
        );
        let arguments = plist["ProgramArguments"].as_array().unwrap();
        assert_eq!(arguments.len(), 2);
        assert_eq!(
            arguments[0].as_string(),
            Some("/Applications/CaCrRemote.app")
        );
        assert_eq!(arguments[1].as_string(), Some("--autostart"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn migration_never_creates_or_rewrites_a_complete_job() {
        let home = home("migrate");
        let path = home.join("Library/LaunchAgents/CaCrRemote.plist");
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", false));
        assert!(!path.exists());
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", true));
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", false));
        // A job already using the marker is left untouched.
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", true));
        assert_eq!(
            agent(&path)["ProgramArguments"].as_array().unwrap().len(),
            2
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn enabling_preserves_launchd_overrides() {
        let home = home("overrides");
        let path = home.join("Library/LaunchAgents/CaCrRemote.plist");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut existing = Dictionary::new();
        existing.insert("Label".into(), Value::String("CaCrRemote".into()));
        existing.insert("RunAtLoad".into(), Value::Boolean(false));
        existing.insert("KeepAlive".into(), Value::Boolean(true));
        existing.insert(
            "ProgramArguments".into(),
            Value::Array(vec![Value::String("/opt/CaCrRemote".into())]),
        );
        Value::Dictionary(existing).to_file_xml(&path).unwrap();
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", true));
        let plist = agent(&path);
        assert_eq!(
            plist.get("KeepAlive").and_then(Value::as_boolean),
            Some(true)
        );
        assert_eq!(
            plist.get("RunAtLoad").and_then(Value::as_boolean),
            Some(false)
        );
        assert_eq!(plist["ProgramArguments"].as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn foreign_or_broken_jobs_are_not_adopted() {
        let home = home("foreign");
        let path = home.join("Library/LaunchAgents/CaCrRemote.plist");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut existing = Dictionary::new();
        existing.insert("Label".into(), Value::String("Other".into()));
        existing.insert(
            "ProgramArguments".into(),
            Value::Array(vec![Value::String("/opt/Other".into())]),
        );
        Value::Dictionary(existing).to_file_xml(&path).unwrap();
        assert!(!configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", true));
        assert!(configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", false));
        std::fs::write(&path, b"not a plist").unwrap();
        assert!(!configure_at(&path, "CaCrRemote", "/opt/CaCrRemote", true));
        let _ = std::fs::remove_dir_all(&home);
    }
}
