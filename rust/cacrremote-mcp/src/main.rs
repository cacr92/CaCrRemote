//! Port of `apps/mcp/src/main.ts`: the `cacrremote-mcp` command line.
//!
//! Commands: `serve --stdio`, `setup`, and `view`. The MCP host runs `serve`;
//! setup and view are the user's local terminal entry points.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use cacrremote_mcp::browser::{open_url, pair_browser, BrowserPanel};
use cacrremote_mcp::common::{self, failure, Failure};
use cacrremote_mcp::engine::Sessions;
use cacrremote_mcp::schema;
use cacrremote_mcp::server::{Server, VERSION};
use cacrremote_mcp::store::{
    Authorization, Config, Credential, DeviceStore, KeyringCredentials, Panel, Update, VideoOptions,
};
use cacrremote_mcp::terminal::TerminalPanel;
use cacrremote_mcp::terminal_view::terminal_view;

const HELP: &str = "cacrremote-mcp serve --stdio [--panel auto|apps|browser|terminal|off] [--browser-launch auto|host|system] [--video-path browser|minirtc] [--video-decoder auto|software] [--config-dir directory]\nDefaults: --panel=auto --browser-launch=auto (Codex/DeepSeek Harness: host sidebar browser; other clients: local environment/system browser)\nExplicit host sidebar: --panel=browser --browser-launch=host\nSystem browser: --panel=browser --browser-launch=system\ncacrremote-mcp view --view VIEW_ID [--config-dir directory] [--cell-aspect 0.5]\ncacrremote-mcp setup [--config-dir directory]\ncacrremote-mcp setup --open-panel --view VIEW_ID [--config-dir directory]\nDevelopment: --native-binary /absolute/path/to/cacrremote-cli\n";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static CLEANED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Options {
    values: std::collections::HashMap<String, String>,
    flags: std::collections::HashSet<String>,
    positionals: Vec<String>,
}

impl Options {
    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

fn parse_options(args: &[String]) -> Result<Options, Failure> {
    let value_flags = [
        "panel",
        "browser-launch",
        "video-path",
        "video-decoder",
        "config-dir",
        "native-binary",
        "view",
        "cell-aspect",
    ];
    let boolean_flags = ["stdio", "open-panel", "help", "version"];
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if let Some(name) = argument.strip_prefix("--") {
            let (name, inline) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (name, None),
            };
            if boolean_flags.contains(&name) {
                if inline.is_some() {
                    return Err(Failure::new("INVALID_COMMAND"));
                }
                options.flags.insert(name.to_string());
            } else if value_flags.contains(&name) {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| Failure::new("INVALID_COMMAND"))?
                    }
                };
                options.values.insert(name.to_string(), value);
            } else {
                return Err(Failure::new("INVALID_COMMAND"));
            }
        } else {
            options.positionals.push(argument.clone());
        }
        index += 1;
    }
    Ok(options)
}

fn run() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = parse_options(&args)?;
    if options.flag("version") {
        println!("{VERSION}");
        return Ok(());
    }
    if options.flag("help") || options.positionals.is_empty() {
        print!("{HELP}");
        return Ok(());
    }
    if options.positionals.len() != 1
        || !["serve", "setup", "view"].contains(&options.positionals[0].as_str())
    {
        return Err(Failure::new("INVALID_COMMAND"));
    }
    let directory = options
        .value("config-dir")
        .map(str::to_string)
        .or_else(|| std::env::var("CACRREMOTE_MCP_CONFIG_DIR").ok());
    let store = DeviceStore::new(directory.as_deref());
    store.initialize()?;
    match options.positionals[0].as_str() {
        "view" => {
            let view = options
                .value("view")
                .ok_or_else(|| Failure::new("VIEW_REQUIRED"))?;
            let aspect = options
                .value("cell-aspect")
                .map(|value| value.parse::<f64>().unwrap_or(f64::NAN))
                .unwrap_or(0.5);
            terminal_view(&store.directory.to_string_lossy(), view, aspect)
        }
        "setup" => {
            if options.flag("open-panel") && options.value("view").is_none() {
                return Err(Failure::new("VIEW_REQUIRED"));
            }
            let view = if options.flag("open-panel") {
                options.value("view")
            } else {
                None
            };
            setup(store, view)
        }
        _ => serve(store, &options),
    }
}

fn serve(store: DeviceStore, options: &Options) -> Result<(), Failure> {
    if !options.flag("stdio") {
        return Err(Failure::new("STDIO_REQUIRED"));
    }
    let config = store.config()?;
    let policy_text = options
        .value("panel")
        .map(str::to_string)
        .unwrap_or_else(|| panel_name(config.panel).to_string());
    if !schema::panel(&policy_text) {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    let policy: Panel =
        serde_json::from_value(json!(policy_text)).map_err(|_| Failure::new("INVALID_ARGUMENT"))?;
    let launch = options.value("browser-launch").unwrap_or("auto");
    if !schema::browser_launch(launch) {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    // Other explicit panel policies do not use the browser launch default.
    if launch == "host" && !matches!(policy, Panel::Auto | Panel::Browser) {
        return Err(Failure::new("BROWSER_LAUNCH_REQUIRES_BROWSER"));
    }
    let video = video_options(options, &config)?;
    let native = options
        .value("native-binary")
        .map(str::to_string)
        .or_else(|| std::env::var("CACRREMOTE_NATIVE_BINARY").ok());
    let sessions = Sessions::new(store, policy, native, Some(video));
    let browser = BrowserPanel::new(Arc::clone(&sessions), launch);
    let terminal = Arc::new(TerminalPanel::new(Arc::clone(&sessions)));
    let server = Server::new(
        Arc::clone(&sessions),
        browser.clone(),
        Arc::clone(&terminal),
    );
    serve_signals(
        Arc::clone(&sessions),
        browser.clone(),
        Arc::clone(&terminal),
    );
    let outcome = server.serve_stdio();
    cleanup(&sessions, &browser, &terminal);
    outcome
}

fn video_options(options: &Options, config: &Config) -> Result<VideoOptions, Failure> {
    let decode_path = options
        .value("video-path")
        .map(str::to_string)
        .unwrap_or_else(|| {
            match config.video.decode_path {
                cacrremote_mcp::store::DecodePath::Browser => "browser",
                cacrremote_mcp::store::DecodePath::Minirtc => "minirtc",
            }
            .to_string()
        });
    let decoder = options
        .value("video-decoder")
        .map(str::to_string)
        .unwrap_or_else(|| {
            match config.video.decoder {
                cacrremote_mcp::store::Decoder::Auto => "auto",
                cacrremote_mcp::store::Decoder::Software => "software",
            }
            .to_string()
        });
    serde_json::from_value(json!({"decode_path": decode_path, "decoder": decoder}))
        .map_err(|_| Failure::new("INVALID_ARGUMENT"))
}

fn panel_name(panel: Panel) -> &'static str {
    match panel {
        Panel::Auto => "auto",
        Panel::Apps => "apps",
        Panel::Browser => "browser",
        Panel::Terminal => "terminal",
        Panel::Off => "off",
    }
}

fn cleanup(sessions: &Arc<Sessions>, browser: &BrowserPanel, terminal: &TerminalPanel) {
    if CLEANED.swap(true, Ordering::SeqCst) {
        return;
    }
    terminal.close();
    browser.close();
    sessions.close();
}

#[cfg(unix)]
extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Signals cannot close panels safely; a helper thread closes them once the
/// flag is set and then exits.
fn serve_signals(sessions: Arc<Sessions>, browser: BrowserPanel, terminal: Arc<TerminalPanel>) {
    #[cfg(unix)]
    {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores an atomic flag.
            unsafe { libc::signal(signal, interrupted as *const () as libc::sighandler_t) };
        }
        std::thread::spawn(move || loop {
            if INTERRUPTED.load(Ordering::SeqCst) {
                cleanup(&sessions, &browser, &terminal);
                std::process::exit(0);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
    }
    #[cfg(not(unix))]
    {
        let _ = (sessions, browser, terminal);
    }
}

fn setup(store: DeviceStore, view: Option<&str>) -> Result<(), Failure> {
    #[cfg(not(unix))]
    {
        let _ = (store, view);
        return Err(Failure::new("SETUP_REQUIRES_TERMINAL"));
    }
    #[cfg(unix)]
    {
        // SAFETY: isatty only inspects the descriptors.
        if unsafe { libc::isatty(0) } != 1 || unsafe { libc::isatty(1) } != 1 {
            return Err(Failure::new("SETUP_REQUIRES_TERMINAL"));
        }
        if let Some(view) = view {
            let url = pair_browser(&store.directory.to_string_lossy(), view)
                .ok_or_else(|| Failure::new("PANEL_NOT_FOUND"))?;
            if open_url(&url) {
                println!("浏览器配对入口已打开。");
            } else {
                println!("请在本机浏览器打开下方一次性链接（60 秒有效，不要发送到聊天）：\n{url}");
            }
            return Ok(());
        }
        setup_device(&store)
    }
}

#[cfg(unix)]
fn setup_device(store: &DeviceStore) -> Result<(), Failure> {
    use cacrremote_mcp::terminal_view::ask;

    let config = store.config()?;
    print!("CaCrRemote MCP · 本地设备配置\n密码只保存到系统凭据库，不写入设备配置。\n");
    let ask_value = |label: &str| -> Result<String, Failure> {
        ask(label, false).map(|value| value.unwrap_or_default())
    };
    let name = ask_value("设备别名：")?;
    let previous = config
        .devices
        .iter()
        .find(|device| device.alias == name)
        .cloned();
    let device_id = match &previous {
        Some(device) => device.device_id.clone(),
        None => ask_value("9 位设备 ID：")?,
    };
    let server = match &previous {
        Some(device) => device.server.clone(),
        None => {
            let answer = ask_value(&format!("服务器 [{}]：", config.server))?;
            if answer.is_empty() {
                config.server.clone()
            } else {
                answer
            }
        }
    };
    let port = match &previous {
        Some(device) => device.port,
        None => {
            let answer = ask_value(&format!("端口 [{}]：", config.port))?;
            answer.parse::<u16>().unwrap_or(config.port).max(1)
        }
    };
    let permission = ask_value("允许未来自动连接？[n / observe / control]：")?;
    let environment = ask_value("使用现有密码环境变量（留空使用系统凭据库）：")?;
    let password = if environment.is_empty() {
        ask("访问密码（隐藏输入，可为空）：", true)?.unwrap_or_default()
    } else {
        String::new()
    };
    let mut request = json!({
        "device_id": device_id,
        "label": name,
        "server": server,
        "port": port,
    });
    if environment.is_empty() {
        request["password"] = json!(password);
    }
    schema::ui_connect(&request)?;
    let mut device = cacrremote_mcp::store::Device {
        alias: name,
        device_id,
        server,
        port,
        authorization: match permission.as_str() {
            "observe" => Some(Authorization::Observe),
            "control" => Some(Authorization::Control),
            _ => None,
        },
        credential: None,
        environment_variable: None,
        unlock_credential: None,
        unlock_environment_variable: None,
    };
    if !environment.is_empty() {
        device.credential = Some(Credential::Environment);
        device.environment_variable = Some(environment.clone());
    }
    if let Some(previous) = previous {
        if previous.unlock_credential.is_some() {
            device.unlock_credential = previous.unlock_credential;
            device.unlock_environment_variable = previous.unlock_environment_variable;
        }
    }
    let mut unlock_secret: Option<String> = None;
    if ask_value("配置锁屏密码，供 Agent 后续自动解锁？[y/N]：")?.to_lowercase() == "y"
    {
        let variable = ask_value("锁屏密码环境变量名称（留空使用系统凭据库）：")?;
        if variable.is_empty() {
            let secret = ask("系统锁屏密码（隐藏输入）：", true)?.unwrap_or_default();
            if !common::is_unlock_password(&secret) {
                return Err(Failure::new("INVALID_ARGUMENT"));
            }
            unlock_secret = Some(secret);
        } else {
            device.unlock_credential = Some(Credential::Environment);
            device.unlock_environment_variable = Some(variable);
        }
    }
    let password = if environment.is_empty() {
        Some(password.as_str())
    } else {
        None
    };
    store.save(
        device,
        password,
        unlock_secret.as_deref(),
        Update::Device,
        &KeyringCredentials,
    )?;
    println!("已保存。Agent 可调用 cacrremote_list_devices；自动连接仍需有效授权和凭据。");
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let report = failure(&error);
        let code = report
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("INTERNAL_ERROR");
        match report.get("reason").and_then(Value::as_str) {
            Some(reason) => eprintln!("cacrremote-mcp: {code} ({reason})"),
            None => eprintln!("cacrremote-mcp: {code}"),
        }
        std::process::exit(1);
    }
}
