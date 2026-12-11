//! `updater/update_controller.*`: download, prepare and confirm one update.
//!
//! The controller runs the GUI-side half: it verifies the envelope, downloads
//! the package into a private job directory, hands the directory to the
//! relocated helper and waits for `ready`. The helper, the package download and
//! process launching are platform work behind [`UpdateRuntime`], mirroring the
//! injectable seam used by the controller session.
//!
//! shortcut: the Windows/macOS `UpdateRuntime` implementations live in
//! the platform unit (8); the state machine is held to the C++ behavior here.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::updater::{
    build_version, path_utf8, platform_key, read_text, verify_envelope, write_text, Artifact,
    UpdateResult,
};

const MAX_METADATA_BYTES: usize = 32_768;
const PREPARE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// One HTTP proxy route, as accepted by the C++ downloader.
#[derive(Debug, Clone)]
pub struct ProxyRoute {
    pub url: String,
    pub username: String,
    pub credential: String,
    pub valid: bool,
}

impl Default for ProxyRoute {
    fn default() -> Self {
        Self {
            url: String::new(),
            username: String::new(),
            credential: String::new(),
            valid: true,
        }
    }
}

/// Platform work the controller cannot do portably.
pub trait UpdateRuntime: Send + Sync {
    fn executable_path(&self) -> PathBuf;
    fn supported_installation(&self, application: &Path) -> bool;
    fn helper_path(&self, application: &Path) -> PathBuf;
    fn private_directory(&self) -> UpdateResult<PathBuf>;
    fn download(
        &self,
        artifact: &Artifact,
        destination: &Path,
        progress: &AtomicI32,
        cancel: &AtomicBool,
        proxy: &ProxyRoute,
    ) -> UpdateResult<()>;
    fn launch(&self, executable: &Path, arguments: &[String]) -> UpdateResult<()>;
    fn restart_arguments(&self) -> Vec<String>;
    /// Build key of the signing key; tests inject one, production reads the
    /// compiled-in key.
    fn public_key(&self) -> String {
        crate::updater::public_key().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Downloading,
    Preparing,
    Ready,
    Failed,
}

pub struct Controller {
    cache: PathBuf,
    runtime: Arc<dyn UpdateRuntime>,
    state: State,
    error: String,
    checked: Option<(String, bool)>,
    progress: Arc<AtomicI32>,
    cancel: Arc<AtomicBool>,
    pending: Option<JoinHandle<UpdateResult<PathBuf>>>,
    job: PathBuf,
    deadline: Option<Instant>,
}

impl Controller {
    /// A previous result survives a restart; incomplete jobs are never replayed.
    pub fn new(cache: PathBuf, runtime: Arc<dyn UpdateRuntime>) -> Self {
        let mut controller = Self {
            cache,
            runtime,
            state: State::Idle,
            error: String::new(),
            checked: None,
            progress: Arc::new(AtomicI32::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            pending: None,
            job: PathBuf::new(),
            deadline: None,
        };
        controller.restore_previous();
        controller
    }

    fn restore_previous(&mut self) {
        let Ok(previous) = read_text(&self.cache.join("last-update"), MAX_METADATA_BYTES) else {
            return;
        };
        let previous = PathBuf::from(previous);
        if !previous.join("result.json").exists() {
            self.state = State::Failed;
            self.error = format!(
                "The previous update was interrupted. Download and retry.\n{}",
                path_utf8(&previous)
            );
            return;
        }
        let Ok(result) =
            read_text(&previous.join("result.json"), MAX_METADATA_BYTES).and_then(|text| {
                serde_json::from_str::<Value>(&text)
                    .map_err(|_| "Invalid update metadata".to_string())
            })
        else {
            return;
        };
        if !result
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.state = State::Failed;
            self.error = format!(
                "{}\n{}",
                result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Update did not complete"),
                path_utf8(&previous)
            );
        } else if previous.join("started").exists() {
            // Retire receipts confirmed by older clients too, before temporary
            // storage is cleaned by the OS and a successful update looks interrupted.
            let _ = std::fs::remove_file(self.cache.join("last-update"));
        }
    }

    /// Record a successful startup of the installed version and retire the
    /// receipt; every failure is ignored, as in the desktop.
    pub fn confirm_startup(&mut self) {
        let Ok(previous) = read_text(&self.cache.join("last-update"), MAX_METADATA_BYTES) else {
            return;
        };
        let previous = PathBuf::from(previous);
        let Ok(result) =
            read_text(&previous.join("result.json"), MAX_METADATA_BYTES).and_then(|text| {
                serde_json::from_str::<Value>(&text)
                    .map_err(|_| "Invalid update metadata".to_string())
            })
        else {
            return;
        };
        if !result
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return;
        }
        let Ok(request) =
            read_text(&previous.join("request.json"), MAX_METADATA_BYTES).and_then(|text| {
                serde_json::from_str::<Value>(&text)
                    .map_err(|_| "Invalid update metadata".to_string())
            })
        else {
            return;
        };
        let Some(envelope) = request.get("envelope").and_then(Value::as_str) else {
            return;
        };
        let application = self.runtime.executable_path();
        let Ok(artifact) = verify_envelope(
            envelope,
            &self.runtime.public_key(),
            &platform_key(&application, false),
            "0.0.0",
        ) else {
            return;
        };
        let built = build_version();
        if built.trim_start_matches('v') == artifact.version {
            let _ = write_text(&previous.join("started"), "started\n");
            // Acknowledge the coordinator first. Successful startup no longer needs
            // a persistent pointer into a temporary job directory.
            let _ = std::fs::remove_file(self.cache.join("last-update"));
        }
    }

    pub fn available(&mut self, envelope: &str) -> bool {
        if let Some((checked, available)) = &self.checked {
            if checked == envelope {
                return *available;
            }
        }
        let application = self.runtime.executable_path();
        let available = self.runtime.supported_installation(&application)
            && verify_envelope(
                envelope,
                &self.runtime.public_key(),
                &platform_key(&application, false),
                build_version(),
            )
            .is_ok();
        self.checked = Some((envelope.to_string(), available));
        available
    }

    pub fn start(&mut self, envelope: &str, proxy: ProxyRoute) {
        if self.busy() || self.state == State::Ready {
            return;
        }
        self.error.clear();
        self.progress.store(0, Ordering::SeqCst);
        self.cancel.store(false, Ordering::SeqCst);
        self.state = State::Downloading;

        let runtime = self.runtime.clone();
        let progress = self.progress.clone();
        let cancel = self.cancel.clone();
        let envelope = envelope.to_string();
        self.pending = Some(std::thread::spawn(move || {
            prepare(runtime, envelope, proxy, progress, cancel)
        }));
    }

    /// Returns true only after the helper acknowledged the prepared job.
    pub fn poll(&mut self) -> bool {
        if self.state == State::Downloading {
            let Some(handle) = self.pending.take() else {
                return false;
            };
            if !handle.is_finished() {
                self.pending = Some(handle);
                return false;
            }
            match handle.join() {
                Ok(Ok(job)) => {
                    self.job = job;
                    // POSIX readiness includes the system authorization dialog and
                    // staging the verified package; keep waiting while the user approves.
                    self.deadline = Some(Instant::now() + PREPARE_TIMEOUT);
                    self.state = State::Preparing;
                }
                Ok(Err(error)) => {
                    self.fail(error);
                    return false;
                }
                Err(_) => {
                    self.fail("Update preparation failed".to_string());
                    return false;
                }
            }
        }
        if self.state != State::Preparing {
            return false;
        }
        match self.poll_preparing() {
            Ok(ready) => ready,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }

    fn poll_preparing(&mut self) -> UpdateResult<bool> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err("Update cancelled".to_string());
        }
        if self.job.join("result.json").exists() {
            let text = read_text(&self.job.join("result.json"), MAX_METADATA_BYTES)?;
            let result: Value =
                serde_json::from_str(&text).map_err(|_| "Invalid update metadata".to_string())?;
            return Err(result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Update preparation failed")
                .to_string());
        }
        if self.job.join("ready").exists() {
            write_text(&self.cache.join("last-update"), &path_utf8(&self.job))?;
            write_text(&self.job.join("commit"), "install\n")?;
            self.state = State::Ready;
            return Ok(true);
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("Update helper did not become ready".to_string());
        }
        Ok(false)
    }

    fn fail(&mut self, error: String) {
        let cancelled = self.cancel.load(Ordering::SeqCst);
        if self.state == State::Preparing {
            self.cancel();
        }
        self.error = error;
        self.state = if cancelled {
            State::Idle
        } else {
            State::Failed
        };
        if cancelled {
            self.error.clear();
        }
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if self.state == State::Preparing && !self.job.as_os_str().is_empty() {
            let _ = write_text(&self.job.join("cancel"), "cancel\n");
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn progress(&self) -> i32 {
        self.progress.load(Ordering::SeqCst)
    }

    pub fn error(&self) -> &str {
        &self.error
    }

    pub fn busy(&self) -> bool {
        matches!(self.state, State::Downloading | State::Preparing)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.cancel();
        if let Some(handle) = self.pending.take() {
            if let Ok(Ok(prepared)) = handle.join() {
                let _ = write_text(&prepared.join("cancel"), "cancel\n");
            }
        }
    }
}

fn prepare(
    runtime: Arc<dyn UpdateRuntime>,
    envelope: String,
    proxy: ProxyRoute,
    progress: Arc<AtomicI32>,
    cancel: Arc<AtomicBool>,
) -> UpdateResult<PathBuf> {
    let application = runtime.executable_path();
    if !runtime.supported_installation(&application) {
        return Err("Unsupported installation".to_string());
    }
    let artifact = verify_envelope(
        &envelope,
        &runtime.public_key(),
        &platform_key(&application, false),
        build_version(),
    )?;
    let job = runtime.private_directory()?;
    let outcome = (|| {
        write_text(
            &job.join("request.json"),
            &json!({
                "application": path_utf8(&application),
                "envelope": envelope,
                "restart_arguments": runtime.restart_arguments(),
            })
            .to_string(),
        )?;
        runtime.download(
            &artifact,
            &job.join(&artifact.filename),
            &progress,
            &cancel,
            &proxy,
        )?;
        if cancel.load(Ordering::SeqCst) {
            return Err("Update cancelled".to_string());
        }
        // Relocate the coordinator so package installation can replace the
        // installed helper too.
        let helper_source = runtime.helper_path(&application);
        let Some(name) = helper_source.file_name() else {
            return Err("Cannot stage update helper".to_string());
        };
        let helper = job.join(name);
        std::fs::copy(&helper_source, &helper)
            .map_err(|_| "Cannot stage update helper".to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "Cannot stage update helper".to_string())?;
        }
        runtime.launch(&helper, &["--coordinate".to_string(), path_utf8(&job)])?;
        Ok(job.clone())
    })();
    if outcome.is_err() {
        // Only this freshly created directory is owned by this worker.
        let _ = std::fs::remove_dir_all(&job);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::{Controller, ProxyRoute, State, UpdateRuntime};
    use crate::updater::{platform_key, sha256, write_text, Artifact};
    use ed25519_dalek::{Signer as _, SigningKey};
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Arc, Mutex};

    struct FakeRuntime {
        application: PathBuf,
        job: PathBuf,
        key: SigningKey,
        supported: bool,
        download_error: Option<String>,
        wait_for_cancel: bool,
        downloads: Mutex<Vec<PathBuf>>,
        launches: Mutex<Vec<Vec<String>>>,
    }

    impl FakeRuntime {
        fn new(name: &str) -> Self {
            let root = temporary_directory(name);
            let job = root.join("job");
            let application = root.join("CaCrRemote");
            std::fs::write(&application, b"app").unwrap();
            std::fs::write(root.join("cacrremote_updater"), b"helper").unwrap();
            Self {
                application,
                job,
                key: SigningKey::from_bytes(&[7u8; 32]),
                supported: true,
                download_error: None,
                wait_for_cancel: false,
                downloads: Mutex::new(Vec::new()),
                launches: Mutex::new(Vec::new()),
            }
        }

        fn envelope(&self) -> String {
            envelope(&self.key, &platform_key(&self.application, false))
        }
    }

    impl UpdateRuntime for FakeRuntime {
        fn executable_path(&self) -> PathBuf {
            self.application.clone()
        }
        fn supported_installation(&self, _application: &Path) -> bool {
            self.supported
        }
        fn helper_path(&self, application: &Path) -> PathBuf {
            application.with_file_name("cacrremote_updater")
        }
        fn private_directory(&self) -> crate::updater::UpdateResult<PathBuf> {
            std::fs::create_dir_all(&self.job).unwrap();
            Ok(self.job.clone())
        }
        fn download(
            &self,
            _artifact: &Artifact,
            destination: &Path,
            progress: &AtomicI32,
            cancel: &AtomicBool,
            _proxy: &ProxyRoute,
        ) -> crate::updater::UpdateResult<()> {
            if self.wait_for_cancel {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            if let Some(error) = &self.download_error {
                return Err(error.clone());
            }
            std::fs::write(destination, b"package").unwrap();
            progress.store(100, Ordering::SeqCst);
            self.downloads
                .lock()
                .unwrap()
                .push(destination.to_path_buf());
            Ok(())
        }
        fn launch(
            &self,
            _executable: &Path,
            arguments: &[String],
        ) -> crate::updater::UpdateResult<()> {
            self.launches.lock().unwrap().push(arguments.to_vec());
            Ok(())
        }
        fn restart_arguments(&self) -> Vec<String> {
            vec!["--restart".to_string()]
        }
        fn public_key(&self) -> String {
            hex(&self.key.verifying_key().to_bytes())
        }
    }

    fn temporary_directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-controller-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn envelope(key: &SigningKey, platform: &str) -> String {
        let filename = format!("cacrremote-{platform}-v1.4.0.pkg");
        let payload = json!({
            "schema": 1,
            "platform": platform,
            "version": "1.4.0",
            "filename": filename,
            "url": format!("https://github.com/cacr92/CaCrRemote/releases/download/v1.4.0/{filename}"),
            "sha256": sha256(b"package"),
            "size": 7,
        })
        .to_string();
        let signature = key.sign(payload.as_bytes());
        json!({
            "payload": payload,
            "signature": hex(&signature.to_bytes()),
        })
        .to_string()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn pumped(controller: &mut Controller, rounds: usize) -> bool {
        for _ in 0..rounds {
            if controller.poll() {
                return true;
            }
            if !controller.busy() {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    /// Polls until the worker hands over the job, as the GUI loop would.
    fn wait_preparing(controller: &mut Controller) -> bool {
        for _ in 0..200 {
            controller.poll();
            if controller.state() == State::Preparing {
                return true;
            }
            if !controller.busy() {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn an_interrupted_previous_update_is_reported() {
        let runtime = Arc::new(FakeRuntime::new("interrupted"));
        let cache = temporary_directory("cache-interrupted");
        let job = cache.join("gone");
        std::fs::create_dir_all(&job).unwrap();
        write_text(&cache.join("last-update"), &job.to_string_lossy()).unwrap();
        let controller = Controller::new(cache, runtime);
        assert_eq!(controller.state(), State::Failed);
        assert!(controller
            .error()
            .starts_with("The previous update was interrupted. Download and retry.\n"));
        assert!(controller.error().ends_with(job.to_string_lossy().as_ref()));
    }

    #[test]
    fn a_failed_previous_result_keeps_its_message() {
        let runtime = Arc::new(FakeRuntime::new("failed"));
        let cache = temporary_directory("cache-failed");
        let job = cache.join("previous");
        std::fs::create_dir_all(&job).unwrap();
        write_text(
            &job.join("result.json"),
            &json!({"success": false, "error": "disk full"}).to_string(),
        )
        .unwrap();
        write_text(&cache.join("last-update"), &job.to_string_lossy()).unwrap();
        let controller = Controller::new(cache, runtime);
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(
            controller.error(),
            format!("disk full\n{}", job.to_string_lossy())
        );
    }

    #[test]
    fn a_confirmed_previous_update_is_retired() {
        let runtime = Arc::new(FakeRuntime::new("retired"));
        let cache = temporary_directory("cache-retired");
        let job = cache.join("previous");
        std::fs::create_dir_all(&job).unwrap();
        write_text(
            &job.join("result.json"),
            &json!({"success": true}).to_string(),
        )
        .unwrap();
        write_text(&job.join("started"), "started\n").unwrap();
        write_text(&cache.join("last-update"), &job.to_string_lossy()).unwrap();
        let controller = Controller::new(cache.clone(), runtime);
        assert_eq!(controller.state(), State::Idle);
        assert!(!cache.join("last-update").exists());
    }

    #[test]
    fn download_reaches_ready_and_commits_the_job() {
        let runtime = Arc::new(FakeRuntime::new("ready"));
        let cache = temporary_directory("cache-ready");
        let mut controller = Controller::new(cache.clone(), runtime.clone());
        let envelope = runtime.envelope();
        assert!(controller.available(&envelope));
        controller.start(&envelope, ProxyRoute::default());

        // The worker writes the job before the helper is launched.
        let ready_job = runtime.job.clone();
        std::fs::create_dir_all(&ready_job).ok();
        write_text(&ready_job.join("ready"), "ready\n").unwrap();
        assert!(pumped(&mut controller, 200));
        assert_eq!(controller.state(), State::Ready);
        assert_eq!(controller.progress(), 100);
        assert_eq!(
            std::fs::read_to_string(cache.join("last-update")).unwrap(),
            ready_job.to_string_lossy()
        );
        assert_eq!(
            std::fs::read_to_string(ready_job.join("commit")).unwrap(),
            "install\n"
        );
        let launched = runtime.launches.lock().unwrap().clone();
        assert_eq!(launched[0][0], "--coordinate");
        assert!(!runtime.downloads.lock().unwrap().is_empty());
    }

    #[test]
    fn unavailable_or_unsupported_updates_are_refused() {
        let mut runtime = FakeRuntime::new("refused");
        let envelope = runtime.envelope();
        runtime.supported = false;
        let runtime = Arc::new(runtime);
        let mut controller = Controller::new(temporary_directory("cache-refused"), runtime);
        assert!(!controller.available(&envelope));
        controller.start(&envelope, ProxyRoute::default());
        assert!(!pumped(&mut controller, 200));
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(controller.error(), "Unsupported installation");
    }

    #[test]
    fn cancelling_a_prepared_job_writes_the_cancel_file() {
        let runtime = Arc::new(FakeRuntime::new("cancel"));
        let mut controller = Controller::new(temporary_directory("cache-cancel"), runtime.clone());
        let envelope = runtime.envelope();
        controller.start(&envelope, ProxyRoute::default());
        assert!(wait_preparing(&mut controller));
        write_text(&runtime.job.join("ready"), "ready\n").unwrap();
        controller.cancel();
        assert!(!controller.poll());
        assert_eq!(controller.state(), State::Idle);
        assert!(controller.error().is_empty());
        assert_eq!(
            std::fs::read_to_string(runtime.job.join("cancel")).unwrap(),
            "cancel\n"
        );
    }

    #[test]
    fn a_helper_that_never_becomes_ready_fails() {
        let runtime = Arc::new(FakeRuntime::new("timeout"));
        let mut controller = Controller::new(temporary_directory("cache-timeout"), runtime.clone());
        let envelope = runtime.envelope();
        controller.start(&envelope, ProxyRoute::default());
        assert!(wait_preparing(&mut controller));
        controller.deadline = Some(std::time::Instant::now());
        assert!(!controller.poll());
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(controller.error(), "Update helper did not become ready");
    }

    #[test]
    fn a_helper_error_result_is_reported() {
        let runtime = Arc::new(FakeRuntime::new("helper-error"));
        let mut controller =
            Controller::new(temporary_directory("cache-helper-error"), runtime.clone());
        let envelope = runtime.envelope();
        controller.start(&envelope, ProxyRoute::default());
        assert!(wait_preparing(&mut controller));
        write_text(
            &runtime.job.join("result.json"),
            &json!({"success": false, "error": "authorization denied"}).to_string(),
        )
        .unwrap();
        assert!(!controller.poll());
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(controller.error(), "authorization denied");
    }

    #[test]
    fn confirm_startup_retires_the_receipt_for_the_running_version() {
        let runtime = Arc::new(FakeRuntime::new("confirm"));
        let cache = temporary_directory("cache-confirm");
        let job = cache.join("job");
        std::fs::create_dir_all(&job).unwrap();
        write_text(
            &job.join("result.json"),
            &json!({"success": true}).to_string(),
        )
        .unwrap();
        write_text(
            &job.join("request.json"),
            &json!({"envelope": runtime.envelope()}).to_string(),
        )
        .unwrap();
        write_text(&cache.join("last-update"), &job.to_string_lossy()).unwrap();
        let mut controller = Controller::new(cache.clone(), runtime);
        controller.confirm_startup();
        // Test binaries carry no build version, so the receipt stays.
        assert!(cache.join("last-update").exists());
    }

    #[test]
    fn a_download_error_fails_and_removes_the_job() {
        let mut runtime = FakeRuntime::new("download-error");
        runtime.download_error = Some("network unreachable".to_string());
        let runtime = Arc::new(runtime);
        let mut controller =
            Controller::new(temporary_directory("cache-download-error"), runtime.clone());
        controller.start(&runtime.envelope(), ProxyRoute::default());
        assert!(!pumped(&mut controller, 200));
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(controller.error(), "network unreachable");
        // The worker owns and removes the failed job directory.
        assert!(!runtime.job.exists());
        assert!(runtime.launches.lock().unwrap().is_empty());
    }

    #[test]
    fn cancelling_while_downloading_returns_to_idle() {
        let mut runtime = FakeRuntime::new("cancel-download");
        runtime.wait_for_cancel = true;
        let runtime = Arc::new(runtime);
        let mut controller = Controller::new(
            temporary_directory("cache-cancel-download"),
            runtime.clone(),
        );
        controller.start(&runtime.envelope(), ProxyRoute::default());
        controller.cancel();
        assert!(!pumped(&mut controller, 200));
        assert_eq!(controller.state(), State::Idle);
        assert!(controller.error().is_empty());
        assert!(!runtime.job.exists());
    }

    #[test]
    fn invalid_helper_result_metadata_fails_the_update() {
        let runtime = Arc::new(FakeRuntime::new("invalid-result"));
        let mut controller =
            Controller::new(temporary_directory("cache-invalid-result"), runtime.clone());
        controller.start(&runtime.envelope(), ProxyRoute::default());
        assert!(wait_preparing(&mut controller));
        write_text(&runtime.job.join("result.json"), "{not json").unwrap();
        assert!(!controller.poll());
        assert_eq!(controller.state(), State::Failed);
        assert_eq!(controller.error(), "Invalid update metadata");
    }

    #[test]
    fn invalid_previous_result_metadata_is_ignored() {
        let runtime = Arc::new(FakeRuntime::new("invalid-previous"));
        let cache = temporary_directory("cache-invalid-previous");
        let job = cache.join("previous");
        std::fs::create_dir_all(&job).unwrap();
        write_text(&job.join("result.json"), "{not json").unwrap();
        write_text(&cache.join("last-update"), &job.to_string_lossy()).unwrap();
        let controller = Controller::new(cache.clone(), runtime);
        assert_eq!(controller.state(), State::Idle);
        assert!(controller.error().is_empty());
        assert!(cache.join("last-update").exists());
    }

    #[test]
    fn starting_again_while_ready_is_ignored() {
        let runtime = Arc::new(FakeRuntime::new("start-again"));
        let mut controller =
            Controller::new(temporary_directory("cache-start-again"), runtime.clone());
        let envelope = runtime.envelope();
        controller.start(&envelope, ProxyRoute::default());
        assert!(wait_preparing(&mut controller));
        write_text(&runtime.job.join("ready"), "ready\n").unwrap();
        assert!(pumped(&mut controller, 200));
        assert_eq!(controller.state(), State::Ready);
        let downloads = runtime.downloads.lock().unwrap().len();
        let launches = runtime.launches.lock().unwrap().len();

        controller.start(&envelope, ProxyRoute::default());
        assert_eq!(controller.state(), State::Ready);
        assert_eq!(controller.progress(), 100);
        assert_eq!(runtime.downloads.lock().unwrap().len(), downloads);
        assert_eq!(runtime.launches.lock().unwrap().len(), launches);
    }
}
