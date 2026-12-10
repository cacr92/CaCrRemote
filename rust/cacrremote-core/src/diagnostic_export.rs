//! `gui/features/feedback/diagnostic_export.*`: bundles bounded log tails and
//! build metadata into a stored ZIP for a GitHub issue.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::build_identity::build_identity;
use crate::private_file;

const MIB: u64 = 1024 * 1024;
const LOG_BUDGET: u64 = 24 * MIB;

#[derive(Clone, Debug, Default)]
pub struct DiagnosticLogDirectories {
    pub application: PathBuf,
    pub transport: PathBuf,
    /// An engaged but empty path means the managed host is unavailable.
    pub host: Option<PathBuf>,
    pub host_components: PathBuf,
    pub user_profile: PathBuf,
    pub using_last_host_directories: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportError {
    #[default]
    None,
    NoLogs,
    ReadFailed,
    WriteFailed,
}

struct Entry {
    name: String,
    text: Vec<u8>,
    crc: u32,
    offset: u32,
}

fn put(out: &mut Vec<u8>, value: u32, bytes: usize) {
    for index in 0..bytes {
        out.push((value >> (index * 8)) as u8);
    }
}

fn crc32(text: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in text {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 };
        }
    }
    crc ^ 0xffff_ffff
}

/// A bounded, stored ZIP needs neither ZIP64 nor an external archiver. Fixed
/// ASCII entry names prevent exported paths from disclosing local directories.
fn zip(entries: &mut [Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries.iter_mut() {
        entry.offset = out.len() as u32;
        entry.crc = crc32(&entry.text);
        put(&mut out, 0x0403_4b50, 4);
        put(&mut out, 20, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 33, 2);
        put(&mut out, entry.crc, 4);
        put(&mut out, entry.text.len() as u32, 4);
        put(&mut out, entry.text.len() as u32, 4);
        put(&mut out, entry.name.len() as u32, 2);
        put(&mut out, 0, 2);
        out.extend_from_slice(entry.name.as_bytes());
        out.extend_from_slice(&entry.text);
    }
    let start = out.len() as u32;
    for entry in entries.iter() {
        put(&mut out, 0x0201_4b50, 4);
        put(&mut out, 20, 2);
        put(&mut out, 20, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 33, 2);
        put(&mut out, entry.crc, 4);
        put(&mut out, entry.text.len() as u32, 4);
        put(&mut out, entry.text.len() as u32, 4);
        put(&mut out, entry.name.len() as u32, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 2);
        put(&mut out, 0, 4);
        put(&mut out, entry.offset, 4);
        out.extend_from_slice(entry.name.as_bytes());
    }
    let size = out.len() as u32 - start;
    put(&mut out, 0x0605_4b50, 4);
    put(&mut out, 0, 2);
    put(&mut out, 0, 2);
    put(&mut out, entries.len() as u32, 2);
    put(&mut out, entries.len() as u32, 2);
    put(&mut out, size, 4);
    put(&mut out, start, 4);
    put(&mut out, 0, 2);
    out
}

fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_env = "ohos") {
        "HarmonyOS"
    } else {
        "Linux"
    }
}

struct LogFile {
    path: PathBuf,
    name: String,
    requested: u64,
    weight: u64,
}

fn same_directory(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

struct LogCollection {
    files: Vec<LogFile>,
    coverage: String,
    read_failed: bool,
}

impl LogCollection {
    fn read_failure(&mut self, name: &str) {
        self.read_failed = true;
        self.coverage.push_str(&format!("{name}: could not read\n"));
    }

    fn add_family(
        &mut self,
        root: &Path,
        stem: &str,
        prefix: &str,
        current_limit: u64,
        expected: bool,
    ) {
        if root.as_os_str().is_empty() {
            return;
        }
        let status = fs::symlink_metadata(root);
        if !status.as_ref().is_ok_and(|status| status.is_dir()) {
            match status {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if expected {
                        self.coverage
                            .push_str(&format!("{prefix}{stem}.log: missing\n"));
                    }
                }
                _ => self.read_failure(&format!("{prefix}{stem}.log")),
            }
            return;
        }
        // CaCrRemote and MiniRTC rotate name.log to name.1.log through name.3.log.
        for rotation in 0..=3 {
            let suffix = if rotation == 0 {
                ".log".to_string()
            } else {
                format!(".{rotation}.log")
            };
            let name = format!("{prefix}{stem}{suffix}");
            let metadata = match fs::symlink_metadata(root.join(format!("{stem}{suffix}"))) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if expected && rotation == 0 {
                        self.coverage.push_str(&format!("{name}: missing\n"));
                    }
                    continue;
                }
                Err(_) => {
                    self.read_failure(&name);
                    continue;
                }
            };
            if !metadata.is_file() {
                self.read_failure(&name);
                continue;
            }
            let size = metadata.len();
            if size == 0 {
                self.coverage.push_str(&format!("{name}: empty\n"));
                continue;
            }
            let limit = if rotation > 0 {
                current_limit.min(5 * MIB)
            } else {
                current_limit
            };
            self.files.push(LogFile {
                path: root.join(format!("{stem}{suffix}")),
                name,
                requested: size.min(limit),
                weight: match rotation {
                    0 => 4,
                    1 => 2,
                    _ => 1,
                },
            });
        }
    }

    fn add_components(&mut self, root: &Path, prefix: &str, limit: u64) {
        for stem in [
            "cacrremote-wgc",
            "cacrremote-display-guard",
            "cacrremote-autostart-cli",
            "cacrremote-service-cli",
            "service/cacrremote",
            "session_helper/cacrremote",
        ] {
            self.add_family(root, stem, prefix, limit, false);
        }
    }
}

fn find_logs(directories: &DiagnosticLogDirectories) -> LogCollection {
    let mut logs = LogCollection {
        files: Vec::new(),
        coverage: String::new(),
        read_failed: false,
    };
    logs.add_family(&directories.application, "cacrremote", "", 8 * MIB, true);
    logs.add_family(&directories.transport, "minirtc", "", 8 * MIB, true);
    logs.add_components(&directories.application, "", 5 * MIB);
    // A portable helper may fall back to its account profile when the
    // installation directory is read-only.
    if !directories.user_profile.as_os_str().is_empty()
        && !same_directory(&directories.user_profile, &directories.application)
    {
        logs.add_family(
            &directories.user_profile,
            "session_helper/cacrremote",
            "profile/",
            2 * MIB,
            false,
        );
    }

    let Some(host) = &directories.host else {
        return logs;
    };
    if host.as_os_str().is_empty() {
        logs.coverage
            .push_str("Persistent host: offline or log directory unavailable.\n");
        return logs;
    }
    if directories.using_last_host_directories {
        logs.coverage
            .push_str("Persistent host: using the last reported log directories.\n");
    }
    logs.add_family(host, "cacrremote", "host/", 2 * MIB, true);
    logs.add_family(host, "minirtc", "host/", 2 * MIB, true);
    // Older hosts advertise only the unattended directory in their account profile.
    let profile = if host.file_name().is_some_and(|name| name == "unattended") {
        host.parent().unwrap_or_else(|| Path::new("")).to_path_buf()
    } else {
        PathBuf::new()
    };
    let components = if directories.host_components.as_os_str().is_empty() {
        profile.clone()
    } else {
        directories.host_components.clone()
    };
    if !components.as_os_str().is_empty() {
        if same_directory(&components, &directories.application) {
            logs.coverage
                .push_str("Host components share the application log directory.\n");
        } else {
            logs.add_components(&components, "host/", 2 * MIB);
        }
    }
    if !profile.as_os_str().is_empty()
        && !same_directory(&profile, &components)
        && !same_directory(&profile, &directories.application)
        && !same_directory(&profile, &directories.user_profile)
    {
        logs.add_family(
            &profile,
            "session_helper/cacrremote",
            "host/profile/",
            2 * MIB,
            false,
        );
    }
    logs
}

fn time_range(data: &[u8]) -> String {
    let mut first = None;
    let mut last: Option<&[u8]> = None;
    let mut pos = 0;
    while pos < data.len() {
        let remaining = data.len() - pos;
        // Both loggers prefix records with [YYYY-MM-DD HH:MM:SS.mmm].
        if remaining >= 25
            && data[pos] == b'['
            && data[pos + 5] == b'-'
            && data[pos + 11] == b' '
            && data[pos + 24] == b']'
        {
            let stamp = &data[pos + 1..pos + 24];
            first.get_or_insert(stamp);
            last = Some(stamp);
        }
        let Some(end) = data[pos..].iter().position(|&byte| byte == b'\n') else {
            break;
        };
        pos += end + 1;
    }
    match (first, last) {
        (Some(first), Some(last)) => format!(
            "{} to {}",
            String::from_utf8_lossy(first),
            String::from_utf8_lossy(last)
        ),
        _ => "timestamps unavailable".to_string(),
    }
}

fn read_tail(path: &Path, limit: u64) -> Result<(Vec<u8>, bool), ()> {
    let mut file = File::open(path).map_err(|_| ())?;
    let size = file.metadata().map_err(|_| ())?.len();
    let count = size.min(limit) as usize;
    let offset = size - count as u64;
    let tail = offset > 0;
    let partial_line = if tail {
        file.seek(SeekFrom::Start(offset - 1)).map_err(|_| ())?;
        let mut previous = [0u8; 1];
        file.read_exact(&mut previous).map_err(|_| ())?;
        previous[0] != b'\n'
    } else {
        false
    };
    let mut data = vec![0u8; count];
    file.seek(SeekFrom::Start(offset)).map_err(|_| ())?;
    file.read_exact(&mut data).map_err(|_| ())?;
    if partial_line {
        if let Some(newline) = data.iter().position(|&byte| byte == b'\n') {
            if newline + 1 < count {
                data.drain(..=newline);
            }
        }
    }
    Ok((data, tail))
}

// Satisfy small files first, then share the remaining bytes among large files.
// Current and recently rotated logs get more space while every source gets a tail.
fn collect_logs(logs: &mut LogCollection, entries: &mut Vec<Entry>, budget: u64) {
    logs.files
        .sort_by(|a, b| (a.requested * b.weight).cmp(&(b.requested * a.weight)));
    let mut weight: u64 = logs.files.iter().map(|file| file.weight).sum();
    let mut remaining = budget;
    let files = std::mem::take(&mut logs.files);
    for file in &files {
        let limit = file
            .requested
            .min(remaining.saturating_mul(file.weight) / weight.max(1));
        weight = weight.saturating_sub(file.weight);
        match read_tail(&file.path, limit) {
            Err(()) => logs.read_failure(&file.name),
            Ok((data, _)) if data.is_empty() => {
                logs.coverage.push_str(&format!("{}: empty\n", file.name));
            }
            Ok((data, tail)) => {
                remaining = remaining.saturating_sub(data.len() as u64);
                let range = time_range(&data);
                logs.coverage.push_str(&format!(
                    "{}: {}{range}\n",
                    file.name,
                    if tail { "(tail): " } else { "" }
                ));
                entries.push(Entry {
                    name: file.name.clone(),
                    text: data,
                    crc: 0,
                    offset: 0,
                });
            }
        }
    }
}

fn time_parts(value: i64, utc: bool) -> (i32, i32, i32, i32, i32, i32) {
    let time: libc::time_t = value as libc::time_t;
    let mut broken_down: libc::tm = unsafe { std::mem::zeroed() };
    #[cfg(unix)]
    {
        // SAFETY: both functions fill a caller-owned `tm`.
        unsafe {
            if utc {
                libc::gmtime_r(&time, &mut broken_down);
            } else {
                libc::localtime_r(&time, &mut broken_down);
            }
        }
    }
    #[cfg(windows)]
    {
        // SAFETY: both functions fill a caller-owned `tm`.
        unsafe {
            if utc {
                libc::gmtime_s(&mut broken_down, &time);
            } else {
                libc::localtime_s(&mut broken_down, &time);
            }
        }
    }
    (
        broken_down.tm_year + 1900,
        broken_down.tm_mon + 1,
        broken_down.tm_mday,
        broken_down.tm_hour,
        broken_down.tm_min,
        broken_down.tm_sec,
    )
}

fn file_stamp(value: i64) -> String {
    let (year, month, day, hour, minute, second) = time_parts(value, false);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn utc_stamp(value: i64) -> String {
    let (year, month, day, hour, minute, second) = time_parts(value, true);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

pub fn diagnostic_file_name(now: i64) -> String {
    format!("CaCrRemote-diagnostics-{}.zip", file_stamp(now))
}

pub fn export_diagnostics(
    directories: &DiagnosticLogDirectories,
    destination: &Path,
    version: &str,
    now: i64,
) -> ExportError {
    let mut entries = Vec::new();
    let mut logs = find_logs(directories);
    collect_logs(&mut logs, &mut entries, LOG_BUDGET);
    if entries.is_empty() {
        return if logs.read_failed {
            ExportError::ReadFailed
        } else {
            ExportError::NoLogs
        };
    }
    let identity = build_identity();
    let info = format!(
        "CaCrRemote diagnostics\nVersion: {version}\nCaCrRemote commit: {}\nCaCrRemote source state: {}\nMiniRTC commit: {}\nMiniRTC source state: {}\nPlatform: {}\nProcess bits: {}\nExported UTC: {}\n{}Included log contents are unredacted.\nConfiguration files and screen previews are not included.\nReview the logs before sharing. GitHub issue attachments are public.\n",
        identity.cacrremote_revision,
        identity.cacrremote_state,
        identity.minirtc_revision,
        identity.minirtc_state,
        platform(),
        std::mem::size_of::<usize>() * 8,
        utc_stamp(now),
        logs.coverage,
    );
    entries.insert(
        0,
        Entry {
            name: "environment.txt".to_string(),
            text: info.into_bytes(),
            crc: 0,
            offset: 0,
        },
    );
    let archive = zip(&mut entries);
    match private_file::write_bytes(destination, &archive) {
        Ok(()) => ExportError::None,
        Err(_) => ExportError::WriteFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-diagnostics-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn directories(application: &Path, transport: &Path) -> DiagnosticLogDirectories {
        DiagnosticLogDirectories {
            application: application.to_path_buf(),
            transport: transport.to_path_buf(),
            ..DiagnosticLogDirectories::default()
        }
    }

    #[test]
    fn file_name_has_the_expected_shape() {
        let name = diagnostic_file_name(1_767_225_245);
        assert!(name.starts_with("CaCrRemote-diagnostics-"));
        assert!(name.ends_with(".zip"));
        assert_eq!(name.len(), "CaCrRemote-diagnostics-".len() + 15 + 4);
    }

    #[test]
    fn missing_logs_report_no_logs_and_their_coverage() {
        let root = temp_dir("missing");
        let directories = directories(&root, &root);
        let mut logs = find_logs(&directories);
        let mut entries = Vec::new();
        collect_logs(&mut logs, &mut entries, LOG_BUDGET);
        assert!(entries.is_empty());
        assert!(logs.coverage.contains("cacrremote.log: missing"));
        assert!(logs.coverage.contains("minirtc.log: missing"));
        assert!(!logs.read_failed);
        let destination = root.join("out.zip");
        assert_eq!(
            export_diagnostics(&directories, &destination, "1.7.9", 0),
            ExportError::NoLogs
        );
        assert!(!destination.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn exports_tails_with_environment_metadata() {
        let root = temp_dir("export");
        let application = root.join("logs");
        let transport = root.join("minirtc");
        fs::create_dir_all(&application).unwrap();
        fs::create_dir_all(&transport).unwrap();
        fs::write(
            application.join("cacrremote.log"),
            "[2026-01-02 03:04:05.006] first\n[2026-01-02 03:04:06.007] last\n",
        )
        .unwrap();
        fs::write(
            transport.join("minirtc.log"),
            "[2026-01-02 03:04:05.006] transport\n",
        )
        .unwrap();
        let directories = directories(&application, &transport);
        let destination = root.join("out.zip");
        assert_eq!(
            export_diagnostics(&directories, &destination, "1.7.9", 1_767_225_245),
            ExportError::None
        );
        let archive = fs::read(&destination).unwrap();
        assert_eq!(&archive[..4], b"PK\x03\x04");
        assert!(archive
            .windows(15)
            .any(|window| window == b"environment.txt"));
        assert!(archive
            .windows(14)
            .any(|window| window == b"cacrremote.log"));
        assert!(archive.windows(11).any(|window| window == b"minirtc.log"));
        let text = String::from_utf8_lossy(&archive);
        assert!(text.contains("Version: 1.7.9"));
        assert!(text.contains("Platform: "));
        assert!(text.contains("cacrremote.log: 2026-01-02 03:04:05.006 to 2026-01-02 03:04:06.007"));
        assert!(text.contains("Included log contents are unredacted."));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_unreadable_family_reports_a_read_failure() {
        let root = temp_dir("unreadable");
        let application = root.join("cacrremote.log");
        fs::write(&application, "not a directory").unwrap();
        let directories = directories(&application, &root);
        assert_eq!(
            export_diagnostics(&directories, &root.join("out.zip"), "1.7.9", 0),
            ExportError::ReadFailed
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tail_reads_skip_a_partial_first_line() {
        let root = temp_dir("tail");
        let path = root.join("log");
        fs::write(&path, "aaaa\nbbbb\ncccc\n").unwrap();
        let (data, tail) = read_tail(&path, 9).unwrap();
        assert!(tail);
        assert_eq!(data, b"cccc\n");
        let (data, tail) = read_tail(&path, 1024).unwrap();
        assert!(!tail);
        assert_eq!(data, b"aaaa\nbbbb\ncccc\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn time_range_ignores_unstamped_lines() {
        assert_eq!(time_range(b"no stamps here\n"), "timestamps unavailable");
        assert_eq!(
            time_range(b"[2026-01-02 03:04:05.006] x\n[2026-01-02 04:05:06.007] y\n"),
            "2026-01-02 03:04:05.006 to 2026-01-02 04:05:06.007"
        );
    }
}
