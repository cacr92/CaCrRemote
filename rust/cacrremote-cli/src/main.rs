//! `cacrremote-cli` entry point, from `apps/cli/main.cpp`.
//!
//! `view`, `bridge --stdio`, `agent --stdio` and `diagnostics` are ported.

#[cfg(unix)]
fn main() {
    std::process::exit(platform::run());
}

#[cfg(not(unix))]
fn main() {
    eprintln!("cacrremote-cli: this platform build is not ported yet");
    std::process::exit(1);
}

#[cfg(unix)]
mod platform {
    use std::env;
    use std::path::PathBuf;

    use cacrremote_cli::agent;
    use cacrremote_cli::bridge;
    use cacrremote_cli::terminal_io;
    use cacrremote_cli::view;
    use cacrremote_controller::controller_session::SessionOptions;
    use cacrremote_terminal::{AnsiDetail, Viewport};
    use serde_json::json;

    const HELP: &str = r#"cacrremote-cli <9-digit-device-id> [--renderer auto|ansi|kitty|sixel] [--fps 1..30]
               [--display 0..63] [--control] [--proxy URL] [--server host] [--port 9099]
               [--quality low|balanced|high|ultra] [--ansi-detail quadrant|half] [--zoom 1..32|native]
               [--cell-aspect auto|0.2..2]
cacrremote-cli view <9-digit-device-id> [options] (compatibility alias)
cacrremote-cli doctor [--json]
cacrremote-cli diagnostics [--server host] [--port 9099] [--last-failure]
cacrremote-cli bridge --stdio [--credential-fd 3] [--server host] [--port 9099]

Connect by device ID: read-only and silent by default; hidden credential prompt on the local terminal.
Read-only: c enables control; q or Ctrl+C quits; ? shows local commands.
Ctrl+] enters persistent local mode: c selects control on return; q quits; Esc/Ctrl+C returns.
View keys (read-only/local): +/- zoom at mouse (= also zooms in); f restores the full desktop and resets pan.
Pan: arrows or i up, j left, k down, l right. Read-only mouse: wheel zooms at pointer; click opens native detail.
Local mode: move the mouse to choose the zoom anchor; clicks and wheel do not change the view.
Zoom uses the current center when no mouse position is available or the pointer is outside the picture.
Local mode stays active after commands, paste or focus loss; remote input remains paused.
Ctrl+T and Ctrl+C pass through in control mode; another Ctrl+] leaves local mode and forwards Ctrl+] if control is enabled.
Default ANSI detail: quadrant. Default quality: high (1920x1080); ultra requests up to 3840x2160.
Remote previews prioritize resolution at every frame rate.
Cell aspect is character width/height: auto detects terminal geometry; use --cell-aspect to calibrate.
Display index is zero-based. ANSI cannot reproduce full desktop text at fit scale.
Auto rendering prefers Kitty, then Sixel, then ANSI. Explicit pixel renderers require a successful probe.
--fps controls local output (default 30). Without it, remote preview adapts to measured output speed.
Explicit --fps keeps a fixed preview request. Kitty transport fallback keeps the local target unchanged.
Preview requests above 15 use the negotiated interactive 30 FPS stream; lower requests use 1/8/15 FPS.
bridge: private NDJSON v1, default 8 FPS, credentials on a separate inherited descriptor.
agent: cacrremote-automation/1, structured actions and PNG screenshots; no terminal required.
No IP direct connection, audio playback, clipboard or file transfer support.
"#;

    struct Settings {
        options: SessionOptions,
        renderer: String,
        detail: AnsiDetail,
        zoom: f64,
        cell_aspect: f64,
        native: bool,
        control: bool,
        stdio: bool,
        secret_fd: i32,
        fps_explicit: bool,
        last_failure: bool,
        video_ws: bool,
    }

    pub fn run() -> i32 {
        match std::panic::catch_unwind(run_inner) {
            Ok(code) => code,
            Err(error) => {
                eprintln!(
                    "cacrremote-cli: {}",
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
        let arguments: Vec<String> = env::args().skip(1).collect();
        if arguments.is_empty() || arguments[0] == "--help" {
            print!("{HELP}");
            return 0;
        }
        if arguments[0] == "doctor" {
            return doctor(&arguments[1..]);
        }
        let mut command = arguments[0].clone();
        let mut index = 1;
        if !matches!(
            command.as_str(),
            "view" | "bridge" | "agent" | "diagnostics"
        ) {
            if !(command.len() == 9 && command.bytes().all(|byte| byte.is_ascii_digit())) {
                eprintln!("cacrremote-cli: expected a 9-digit device ID or a command; use --help");
                return 1;
            }
            command = "view".to_string();
            index = 0;
        }
        let device = if command == "view" {
            let Some(device) = arguments.get(index) else {
                eprintln!("cacrremote-cli: device ID required");
                return 1;
            };
            if device.len() != 9 || !device.bytes().all(|byte| byte.is_ascii_digit()) {
                eprintln!("cacrremote-cli: device ID must contain 9 digits");
                return 1;
            }
            index += 1;
            device.clone()
        } else {
            String::new()
        };
        let settings = match parse(&command, &arguments[index..]) {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!("cacrremote-cli: {error}");
                return 1;
            }
        };
        match command.as_str() {
            "view" => run_view(&device, settings),
            "bridge" => run_bridge(settings),
            "agent" => run_agent(settings),
            "diagnostics" => run_diagnostics(settings),
            other => {
                eprintln!("cacrremote-cli: {other} is not ported yet");
                1
            }
        }
    }

    fn parse(command: &str, arguments: &[String]) -> Result<Settings, String> {
        let mut settings = Settings {
            options: SessionOptions {
                network_proxy: env::var("CACRREMOTE_NETWORK_PROXY").unwrap_or_default(),
                proxy_username: env::var("CACRREMOTE_PROXY_USERNAME").unwrap_or_default(),
                proxy_credential: env::var("CACRREMOTE_PROXY_PASSWORD").unwrap_or_default(),
                diagnostic_directory: diagnostic_directory(),
                ..SessionOptions::default()
            },
            renderer: "auto".to_string(),
            detail: AnsiDetail::Quadrant,
            zoom: 1.0,
            cell_aspect: 0.0,
            native: false,
            control: false,
            stdio: false,
            secret_fd: 3,
            fps_explicit: false,
            last_failure: false,
            video_ws: false,
        };
        if command == "agent" {
            settings.options.fps = 30;
        }
        let mut iterator = arguments.iter();
        while let Some(argument) = iterator.next() {
            match argument.as_str() {
                "--control" if command == "view" => settings.control = true,
                "--stdio" if command != "view" => settings.stdio = true,
                "--video-ws" if command == "agent" => settings.video_ws = true,
                "--last-failure" if command == "diagnostics" => settings.last_failure = true,
                "--proxy" | "--server" | "--port" | "--quality" | "--log-dir" | "--fps"
                | "--display" | "--renderer" | "--ansi-detail" | "--cell-aspect" | "--zoom"
                | "--credential-fd" => {
                    let value = iterator
                        .next()
                        .ok_or_else(|| "option value missing".to_string())?;
                    match argument.as_str() {
                        "--proxy" => {
                            let normalized = cacrremote_minirtc::normalize_network_proxy(value)
                                .filter(|proxy| !proxy.is_empty())
                                .ok_or_else(|| "invalid network proxy address".to_string())?;
                            if !settings.options.network_proxy.is_empty()
                                && (!settings.options.proxy_username.is_empty()
                                    || !settings.options.proxy_credential.is_empty())
                            {
                                let original = cacrremote_minirtc::normalize_network_proxy(
                                    &settings.options.network_proxy,
                                )
                                .unwrap_or_default();
                                if original != normalized {
                                    return Err(
                                        "proxy credentials are scoped to CACRREMOTE_NETWORK_PROXY"
                                            .to_string(),
                                    );
                                }
                            }
                            settings.options.network_proxy = normalized;
                        }
                        "--server" => settings.options.host = value.clone(),
                        "--port" => settings.options.port = number(value, 1, 65535)?,
                        "--log-dir" if command == "agent" => {
                            settings.options.log_directory = value.clone();
                        }
                        "--fps" if command == "view" => {
                            settings.options.fps = number(value, 1, 30)?;
                            settings.fps_explicit = true;
                        }
                        "--display" if command == "view" => {
                            settings.options.display = number(value, 0, 63)?;
                        }
                        "--renderer" if command == "view" => settings.renderer = value.clone(),
                        "--quality" => quality(&mut settings.options, value)?,
                        "--ansi-detail" if command == "view" => {
                            settings.detail = match value.as_str() {
                                "half" => AnsiDetail::Half,
                                "quadrant" => AnsiDetail::Quadrant,
                                _ => return Err("ansi-detail must be half or quadrant".into()),
                            };
                        }
                        "--cell-aspect" if command == "view" => {
                            settings.cell_aspect = if value == "auto" {
                                0.0
                            } else {
                                value
                                    .parse::<f64>()
                                    .ok()
                                    .filter(|aspect| {
                                        aspect.is_finite() && (0.2..=2.0).contains(aspect)
                                    })
                                    .ok_or_else(|| {
                                        "cell aspect must be auto or 0.2..2".to_string()
                                    })?
                            };
                        }
                        "--zoom" if command == "view" => {
                            settings.native = value == "native";
                            settings.zoom = if settings.native {
                                1.0
                            } else {
                                f64::from(number(value, 1, 32)?)
                            };
                        }
                        "--credential-fd" if command != "view" => {
                            settings.secret_fd = number(value, 3, 1024)?;
                        }
                        _ => return Err("unsupported option".to_string()),
                    }
                }
                other => return Err(format!("unsupported option {other}")),
            }
        }
        if !matches!(
            settings.renderer.as_str(),
            "auto" | "ansi" | "kitty" | "sixel"
        ) {
            return Err("unknown renderer".into());
        }
        if command != "view" && !settings.stdio && command != "diagnostics" {
            return Err("automation and bridge require --stdio".into());
        }
        Ok(settings)
    }

    fn run_view(device: &str, settings: Settings) -> i32 {
        let Ok(log_directory) = terminal_io::logs() else {
            eprintln!("cacrremote-cli: cannot create private log directory");
            return 1;
        };
        let mut options = settings.options;
        options.log_directory = log_directory;
        let output = terminal_io::duplicate(1);
        if output < 0 {
            eprintln!("cacrremote-cli: cannot preserve output channel");
            return 1;
        }
        let log = terminal_io::open_log(&format!("{}/client.log", options.log_directory));
        if log < 0 || terminal_io::redirect(log, 2) < 0 {
            eprintln!("cacrremote-cli: cannot open diagnostic log");
            return 1;
        }
        terminal_io::close(log);
        if terminal_io::redirect(2, 1) < 0 {
            eprintln!("cacrremote-cli: cannot isolate protocol output");
            return 1;
        }
        eprintln!(
            "{}",
            json!({
                "event": "startup",
                "executable": env::args().next().unwrap_or_default(),
                "terminal_program": env::var("TERM_PROGRAM").unwrap_or_default(),
                "input_shortcuts": "local_commands_v2",
                "log_directory": options.log_directory,
            })
        );
        let view_options = view::ViewOptions {
            renderer: settings.renderer,
            control: settings.control,
            detail: settings.detail,
            zoom: settings.zoom,
            native: settings.native,
            cell_aspect: settings.cell_aspect,
            fps_explicit: settings.fps_explicit,
        };
        match view::view(options.clone(), device, output, view_options) {
            Ok(code) => code,
            Err(error) => {
                let mut message = format!("cacrremote-cli: {error}\r\n");
                if error == "connection_lost" {
                    message.push_str("The remote connection was lost after connecting.\r\n");
                }
                message.push_str(&format!("Diagnostics: {}\r\n", options.log_directory));
                terminal_io::write(output, message.as_bytes());
                1
            }
        }
    }

    fn run_diagnostics(settings: Settings) -> i32 {
        match cacrremote_minirtc::read_diagnostic_report(
            &settings.options.diagnostic_directory,
            &settings.options.host,
            settings.options.port,
            settings.last_failure,
        ) {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(error) => {
                eprintln!("cacrremote-cli: {error}");
                1
            }
        }
    }

    fn run_bridge(settings: Settings) -> i32 {
        let Ok(log_directory) = terminal_io::logs() else {
            eprintln!("cacrremote-cli: cannot create private log directory");
            return 1;
        };
        let mut options = settings.options;
        options.log_directory = log_directory.clone();
        let output = terminal_io::duplicate(1);
        if output < 0 {
            eprintln!("cacrremote-cli: cannot preserve output channel");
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
        bridge::run(output, options, settings.secret_fd)
    }

    fn run_agent(settings: Settings) -> i32 {
        let Ok(log_directory) = terminal_io::logs() else {
            eprintln!("cacrremote-cli: cannot create private log directory");
            return 1;
        };
        let mut options = settings.options;
        if options.log_directory.is_empty() {
            options.log_directory = log_directory;
        }
        let output = terminal_io::duplicate(1);
        if output < 0 {
            eprintln!("cacrremote-cli: cannot preserve output channel");
            return 1;
        }
        let log = terminal_io::open_log(&format!("{}/client.log", options.log_directory));
        if log < 0 || terminal_io::redirect(log, 2) < 0 {
            eprintln!("cacrremote-cli: cannot open diagnostic log");
            return 1;
        }
        terminal_io::close(log);
        if terminal_io::redirect(2, 1) < 0 {
            eprintln!("cacrremote-cli: cannot isolate protocol output");
            return 1;
        }
        eprintln!(
            "{}",
            json!({
                "event": "startup",
                "executable": env::args().next().unwrap_or_default(),
                "terminal_program": env::var("TERM_PROGRAM").unwrap_or_default(),
                "input_shortcuts": "local_commands_v2",
                "log_directory": options.log_directory,
            })
        );
        match agent::Automation::new(output, options, settings.secret_fd, settings.video_ws) {
            Some(mut automation) => automation.run(),
            None => {
                eprintln!("cacrremote-cli: cannot initialize automation channel");
                1
            }
        }
    }

    fn doctor(arguments: &[String]) -> i32 {
        if arguments.len() > 1 || arguments.first().is_some_and(|value| value != "--json") {
            eprintln!("cacrremote-cli: doctor accepts only --json");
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
            "automation_protocol": "cacrremote-automation/1",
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

    fn quality(options: &mut SessionOptions, name: &str) -> Result<(), String> {
        let (quality, width, height, bitrate) = match name {
            "low" => (0, 640, 360, 1_000_000),
            "balanced" => (1, 1280, 720, 2_500_000),
            "high" => (2, 1920, 1080, 6_000_000),
            "ultra" => (2, 3840, 2160, 12_000_000),
            _ => return Err("quality must be low, balanced, high or ultra".into()),
        };
        options.quality = quality;
        options.preview_width = width;
        options.preview_height = height;
        options.max_bitrate_bps = bitrate;
        Ok(())
    }

    fn number(value: &str, low: i32, high: i32) -> Result<i32, String> {
        let parsed = value
            .parse::<i32>()
            .map_err(|_| "numeric option out of range".to_string())?;
        if (low..=high).contains(&parsed) {
            Ok(parsed)
        } else {
            Err("numeric option out of range".into())
        }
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
                    .join("cacrremote-cli")
                    .join("diagnostics")
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_default()
    }
}
