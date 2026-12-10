//! Recent-connection metadata directory, from `thumbnail/thumbnail.cpp`.
//!
//! Each connection is `<remote_id>.json` plus an optional `<remote_id>.png`
//! preview. Records are validated on load; the preview is never required, so a
//! deleted or unreadable image must not hide the device.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::history_record::{self, HistoryRecord, ReadMode};
use crate::private_file;

#[derive(Clone, Debug)]
pub struct StoredConnection {
    pub record: HistoryRecord,
    /// Metadata write time; previews do not affect ordering.
    pub modified: SystemTime,
}

fn record_path(directory: &Path, remote_id: &str) -> PathBuf {
    directory.join(format!("{remote_id}.json"))
}

pub fn preview_path(directory: &Path, remote_id: &str) -> PathBuf {
    directory.join(format!("{remote_id}.png"))
}

/// Reads every valid metadata file, newest first. Files whose stem and
/// `remote_id` disagree, or whose JSON is malformed, are ignored.
pub fn list(directory: &Path) -> Vec<StoredConnection> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(text) = private_file::read(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str(&text) else {
            continue;
        };
        let Some(record) = history_record::parse(stem, &value, ReadMode::List) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        records.push(StoredConnection { record, modified });
    }
    records.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.record.remote_id.cmp(&right.record.remote_id))
    });
    records
}

pub fn load(directory: &Path, remote_id: &str, mode: ReadMode) -> Option<HistoryRecord> {
    let text = private_file::read(&record_path(directory, remote_id)).ok()?;
    let value = serde_json::from_str(&text).ok()?;
    history_record::parse(remote_id, &value, mode)
}

/// Atomically replaces the metadata file; the preview, if any, is untouched.
pub fn save(directory: &Path, record: &HistoryRecord) -> Result<(), String> {
    private_file::ensure_directory(directory, true).map_err(|error| format!("{error:?}"))?;
    let text = history_record::to_json(record).to_string();
    private_file::write(&record_path(directory, &record.remote_id), &text)
        .map_err(|error| format!("{error:?}"))
}

/// Removes the record and its preview. Returns false when neither existed.
pub fn remove(directory: &Path, remote_id: &str) -> Result<bool, String> {
    let mut removed = false;
    for path in [
        record_path(directory, remote_id),
        preview_path(directory, remote_id),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cacrremote_wire::cursor::HostPlatform;

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-history-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn cloud_record(remote_id: &str) -> HistoryRecord {
        HistoryRecord {
            version: 4,
            remote_id: remote_id.to_string(),
            kind: history_record::RecordKind::CloudId,
            host_name: "Desk".into(),
            platform: HostPlatform::MacOS,
            controller_id: String::new(),
            connected_at: 0,
            lan: history_record::LanTarget::default(),
            credential_store: "system".into(),
            legacy_password_hex: String::new(),
        }
    }

    #[test]
    fn saves_lists_and_loads_metadata() {
        let directory = directory("roundtrip");
        save(&directory, &cloud_record("123456789")).unwrap();
        save(&directory, &cloud_record("987654321")).unwrap();
        // A malformed file and a stray preview are ignored by the listing.
        std::fs::write(directory.join("111111111.json"), "{").unwrap();
        std::fs::write(directory.join("123456789.png"), b"png").unwrap();

        let records = list(&directory);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].record.host_name, "Desk");
        assert!(load(&directory, "123456789", ReadMode::Load).is_some());
        assert!(load(&directory, "111111111", ReadMode::Load).is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn remove_deletes_the_record_and_preview() {
        let directory = directory("remove");
        save(&directory, &cloud_record("123456789")).unwrap();
        std::fs::write(preview_path(&directory, "123456789"), b"png").unwrap();
        assert!(remove(&directory, "123456789").unwrap());
        assert!(!record_path(&directory, "123456789").exists());
        assert!(!preview_path(&directory, "123456789").exists());
        assert!(!remove(&directory, "123456789").unwrap());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
