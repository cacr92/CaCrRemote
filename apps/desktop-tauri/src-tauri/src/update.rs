//! Desktop updater: version checks, package download and the install helper.
//!
//! `cacrremote-core` owns the signed envelopes, the download state machine and
//! the install ordering; this module supplies the macOS process, file and HTTP
//! work behind them, and is also the update helper mode of the application.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::time::Instant;

use cacrremote_core::config_center::ProxySettings;
use cacrremote_core::update_checker::UPDATE_SERVER_HOST;
use cacrremote_core::update_controller::{Controller, ProxyRoute, State, UpdateRuntime};
use cacrremote_core::updater::{self, verify_package, Artifact, UpdateResult};
use cacrremote_minirtc::{valid_proxy_settings, ProxyKind};
#[cfg(target_os = "macos")]
use cacrremote_platform::macos_update as update_platform;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use cacrremote_platform::single_instance::{InstanceResult, InstanceRole, SingleInstanceGuard};
#[cfg(target_os = "windows")]
use cacrremote_platform::windows_update as update_platform;
use cacrremote_wire::app_version::{is_newer_version_with_metadata, parse_version_info_json};
use serde::Serialize;

#[cfg(any(target_os = "macos", target_os = "windows"))]
const MAX_METADATA_BYTES: usize = 65_536;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

const DOWNLOAD_ORIGIN: &str = "https://github.com/cacr92/CaCrRemote/releases/latest";

/// One result of a manual or scheduled version check.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckDto {
    pub status: String,
    pub current_version: String,
    pub version: String,
    pub release_name: String,
    pub release_notes: String,
    pub release_date: String,
    pub download_url: String,
    pub envelope: String,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStateDto {
    pub state: String,
    pub progress: i32,
    pub error: String,
}

/// The proxy the desktop uses for update traffic: only full proxies apply.
pub fn update_proxy(settings: &ProxySettings) -> ProxyRoute {
    if !settings.full() {
        return ProxyRoute::default();
    }
    let kind = match settings.mode {
        cacrremote_core::config_center::ProxyMode::Manual
        | cacrremote_core::config_center::ProxyMode::System => Some(ProxyKind::Full),
        _ => None,
    };
    ProxyRoute {
        url: settings.url.clone(),
        username: settings.username.clone(),
        credential: settings.credential.clone(),
        valid: valid_proxy_settings(
            kind,
            &settings.url,
            &settings.username,
            &settings.credential,
        ),
    }
}

/// `CheckUpdateViaProxy`: fetch the signed manifest and compare versions.
pub fn check(current_version: &str, proxy: &ProxyRoute) -> UpdateCheckDto {
    let failed = |status: &str| UpdateCheckDto {
        status: status.to_string(),
        current_version: current_version.to_string(),
        ..UpdateCheckDto::default()
    };
    if !proxy.valid {
        return failed("failed");
    }
    let body = match fetch_manifest(proxy) {
        Ok(body) => body,
        Err(status) => return failed(status),
    };
    let executable = std::env::current_exe().unwrap_or_default();
    parse_manifest(current_version, &executable, &body)
}

fn fetch_manifest(proxy: &ProxyRoute) -> Result<String, &'static str> {
    let agent = build_agent(proxy, CHECK_TIMEOUT).map_err(|_| "failed")?;
    let url = format!("https://{UPDATE_SERVER_HOST}/version.json");
    let mut response = agent.get(&url).call().map_err(|_| "failed")?;
    if response.status().as_u16() != 200 {
        return Err("failed");
    }
    let mut body = String::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut body)
        .map_err(|_| "failed")?;
    if body.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("failed");
    }
    Ok(body)
}

fn parse_manifest(current_version: &str, executable: &Path, manifest: &str) -> UpdateCheckDto {
    let failed = UpdateCheckDto {
        status: "failed".to_string(),
        current_version: current_version.to_string(),
        ..UpdateCheckDto::default()
    };
    let Some(info) = parse_version_info_json(manifest) else {
        return failed;
    };
    let platform = updater::platform_key(executable, false);
    let download_url = updater::download_url(manifest, &platform, &info.version);
    let envelope = if download_url == DOWNLOAD_ORIGIN {
        String::new()
    } else {
        updater::signed_download(manifest, &platform)
    };
    let available = is_newer_version_with_metadata(
        current_version,
        &info.version,
        &info.release_date,
        info.patch,
    );
    UpdateCheckDto {
        status: if available { "available" } else { "up-to-date" }.to_string(),
        current_version: current_version.to_string(),
        version: info.version,
        release_name: info.release_name,
        release_notes: info.release_notes,
        release_date: info.release_date,
        download_url,
        envelope,
    }
}

fn build_agent(proxy: &ProxyRoute, timeout: Duration) -> Result<ureq::Agent, String> {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        // The desktop never follows redirects for manifests or packages.
        .max_redirects(0);
    if !proxy.url.is_empty() {
        config = config.proxy(Some(proxy_from_route(proxy)?));
    }
    Ok(ureq::Agent::new_with_config(config.build()))
}

fn proxy_from_route(route: &ProxyRoute) -> Result<ureq::Proxy, String> {
    if !route.valid {
        return Err("Update proxy configuration unavailable".to_string());
    }
    let authority = route.url.strip_prefix("http://").unwrap_or(&route.url);
    let uri = if route.username.is_empty() {
        format!("http://{authority}")
    } else {
        format!(
            "http://{}:{}@{authority}",
            encode_component(&route.username),
            encode_component(&route.credential)
        )
    };
    ureq::Proxy::new(&uri).map_err(|_| "Update proxy configuration unavailable".to_string())
}

fn encode_component(value: &str) -> String {
    const UNRESERVED: &[u8] = b"-._~";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || UNRESERVED.contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The GUI-side runtime: download, helper launch and restart.
pub struct DesktopUpdateRuntime;

impl UpdateRuntime for DesktopUpdateRuntime {
    fn executable_path(&self) -> PathBuf {
        std::env::current_exe().unwrap_or_default()
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn supported_installation(&self, application: &Path) -> bool {
        update_platform::supported_installation(application)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn supported_installation(&self, _application: &Path) -> bool {
        false
    }

    fn helper_path(&self, application: &Path) -> PathBuf {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            update_platform::helper_path(application)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            application.to_path_buf()
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn private_directory(&self) -> UpdateResult<PathBuf> {
        update_platform::private_directory()
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn private_directory(&self) -> UpdateResult<PathBuf> {
        Err("Unsupported installation".to_string())
    }

    fn download(
        &self,
        artifact: &Artifact,
        destination: &Path,
        progress: &AtomicI32,
        cancel: &AtomicBool,
        proxy: &ProxyRoute,
    ) -> UpdateResult<()> {
        let agent = build_agent(proxy, Duration::from_secs(30 * 60))?;
        let response = agent
            .get(&artifact.url)
            .call()
            .map_err(|_| "Update download failed".to_string())?;
        if response.status().as_u16() != 200 {
            return Err("Update download failed".to_string());
        }
        let mut output = std::fs::File::create(destination)
            .map_err(|_| "Cannot create update download".to_string())?;
        let mut reader = response.into_body().into_reader();
        let mut buffer = [0u8; 65_536];
        let mut received: u64 = 0;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("Update cancelled".to_string());
            }
            let read = reader
                .read(&mut buffer)
                .map_err(|_| "Update download failed".to_string())?;
            if read == 0 {
                break;
            }
            if read as u64 > artifact.size.saturating_sub(received) {
                return Err("Update download failed".to_string());
            }
            output
                .write_all(&buffer[..read])
                .map_err(|_| "Cannot create update download".to_string())?;
            received += read as u64;
            progress.store(
                (received * 100 / artifact.size.max(1)) as i32,
                Ordering::SeqCst,
            );
        }
        output
            .flush()
            .map_err(|_| "Cannot create update download".to_string())?;
        if received != artifact.size || cancel.load(Ordering::SeqCst) {
            return Err(if cancel.load(Ordering::SeqCst) {
                "Update cancelled"
            } else {
                "Update download failed"
            }
            .to_string());
        }
        verify_package(destination, artifact)
    }

    fn launch(&self, executable: &Path, arguments: &[String]) -> UpdateResult<()> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            update_platform::launch(executable, arguments)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            std::process::Command::new(executable)
                .args(arguments)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|_| "Cannot execute update helper".to_string())
        }
    }

    fn restart_arguments(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Update controller state owned by the Tauri application.
pub struct Updates {
    controller: Mutex<Controller>,
}

impl Updates {
    pub fn new(cache: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&cache);
        let mut controller = Controller::new(cache, Arc::new(DesktopUpdateRuntime));
        // Record a successful startup of the installed version; failures are
        // ignored by the controller, as in the desktop.
        controller.confirm_startup();
        Self {
            controller: Mutex::new(controller),
        }
    }

    pub fn snapshot(&self) -> UpdateStateDto {
        let Ok(mut controller) = self.controller.lock() else {
            return UpdateStateDto {
                state: "failed".to_string(),
                error: "Update state is unavailable".to_string(),
                ..UpdateStateDto::default()
            };
        };
        controller.poll();
        UpdateStateDto {
            state: match controller.state() {
                State::Idle => "idle",
                State::Downloading => "downloading",
                State::Preparing => "preparing",
                State::Ready => "ready",
                State::Failed => "failed",
            }
            .to_string(),
            progress: controller.progress(),
            error: controller.error().to_string(),
        }
    }

    pub fn start(&self, envelope: &str, proxy: ProxyRoute) -> bool {
        let Ok(mut controller) = self.controller.lock() else {
            return false;
        };
        if envelope.is_empty() || !controller.available(envelope) {
            return false;
        }
        controller.start(envelope, proxy);
        true
    }

    pub fn cancel(&self) {
        if let Ok(mut controller) = self.controller.lock() {
            controller.cancel();
        }
    }
}

fn configured_proxy(state: &crate::AppState) -> ProxyRoute {
    state
        .config
        .lock()
        .map(|config| update_proxy(config.proxy_settings()))
        .unwrap_or_default()
}

#[tauri::command]
pub(crate) async fn update_check(
    state: tauri::State<'_, crate::AppState>,
) -> Result<UpdateCheckDto, String> {
    let proxy = configured_proxy(&state);
    let current = env!("CARGO_PKG_VERSION").to_string();
    tauri::async_runtime::spawn_blocking(move || check(&current, &proxy))
        .await
        .map_err(|_| "Update check failed".to_string())
}

#[tauri::command]
pub(crate) fn update_state(state: tauri::State<'_, crate::AppState>) -> UpdateStateDto {
    state.updates.snapshot()
}

#[tauri::command]
pub(crate) fn update_start(
    state: tauri::State<'_, crate::AppState>,
    envelope: String,
) -> Result<bool, String> {
    let proxy = configured_proxy(&state);
    Ok(state.updates.start(&envelope, proxy))
}

#[tauri::command]
pub(crate) fn update_cancel(state: tauri::State<'_, crate::AppState>) {
    state.updates.cancel();
}

// The helper mode: the application started with `--coordinate <job>` waits for
// itself to exit, then elevates `--install <job>` to finish the install.

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct InstallRequest {
    application: PathBuf,
    artifact: Artifact,
    restart_arguments: Vec<String>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn read_request(job: &Path) -> Result<InstallRequest, String> {
    let text = updater::read_text(&job.join("request.json"), MAX_METADATA_BYTES)?;
    let request: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| "Invalid update metadata".to_string())?;
    let application = request
        .get("application")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "Invalid update metadata".to_string())?;
    if !supported_installation(&application) {
        return Err("Invalid installation destination".to_string());
    }
    let envelope = request
        .get("envelope")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "Invalid update envelope".to_string())?;
    let artifact = updater::verify_envelope(
        envelope,
        updater::public_key(),
        &updater::platform_key(&application, false),
        updater::build_version(),
    )?;
    let restart_arguments = request
        .get("restart_arguments")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(InstallRequest {
        application,
        artifact,
        restart_arguments,
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn supported_installation(application: &Path) -> bool {
    DesktopUpdateRuntime.supported_installation(application)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn wait_for_commit(job: &Path, marker: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if job.join("cancel").exists() {
            return Err("Update cancelled before application exit".to_string());
        }
        if job.join(marker).exists() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("Application did not confirm update installation".to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn install(job: &Path) -> i32 {
    if !update_platform::is_privileged() {
        return 2;
    }
    let mut stage = PathBuf::new();
    let outcome = (|| -> Result<(), String> {
        let request = read_request(job)?;
        stage = update_platform::private_directory()?;
        let package = stage.join(&request.artifact.filename);
        // A privileged installer never executes the caller's writable file:
        // copy into private storage, then verify the exact copy being installed.
        updater::copy_package(
            &job.join(&request.artifact.filename),
            &package,
            &request.artifact,
        )?;
        #[cfg(target_os = "macos")]
        {
            if job.join("cancel").exists() {
                return Err("Update cancelled before application exit".to_string());
            }
            let _maintenance = update_platform::MaintenanceLock::new(&request.application)?;
            // An empty directory publishes readiness atomically without
            // writing through a caller-controlled file.
            if std::fs::create_dir(job.join("ready")).is_err() {
                return Err("Update readiness was already published".to_string());
            }
            wait_for_commit(job, "coordinator-ready")?;
            if !job.join("commit").exists() {
                return Err("Application did not commit the update".to_string());
            }
        }
        // On Windows the coordinator already waited for the commit and the
        // application's exit, and holds the maintenance lock itself.
        update_platform::wait_for_application_exit(&request.application)?;
        update_platform::install_package(&package, &request.application)
    })();
    update_platform::restore_services();
    if let Err(error) = &outcome {
        eprintln!("{error}");
    }
    if !stage.as_os_str().is_empty() {
        let _ = std::fs::remove_dir_all(&stage);
    }
    if outcome.is_ok() {
        0
    } else {
        1
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn coordinate(job: &Path) -> i32 {
    let client = SingleInstanceGuard::new("CaCrRemote");
    let launcher = SingleInstanceGuard::new("CaCrRemote");
    let mut application = PathBuf::new();
    let mut restart_arguments = Vec::new();
    let mut committed = false;
    let mut exited = false;
    let mut elevated: Option<std::thread::JoinHandle<Result<i32, String>>> = None;
    #[cfg(target_os = "windows")]
    let mut maintenance: Option<update_platform::MaintenanceLock> = None;
    let outcome = (|| -> Result<(), String> {
        let request = read_request(job)?;
        application = request.application.clone();
        restart_arguments = request.restart_arguments.clone();
        #[cfg(target_os = "windows")]
        let helper =
            std::env::current_exe().map_err(|_| "Cannot locate update helper".to_string())?;
        // This relocated copy is held read-only across UAC and installation.
        #[cfg(target_os = "windows")]
        let _pinned = update_platform::pin_helper(&helper)?;
        #[cfg(target_os = "windows")]
        {
            maintenance = Some(update_platform::MaintenanceLock::new(&application)?);
        }
        verify_package(&job.join(&request.artifact.filename), &request.artifact)?;
        #[cfg(target_os = "macos")]
        {
            // The root helper publishes ready only after authorization and
            // verification of its private package copy, then waits for the GUI's
            // commit before touching the installation.
            let helper = update_platform::helper_path(&application);
            let elevated_job = job.to_path_buf();
            elevated = Some(std::thread::spawn(move || {
                update_platform::run_elevated(&helper, &elevated_job)
            }));
            while !job.join("commit").exists() {
                if elevated.as_ref().is_some_and(|handle| handle.is_finished()) {
                    let handle = elevated.take().expect("the helper thread was set above");
                    let code = handle
                        .join()
                        .unwrap_or_else(|_| Err("Cannot run the update helper".to_string()))?;
                    return Err(format!(
                        "Update preparation failed or authorization was cancelled (code {code})"
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        #[cfg(target_os = "windows")]
        {
            // Publish readiness, wait for the GUI's commit, then ask for UAC
            // only after the application has exited.
            updater::write_text(&job.join("ready"), "ready\n")?;
            wait_for_commit(job, "commit")?;
        }
        committed = true;
        let exit_deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let client_result = client.try_acquire(InstanceRole::Client);
            let launcher_result = launcher.try_acquire(InstanceRole::Launcher);
            if let InstanceResult::Error(error) = &client_result {
                return Err(format!("Cannot wait for application exit: {error}"));
            }
            if let InstanceResult::Error(error) = &launcher_result {
                return Err(format!("Cannot wait for application exit: {error}"));
            }
            if client_result == InstanceResult::Acquired
                && launcher_result == InstanceResult::Acquired
            {
                break;
            }
            if Instant::now() >= exit_deadline {
                return Err("CaCrRemote did not exit; no files were installed".to_string());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        exited = true;
        #[cfg(target_os = "macos")]
        {
            // Hold the initiating user's launch guards through the result receipt,
            // even after the privileged installer exits.
            updater::write_text(&job.join("coordinator-ready"), "ready\n")?;
            let handle = elevated.take().expect("the helper thread was set above");
            let code = handle
                .join()
                .unwrap_or_else(|_| Err("Cannot run the update helper".to_string()))?;
            if code != 0 {
                return Err(format!(
                    "Installation failed or authorization was cancelled (code {code})"
                ));
            }
        }
        #[cfg(target_os = "windows")]
        {
            let code = update_platform::run_elevated(&helper, job)?;
            if code != 0 {
                return Err(format!(
                    "Installation failed or authorization was cancelled (code {code})"
                ));
            }
        }
        Ok(())
    })();
    let mut success = outcome.is_ok();
    let mut error = outcome.err().unwrap_or_default();
    if let Some(handle) = elevated.take() {
        // The elevated helper may still be waiting for authorization.
        let _ = updater::write_text(&job.join("cancel"), "cancel\n");
        let _ = handle.join();
    }
    let _ = updater::write_text(
        &job.join("result.json"),
        &serde_json::json!({ "success": success, "error": error }).to_string(),
    );
    client.release();
    launcher.release();
    #[cfg(target_os = "windows")]
    drop(maintenance);
    if committed && exited {
        match update_platform::restart(&application, &restart_arguments) {
            Ok(()) if success => {
                let deadline = Instant::now() + Duration::from_secs(90);
                while !job.join("started").exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(200));
                }
                if !job.join("started").exists() {
                    success = false;
                    error = "Installation finished but the new application did not confirm startup. Open CaCrRemote or run the installer manually.".to_string();
                    let _ = updater::write_text(
                        &job.join("result.json"),
                        &serde_json::json!({ "success": false, "error": error }).to_string(),
                    );
                }
            }
            Ok(()) => {}
            Err(restart_error) => {
                success = false;
                error = format!("Could not restart CaCrRemote: {restart_error}");
                let _ = updater::write_text(
                    &job.join("result.json"),
                    &serde_json::json!({ "success": false, "error": error }).to_string(),
                );
            }
        }
    }
    if success {
        // Keep request/result for diagnostics, remove the large download and
        // the staged helper (which is this process on Windows).
        let current = std::env::current_exe().unwrap_or_default();
        if let Ok(entries) = std::fs::read_dir(job) {
            for entry in entries.flatten() {
                let path = entry.path();
                let extension = path.extension().and_then(|extension| extension.to_str());
                if extension == Some("pkg")
                    || (cfg!(target_os = "windows") && extension == Some("exe") && path != current)
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
    if success {
        0
    } else {
        1
    }
}

/// Entry point when the application starts in update-helper mode.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn run_helper(arguments: &[String]) -> i32 {
    if arguments.len() != 3 {
        return 2;
    }
    let job = PathBuf::from(&arguments[2]);
    let is_directory = std::fs::symlink_metadata(&job)
        .map(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
        .unwrap_or(false);
    if !job.is_absolute() || !is_directory {
        return 2;
    }
    match arguments[1].as_str() {
        "--install" => install(&job),
        "--coordinate" if update_platform::owned_job_directory(&job) => coordinate(&job),
        _ => 2,
    }
}

/// Updates install through the platform package helper only.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn run_helper(_arguments: &[String]) -> i32 {
    2
}

#[cfg(test)]
mod tests {
    use super::{
        encode_component, parse_manifest, proxy_from_route, update_proxy, ProxySettings,
        UpdateCheckDto,
    };
    use cacrremote_core::config_center::ProxyMode;
    use cacrremote_core::update_controller::ProxyRoute;
    use serde_json::json;

    const MANIFEST: &str = r#"{
        "latest_version": "9.9.9",
        "releaseName": "Autumn",
        "releaseNotes": "Notes",
        "releaseDate": "2026-12-01",
        "downloads": {
            "macos-arm64": {
                "version": "9.9.9",
                "filename": "cacrremote-macos-arm64-v9.9.9.pkg",
                "url": "https://github.com/cacr92/CaCrRemote/releases/download/v9.9.9/cacrremote-macos-arm64-v9.9.9.pkg",
                "sha256": "00",
                "size": 1,
                "update": {"payload": "e30=", "signature": "00"}
            }
        }
    }"#;

    #[test]
    fn a_newer_manifest_is_available_with_its_envelope() {
        let check = parse_manifest("1.0.0", std::path::Path::new("/tmp/CaCrRemote"), MANIFEST);
        assert_eq!(check.status, "available");
        assert_eq!(check.version, "9.9.9");
        assert_eq!(check.release_name, "Autumn");
        assert_eq!(
            check.download_url,
            "https://github.com/cacr92/CaCrRemote/releases/download/v9.9.9/cacrremote-macos-arm64-v9.9.9.pkg"
        );
        assert!(!check.envelope.is_empty());
    }

    #[test]
    fn the_same_or_older_release_is_up_to_date() {
        let check = parse_manifest("9.9.9", std::path::Path::new("/tmp/CaCrRemote"), MANIFEST);
        assert_eq!(check.status, "up-to-date");
        assert_eq!(check.current_version, "9.9.9");
    }

    #[test]
    fn a_manifest_without_a_platform_download_falls_back_to_the_release_site() {
        let manifest = json!({"latest_version": "9.9.9"}).to_string();
        let check = parse_manifest("1.0.0", std::path::Path::new("/tmp/CaCrRemote"), &manifest);
        assert_eq!(check.status, "available");
        assert_eq!(
            check.download_url,
            "https://github.com/cacr92/CaCrRemote/releases/latest"
        );
        assert!(check.envelope.is_empty());
    }

    #[test]
    fn an_unparseable_manifest_fails_the_check() {
        let check = parse_manifest("1.0.0", std::path::Path::new("/tmp/CaCrRemote"), "not json");
        assert_eq!(check.status, "failed");
        assert!(check.version.is_empty());
    }

    #[test]
    fn only_full_proxy_modes_route_update_traffic() {
        let mut settings = ProxySettings {
            mode: ProxyMode::Off,
            url: "http://127.0.0.1:8080".to_string(),
            ..ProxySettings::default()
        };
        let off = update_proxy(&settings);
        assert!(off.url.is_empty() && off.username.is_empty() && off.valid);
        settings.mode = ProxyMode::Manual;
        settings.username = "user".to_string();
        settings.credential = "0".repeat(32);
        let route = update_proxy(&settings);
        assert!(route.valid);
        assert_eq!(route.url, "http://127.0.0.1:8080");
        settings.credential = String::new();
        // A username without a credential reference is not a valid full proxy.
        assert!(!update_proxy(&settings).valid);
    }

    #[test]
    fn proxy_credentials_are_percent_encoded() {
        let route = ProxyRoute {
            url: "http://127.0.0.1:8080".to_string(),
            username: "user name".to_string(),
            credential: "p@ss:word".to_string(),
            valid: true,
        };
        // Proxy::new accepts the encoded URI; unencodable input is refused.
        assert!(proxy_from_route(&route).is_ok());
        assert_eq!(encode_component("a b+c"), "a%20b%2Bc");
        let invalid = ProxyRoute {
            valid: false,
            ..route
        };
        assert!(proxy_from_route(&invalid).is_err());
    }

    #[test]
    fn update_check_dto_serializes_the_camel_case_ui_contract() {
        let dto = UpdateCheckDto {
            status: "available".into(),
            current_version: "1.0.0".into(),
            version: "1.1.0".into(),
            release_name: "Autumn".into(),
            release_notes: "Notes".into(),
            release_date: "2026-12-01".into(),
            download_url: "https://example.com/cacrremote.pkg".into(),
            envelope: "e30=".into(),
        };
        assert_eq!(
            serde_json::to_value(dto).expect("update check json"),
            json!({
                "status": "available",
                "currentVersion": "1.0.0",
                "version": "1.1.0",
                "releaseName": "Autumn",
                "releaseNotes": "Notes",
                "releaseDate": "2026-12-01",
                "downloadUrl": "https://example.com/cacrremote.pkg",
                "envelope": "e30="
            })
        );
    }
}
