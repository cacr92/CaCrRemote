//! Received files for the controlled-host panel.
//!
//! One [`FileReceiver`] per controller, matching the desktop manager's
//! `ReceiverFor`; progress rows are keyed by controller and wire file ID.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use cacrremote_controller::file_transfer_core::{ReceiveState, ReceiveStatus, SendFn};
use cacrremote_core::file_receiver::FileReceiver;
use serde::Serialize;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // INFALLIBLE: no code panics while holding these mutexes.
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransferDto {
    pub id: u32,
    pub remote: String,
    pub name: String,
    pub total: u64,
    pub received: u64,
    pub status: String,
}

#[derive(Default)]
pub struct Transfers {
    receivers: Mutex<BTreeMap<String, Arc<FileReceiver>>>,
    files: Arc<Mutex<Vec<FileTransferDto>>>,
    version: Arc<AtomicU64>,
    directory: Mutex<Option<PathBuf>>,
}

impl Transfers {
    /// Sends received files to `directory`, or back to `$HOME/Desktop` when
    /// empty. Existing receivers switch immediately.
    pub fn set_directory(&self, directory: Option<PathBuf>) {
        *lock(&self.directory) = directory.clone();
        for receiver in lock(&self.receivers).values() {
            if let Some(directory) = &directory {
                receiver.set_output_dir(directory.clone());
            }
        }
    }

    /// The controller's receiver, created into the configured directory (or
    /// `$HOME/Desktop`) on first use.
    pub fn receiver(&self, remote: &str, send: SendFn) -> Arc<FileReceiver> {
        let mut receivers = lock(&self.receivers);
        if let Some(receiver) = receivers.get(remote) {
            return Arc::clone(receiver);
        }
        let files = Arc::clone(&self.files);
        let version = Arc::clone(&self.version);
        let controller = remote.to_string();
        let progress = Arc::new(move |state: &ReceiveState| {
            update(&files, &version, &controller, state);
        });
        let receiver = Arc::new(match lock(&self.directory).clone() {
            Some(directory) => FileReceiver::with_directory(directory, Some(send), Some(progress)),
            None => FileReceiver::new(Some(send), Some(progress)),
        });
        receivers.insert(remote.to_string(), Arc::clone(&receiver));
        receiver
    }

    pub fn pump(&self, now: Instant) {
        let receivers: Vec<Arc<FileReceiver>> =
            lock(&self.receivers).values().map(Arc::clone).collect();
        for receiver in receivers {
            receiver.poll(now);
        }
    }

    pub fn cancel(&self, remote: &str) {
        let receiver = lock(&self.receivers).remove(remote);
        if let Some(receiver) = receiver {
            receiver.cancel();
        }
    }

    pub fn cancel_all(&self) {
        let receivers = std::mem::take(&mut *lock(&self.receivers));
        for receiver in receivers.into_values() {
            receiver.cancel();
        }
    }

    pub fn snapshot(&self) -> Vec<FileTransferDto> {
        lock(&self.files).clone()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }
}

fn update(
    files: &Mutex<Vec<FileTransferDto>>,
    version: &AtomicU64,
    remote: &str,
    state: &ReceiveState,
) {
    let mut files = lock(files);
    let name = String::from_utf8_lossy(&state.name).into_owned();
    let status = match state.status {
        ReceiveStatus::Receiving => "receiving",
        ReceiveStatus::Completed => "completed",
        ReceiveStatus::Failed => "failed",
        ReceiveStatus::Cancelled => "cancelled",
    };
    if let Some(file) = files
        .iter_mut()
        .find(|file| file.remote == remote && file.id == state.id)
    {
        if !name.is_empty() {
            file.name = name;
        }
        file.total = state.total;
        file.received = state.received;
        file.status = status.into();
    } else if !name.is_empty() {
        files.push(FileTransferDto {
            id: state.id,
            remote: remote.to_string(),
            name,
            total: state.total,
            received: state.received,
            status: status.into(),
        });
    } else {
        // A cancelled browser reservation has no name and no row yet.
        return;
    }
    version.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: u32, name: &[u8], received: u64, status: ReceiveStatus) -> ReceiveState {
        ReceiveState {
            id,
            name: name.to_vec(),
            total: 100,
            received,
            status,
        }
    }

    #[test]
    fn configured_directory_applies_to_new_and_existing_receivers() {
        let transfers = Transfers::default();
        let directory = std::env::temp_dir().join("cacrremote-received");
        transfers.set_directory(Some(directory.clone()));
        let receiver = transfers.receiver("111111111", Arc::new(|_, _| 0));
        assert_eq!(receiver.output_dir(), directory);
        let next = std::env::temp_dir().join("cacrremote-received-next");
        transfers.set_directory(Some(next.clone()));
        assert_eq!(receiver.output_dir(), next);
        transfers.set_directory(None);
        assert_eq!(
            transfers
                .receiver("111111111", Arc::new(|_, _| 0))
                .output_dir(),
            next
        );
        assert_eq!(
            transfers
                .receiver("222222222", Arc::new(|_, _| 0))
                .output_dir(),
            FileReceiver::default_desktop_path()
        );
    }

    #[test]
    fn rows_are_keyed_by_controller_and_wire_id() {
        let transfers = Transfers::default();
        let files = Arc::clone(&transfers.files);
        let version = Arc::clone(&transfers.version);
        update(
            &files,
            &version,
            "111111111",
            &state(7, b"a.bin", 40, ReceiveStatus::Receiving),
        );
        update(
            &files,
            &version,
            "222222222",
            &state(7, b"b.bin", 0, ReceiveStatus::Receiving),
        );
        update(
            &files,
            &version,
            "111111111",
            &state(7, b"", 100, ReceiveStatus::Completed),
        );
        // A cancelled reservation without a name and without a row is ignored.
        update(
            &files,
            &version,
            "333333333",
            &state(9, b"", 0, ReceiveStatus::Cancelled),
        );
        let files = transfers.snapshot();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "a.bin");
        assert_eq!(files[0].status, "completed");
        assert_eq!(files[1].name, "b.bin");
        assert_eq!(files[1].status, "receiving");
        assert_eq!(transfers.version(), 3);
    }

    #[test]
    fn cancelling_drops_the_controller_receiver() {
        let transfers = Transfers::default();
        let send: SendFn = Arc::new(|_: &str, _: &[u8]| 0);
        let first = transfers.receiver("111111111", Arc::clone(&send));
        assert!(Arc::ptr_eq(
            &first,
            &transfers.receiver("111111111", Arc::clone(&send))
        ));
        transfers.cancel("111111111");
        assert!(!Arc::ptr_eq(
            &first,
            &transfers.receiver("111111111", send.clone())
        ));
        transfers.cancel_all();
        assert!(lock(&transfers.receivers).is_empty());
    }

    #[test]
    fn file_transfer_rows_serialize_the_ui_contract() {
        let dto = FileTransferDto {
            id: 7,
            remote: "123456789".into(),
            name: "report.pdf".into(),
            total: 2048,
            received: 512,
            status: "receiving".into(),
        };
        assert_eq!(
            serde_json::to_value(dto).expect("file transfer json"),
            serde_json::json!({
                "id": 7,
                "remote": "123456789",
                "name": "report.pdf",
                "total": 2048,
                "received": 512,
                "status": "receiving"
            })
        );
    }
}
