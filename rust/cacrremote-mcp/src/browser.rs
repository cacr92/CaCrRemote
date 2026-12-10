//! Port of `apps/mcp/src/browser.ts`: the loopback HTTP panel the user pairs a
//! browser with, its single-use launchers and the setup IPC channel.
//!
//! The listener binds 127.0.0.1 only, rejects foreign Host/Origin headers, and
//! keeps every pairing credential out of tool results.
//!
//! shortcut: the setup channel is a Unix domain socket; the Windows named pipe
//! arrives with the platform unit. HTTP requests are one per connection.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::browser_host::{browser_next_step, BrowserHost};
use crate::common::{self, Failure};
use crate::engine::now_ms;
use crate::engine::Sessions;
use crate::environment::display_environment;
use crate::sessions::{View, ViewPanel};
use crate::store::Panel;

const GRANT_TTL_MS: u64 = 60_000;
const CLIENT_TTL_MS: u64 = 12 * 60 * 60 * 1000;
const MAX_GRANTS: usize = 32;
const MAX_CLIENTS: usize = 32;
const MAX_BODY_BYTES: usize = 65_536;
const MAX_HEADER_BYTES: usize = 16_384;
const MAX_HEADERS: usize = 32;

pub fn open_url(url: &str) -> bool {
    if !display_environment(std::env::consts::OS, &std::env::vars().collect(), false).gui {
        return false;
    }
    let (command, args) = if cfg!(target_os = "windows") {
        ("rundll32.exe", vec!["url.dll,FileProtocolHandler", url])
    } else if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else {
        ("xdg-open", vec![url])
    };
    let mut child = match std::process::Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                // The opener stays alive with the browser; that is not failure.
                return true;
            }
            Err(_) => return false,
        }
    }
}

#[derive(Clone)]
struct Grant {
    view: String,
    generation: u64,
    expires: u64,
    directory: Option<PathBuf>,
    launcher: Option<String>,
}

struct Client {
    csrf: String,
    views: HashSet<String>,
    expires: u64,
}

struct Inner {
    sessions: Arc<Sessions>,
    launch: String,
    closed: AtomicBool,
    start: Mutex<()>,
    origin: Mutex<String>,
    cookie: String,
    html: Mutex<String>,
    grants: Mutex<HashMap<String, Grant>>,
    launchers: Mutex<HashMap<String, String>>,
    clients: Mutex<HashMap<String, Client>>,
    descriptor: Mutex<Option<PathBuf>>,
    ipc_path: Mutex<Option<String>>,
}

#[derive(Clone)]
pub struct BrowserPanel {
    inner: Arc<Inner>,
}

impl BrowserPanel {
    pub fn new(sessions: Arc<Sessions>, launch: &str) -> Self {
        Self {
            inner: Arc::new(Inner {
                sessions,
                launch: launch.to_string(),
                closed: AtomicBool::new(false),
                start: Mutex::new(()),
                origin: Mutex::new(String::new()),
                cookie: format!("cacrremote_{}", common::token()),
                html: Mutex::new(String::new()),
                grants: Mutex::new(HashMap::new()),
                launchers: Mutex::new(HashMap::new()),
                clients: Mutex::new(HashMap::new()),
                descriptor: Mutex::new(None),
                ipc_path: Mutex::new(None),
            }),
        }
    }

    pub fn connect_domains(&self) -> Result<Vec<String>, Failure> {
        self.start()?;
        // Native processes own ephemeral video ports, including after reconnect.
        Ok(vec![self.origin()?, "ws://127.0.0.1:*".into()])
    }

    pub fn video(&self, view: &View) -> Result<Value, Failure> {
        self.start()?;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        let origin = self.origin()?;
        self.inner.sessions.open_video(view, &origin)
    }

    pub fn open(&self, view: &View, host: Option<BrowserHost>) -> Result<Value, Failure> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        self.start()?;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        let (key, _grant, url) = self.bootstrap(view)?;
        let launch = if self.inner.launch == "auto" {
            if host.is_some() {
                "host"
            } else {
                "system"
            }
        } else {
            self.inner.launch.as_str()
        };
        let mut launcher: Option<String> = None;
        let mut opened = false;
        let outcome = (|| -> Result<(), Failure> {
            if launch == "host" && host == Some(BrowserHost::DeepseekHarness) {
                // Harness rejects file: navigation. Keep the bootstrap credential
                // out of tool results and exchange a separate single-use launcher.
                let token = common::token();
                self.inner
                    .launchers
                    .lock()
                    .unwrap()
                    .insert(token.clone(), key.clone());
                self.grant_update(&key, |grant| grant.launcher = Some(token.clone()));
                launcher = Some(format!("{}/launch/{token}", self.origin()?));
            } else if launch == "host" {
                // The host opens a local document, never a model-visible bearer URL.
                let directory =
                    std::env::temp_dir().join(format!("cacrremote-mcp-launch-{}", common::token()));
                std::fs::create_dir_all(&directory)
                    .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))?;
                let path = directory.join("open.html");
                let page = format!(
                    "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; base-uri 'none'\"><meta http-equiv=\"refresh\" content=\"0;url={url}\"><title>CaCrRemote MCP</title></head><body><p>正在打开 CaCrRemote…</p><a href=\"{url}\" rel=\"noreferrer\">打开画面</a></body></html>"
                );
                write_private(&path, page.as_bytes())?;
                self.grant_update(&key, |grant| grant.directory = Some(directory.clone()));
                if self.inner.closed.load(Ordering::SeqCst)
                    || self.inner.grants.lock().unwrap().get(&key).is_none()
                {
                    return Err(Failure::new("PANEL_CLOSED"));
                }
                launcher = Some(file_url(&path));
            } else {
                opened = open_url(&url);
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            self.remove_grant(&key);
            return Err(error);
        }
        let Some(grant) = self.inner.grants.lock().unwrap().get(&key).cloned() else {
            return Err(Failure::new("PANEL_CLOSED"));
        };
        let mut value = Value::Object(self.inner.sessions.describe(view));
        value["browser_opened"] = json!(opened);
        value["browser_url"] = json!(self.origin()?);
        value["browser_launch"] = json!(launch);
        if let Some(host) = host {
            value["browser_host"] = json!(match host {
                BrowserHost::Codex => "codex",
                BrowserHost::DeepseekHarness => "deepseek-harness",
            });
        }
        if let Some(launcher) = launcher {
            value["browser_launch_url"] = json!(launcher);
            value["browser_launch_expires_in_ms"] = json!(grant.expires.saturating_sub(now_ms()));
            value["browser_launch_expires_at_ms"] = json!(grant.expires);
            value["next_step"] = json!(browser_next_step(host));
        }
        value["pairing_command"] = json!({
            "command": "cacrremote-mcp",
            "args": [
                "setup",
                "--open-panel",
                "--view",
                view.id,
                "--config-dir",
                self.inner.sessions.store.directory,
            ],
        });
        Ok(value)
    }

    fn origin(&self) -> Result<String, Failure> {
        let origin = self.inner.origin.lock().unwrap().clone();
        if origin.is_empty() {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        Ok(origin)
    }

    fn grant_update<F: FnOnce(&mut Grant)>(&self, key: &str, change: F) {
        if let Some(grant) = self.inner.grants.lock().unwrap().get_mut(key) {
            change(grant);
        }
    }

    fn bootstrap(&self, view: &View) -> Result<(String, Grant, String), Failure> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        if view.panel != ViewPanel::Browser
            || !matches!(self.inner.sessions.policy, Panel::Auto | Panel::Browser)
        {
            return Err(Failure::new("PANEL_POLICY_DENIED"));
        }
        let mut grants = self.inner.grants.lock().unwrap();
        let now = now_ms();
        grants.retain(|_, grant| grant.expires > now);
        if grants.len() >= MAX_GRANTS {
            return Err(Failure::new("VIEW_LIMIT"));
        }
        let key = common::token();
        let grant = Grant {
            view: view.id.clone(),
            generation: view.generation,
            expires: now + GRANT_TTL_MS,
            directory: None,
            launcher: None,
        };
        grants.insert(key.clone(), grant.clone());
        drop(grants);
        let url = format!("{}/#bootstrap={key}", self.origin()?);
        Ok((key, grant, url))
    }

    fn remove_grant(&self, key: &str) {
        let grant = self.inner.grants.lock().unwrap().remove(key);
        if let Some(grant) = grant {
            if let Some(launcher) = grant.launcher {
                self.inner.launchers.lock().unwrap().remove(&launcher);
            }
            if let Some(directory) = grant.directory {
                let _ = std::fs::remove_dir_all(directory);
            }
        }
    }

    fn start(&self) -> Result<(), Failure> {
        let _guard = self.inner.start.lock().unwrap();
        if !self.inner.origin.lock().unwrap().is_empty() {
            return Ok(());
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        let html = read_viewer_html()?;
        *self.inner.html.lock().unwrap() = html;
        let listener =
            TcpListener::bind(("127.0.0.1", 0)).map_err(|_| Failure::new("PANEL_CLOSED"))?;
        let port = listener
            .local_addr()
            .map_err(|_| Failure::new("PANEL_CLOSED"))?
            .port();
        *self.inner.origin.lock().unwrap() = format!("http://127.0.0.1:{port}");
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        start_accepting(&self.inner, listener);
        if let Err(error) = start_ipc(&self.inner) {
            self.inner.closed.store(true, Ordering::SeqCst);
            return Err(error);
        }
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        let sweeper = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            while !sweeper.closed.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
                let now = now_ms();
                let expired: Vec<String> = sweeper
                    .grants
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, grant)| grant.expires <= now)
                    .map(|(key, _)| key.clone())
                    .collect();
                for key in expired {
                    BrowserPanel {
                        inner: Arc::clone(&sweeper),
                    }
                    .remove_grant(&key);
                }
                sweeper
                    .clients
                    .lock()
                    .unwrap()
                    .retain(|_, client| client.expires > now);
            }
        });
        Ok(())
    }

    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.sessions.revoke_video(None);
        let keys: Vec<String> = self.inner.grants.lock().unwrap().keys().cloned().collect();
        for key in keys {
            self.remove_grant(&key);
        }
        self.inner.clients.lock().unwrap().clear();
        self.inner.launchers.lock().unwrap().clear();
        if let Some(descriptor) = self.inner.descriptor.lock().unwrap().take() {
            let _ = std::fs::remove_file(descriptor);
        }
        #[cfg(unix)]
        if let Some(path) = self.inner.ipc_path.lock().unwrap().take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn read_viewer_html() -> Result<String, Failure> {
    read_viewer("viewer-browser.html")
}

/// The MCP Apps resource document, same build output as the browser panel.
pub fn viewer_apps_html() -> Result<String, Failure> {
    read_viewer("viewer-apps.html")
}

fn read_viewer(file: &str) -> Result<String, Failure> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("CACRREMOTE_MCP_VIEWER") {
        candidates.push(PathBuf::from(path));
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.push(directory.join(file));
        }
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/mcp/dist")
            .join(file),
    );
    for path in candidates {
        if let Ok(html) = std::fs::read_to_string(&path) {
            return Ok(html);
        }
    }
    Err(Failure::new("VIEWER_UNAVAILABLE"))
}

/// The panel's node-side build writes `viewer-browser.html`; Rust serves it
/// verbatim and only substitutes the CSP nonce.
fn page_with_nonce(html: &str, nonce: &str) -> String {
    html.replace("__CACRREMOTE_NONCE__", nonce)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))?;
    file.write_all(bytes)
        .and_then(|_| file.flush())
        .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))
}

fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

fn start_accepting(inner: &Arc<Inner>, listener: TcpListener) {
    let _ = listener.set_nonblocking(true);
    let accepting = Arc::clone(inner);
    std::thread::spawn(move || loop {
        if accepting.closed.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&accepting);
                std::thread::spawn(move || {
                    let _ = serve(&state, stream);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    });
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Reply {
    code: u16,
    value: Value,
    page: Option<(String, String)>,
    location: Option<String>,
    extra: Vec<(String, String)>,
}

impl Reply {
    fn json(code: u16, value: Value) -> Self {
        Self {
            code,
            value,
            page: None,
            location: None,
            extra: Vec::new(),
        }
    }

    fn page(html: String, nonce: String) -> Self {
        Self {
            code: 200,
            value: Value::Null,
            page: Some((html, nonce)),
            location: None,
            extra: Vec::new(),
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            code: 302,
            value: Value::Null,
            page: None,
            location: Some(location),
            extra: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: String) -> Self {
        self.extra.push((name.to_string(), value));
        self
    }
}

fn serve(inner: &Arc<Inner>, mut stream: TcpStream) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(45)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let request = match read_request(&mut stream) {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(error) => {
            return write_reply(&mut stream, &Reply::json(400, error_value(&error)));
        }
    };
    let reply = handle(inner, &request);
    write_reply(&mut stream, &reply)
}

fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, Failure> {
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|_| Failure::new("PANEL_CLOSED"))?,
    );
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|_| Failure::new("PANEL_CLOSED"))?;
        if read == 0 {
            return Ok(None);
        }
        if head.len() + line.len() > MAX_HEADER_BYTES {
            return Err(Failure::new("MESSAGE_TOO_LARGE"));
        }
        let done = line == "\r\n" || line == "\n";
        head.extend_from_slice(line.as_bytes());
        if done {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let mut lines = text.split("\r\n").filter(|line| !line.is_empty());
    let Some(request_line) = lines.next() else {
        return Err(Failure::new("INVALID_ARGUMENT"));
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(Failure::new("INVALID_ARGUMENT"));
    };
    let mut headers = HashMap::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(Failure::new("INVALID_ARGUMENT"));
        };
        if headers.len() >= MAX_HEADERS {
            return Err(Failure::new("MESSAGE_TOO_LARGE"));
        }
        headers.insert(name.trim().to_lowercase(), value.trim().to_string());
    }
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_lowercase().contains("chunked"))
    {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    let length = match headers.get("content-length") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| Failure::new("INVALID_ARGUMENT"))?,
        None => 0,
    };
    if length > MAX_BODY_BYTES {
        return Err(Failure::new("MESSAGE_TOO_LARGE"));
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .map_err(|_| Failure::new("PANEL_CLOSED"))?;
    Ok(Some(Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or("").to_string(),
        headers,
        body,
    }))
}

fn handle(inner: &Arc<Inner>, request: &Request) -> Reply {
    let origin = inner.origin.lock().unwrap().clone();
    let authority = origin.trim_start_matches("http://").to_string();
    if origin.is_empty() {
        return Reply::json(503, error("PANEL_CLOSED"));
    }
    if request.headers.get("host") != Some(&authority)
        || request
            .headers
            .get("origin")
            .is_some_and(|value| *value != origin)
    {
        return Reply::json(403, error("ORIGIN_DENIED"));
    }
    if let Some(launcher) = request.path.strip_prefix("/launch/") {
        if request.method == "GET" && launcher_key(launcher) {
            return launch(inner, launcher, &origin);
        }
    }
    if request.path == "/" && request.method == "GET" {
        let nonce = common::token();
        let html = inner.html.lock().unwrap().clone();
        if html.is_empty() {
            return Reply::json(503, error("PANEL_CLOSED"));
        }
        return Reply::page(page_with_nonce(&html, &nonce), nonce);
    }
    if request.path == "/api/context" && request.method == "GET" {
        let Some(client) = client(inner, request) else {
            return Reply::json(401, error("PAIRING_REQUIRED"));
        };
        let live: HashSet<String> = inner
            .sessions
            .views_snapshot()
            .into_iter()
            .map(|view| view.id)
            .collect();
        let mut client = client;
        client.views.retain(|id| live.contains(id));
        if client.views.is_empty() {
            return Reply::json(401, error("PAIRING_REQUIRED"));
        }
        let views: Vec<Value> = client
            .views
            .iter()
            .filter_map(|id| inner.sessions.view(id).ok())
            .map(|view| Value::Object(inner.sessions.describe(&view)))
            .collect();
        return Reply::json(200, json!({"csrf": client.csrf, "views": views}));
    }
    if request.method != "POST" || request.headers.get("origin") != Some(&origin) {
        return Reply::json(403, error("ORIGIN_DENIED"));
    }
    let body = match request_body(request) {
        Ok(body) => body,
        Err(error) => return Reply::json(400, error_value(&error)),
    };
    if request.path == "/api/bootstrap" {
        return bootstrap_client(inner, request, &body);
    }
    let Some(client) = client(inner, request) else {
        return Reply::json(400, error("PANEL_UNAUTHORIZED"));
    };
    let csrf = request.headers.get("x-cacrremote-csrf").map(String::as_str);
    if !csrf.is_some_and(|value| common::equal(&client.csrf, value)) {
        return Reply::json(400, error("PANEL_UNAUTHORIZED"));
    }
    let Some(view_id) = body.get("view_id").and_then(Value::as_str) else {
        return Reply::json(400, error("VIEW_UNAUTHORIZED"));
    };
    if !client.views.contains(view_id) {
        return Reply::json(400, error("VIEW_UNAUTHORIZED"));
    }
    let name = request.path.strip_prefix("/api/").unwrap_or("");
    if !matches!(
        name,
        "ready"
            | "devices"
            | "status"
            | "connect"
            | "video_open"
            | "control"
            | "unlock"
            | "recovery"
            | "input"
            | "audio"
    ) {
        return Reply::json(400, error("UNKNOWN_ACTION"));
    }
    let view = match inner.sessions.view(view_id) {
        Ok(view) => view,
        Err(failure) => return Reply::json(400, error_value(&failure)),
    };
    let mut args = body.clone();
    if let Some(map) = args.as_object_mut() {
        map.remove("view_id");
    }
    let result = if name == "video_open" {
        inner.browser_video(&view)
    } else {
        inner.sessions.ui_action(&view, name, &args)
    };
    match result {
        Ok(result) => Reply::json(200, result),
        Err(failure) => Reply::json(400, error_value(&failure)),
    }
}

impl Inner {
    fn browser_video(&self, view: &View) -> Result<Value, Failure> {
        let origin = self.origin.lock().unwrap().clone();
        if self.closed.load(Ordering::SeqCst) {
            return Err(Failure::new("PANEL_CLOSED"));
        }
        self.sessions.open_video(view, &origin)
    }
}

fn launch(inner: &Arc<Inner>, launcher: &str, origin: &str) -> Reply {
    let key = inner.launchers.lock().unwrap().remove(launcher);
    let Some(key) = key else {
        return Reply::json(410, error("LAUNCHER_EXPIRED"));
    };
    let grant = inner.grants.lock().unwrap().get(&key).cloned();
    let valid = grant.as_ref().is_some_and(|grant| {
        grant.expires > now_ms()
            && inner.sessions.view(&grant.view).is_ok_and(|view| {
                view.panel == ViewPanel::Browser && view.generation == grant.generation
            })
    });
    if !valid {
        BrowserPanel {
            inner: Arc::clone(inner),
        }
        .remove_grant(&key);
        return Reply::json(410, error("LAUNCHER_EXPIRED"));
    }
    if let Some(grant) = grant {
        if grant.launcher.as_deref() == Some(launcher) {
            let panel = BrowserPanel {
                inner: Arc::clone(inner),
            };
            panel.grant_update(&key, |grant| grant.launcher = None);
        }
    }
    Reply::redirect(format!("{origin}/#bootstrap={key}"))
}

fn bootstrap_client(inner: &Arc<Inner>, request: &Request, body: &Value) -> Reply {
    let Some(token) = body.get("token").and_then(Value::as_str) else {
        return Reply::json(400, error("PAIRING_REQUIRED"));
    };
    let grant = inner.grants.lock().unwrap().get(token).cloned();
    let Some(grant) = grant else {
        return Reply::json(400, error("PAIRING_REQUIRED"));
    };
    let view = inner.sessions.view(&grant.view).ok();
    let valid = grant.expires >= now_ms()
        && view.is_some_and(|view| {
            view.panel == ViewPanel::Browser && view.generation == grant.generation
        });
    if !valid {
        return Reply::json(400, error("PAIRING_REQUIRED"));
    }
    BrowserPanel {
        inner: Arc::clone(inner),
    }
    .remove_grant(token);
    let view = match inner.sessions.view(&grant.view) {
        Ok(view) if view.panel == ViewPanel::Browser && view.generation == grant.generation => view,
        _ => return Reply::json(400, error("PAIRING_REQUIRED")),
    };
    if inner.closed.load(Ordering::SeqCst) {
        return Reply::json(400, error("PAIRING_REQUIRED"));
    }
    let now = now_ms();
    let mut clients = inner.clients.lock().unwrap();
    clients.retain(|_, client| client.expires >= now);
    let existing = cookie_client(inner, request, &clients);
    if existing.is_none() && clients.len() >= MAX_CLIENTS {
        return Reply::json(400, error("VIEW_LIMIT"));
    }
    let mut client = match existing {
        Some(client) => client,
        None => Client {
            csrf: common::token(),
            views: HashSet::new(),
            expires: 0,
        },
    };
    client.views.insert(grant.view.clone());
    client.expires = now + CLIENT_TTL_MS;
    let session = common::token();
    clients.retain(|_, other| other.csrf != client.csrf);
    let csrf = client.csrf.clone();
    let mut response = Map::new();
    response.insert("csrf".into(), json!(csrf));
    clients.insert(session.clone(), client);
    drop(clients);
    for (key, value) in inner.sessions.describe(&view) {
        response.insert(key, value);
    }
    Reply::json(200, Value::Object(response)).with_header(
        "Set-Cookie",
        format!(
            "{}={session}; HttpOnly; SameSite=Strict; Path=/api",
            inner.cookie
        ),
    )
}

fn request_body(request: &Request) -> Result<Value, Failure> {
    if request.headers.get("content-type").map(String::as_str) != Some("application/json") {
        return Err(Failure::new("CONTENT_TYPE_REQUIRED"));
    }
    if request.body.len() > MAX_BODY_BYTES {
        return Err(Failure::new("MESSAGE_TOO_LARGE"));
    }
    let value: Value =
        serde_json::from_slice(&request.body).map_err(|_| Failure::new("INVALID_ARGUMENT"))?;
    if !value.is_object() {
        return Err(Failure::new("INVALID_ARGUMENT"));
    }
    Ok(value)
}

fn client(inner: &Arc<Inner>, request: &Request) -> Option<Client> {
    let clients = inner.clients.lock().unwrap();
    cookie_client(inner, request, &clients)
}

fn cookie_client(
    inner: &Arc<Inner>,
    request: &Request,
    clients: &HashMap<String, Client>,
) -> Option<Client> {
    let cookies = request.headers.get("cookie")?;
    let prefix = format!("{}=", inner.cookie);
    let session = cookies
        .split(';')
        .map(str::trim)
        .find_map(|entry| entry.strip_prefix(&prefix))?;
    clients
        .get(session)
        .filter(|client| client.expires > now_ms())
        .map(|client| Client {
            csrf: client.csrf.clone(),
            views: client.views.clone(),
            expires: client.expires,
        })
}

fn launcher_key(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn error(code: &str) -> Value {
    error_value(&Failure::new(code))
}

fn error_value(state: &Failure) -> Value {
    json!({"error": crate::common::failure(state)})
}

fn write_reply(stream: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let (content_type, body, extra): (&str, Vec<u8>, Vec<(String, String)>) = match &reply.page {
        Some((html, nonce)) => (
            "text/html; charset=utf-8",
            html.as_bytes().to_vec(),
            vec![(
                "Content-Security-Policy".to_string(),
                format!(
                    "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; img-src data:; connect-src 'self' ws://127.0.0.1:*; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
                ),
            )],
        ),
        None => (
            "application/json; charset=utf-8",
            if reply.value.is_null() {
                Vec::new()
            } else {
                serde_json::to_vec(&reply.value).unwrap_or_default()
            },
            Vec::new(),
        ),
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n",
        reply.code,
        reason(reply.code),
        body.len()
    );
    for (name, value) in &reply.extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    for (name, value) in &extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(location) = &reply.location {
        head.push_str(&format!("Location: {location}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        410 => "Gone",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

#[cfg(unix)]
fn start_ipc(inner: &Arc<Inner>) -> Result<(), Failure> {
    use std::os::unix::net::UnixListener;

    let secret = common::token();
    let suffix: String = common::token().chars().take(20).collect();
    let endpoint = std::env::temp_dir().join(format!("cd-mcp-{suffix}.sock"));
    let endpoint_text = endpoint.to_string_lossy().to_string();
    let listener = UnixListener::bind(&endpoint).map_err(|_| Failure::new("PANEL_CLOSED"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600));
    }
    listener
        .set_nonblocking(true)
        .map_err(|_| Failure::new("PANEL_CLOSED"))?;
    let accepting = Arc::clone(inner);
    let accepting_secret = secret.clone();
    std::thread::spawn(move || loop {
        if accepting.closed.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&accepting);
                let secret = accepting_secret.clone();
                std::thread::spawn(move || {
                    let _ = serve_ipc(&state, stream, &secret);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    });
    *inner.ipc_path.lock().unwrap() = Some(endpoint_text.clone());
    let descriptor = inner
        .sessions
        .store
        .directory
        .join(format!("run-{}-{suffix}.json", std::process::id()));
    let bytes = serde_json::to_vec(&json!({
        "pid": std::process::id(),
        "endpoint": endpoint_text,
        "secret": secret,
    }))
    .map_err(|_| Failure::new("CONFIG_WRITE_FAILED"))?;
    if write_private(&descriptor, &bytes).is_err() {
        let _ = std::fs::remove_file(&endpoint);
        return Err(Failure::new("CONFIG_WRITE_FAILED"));
    }
    *inner.descriptor.lock().unwrap() = Some(descriptor);
    Ok(())
}

#[cfg(not(unix))]
fn start_ipc(_inner: &Arc<Inner>) -> Result<(), Failure> {
    Err(Failure::new("PLATFORM_UNSUPPORTED"))
}

#[cfg(unix)]
fn serve_ipc(
    inner: &Arc<Inner>,
    stream: std::os::unix::net::UnixStream,
    secret: &str,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let mut limited = (&mut reader).take(2048);
    if limited.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let reply = match pairing_url(inner, secret, &line) {
        Ok(url) => json!({"ok": true, "url": url}),
        Err(_) => json!({"ok": false}),
    };
    let mut stream = stream;
    stream.write_all(format!("{reply}\n").as_bytes())?;
    stream.flush()
}

fn pairing_url(inner: &Arc<Inner>, secret: &str, line: &str) -> Result<String, Failure> {
    let request: Value = serde_json::from_str(line).map_err(|_| Failure::new("PAIRING_DENIED"))?;
    let Some(supplied) = request.get("secret").and_then(Value::as_str) else {
        return Err(Failure::new("PAIRING_DENIED"));
    };
    if !common::equal(supplied, secret) {
        return Err(Failure::new("PAIRING_DENIED"));
    }
    let Some(view_id) = request.get("view_id").and_then(Value::as_str) else {
        return Err(Failure::new("PAIRING_DENIED"));
    };
    let view = inner.sessions.view(view_id)?;
    if view.panel != ViewPanel::Browser
        || !matches!(inner.sessions.policy, Panel::Auto | Panel::Browser)
    {
        return Err(Failure::new("PANEL_POLICY_DENIED"));
    }
    // Only the authenticated local setup process receives this URL.
    let panel = BrowserPanel {
        inner: Arc::clone(inner),
    };
    let (_, _, url) = panel.bootstrap(&view)?;
    Ok(url)
}

/// Pair with the running server from the setup command.
pub fn pair_browser(directory: &str, view: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let entries = std::fs::read_dir(directory).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !run_descriptor(&name) {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let (Some(endpoint), Some(secret)) = (
                value.get("endpoint").and_then(Value::as_str),
                value.get("secret").and_then(Value::as_str),
            ) else {
                continue;
            };
            if let Some(url) = ipc_bootstrap(endpoint, secret, view) {
                return Some(url);
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = (directory, view);
        None
    }
}

#[cfg(unix)]
fn ipc_bootstrap(endpoint: &str, secret: &str, view: &str) -> Option<String> {
    use std::os::unix::net::UnixStream;

    let stream = UnixStream::connect(endpoint).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut writer = stream.try_clone().ok()?;
    writer
        .write_all(format!("{}\n", json!({"secret": secret, "view_id": view})).as_bytes())
        .ok()?;
    writer.flush().ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut limited = (&mut reader).take(2048);
    limited.read_line(&mut line).ok()?;
    let value: Value = serde_json::from_str(&line).ok()?;
    let url = value
        .get("ok")
        .and_then(Value::as_bool)
        .filter(|ok| *ok)
        .and_then(|_| value.get("url"))
        .and_then(Value::as_str)?;
    bootstrap_url(url).then(|| url.to_string())
}

/// `http://127.0.0.1:<port>/#bootstrap=<token>`.
fn bootstrap_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port, token)) = rest.split_once("/#bootstrap=") else {
        return false;
    };
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// `run-<pid>-<suffix>.json`.
fn run_descriptor(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("run-") else {
        return false;
    };
    let Some(rest) = rest.strip_suffix(".json") else {
        return false;
    };
    let Some((pid, suffix)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::{
        bootstrap_url, file_url, handle, launcher_key, page_with_nonce, run_descriptor,
        BrowserPanel, Inner, Request,
    };
    use crate::common;
    use crate::engine::Sessions;
    use crate::sessions::ViewPanel;
    use crate::store::{DeviceStore, Panel};
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    fn panel() -> (Arc<Inner>, crate::sessions::View) {
        let directory =
            std::env::temp_dir().join(format!("cacrremote-browser-{}", common::token()));
        let store = DeviceStore::new(Some(&directory.to_string_lossy()));
        let sessions = Sessions::new(store, Panel::Browser, None, None);
        let view = sessions.create(ViewPanel::Browser, None).unwrap();
        let inner = Arc::new(Inner {
            sessions,
            launch: "system".into(),
            closed: AtomicBool::new(false),
            start: Mutex::new(()),
            origin: Mutex::new("http://127.0.0.1:4321".into()),
            cookie: "cacrremote_test".into(),
            html: Mutex::new("<html nonce=\"__CACRREMOTE_NONCE__\"></html>".into()),
            grants: Mutex::new(HashMap::new()),
            launchers: Mutex::new(HashMap::new()),
            clients: Mutex::new(HashMap::new()),
            descriptor: Mutex::new(None),
            ipc_path: Mutex::new(None),
        });
        (inner, view)
    }

    fn request(method: &str, path: &str, body: Option<serde_json::Value>) -> Request {
        let mut headers = HashMap::new();
        headers.insert("host".into(), "127.0.0.1:4321".to_string());
        if method == "POST" {
            headers.insert("origin".into(), "http://127.0.0.1:4321".to_string());
            headers.insert("content-type".into(), "application/json".to_string());
        }
        Request {
            method: method.into(),
            path: path.into(),
            headers,
            body: body
                .map(|value| serde_json::to_vec(&value).unwrap())
                .unwrap_or_default(),
        }
    }

    #[test]
    fn panel_pairs_a_browser_and_serves_only_authorized_actions() {
        let (inner, view) = panel();
        let page = handle(&inner, &request("GET", "/", None));
        assert_eq!(page.code, 200);
        let (html, nonce) = page.page.clone().unwrap();
        assert!(html.contains(&format!("nonce=\"{nonce}\"")));
        let mut foreign = request("GET", "/", None);
        foreign.headers.insert("host".into(), "evil.example".into());
        assert_eq!(handle(&inner, &foreign).code, 403);
        let mut cross_origin = request("POST", "/api/bootstrap", Some(json!({"token": "x"})));
        cross_origin
            .headers
            .insert("origin".into(), "http://evil.example".into());
        assert_eq!(handle(&inner, &cross_origin).code, 403);
        let unpaired = handle(
            &inner,
            &request("POST", "/api/bootstrap", Some(json!({"token": "nope"}))),
        );
        assert_eq!(unpaired.value["error"]["code"], "PAIRING_REQUIRED");
        let (key, _, _) = BrowserPanel {
            inner: Arc::clone(&inner),
        }
        .bootstrap(&view)
        .unwrap();
        let paired = handle(
            &inner,
            &request("POST", "/api/bootstrap", Some(json!({"token": key}))),
        );
        assert_eq!(paired.code, 200);
        let csrf = paired.value["csrf"].as_str().unwrap().to_string();
        assert_eq!(paired.value["view_id"], json!(view.id));
        let cookie = paired
            .extra
            .iter()
            .find(|(name, _)| name == "Set-Cookie")
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let mut status = request("POST", "/api/status", Some(json!({"view_id": view.id})));
        status.headers.insert("cookie".into(), cookie.clone());
        assert_eq!(
            handle(&inner, &status).value["error"]["code"],
            "PANEL_UNAUTHORIZED"
        );
        status
            .headers
            .insert("x-cacrremote-csrf".into(), csrf.clone());
        let allowed = handle(&inner, &status);
        assert_eq!(allowed.code, 200);
        assert_eq!(allowed.value["view_id"], json!(view.id));
        let mut context = request("GET", "/api/context", None);
        context.headers.insert("cookie".into(), cookie);
        let listed = handle(&inner, &context);
        assert_eq!(listed.code, 200);
        assert_eq!(listed.value["csrf"], json!(csrf));
        assert_eq!(listed.value["views"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn descriptors_match_only_the_run_pattern() {
        assert!(run_descriptor("run-42-AbC_12-x.json"));
        assert!(!run_descriptor("run-.json"));
        assert!(!run_descriptor("run-x-1.json"));
        assert!(!run_descriptor("terminal-1-a.json"));
    }

    #[test]
    fn pairing_urls_are_loopback_bootstrap_links() {
        assert!(bootstrap_url("http://127.0.0.1:5555/#bootstrap=abc_DEF-1"));
        assert!(!bootstrap_url("http://127.0.0.1:5555/#bootstrap="));
        assert!(!bootstrap_url("http://example.com/#bootstrap=abc"));
        assert!(!bootstrap_url("https://127.0.0.1:5555/#bootstrap=abc"));
        assert!(!bootstrap_url("http://127.0.0.1:5555/api/video"));
    }

    #[test]
    fn launcher_tokens_are_url_safe() {
        assert!(launcher_key("abc_DEF-123"));
        assert!(!launcher_key("abc/../x"));
        assert!(!launcher_key(""));
    }

    #[test]
    fn nonce_substitution_touches_only_placeholders() {
        let page = page_with_nonce("<style nonce=\"__CACRREMOTE_NONCE__\">", "abc");
        assert_eq!(page, "<style nonce=\"abc\">");
        let path = Path::new("/tmp/x/open.html");
        assert_eq!(file_url(path), "file:///tmp/x/open.html");
    }
}
