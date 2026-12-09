//! `crossdesk-cli` entry point, from `apps/cli/main.cpp`.
//!
//! `bridge --stdio` is ported; `view`, `agent` and `diagnostics` still run in
//! the C++ CLI until the remaining units land.

#[cfg(unix)]
fn main() {
    std::process::exit(platform::run());
}

#[cfg(not(unix))]
fn main() {
    eprintln!("crossdesk-cli: this platform build is not ported yet");
    std::process::exit(1);
}

#[cfg(unix)]
mod platform {
    use std::env;
    use std::path::PathBuf;

    use crossdesk_cli::bridge;
    use crossdesk_cli::terminal_io;
    use crossdesk_controller::controller_session::SessionOptions;
    use crossdesk_terminal::Viewport;
    use serde_json::json;

    const HELP: &str = r#"crossdesk-cli <9-digit-device-id> [options]
crossdesk-cli doctor [--json]
crossdesk-cli bridge --stdio [--credential-fd 3] [--server host] [--port 9099]

Connect by device ID: read-only and silent by default.
Bridge: one JSON request per line on stdin, replies and state/frame events on stdout.
Default quality: high (1920x1080).
"#;

    pub fn run() -> i32 {
        match std::panic::catch_unwind(run_inner) {
            Ok(code) => code,
            Err(error) => {
                eprintln!(
                    "crossdesk-cli: {}",
                    error
                        .downcast_ref::<String>()
                        .cloned()
                        .unwrap_or_else(|| "internal error".to_string())
                );
                1
            }
        }
    }

    fn run_inner() -> i32 {
        terminal_io::initialize_io();
        let mut arguments = env::args().skip(1);
        let Some(command) = arguments.next() else {
            print!("{HELP}");
            return 0;
        };
        if command == "--help" {
            print!("{HELP}");
            return 0;
        }
        let Some(command) = normalize_command(&command) else {
            eprintln!("crossdesk-cli: expected a 9-digit device ID or a command; use --help");
            return 1;
        };
        match command.as_str() {
            "doctor" => doctor(arguments.collect()),
            "bridge" => bridge_command(arguments.collect()),
            other => {
                eprintln!("crossdesk-cli: {other} is not ported yet");
                1
            }
        }
    }

    fn normalize_command(command: &str) -> Option<String> {
        if matches!(
            command,
            "view" | "bridge" | "agent" | "diagnostics" | "doctor"
        ) {
            return Some(command.to_string());
        }
        if command.len() == 9 && command.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some("view".to_string());
        }
        None
    }

    fn doctor(arguments: Vec<String>) -> i32 {
        if arguments.len() > 1 || arguments.first().is_some_and(|value| value != "--json") {
            eprintln!("crossdesk-cli: doctor accepts only --json");
            return 1;
        }
        let size = terminal_size();
        let report = json!({
            "version": 1,
            "platform": terminal_io::platform(),
            "stdin_tty": terminal_io::is_tty(0),
            "stdout_tty": terminal_io::is_tty(1),
            "term": env::var("TERM").unwrap_or_default(),
            "terminal_program": env::var("TERM_PROGRAM").unwrap_or_default(),
            "input_shortcuts": "local_commands_v2",
            "transport_diagnostics": true,
            "utf8": size.utf8,
            "colors": size.colors,
            "cell_aspect": size.cell_aspect,
            "pixel_width": size.pixel_width,
            "pixel_height": size.pixel_height,
            "multiplexer": !env::var("TMUX").unwrap_or_default().is_empty()
                || !env::var("STY").unwrap_or_default().is_empty(),
            "software_decode": true,
            "kitty": "probe_on_view",
            "sixel": "probe_on_view",
            "audio_playback": false,
            "bridge_version": 1,
            "automation_terminal_protocol": "ansi/1",
            "automation_protocol": "crossdesk-automation/1",
            "automation_unlock_protocol": "password/1",
            "automation_video": "h264-annexb/1",
            "automation_video_transport": "loopback-websocket/1",
            "automation_video_protocols": ["h264-annexb/1", "nv12/1"],
            "automation_video_decoders": ["auto", "software"],
        });
        println!(
            "{}",
            if arguments.is_empty() {
                report.to_string()
            } else {
                serde_json::to_string_pretty(&report).unwrap_or_default()
            }
        );
        0
    }

    fn bridge_command(arguments: Vec<String>) -> i32 {
        let mut options = SessionOptions {
            network_proxy: env::var("CROSSDESK_NETWORK_PROXY").unwrap_or_default(),
            proxy_username: env::var("CROSSDESK_PROXY_USERNAME").unwrap_or_default(),
            proxy_credential: env::var("CROSSDESK_PROXY_PASSWORD").unwrap_or_default(),
            diagnostic_directory: diagnostic_directory(),
            ..SessionOptions::default()
        };
        let mut stdio = false;
        let mut secret_fd = 3i32;
        let mut iterator = arguments.into_iter();
        while let Some(argument) = iterator.next() {
            match argument.as_str() {
                "--stdio" => stdio = true,
                "--proxy" | "--server" | "--port" | "--quality" | "--credential-fd" => {
                    let Some(value) = iterator.next() else {
                        eprintln!("crossdesk-cli: option value missing");
                        return 1;
                    };
                    let outcome = match argument.as_str() {
                        "--proxy" => crossdesk_minirtc::normalize_network_proxy(&value)
                            .map(|proxy| options.network_proxy = proxy),
                        "--server" => {
                            options.host = value;
                            Some(())
                        }
                        "--port" => number(&value, 1, 65535).map(|port| options.port = port),
                        "--quality" => quality(&mut options, &value),
                        _ => number(&value, 3, 1024).map(|fd| secret_fd = fd),
                    };
                    if outcome.is_none() {
                        eprintln!("crossdesk-cli: invalid option value");
                        return 1;
                    }
                }
                _ => {
                    eprintln!("crossdesk-cli: unsupported option {argument}");
                    return 1;
                }
            }
        }
        if !stdio {
            eprintln!("crossdesk-cli: bridge requires --stdio");
            return 1;
        }
        let Ok(log_directory) = terminal_io::logs() else {
            eprintln!("crossdesk-cli: cannot create private log directory");
            return 1;
        };
        options.log_directory = log_directory.clone();
        let output = terminal_io::duplicate(1);
        if output < 0 {
            eprintln!("crossdesk-cli: cannot preserve output channel");
            return 1;
        }
        eprintln!(
            "{}",
            json!({
                "event": "startup",
                "executable": env::args().next().unwrap_or_default(),
                "terminal_program": env::var("TERM_PROGRAM").unwrap_or_default(),
                "input_shortcuts": "local_commands_v2",
                "log_directory": log_directory,
            })
        );
        bridge::run(output, options, secret_fd)
    }

    fn quality(options: &mut SessionOptions, name: &str) -> Option<()> {
        let (quality, width, height, bitrate) = match name {
            "low" => (0, 640, 360, 1_000_000),
            "balanced" => (1, 1280, 720, 2_500_000),
            "high" => (2, 1920, 1080, 6_000_000),
            "ultra" => (2, 3840, 2160, 12_000_000),
            _ => return None,
        };
        options.quality = quality;
        options.preview_width = width;
        options.preview_height = height;
        options.max_bitrate_bps = bitrate;
        Some(())
    }

    fn number(value: &str, low: i32, high: i32) -> Option<i32> {
        let parsed = value.parse::<i32>().ok()?;
        (low..=high).contains(&parsed).then_some(parsed)
    }

    struct Size {
        utf8: bool,
        colors: i32,
        cell_aspect: f64,
        pixel_width: i32,
        pixel_height: i32,
    }

    fn terminal_size() -> Size {
        let window = terminal_io::get_terminal_size(0);
        let columns = window.columns.max(1);
        let rows = window.rows.max(1);
        let cell_aspect = if window.pixel_width > 0 && window.pixel_height > 0 {
            (f64::from(window.pixel_width) * f64::from(window.rows)
                / (f64::from(window.pixel_height) * f64::from(window.columns)))
            .clamp(0.2, 2.0)
        } else {
            Viewport::default().cell_aspect
        };
        let locale = env::var("LC_ALL")
            .or_else(|_| env::var("LC_CTYPE"))
            .or_else(|_| env::var("LANG"))
            .unwrap_or_default();
        let term = env::var("TERM").unwrap_or_default();
        let color = env::var("COLORTERM").unwrap_or_default();
        let colors = if color == "truecolor" || color == "24bit" {
            24
        } else if term.contains("256color") {
            256
        } else {
            8
        };
        Size {
            utf8: locale.contains("UTF-8") || locale.contains("utf8") || locale.contains("utf-8"),
            colors,
            cell_aspect,
            pixel_width: window.pixel_width * columns / window.columns.max(1),
            pixel_height: window.pixel_height * rows / window.rows.max(1),
        }
    }

    fn diagnostic_directory() -> String {
        let state = env::var("XDG_STATE_HOME")
            .ok()
            .filter(|value| PathBuf::from(value).is_absolute())
            .map(PathBuf::from)
            .or_else(|| {
                env::var("HOME")
                    .ok()
                    .filter(|value| PathBuf::from(value).is_absolute())
                    .map(|home| PathBuf::from(home).join(".local").join("state"))
            });
        state
            .map(|state| {
                state
                    .join("crossdesk-cli")
                    .join("diagnostics")
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_default()
    }
}
