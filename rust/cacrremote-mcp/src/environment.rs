//! Port of `apps/mcp/src/environment.ts`.
//!
//! MCP stdio is normally piped even when its host is an interactive terminal,
//! so the desktop is detected independently, without opening `/dev/tty`.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayEnvironment {
    pub gui: bool,
    pub terminal: bool,
}

fn has(env: &BTreeMap<String, String>, key: &str) -> bool {
    env.get(key).is_some_and(|value| !value.is_empty())
}

#[cfg(unix)]
fn console_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/dev/console")
        .ok()
        .map(|metadata| metadata.uid())
}

#[cfg(not(unix))]
fn console_uid() -> Option<u32> {
    None
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    // SAFETY: getuid has no preconditions and cannot fail.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

pub fn display_environment(
    platform: &str,
    env: &BTreeMap<String, String>,
    tty: bool,
) -> DisplayEnvironment {
    let ssh = has(env, "SSH_CONNECTION") || has(env, "SSH_TTY") || has(env, "SSH_CLIENT");
    let mut gui = false;
    if platform == "linux" {
        gui = has(env, "DISPLAY") || has(env, "WAYLAND_DISPLAY");
    } else if platform == "darwin" && !ssh {
        // No logged-in desktop session leaves the console owned by root.
        gui = match (console_uid(), current_uid()) {
            (Some(uid), Some(mine)) => uid != 0 && uid == mine,
            _ => false,
        };
    } else if platform == "win32" {
        gui = !ssh
            && env.get("SESSIONNAME").map(|name| name.to_lowercase()) != Some("services".into());
    }
    DisplayEnvironment {
        gui,
        terminal: tty
            || has(env, "SSH_TTY")
            || (has(env, "TERM") && env.get("TERM").map(String::as_str) != Some("dumb")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn linux_needs_a_display_server() {
        assert!(display_environment("linux", &environment(&[("DISPLAY", ":0")]), false).gui);
        assert!(
            display_environment(
                "linux",
                &environment(&[("WAYLAND_DISPLAY", "wayland-0")]),
                false
            )
            .gui
        );
        assert!(!display_environment("linux", &environment(&[("DISPLAY", "")]), false).gui);
    }

    #[test]
    fn windows_services_session_is_not_a_desktop() {
        assert!(
            !display_environment("win32", &environment(&[("SESSIONNAME", "Services")]), false).gui
        );
        assert!(
            display_environment("win32", &environment(&[("SESSIONNAME", "Console")]), false).gui
        );
        assert!(display_environment("win32", &environment(&[]), false).gui);
        assert!(
            !display_environment(
                "win32",
                &environment(&[("SESSIONNAME", "Console"), ("SSH_CONNECTION", "1 2 3 4")]),
                false
            )
            .gui
        );
    }

    #[test]
    fn ssh_never_counts_as_a_desktop() {
        assert!(
            !display_environment(
                "darwin",
                &environment(&[("SSH_TTY", "/dev/ttys001")]),
                false
            )
            .gui
        );
    }

    #[test]
    fn terminal_follows_the_tty_and_term() {
        assert!(display_environment("linux", &environment(&[]), true).terminal);
        assert!(
            display_environment("linux", &environment(&[("TERM", "xterm-256color")]), false)
                .terminal
        );
        assert!(!display_environment("linux", &environment(&[("TERM", "dumb")]), false).terminal);
        assert!(!display_environment("linux", &environment(&[]), false).terminal);
        assert!(
            display_environment("linux", &environment(&[("SSH_TTY", "/dev/pts/1")]), false)
                .terminal
        );
    }
}
