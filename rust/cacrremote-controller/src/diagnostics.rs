//! Transport diagnostics, from `libs/controller/src/controller_diagnostics.cpp`.
//!
//! Only audited transport events reach `transport.log`: signaling errors and
//! SDP can contain credentials, so every other MiniRTC message stays hidden.
//!
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 2;

/// Maps one MiniRTC log record to a safe diagnostic line.
pub fn diagnostic_event(source: &str, text: &str) -> Option<String> {
    let source = source.rsplit(['/', '\\']).next().unwrap_or(source);
    if source == "client_diagnostics.cpp" && text == "Reset corrupt signaling diagnostic ID" {
        return Some(text.to_string());
    }
    if source == "ws_client.cpp" {
        if text == "WebSocket connection opened" {
            return Some(text.to_string());
        }
        let mut prefixes = vec![
            "Signaling transport failure: category=",
            "Signaling transport closed: code=",
            "Scheduling signaling reconnect: attempt=",
            "Will retry connection after ",
        ];
        if cfg!(debug_assertions) {
            prefixes.push("Signaling timeouts: client=");
            prefixes.push("Signaling retry wait: client=");
        }
        if prefixes.iter().any(|prefix| text.starts_with(prefix)) {
            return Some(text.to_string());
        }
    }
    if cfg!(debug_assertions)
        && source == "ws_connection_diagnostics.cpp"
        && text.starts_with("Signaling stage: ")
    {
        return Some(text.to_string());
    }
    if source == "ice_transport.cpp" {
        if let Some(marker) = text.rfind("state_change: ") {
            let state = &text[marker + "state_change: ".len()..];
            if matches!(
                state,
                "disconnected" | "gathering" | "connecting" | "connected" | "ready" | "failed"
            ) {
                return Some(format!("ICE state: {state}"));
            }
        }
        if matches!(
            text,
            "Traversal using relay server"
                | "Traversal using p2p"
                | "Selected ICE pair is not available yet"
        ) {
            return Some(text.to_string());
        }
    }
    if source == "ice_agent.cpp" {
        if matches!(
            text,
            "DTLS handshake started, awaiting peer packets..."
                | "DTLS handshake retransmission failed"
                | "DTLS peer certificate missing"
                | "DTLS peer fingerprint mismatch"
                | "DTLS peer fingerprint verified"
                | "DTLS peer not verified"
                | "No SRTP profile selected"
                | "SSL_export_keying_material failed"
                | "StartDtls failed"
                | "libnice has no relay upgrade extension; rebuild dependencies"
        ) {
            return Some(text.to_string());
        }
        // Variable payloads (native errors) stay out of the log entirely.
        for prefix in [
            "DTLS handshake timed out after ",
            "DTLS handshake start failed, err=",
            "DTLS packet processing failed, err=",
        ] {
            if text.starts_with(prefix) {
                return Some(prefix.to_string());
            }
        }
    }
    None
}

static LOG: OnceLock<Mutex<Option<DiagnosticLog>>> = OnceLock::new();

/// Registers the audited MiniRTC sink. Re-initializing replaces the log file,
/// matching the C++ controller, which reconfigures the process-wide callback.
pub fn initialize(directory: &Path) -> Result<(), String> {
    let mut log = DiagnosticLog::new(directory);
    log.open();
    *LOG.get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| "diagnostic log poisoned".to_string())? = Some(log);
    cacrremote_minirtc::install_log_sink(|record| {
        let source = record.source.unwrap_or_default();
        let text = String::from_utf8_lossy(record.message);
        if let Some(event) = diagnostic_event(source, &text) {
            write(&event);
        }
    })
}

/// Appends one already-audited controller event.
pub fn write(message: &str) {
    let Some(lock) = LOG.get() else {
        return;
    };
    let Ok(mut log) = lock.lock() else {
        return;
    };
    if let Some(log) = log.as_mut() {
        log.write(message);
    }
}

/// Rotating `transport.log`; failures never escape the owner thread.
pub struct DiagnosticLog {
    directory: PathBuf,
    file: Option<File>,
    bytes: u64,
}

impl DiagnosticLog {
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            file: None,
            bytes: 0,
        }
    }

    pub fn write(&mut self, message: &str) {
        if message.is_empty() {
            return;
        }
        if self.file.is_none() {
            self.open();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let line = format!("[{:?}] {message}\n", std::time::SystemTime::now());
        if file.write_all(line.as_bytes()).is_err() {
            self.file = None;
            return;
        }
        self.bytes += line.len() as u64;
        if self.bytes >= MAX_FILE_BYTES {
            self.rotate();
        }
    }

    fn open(&mut self) {
        let path = self.directory.join("transport.log");
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => {
                self.bytes = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                self.file = Some(file);
            }
            Err(_) => self.file = None,
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        // Keep the newest previous file as `.1`; older copies are replaced.
        for index in (1..MAX_FILES).rev() {
            let from = self.directory.join(if index == 1 {
                "transport.log".to_string()
            } else {
                format!("transport.{}.log", index - 1)
            });
            let to = self.directory.join(format!("transport.{index}.log"));
            let _ = std::fs::rename(from, to);
        }
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::{diagnostic_event, DiagnosticLog};

    fn temporary_directory() -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-diagnostics-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn only_audited_transport_events_are_kept() {
        assert_eq!(
            diagnostic_event("/src/ws_client.cpp", "WebSocket connection opened").as_deref(),
            Some("WebSocket connection opened")
        );
        assert!(diagnostic_event("ws_client.cpp", "login https://host failed").is_none());
        assert_eq!(
            diagnostic_event("ice_transport.cpp", "candidate state_change: connected").as_deref(),
            Some("ICE state: connected")
        );
        assert_eq!(
            diagnostic_event("ice_transport.cpp", "state_change: weird").as_deref(),
            None
        );
        assert_eq!(
            diagnostic_event("ice_agent.cpp", "DTLS handshake timed out after 5000ms").as_deref(),
            Some("DTLS handshake timed out after ")
        );
        assert_eq!(
            diagnostic_event("ice_agent.cpp", "StartDtls failed").as_deref(),
            Some("StartDtls failed")
        );
        assert!(diagnostic_event("sdp.cpp", "a=candidate ...").is_none());
    }

    #[test]
    fn the_log_rotates_at_one_megabyte() {
        let directory = temporary_directory();
        let mut log = DiagnosticLog::new(&directory);
        let line = "x".repeat(1024);
        for _ in 0..1100 {
            log.write(&line);
        }
        assert!(directory.join("transport.log").exists());
        assert!(directory.join("transport.1.log").exists());
        drop(log);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn controller_events_and_the_minirtc_sink_share_one_log() {
        let directory = temporary_directory();
        super::initialize(&directory).expect("initialize");
        super::write("Session registering");
        let text = std::fs::read_to_string(directory.join("transport.log")).expect("log");
        assert!(text.contains("Session registering"));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
