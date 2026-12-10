//! `version_checker/update_checker.*`: the UI-thread-owned update poller.
//!
//! Only the fetch function runs on a worker thread; it returns a value and
//! never touches UI state. The HTTP fetch itself belongs to the network unit.

use std::sync::mpsc::TryRecvError;
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime};

use cacrremote_wire::app_version::{
    is_newer_version_with_metadata, is_valid_app_version, VersionInfo,
};

pub const UPDATE_SERVER_HOST: &str = "raw.githubusercontent.com/cacr92/CaCrRemote/main";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheckError {
    Failed,
    CertificateVerification,
}

pub type UpdateCheckResult = Result<VersionInfo, UpdateCheckError>;
pub type TimePoint = SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Checking,
    UpToDate,
    Available,
    Failed,
    CertificateError,
}

const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];
const NEXT_CHECK: Duration = Duration::from_secs(6 * 60 * 60);

pub struct UpdateChecker {
    current_version: String,
    fetch: Arc<dyn Fn() -> UpdateCheckResult + Send + Sync>,
    pending: Option<PendingCheck>,
    latest: Option<VersionInfo>,
    next_check: TimePoint,
    status: Status,
    failures: u32,
    update_available: bool,
    stopped: bool,
}

/// A worker plus the channel its result arrives on, so `poll` never blocks.
struct PendingCheck {
    result: mpsc::Receiver<UpdateCheckResult>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl UpdateChecker {
    pub fn new<F>(current_version: impl Into<String>, fetch: F) -> Self
    where
        F: Fn() -> UpdateCheckResult + Send + Sync + 'static,
    {
        Self {
            current_version: current_version.into(),
            fetch: Arc::new(fetch),
            pending: None,
            latest: None,
            // An overdue check runs on the first tick.
            next_check: TimePoint::UNIX_EPOCH,
            status: Status::Idle,
            failures: 0,
            update_available: false,
            stopped: false,
        }
    }

    pub fn request_check(&mut self) -> bool {
        self.request_check_at(SystemTime::now())
    }

    /// Manual requests bypass the schedule but share an already running check.
    pub fn request_check_at(&mut self, _now: TimePoint) -> bool {
        if self.stopped || self.pending.is_some() {
            return false;
        }
        let (sender, receiver) = mpsc::channel();
        let fetch = Arc::clone(&self.fetch);
        let worker = std::thread::spawn(move || {
            let result = fetch();
            let _ = sender.send(result);
        });
        self.pending = Some(PendingCheck {
            result: receiver,
            worker: Some(worker),
        });
        self.status = Status::Checking;
        true
    }

    /// Starts due checks and consumes ready results without blocking. Returns
    /// true when a result was consumed; failures keep the last successful info.
    pub fn poll(&mut self) -> bool {
        self.poll_at(SystemTime::now())
    }

    pub fn poll_at(&mut self, now: TimePoint) -> bool {
        if self.stopped {
            return false;
        }
        let Some(pending) = &mut self.pending else {
            if now >= self.next_check {
                let _ = self.request_check_at(now);
            }
            return false;
        };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(UpdateCheckError::Failed),
        };
        if let Some(worker) = pending.worker.take() {
            let _ = worker.join();
        }
        self.pending = None;
        match result {
            Err(error) => {
                self.schedule_retry(now, error);
            }
            Ok(info) => {
                // Branch names followed by a date are not application versions;
                // comparing their first digit sequence would misreport updates.
                if !is_valid_app_version(&self.current_version)
                    || !is_valid_app_version(&info.version)
                {
                    self.schedule_retry(now, UpdateCheckError::Failed);
                    return true;
                }
                self.update_available = is_newer_version_with_metadata(
                    &self.current_version,
                    &info.version,
                    &info.release_date,
                    info.patch,
                );
                self.latest = Some(info);
                self.status = if self.update_available {
                    Status::Available
                } else {
                    Status::UpToDate
                };
                self.failures = 0;
                self.next_check = now + NEXT_CHECK;
            }
        }
        true
    }

    pub fn stop(&mut self) {
        self.stopped = true;
        if let Some(pending) = self.pending.take() {
            if let Some(worker) = pending.worker {
                let _ = worker.join();
            }
        }
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn update_available(&self) -> bool {
        self.update_available
    }

    pub fn latest(&self) -> Option<&VersionInfo> {
        self.latest.as_ref()
    }

    pub fn next_check(&self) -> TimePoint {
        self.next_check
    }

    fn schedule_retry(&mut self, now: TimePoint, error: UpdateCheckError) {
        let delay = RETRY_DELAYS[self.failures.min(2) as usize];
        self.next_check = now + delay;
        self.failures = (self.failures + 1).min(3);
        self.status = if error == UpdateCheckError::CertificateVerification {
            Status::CertificateError
        } else {
            Status::Failed
        };
    }
}

impl Drop for UpdateChecker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::{Status, UpdateCheckError, UpdateCheckResult, UpdateChecker};
    use cacrremote_wire::app_version::VersionInfo;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    fn info(version: &str, date: &str, patch: i32) -> VersionInfo {
        VersionInfo {
            version: version.to_string(),
            release_date: date.to_string(),
            patch,
            ..VersionInfo::default()
        }
    }

    fn queued(
        results: Vec<UpdateCheckResult>,
    ) -> impl Fn() -> UpdateCheckResult + Send + Sync + Clone {
        let queue = Arc::new(Mutex::new(results));
        move || queue.lock().unwrap().remove(0)
    }

    fn wait(checker: &mut UpdateChecker, now: SystemTime) -> bool {
        for _ in 0..2_000 {
            if checker.poll_at(now) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("update check never completed");
    }

    #[test]
    fn a_newer_release_is_reported_and_schedules_six_hours() {
        let now = SystemTime::now();
        let mut checker =
            UpdateChecker::new("1.2.3", queued(vec![Ok(info("1.3.0", "2026-01-01", -1))]));
        assert_eq!(checker.status(), Status::Idle);
        assert!(checker.request_check_at(now));
        assert_eq!(checker.status(), Status::Checking);
        // A running check is shared, not duplicated.
        assert!(!checker.request_check_at(now));
        assert!(wait(&mut checker, now));
        assert_eq!(checker.status(), Status::Available);
        assert!(checker.update_available());
        assert_eq!(
            checker.latest().map(|value| value.version.as_str()),
            Some("1.3.0")
        );
        assert_eq!(checker.next_check(), now + Duration::from_secs(6 * 60 * 60));
        assert!(!checker.poll_at(now + Duration::from_secs(60 * 60)));
    }

    #[test]
    fn an_equal_release_is_up_to_date() {
        let now = SystemTime::now();
        let mut checker = UpdateChecker::new("1.2.3", queued(vec![Ok(info("1.2.3", "", -1))]));
        assert!(wait(&mut checker, now));
        assert_eq!(checker.status(), Status::UpToDate);
        assert!(!checker.update_available());
    }

    #[test]
    fn failures_back_off_five_thirty_and_sixty_minutes() {
        let now = SystemTime::now();
        let mut checker = UpdateChecker::new(
            "1.2.3",
            queued(vec![
                Err(UpdateCheckError::Failed),
                Err(UpdateCheckError::Failed),
                Err(UpdateCheckError::Failed),
            ]),
        );
        assert!(checker.request_check_at(now) && wait(&mut checker, now));
        assert_eq!(checker.status(), Status::Failed);
        assert_eq!(checker.next_check(), now + Duration::from_secs(5 * 60));
        assert!(!checker.poll_at(now + Duration::from_secs(4 * 60)));
        let second = now + Duration::from_secs(5 * 60);
        assert!(!checker.poll_at(second));
        assert_eq!(checker.status(), Status::Checking);
        assert!(wait(&mut checker, second));
        assert_eq!(checker.next_check(), second + Duration::from_secs(30 * 60));
        let third = second + Duration::from_secs(30 * 60);
        assert!(!checker.poll_at(third));
        assert!(wait(&mut checker, third));
        assert_eq!(checker.next_check(), third + Duration::from_secs(60 * 60));
    }

    #[test]
    fn certificate_errors_are_reported_separately() {
        let now = SystemTime::now();
        let mut checker = UpdateChecker::new(
            "1.2.3",
            queued(vec![Err(UpdateCheckError::CertificateVerification)]),
        );
        assert!(checker.request_check_at(now) && wait(&mut checker, now));
        assert_eq!(checker.status(), Status::CertificateError);
    }

    #[test]
    fn invalid_versions_keep_the_last_result_and_retry() {
        let now = SystemTime::now();
        let mut checker = UpdateChecker::new(
            "release/2026-01-01",
            queued(vec![Ok(info("1.3.0", "2026-01-01", -1))]),
        );
        assert!(wait(&mut checker, now));
        assert_eq!(checker.status(), Status::Failed);
        assert!(!checker.update_available());
        assert!(checker.latest().is_none());
        assert_eq!(checker.next_check(), now + Duration::from_secs(5 * 60));
    }

    #[test]
    fn the_first_poll_starts_an_overdue_check() {
        let now = SystemTime::now();
        let mut checker = UpdateChecker::new("1.2.3", queued(vec![Ok(info("1.2.3", "", -1))]));
        assert!(!checker.poll_at(now));
        assert_eq!(checker.status(), Status::Checking);
        assert!(wait(&mut checker, now));
    }
}
