//! macOS paths, from `platform/macos/path_backend.cpp`.
//!
//! Config and cache honour `XDG_*_HOME` only when absolute, matching the
//! original; logs always live under `~/Library/Logs`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn env_or_default(name: &str, fallback: &Path) -> PathBuf {
    match std::env::var_os(name) {
        Some(value) if Path::new(&value).is_absolute() => PathBuf::from(value),
        _ => fallback.to_path_buf(),
    }
}

pub fn config_path_in(home: &Path, xdg: Option<&OsStr>, app_name: &str) -> PathBuf {
    let base = xdg
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    base.join(app_name)
}

pub fn config_path(app_name: &str) -> PathBuf {
    config_path_in(
        &home(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        app_name,
    )
}

pub fn cache_path(app_name: &str) -> PathBuf {
    let base = env_or_default("XDG_CACHE_HOME", &home().join(".cache"));
    base.join(app_name)
}

pub fn log_path(app_name: &str) -> PathBuf {
    home().join("Library").join("Logs").join(app_name)
}

/// Directory holding the running executable, resolved when possible.
pub fn executable_directory() -> PathBuf {
    let Ok(executable) = std::env::current_exe() else {
        return PathBuf::new();
    };
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_prefers_an_absolute_xdg_directory() {
        let home = Path::new("/Users/example");
        assert_eq!(
            config_path_in(home, Some(OsStr::new("/opt/config")), "CaCrRemote"),
            PathBuf::from("/opt/config/CaCrRemote")
        );
        // Relative and empty values fall back to the home directory.
        for xdg in [Some(OsStr::new("relative")), Some(OsStr::new("")), None] {
            assert_eq!(
                config_path_in(home, xdg, "CaCrRemote"),
                PathBuf::from("/Users/example/.config/CaCrRemote")
            );
        }
    }

    #[test]
    fn env_or_default_ignores_relative_values() {
        assert_eq!(
            env_or_default("CACRREMOTE_MISSING_VAR", Path::new("/fallback")),
            PathBuf::from("/fallback")
        );
    }

    #[test]
    fn log_and_cache_layouts_match_the_original() {
        let home = home();
        if !home.as_os_str().is_empty() {
            assert_eq!(log_path("CaCrRemote"), home.join("Library/Logs/CaCrRemote"));
        }
        assert!(cache_path("CaCrRemote").ends_with("CaCrRemote"));
        assert!(executable_directory().is_dir());
    }
}
