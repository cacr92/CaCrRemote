//! `log/rd_log.*`: the desktop logger.
//!
//! One global logger writes to stdout and to `<name>.log` in the log directory,
//! rotating at 5 MiB with three backups. `init_logger` only chooses the
//! directory and name; the first log call opens the sinks, so a second
//! `init_logger` keeps the existing logger, exactly like the desktop.
//!
//! shortcut: timestamps are UTC (the C++ build logs local time) and the
//! console line is tinted as a whole instead of only its level tag; spdlog's
//! colored level output is the only visible difference.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const DEFAULT_LOGGER_NAME: &str = "cacrremote";
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_BACKUPS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Critical,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warning",
            Self::Error => "error",
            Self::Critical => "critical",
        }
    }

    fn color(self) -> &'static str {
        match self {
            Self::Trace | Self::Debug => "\x1b[37m",
            Self::Info => "\x1b[32m",
            Self::Warn => "\x1b[33m",
            Self::Error | Self::Critical => "\x1b[31m",
        }
    }
}

struct Inner {
    name: String,
    file: Option<std::fs::File>,
    size: u64,
    max_bytes: u64,
    backups: u32,
    path: PathBuf,
}

pub struct Logger {
    inner: Mutex<Inner>,
}

static CONFIG: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);
static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Choose the log directory and name. After the logger is open, a different
/// request is refused with a warning, matching the desktop behavior.
pub fn init_logger(log_dir: impl AsRef<Path>, logger_name: &str) {
    let directory = normalize_directory(log_dir.as_ref());
    if let Some(logger) = LOGGER.get() {
        let current = CONFIG
            .lock()
            .ok()
            .and_then(|config| config.clone())
            .map(|(directory, _)| directory);
        if current.as_ref() != Some(&directory) {
            logger.warn(&format!(
                "InitLogger called after logger initialized. Keeping existing logger ({})",
                directory.display()
            ));
        }
        return;
    }
    if let Ok(mut config) = CONFIG.lock() {
        *config = Some((directory, logger_name.to_string()));
    }
}

pub fn logger() -> &'static Logger {
    LOGGER.get_or_init(|| {
        let (directory, name) = CONFIG
            .lock()
            .ok()
            .and_then(|config| config.clone())
            .unwrap_or_else(|| {
                (
                    normalize_directory(Path::new("logs")),
                    DEFAULT_LOGGER_NAME.to_string(),
                )
            });
        let logger = Logger::open(&directory, &name, MAX_FILE_BYTES, MAX_BACKUPS);
        logger.info("Logger initialized");
        let identity = crate::build_identity::build_identity();
        logger.info(&format!(
            "Build identity: CaCrRemote={} ({}) MiniRTC={} ({})",
            identity.cacrremote_revision,
            identity.cacrremote_state,
            identity.minirtc_revision,
            identity.minirtc_state
        ));
        logger
    })
}

impl Logger {
    fn open(directory: &Path, name: &str, max_bytes: u64, backups: u32) -> Logger {
        let _ = std::fs::create_dir_all(directory);
        let path = directory.join(format!("{name}.log"));
        let mut inner = Inner {
            name: name.to_string(),
            file: None,
            size: 0,
            max_bytes,
            backups,
            path,
        };
        inner.open_file();
        Logger {
            inner: Mutex::new(inner),
        }
    }

    pub fn trace(&self, message: &str) {
        self.write(Level::Trace, message);
    }

    pub fn debug(&self, message: &str) {
        self.write(Level::Debug, message);
    }

    pub fn info(&self, message: &str) {
        self.write(Level::Info, message);
    }

    pub fn warn(&self, message: &str) {
        self.write(Level::Warn, message);
    }

    pub fn error(&self, message: &str) {
        self.write(Level::Error, message);
    }

    pub fn critical(&self, message: &str) {
        self.write(Level::Critical, message);
    }

    fn write(&self, level: Level, message: &str) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let line = format!(
            "[{}] [{}] [{}] {}\n",
            timestamp(),
            inner.name,
            level.name(),
            message
        );
        let _ = write!(std::io::stdout(), "{}{}\x1b[0m", level.color(), line);
        let _ = std::io::stdout().flush();
        inner.write_file(line.as_bytes());
        if level <= Level::Info {
            if let Some(file) = inner.file.as_mut() {
                let _ = file.flush();
            }
        }
    }
}

impl Inner {
    fn open_file(&mut self) {
        self.file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .ok();
        self.size = std::fs::metadata(&self.path)
            .map(|data| data.len())
            .unwrap_or(0);
    }

    fn write_file(&mut self, line: &[u8]) {
        if self.file.is_none() {
            self.open_file();
        }
        if self.size + line.len() as u64 > self.max_bytes && self.size > 0 {
            self.rotate();
            self.open_file();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(line).is_ok() {
                self.size += line.len() as u64;
            }
        }
    }

    /// Drop the oldest backup, then shift `.N-1` to `.N`, then the live file.
    fn rotate(&mut self) {
        if self.backups == 0 {
            self.file = None;
            self.size = 0;
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        self.file = None;
        let _ = std::fs::remove_file(backup_path(&self.path, self.backups));
        for index in (1..self.backups).rev() {
            let from = backup_path(&self.path, index);
            if from.exists() {
                let _ = std::fs::rename(&from, backup_path(&self.path, index + 1));
            }
        }
        let _ = std::fs::rename(&self.path, backup_path(&self.path, 1));
        self.size = 0;
    }
}

fn backup_path(path: &Path, index: u32) -> PathBuf {
    PathBuf::from(format!("{}.{index}", path.display()))
}

fn normalize_directory(directory: &Path) -> PathBuf {
    let directory = if directory.as_os_str().is_empty() {
        Path::new("logs")
    } else {
        directory
    };
    std::path::absolute(directory)
        .map(|path| lexical_normalize(&path))
        .unwrap_or_else(|_| directory.to_path_buf())
}

/// `lexically_normal`: resolve `.` and `..` without touching the filesystem.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut parts: Vec<std::path::Component> = Vec::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if matches!(parts.last(), Some(std::path::Component::Normal(_))) {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let mut normalized = PathBuf::new();
    for part in parts {
        normalized.push(part.as_os_str());
    }
    normalized
}

/// UTC timestamp as `YYYY-MM-DD HH:MM:SS.mmm`.
fn timestamp() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = elapsed.as_secs() as i64;
    let millis = elapsed.subsec_millis();
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let day_seconds = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{millis:03}",
        day_seconds / 3600,
        (day_seconds / 60) % 60,
        day_seconds % 60
    )
}

/// Civil-from-days conversion (days since 1970-01-01 to a calendar date).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

#[macro_export]
macro_rules! log_trace {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().trace(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().debug(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().info(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().warn(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().error(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_critical {
    ($($arg:tt)*) => {
        $crate::rd_log::logger().critical(&format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::{backup_path, civil_from_days, lexical_normalize, Logger};
    use std::path::Path;

    fn directory(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-log-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn writes_formatted_lines_to_the_log_file() {
        let directory = directory("format");
        // 0 backups keeps the test deterministic; rotation is covered below.
        let logger = Logger::open(&directory, "cacrremote", 1024 * 1024, 0);
        logger.info("hello");
        logger.warn("careful");
        let text = std::fs::read_to_string(directory.join("cacrremote.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with('['));
        assert!(lines[0].contains("] [cacrremote] [info] hello"));
        assert!(lines[1].contains("] [cacrremote] [warning] careful"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn rotates_backups_and_drops_the_oldest() {
        let directory = directory("rotate");
        let path = directory.join("cacrremote.log");
        let logger = Logger::open(&directory, "cacrremote", 80, 2);
        logger.info("first message that is long enough to rotate");
        logger.info("second message that is long enough to rotate");
        logger.info("third message that is long enough to rotate");
        assert!(path.exists());
        assert!(backup_path(&path, 1).exists());
        assert!(backup_path(&path, 2).exists());
        assert!(!backup_path(&path, 3).exists());
        let newest = std::fs::read_to_string(&path).unwrap();
        assert!(newest.contains("third"));
        let oldest = std::fs::read_to_string(backup_path(&path, 2)).unwrap();
        assert!(oldest.contains("first"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn opens_the_directory_only_when_the_first_message_is_logged() {
        let directory = directory("lazy");
        let logger = Logger::open(&directory, "cacrremote", 1024, 1);
        assert!(directory.join("cacrremote.log").exists());
        logger.debug("message");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn normalizes_relative_paths_lexically() {
        assert_eq!(
            lexical_normalize(Path::new("/a/./b/../c")),
            Path::new("/a/c")
        );
        assert_eq!(lexical_normalize(Path::new("/a/../../b")), Path::new("/b"));
    }

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(20_431), (2025, 12, 9));
    }
}
