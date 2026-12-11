//! Port of `libs/controller/src/controller_files.cpp`.
//!
//! Owns one peer's file session: the reliable transfer engine plus the
//! filesystem browser. Commands come from the local UI, messages and binary
//! chunks from the peer, and `tick` turns worker events into wire traffic.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use cacrremote_wire::cursor::HostPlatform;
use cacrremote_wire::file_transfer::decode_file_chunk;
use serde_json::{json, Value};

use crate::file_browser::{
    Callbacks as BrowserCallbacks, FileBrowser, Json, SendFn as BrowserSendFn,
};
use crate::file_transfer_core::{Options, ReceiveState, ReceiveStatus, Session};

const CONTROL_STREAM: &str = "control_data";

pub type SendFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

struct Upload {
    id: u32,
    path: String,
}

struct Route {
    peer: String,
    expires: Instant,
}

struct Inner {
    output: VecDeque<(String, String)>,
    output_bytes: usize,
    uploads: VecDeque<Upload>,
    files: BTreeMap<u32, Json>,
    listings: BTreeMap<u32, Json>,
    routes: BTreeMap<u32, Route>,
    history: BTreeMap<String, Json>,
    arguments: BTreeMap<String, String>,
    operation: String,
    state: String,
    destination: String,
    download: bool,
    prepared: bool,
    sending: u32,
    completed_receive: u32,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            output: VecDeque::new(),
            output_bytes: 0,
            uploads: VecDeque::new(),
            files: BTreeMap::new(),
            listings: BTreeMap::new(),
            routes: BTreeMap::new(),
            history: BTreeMap::new(),
            arguments: BTreeMap::new(),
            operation: String::new(),
            state: "idle".to_string(),
            destination: String::new(),
            download: false,
            prepared: false,
            sending: 0,
            completed_receive: 0,
        }
    }
}

struct State {
    inner: Mutex<Inner>,
    transfer: OnceLock<Arc<Session>>,
    browser: OnceLock<Arc<FileBrowser>>,
    send: SendFn,
}

fn terminal(state: &str) -> bool {
    matches!(state, "completed" | "failed" | "cancelled")
}

fn utf8(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn filename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn compact(value: &Json) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn snapshot(inner: &Inner, offset: usize, limit: usize) -> Json {
    let files: Vec<Json> = inner
        .files
        .values()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect();
    let count = files.len();
    let next_offset = if offset + count < inner.files.len() {
        json!(offset + count)
    } else {
        Value::Null
    };
    json!({
        "operation_id": inner.operation,
        "state": inner.state,
        "files": files,
        "total_files": inner.files.len(),
        "offset": offset,
        "prepared": inner.prepared,
        "next_offset": next_offset,
    })
}

impl State {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn queue(&self, stream: &str, message: &str) -> bool {
        let mut inner = self.lock();
        if inner.output.len() >= 256 || inner.output_bytes + message.len() > 2 * 1024 * 1024 {
            return false;
        }
        inner.output_bytes += message.len();
        inner
            .output
            .push_back((stream.to_string(), message.to_string()));
        true
    }
}

/// One peer's file commands and transfers.
pub struct ControllerFiles {
    state: Arc<State>,
}

impl ControllerFiles {
    pub fn new(send: SendFn) -> Self {
        let state = Arc::new_cyclic(|_| State {
            inner: Mutex::new(Inner::default()),
            transfer: OnceLock::new(),
            browser: OnceLock::new(),
            send,
        });
        state.init();
        Self { state }
    }

    pub fn command(&self, request: &Json) -> Result<Json, String> {
        let state = &self.state;
        for key in ["offset", "request_id"] {
            if let Some(value) = request.get(key) {
                match value.as_u64() {
                    Some(number) if number <= u64::from(u32::MAX) => {}
                    _ => return Err("INVALID_ARGUMENT".into()),
                }
            }
        }
        for key in ["path", "destination", "operation_id"] {
            if let Some(value) = request.get(key) {
                let text = value.as_str().ok_or("INVALID_ARGUMENT")?;
                if text.len() > 4096 || text.contains('\0') {
                    return Err("INVALID_ARGUMENT".into());
                }
            }
        }
        let command = request
            .get("operation")
            .and_then(Value::as_str)
            .ok_or("INVALID_ARGUMENT")?;
        if command == "list" {
            {
                let mut inner = state.lock();
                if inner.listings.len() >= 32 {
                    let ids: Vec<u32> = inner.listings.keys().copied().collect();
                    for id in ids {
                        if inner.listings.len() < 32 {
                            break;
                        }
                        let pending = inner
                            .listings
                            .get(&id)
                            .and_then(|listing| listing.get("state"))
                            .and_then(Value::as_str)
                            == Some("pending");
                        if !pending {
                            inner.listings.remove(&id);
                        }
                    }
                }
                if inner.listings.len() >= 32 {
                    return Err("FILE_REQUEST_LIMIT".into());
                }
            }
            let path = request.get("path").and_then(Value::as_str).unwrap_or("");
            let Some(browser) = state.browser.get() else {
                return Err("FILES_UNSUPPORTED".into());
            };
            let id = browser.list("remote", path, false);
            state
                .lock()
                .listings
                .insert(id, json!({ "state": "pending" }));
            return Ok(json!({ "request_id": id, "state": "pending" }));
        }
        if command == "list_result" {
            let inner = state.lock();
            let id = request
                .get("request_id")
                .and_then(Value::as_u64)
                .ok_or("INVALID_ARGUMENT")? as u32;
            let Some(found) = inner.listings.get(&id).cloned() else {
                return Err("FILE_REQUEST_NOT_FOUND".into());
            };
            if found.get("entries").is_none() {
                return Ok(found);
            }
            let entries = found
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let offset = request.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            if offset > entries.len() {
                return Err("INVALID_ARGUMENT".into());
            }
            let mut result = found;
            result["entries"] = json!(entries[offset..(offset + 256).min(entries.len())]);
            let count = entries.len();
            let loaded = result["entries"].as_array().map(Vec::len).unwrap_or(0);
            result["next_offset"] = if offset + loaded < count {
                json!(offset + loaded)
            } else {
                Value::Null
            };
            result["request_id"] = json!(id);
            return Ok(result);
        }
        if command == "list_cancel" {
            let id = request
                .get("request_id")
                .and_then(Value::as_u64)
                .ok_or("INVALID_ARGUMENT")? as u32;
            if let Some(browser) = state.browser.get() {
                browser.cancel_list("remote", id);
            }
            state.lock().listings.remove(&id);
            return Ok(json!({ "cancelled": true }));
        }
        if command == "status" {
            let inner = state.lock();
            let operation = request
                .get("operation_id")
                .and_then(Value::as_str)
                .ok_or("INVALID_ARGUMENT")?;
            let offset = request.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            if operation == inner.operation {
                return Ok(snapshot(&inner, offset, 256));
            }
            let Some(found) = inner.history.get(operation).cloned() else {
                return Err("FILE_REQUEST_NOT_FOUND".into());
            };
            let all = found
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if offset > all.len() {
                return Err("INVALID_ARGUMENT".into());
            }
            let mut result = found;
            result["files"] = json!(all[offset..(offset + 256).min(all.len())]);
            let loaded = result["files"].as_array().map(Vec::len).unwrap_or(0);
            result["offset"] = json!(offset);
            result["next_offset"] = if offset + loaded < all.len() {
                json!(offset + loaded)
            } else {
                Value::Null
            };
            return Ok(result);
        }
        if command == "cancel" {
            let mut incoming: Vec<(u32, u64)> = Vec::new();
            let operation = {
                let mut inner = state.lock();
                let operation = request
                    .get("operation_id")
                    .and_then(Value::as_str)
                    .ok_or("INVALID_ARGUMENT")?;
                if operation != inner.operation {
                    return Err("FILE_REQUEST_NOT_FOUND".into());
                }
                if terminal(&inner.state) {
                    return Ok(snapshot(&inner, 0, 256));
                }
                for (id, file) in inner.files.iter_mut() {
                    let state = file.get("state").and_then(Value::as_str).unwrap_or("");
                    if terminal(state) {
                        continue;
                    }
                    file["state"] = json!("cancelled");
                    if file.get("direction").and_then(Value::as_str) == Some("download") {
                        incoming
                            .push((*id, file.get("total").and_then(Value::as_u64).unwrap_or(0)));
                    }
                }
                inner.uploads.clear();
                inner.state = "cancelled".to_string();
                inner.output.clear();
                inner.output_bytes = 0;
                for listing in inner.listings.values_mut() {
                    if listing.get("state").and_then(Value::as_str) == Some("pending") {
                        *listing = json!({ "state": "failed", "error": "CANCELLED" });
                    }
                }
                inner.operation.clone()
            };
            if let Some(browser) = state.browser.get() {
                browser.disconnect(&operation);
            }
            if let Some(transfer) = state.transfer.get() {
                if transfer.cancel_send() {
                    let mut inner = state.lock();
                    let sending = inner.sending;
                    if let Some(file) = inner.files.get_mut(&sending) {
                        file["state"] = json!("cancelled");
                    }
                }
                for (id, _) in incoming {
                    transfer.cancel_receive(id);
                    if let Some(browser) = state.browser.get() {
                        browser.cancel_transfer(&operation, id);
                    }
                }
            }
            return Ok(state.lock().clone_snapshot());
        }
        if command != "upload" && command != "download" && command != "copy_to_point" {
            return Err("INVALID_ARGUMENT".into());
        }
        let point = if command == "copy_to_point" {
            let x = request.get("x").and_then(Value::as_i64);
            let y = request.get("y").and_then(Value::as_i64);
            match (x, y) {
                (Some(x), Some(y)) if i32::try_from(x).is_ok() && i32::try_from(y).is_ok() => {
                    Some((x as i32, y as i32))
                }
                _ => return Err("INVALID_ARGUMENT".into()),
            }
        } else {
            None
        };
        let operation = request
            .get("operation_id")
            .and_then(Value::as_str)
            .ok_or("INVALID_ARGUMENT")?
            .to_string();
        let paths: Vec<String> = request
            .get("paths")
            .and_then(Value::as_array)
            .ok_or("INVALID_ARGUMENT")?
            .iter()
            .map(|path| path.as_str().map(str::to_string))
            .collect::<Option<Vec<String>>>()
            .ok_or("INVALID_ARGUMENT")?;
        let mut destination = match point {
            // The host resolves the destination from the drop point.
            Some(_) => String::new(),
            None => request
                .get("destination")
                .and_then(Value::as_str)
                .ok_or("INVALID_ARGUMENT")?
                .to_string(),
        };
        if paths.is_empty()
            || paths.len() > 256
            || operation.is_empty()
            || (point.is_none() && destination.is_empty())
        {
            return Err("INVALID_ARGUMENT".into());
        }
        if command == "download" {
            destination =
                utf8(&std::fs::canonicalize(&destination).map_err(|error| error.to_string())?);
        }
        {
            let mut inner = state.lock();
            if let Some(arguments) = inner.arguments.get(&operation) {
                if arguments != &compact(request) {
                    return Err("OPERATION_ID_CONFLICT".into());
                }
                return Ok(if operation == inner.operation {
                    snapshot(&inner, 0, 256)
                } else {
                    inner
                        .history
                        .get(&operation)
                        .cloned()
                        .unwrap_or(Value::Null)
                });
            }
            if !inner.operation.is_empty() && !terminal(&inner.state) {
                return Err("FILE_TRANSFER_BUSY".into());
            }
            if !inner.operation.is_empty() {
                let previous = inner.operation.clone();
                let saved = snapshot(&inner, 0, 4096);
                inner.history.insert(previous, saved);
            }
            if inner.history.len() >= 4 {
                if let Some(first) = inner.history.keys().next().cloned() {
                    inner.arguments.remove(&first);
                    inner.history.remove(&first);
                }
            }
            inner.arguments.insert(operation.clone(), compact(request));
            inner.operation = operation.clone();
            inner.state = "preparing".to_string();
            inner.prepared = false;
            inner.destination = destination.clone();
            inner.download = command == "download";
            inner.files.clear();
            inner.uploads.clear();
        }
        if let Some(browser) = state.browser.get() {
            if let Some((x, y)) = point {
                browser.copy_to_point(&operation, paths, x, y, Some(Arc::new(|| {})), &operation);
            } else {
                browser.copy(&operation, &paths, &destination, command == "download", "");
            }
        }
        Ok(json!({ "operation_id": operation, "state": "preparing" }))
    }

    pub fn message(&self, message: Json, sender: HostPlatform) {
        let peer = {
            let mut inner = self.state.lock();
            let op = message.get("op").and_then(Value::as_str).unwrap_or("");
            if op == "reply" {
                let Some(id) = message.get("id").and_then(Value::as_u64) else {
                    return;
                };
                let Some(route) = inner.routes.remove(&(id as u32)) else {
                    return;
                };
                route.peer
            } else if op == "prepare" || op == "notice" {
                // Older peers omit the operation id on browser sends.
                let transfer = message
                    .get("transfer_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if terminal(&inner.state) || (!transfer.is_empty() && transfer != inner.operation) {
                    return;
                }
                if op == "prepare"
                    && (!inner.download
                        || message.get("destination").and_then(Value::as_str)
                            != Some(inner.destination.as_str()))
                {
                    return;
                }
                inner.operation.clone()
            } else {
                return;
            }
        };
        if let Some(browser) = self.state.browser.get() {
            browser.handle(&peer, message, sender);
        }
    }

    pub fn receive(&self, data: &[u8], acknowledgement: bool) {
        let Some(transfer) = self.state.transfer.get() else {
            return;
        };
        if acknowledgement {
            transfer.ack(data, Instant::now());
            return;
        }
        let Some(chunk) = decode_file_chunk(data) else {
            return;
        };
        {
            let inner = self.state.lock();
            let Some(file) = inner.files.get(&chunk.header.file_id) else {
                return;
            };
            if file.get("direction").and_then(Value::as_str) != Some("download")
                || terminal(file.get("state").and_then(Value::as_str).unwrap_or(""))
            {
                return;
            }
        }
        transfer.receive(data, Instant::now());
    }

    pub fn tick(&self) {
        let state = &self.state;
        let Some(browser) = state.browser.get() else {
            return;
        };
        let Some(transfer) = state.transfer.get() else {
            return;
        };
        let mut events = browser.take_events("remote");
        {
            let inner = state.lock();
            if !inner.operation.is_empty() {
                let operation = inner.operation.clone();
                drop(inner);
                events.extend(browser.take_events(&operation));
            }
        }
        for event in events {
            let mut inner = state.lock();
            if event.id != 0 {
                if let std::collections::btree_map::Entry::Occupied(mut entry) =
                    inner.listings.entry(event.id)
                {
                    let mut result = event.result;
                    result["state"] = json!(if result.get("ok") == Some(&Value::Bool(true)) {
                        "completed"
                    } else {
                        "failed"
                    });
                    entry.insert(result);
                }
            } else if !inner.operation.is_empty() && !terminal(&inner.state) {
                if event.result.get("ok") == Some(&Value::Bool(false)) {
                    inner.state = "failed".to_string();
                }
                if event.result.get("message").and_then(Value::as_str) == Some("queued")
                    && (!inner.download
                        || event.result.get("op").and_then(Value::as_str) == Some("notice"))
                {
                    inner.prepared = true;
                }
            }
        }
        let mut next = None;
        if !transfer.sending() {
            let mut inner = state.lock();
            if !inner.uploads.is_empty() && !terminal(&inner.state) {
                if let Some(upload) = inner.uploads.pop_front() {
                    inner.sending = upload.id;
                    next = Some(upload);
                }
            }
        }
        if let Some(upload) = next {
            let path = std::path::PathBuf::from(&upload.path);
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();
            if !transfer.start_with_id(&path, &name, Instant::now(), upload.id) {
                state.lock().files.entry(upload.id).or_insert(Value::Null)["state"] =
                    json!("failed");
            }
        }
        transfer.pump(Instant::now());
        let output = {
            let mut inner = state.lock();
            let output: VecDeque<(String, String)> = std::mem::take(&mut inner.output);
            inner.output_bytes = 0;
            let now = Instant::now();
            inner.routes.retain(|_, route| route.expires > now);
            if inner.prepared && !terminal(&inner.state) {
                let mut complete = true;
                let mut failed = false;
                let mut cancelled = false;
                for file in inner.files.values() {
                    let state = file
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("queued");
                    complete &= terminal(state);
                    failed |= state == "failed";
                    cancelled |= state == "cancelled";
                }
                inner.state = if complete {
                    if failed {
                        "failed"
                    } else if cancelled {
                        "cancelled"
                    } else {
                        "completed"
                    }
                } else {
                    "transferring"
                }
                .to_string();
            }
            output
        };
        for (stream, message) in output {
            if !(state.send)(&stream, &message) {
                state.lock().state = "failed".to_string();
            }
        }
    }
}

impl Inner {
    fn clone_snapshot(&self) -> Json {
        snapshot(self, 0, 256)
    }
}

impl State {
    fn init(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let queue_weak = weak.clone();
        let send = Arc::new(move |stream: &str, data: &[u8]| -> i32 {
            let Some(state) = queue_weak.upgrade() else {
                return -1;
            };
            let message = String::from_utf8_lossy(data);
            if state.queue(stream, &message) {
                0
            } else {
                -1
            }
        });
        let progress_weak = weak.clone();
        let progress = Arc::new(
            move |_: &[u8], progress: f64, outbound: bool, path: &Path| {
                let Some(state) = progress_weak.upgrade() else {
                    return;
                };
                let mut inner = state.lock();
                let sending = inner.sending;
                if outbound && sending != 0 {
                    if let Some(file) = inner.files.get_mut(&sending) {
                        let total = file.get("total").and_then(Value::as_u64).unwrap_or(0);
                        file["bytes"] = json!(if progress < 0.0 {
                            file.get("bytes").and_then(Value::as_u64).unwrap_or(0)
                        } else {
                            (progress * total as f64) as u64
                        });
                        file["state"] = json!(if progress < 0.0 {
                            "failed"
                        } else if progress >= 1.0 {
                            "completed"
                        } else {
                            "transferring"
                        });
                    }
                }
                let completed = inner.completed_receive;
                if !outbound && !path.as_os_str().is_empty() && completed != 0 {
                    if let Some(file) = inner.files.get_mut(&completed) {
                        file["local_path"] = json!(utf8(path));
                    }
                    inner.completed_receive = 0;
                }
            },
        );
        let receive_weak = weak.clone();
        let receive = Arc::new(move |progress: &ReceiveState| {
            let Some(state) = receive_weak.upgrade() else {
                return;
            };
            let mut inner = state.lock();
            if !inner.files.contains_key(&progress.id) {
                return;
            }
            if progress.status == ReceiveStatus::Completed {
                inner.completed_receive = progress.id;
            }
            let Some(file) = inner.files.get_mut(&progress.id) else {
                return;
            };
            file["name"] = json!(String::from_utf8_lossy(&progress.name));
            file["total"] = json!(progress.total);
            file["bytes"] = json!(progress.received);
            file["state"] = json!(match progress.status {
                ReceiveStatus::Completed => "completed",
                ReceiveStatus::Cancelled => "cancelled",
                ReceiveStatus::Failed => "failed",
                ReceiveStatus::Receiving => "transferring",
            });
        });
        let transfer = Session::new(
            Some(send),
            Some(progress),
            Some(receive),
            Options {
                remove_source: false,
                receive_subdirectory: false,
                max_incoming: 32,
            },
        );
        let _ = self.transfer.set(Arc::new(transfer));

        let browser_send_weak = weak.clone();
        let browser_send: BrowserSendFn = Arc::new(move |peer: &str, message: &Json| -> bool {
            let Some(state) = browser_send_weak.upgrade() else {
                return false;
            };
            let mut packet = message.clone();
            let op = packet.get("op").and_then(Value::as_str).unwrap_or("");
            if op != "reply" && op != "notice" {
                let mut inner = state.lock();
                if inner.routes.len() >= 512 {
                    return false;
                }
                let Some(id) = packet.get("id").and_then(Value::as_u64) else {
                    return false;
                };
                inner.routes.insert(
                    id as u32,
                    Route {
                        peer: peer.to_string(),
                        expires: Instant::now() + Duration::from_secs(30),
                    },
                );
                if peer != "remote" {
                    packet["transfer_id"] = json!(peer);
                }
            }
            state.queue(CONTROL_STREAM, &compact(&packet))
        });
        let enqueue_weak = weak.clone();
        let enqueue = Arc::new(
            move |peer: &str, path: &str, id: u32, _token: &str, _tracked: bool| -> bool {
                let Some(state) = enqueue_weak.upgrade() else {
                    return false;
                };
                let Ok(metadata) = std::fs::metadata(path) else {
                    return false;
                };
                if !metadata.is_file() {
                    return false;
                }
                let total = metadata.len();
                let mut inner = state.lock();
                if peer != inner.operation || terminal(&inner.state) || inner.files.len() >= 4096 {
                    return false;
                }
                inner.files.insert(
                    id,
                    json!({
                        "file_id": id,
                        "name": filename(path),
                        "direction": "upload",
                        "total": total,
                        "bytes": 0,
                        "state": "queued",
                    }),
                );
                inner.uploads.push_back(Upload {
                    id,
                    path: path.to_string(),
                });
                true
            },
        );
        let reserve_weak = weak.clone();
        let reserve = Arc::new(move |peer: &str, id: u32, directory: &Path| -> bool {
            let Some(state) = reserve_weak.upgrade() else {
                return false;
            };
            {
                let inner = state.lock();
                if !inner.download
                    || peer != inner.operation
                    || terminal(&inner.state)
                    || inner.files.len() >= 4096
                {
                    return false;
                }
            }
            let Some(transfer) = state.transfer.get().cloned() else {
                return false;
            };
            if !transfer.reserve_directory(id, directory.to_path_buf()) {
                return false;
            }
            {
                let mut inner = state.lock();
                if peer == inner.operation && !terminal(&inner.state) {
                    inner.files.insert(
                        id,
                        json!({
                            "file_id": id,
                            "direction": "download",
                            "total": 0,
                            "bytes": 0,
                            "state": "queued",
                            "directory": utf8(directory),
                        }),
                    );
                    return true;
                }
            }
            transfer.cancel_receive(id);
            false
        });
        let browser = FileBrowser::new(BrowserCallbacks {
            send: browser_send,
            enqueue,
            reserve,
            cancel: None,
            drop_directory: None,
            observe: None,
        });
        let _ = self.browser.set(Arc::new(browser));
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(browser) = self.browser.get() {
            browser.stop();
        }
        if let Some(transfer) = self.transfer.get() {
            transfer.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controller() -> ControllerFiles {
        ControllerFiles::new(Arc::new(|_, _| true))
    }

    #[test]
    fn rejects_malformed_commands() {
        let files = controller();
        assert_eq!(
            files.command(&json!({"operation": "status"})).unwrap_err(),
            "INVALID_ARGUMENT"
        );
        assert_eq!(
            files
                .command(&json!({"operation": "status", "operation_id": "x", "offset": -1}))
                .unwrap_err(),
            "INVALID_ARGUMENT"
        );
        assert_eq!(
            files.command(&json!({"operation": "nope"})).unwrap_err(),
            "INVALID_ARGUMENT"
        );
        assert_eq!(
            files
                .command(&json!({"operation": "status", "operation_id": "gone"}))
                .unwrap_err(),
            "FILE_REQUEST_NOT_FOUND"
        );
    }

    #[test]
    fn lists_start_pending_and_cancel() {
        let files = controller();
        let listed = files.command(&json!({"operation": "list"})).unwrap();
        let id = listed["request_id"].as_u64().unwrap() as u32;
        assert_eq!(listed["state"], "pending");
        let result = files
            .command(&json!({"operation": "list_result", "request_id": id}))
            .unwrap();
        assert_eq!(result["state"], "pending");
        let cancelled = files
            .command(&json!({"operation": "list_cancel", "request_id": id}))
            .unwrap();
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(
            files
                .command(&json!({"operation": "list_result", "request_id": id}))
                .unwrap_err(),
            "FILE_REQUEST_NOT_FOUND"
        );
    }

    #[test]
    fn idle_status_is_a_snapshot() {
        let files = controller();
        let status = files
            .command(&json!({"operation": "status", "operation_id": ""}))
            .unwrap();
        assert_eq!(status["state"], "idle");
        assert_eq!(status["total_files"], 0);
        assert_eq!(status["next_offset"], Value::Null);
    }

    #[test]
    fn uploading_queues_one_prepare_for_the_peer() {
        let root = std::env::temp_dir().join(format!("cacrremote-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("note.txt");
        std::fs::write(&source, b"payload").unwrap();
        let sent = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured = Arc::clone(&sent);
        let files = ControllerFiles::new(Arc::new(move |stream, message| {
            lock(&captured).push((stream.to_string(), message.to_string()));
            true
        }));
        let command = json!({
            "operation": "upload",
            "operation_id": "op",
            "paths": [utf8(&source)],
            "destination": "/somewhere",
        });
        assert_eq!(files.command(&command).unwrap()["state"], "preparing");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut prepare = None;
        while Instant::now() < deadline && prepare.is_none() {
            files.tick();
            prepare = lock(&sent)
                .iter()
                .find(|(_, message)| message.contains("\"op\":\"prepare\""))
                .map(|(_, message)| message.clone());
            std::thread::sleep(Duration::from_millis(5));
        }
        let message = prepare.expect("prepare was not sent");
        let value: Json = serde_json::from_str(&message).unwrap();
        assert_eq!(value["op"], "prepare");
        assert_eq!(value["file_count"], 1);
        assert_eq!(value["total_bytes"], 7);
        assert_eq!(value["items"][0]["directory"], "");
        // Without a transfer id the prepare request carries no per-file name.
        assert!(value["items"][0].get("name").is_none());
        assert_ne!(value["items"][0]["file_id"], 0);
        drop(files);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dropping_asks_the_host_for_the_destination_directory() {
        let root = std::env::temp_dir().join(format!("cacrremote-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("note.txt");
        std::fs::write(&source, b"payload").unwrap();
        let sent = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured = Arc::clone(&sent);
        let files = ControllerFiles::new(Arc::new(move |stream, message| {
            lock(&captured).push((stream.to_string(), message.to_string()));
            true
        }));
        let command = json!({
            "operation": "copy_to_point",
            "operation_id": "op",
            "paths": [utf8(&source)],
            "x": 640,
            "y": 360,
        });
        assert_eq!(files.command(&command).unwrap()["state"], "preparing");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut request = None;
        while Instant::now() < deadline && request.is_none() {
            files.tick();
            request = lock(&sent)
                .iter()
                .find(|(_, message)| message.contains("\"op\":\"drop_directory\""))
                .map(|(_, message)| message.clone());
            std::thread::sleep(Duration::from_millis(5));
        }
        let value: Json =
            serde_json::from_str(&request.expect("drop_directory was not sent")).unwrap();
        assert_eq!(value["x"], 640);
        assert_eq!(value["y"], 360);
        assert_eq!(
            files
                .command(&json!({
                    "operation": "copy_to_point",
                    "operation_id": "bad",
                    "paths": [utf8(&source)],
                    "x": 1,
                }))
                .unwrap_err(),
            "INVALID_ARGUMENT"
        );
        drop(files);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    #[test]
    fn download_answers_a_prepare_without_an_operation_id() {
        let root = std::env::temp_dir().join(format!("cacrremote-download-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let destination = utf8(&std::fs::canonicalize(&root).unwrap());
        let sent = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured = Arc::clone(&sent);
        let files = ControllerFiles::new(Arc::new(move |stream, message| {
            lock(&captured).push((stream.to_string(), message.to_string()));
            true
        }));
        let command = json!({
            "operation": "download",
            "operation_id": "op",
            "paths": ["/remote/file.txt"],
            "destination": destination,
        });
        files.command(&command).unwrap();
        files.message(
            json!({
                "type": "file_browser",
                "version": 1,
                "op": "prepare",
                "id": 7,
                "destination": destination,
                "items": [{"file_id": 5, "directory": ""}],
                "transfer_id": "",
                "file_count": 1,
                "total_bytes": 4,
            }),
            HostPlatform::MacOS,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reply = None;
        while Instant::now() < deadline && reply.is_none() {
            files.tick();
            reply = lock(&sent)
                .iter()
                .find(|(_, message)| message.contains("\"op\":\"reply\""))
                .map(|(_, message)| message.clone());
            std::thread::sleep(Duration::from_millis(5));
        }
        let value: Json = serde_json::from_str(&reply.expect("prepare was not answered")).unwrap();
        assert_eq!(value["id"], 7);
        assert_eq!(value["ok"], true);
        drop(files);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelling_an_unknown_operation_is_not_found() {
        let files = controller();
        assert_eq!(
            files
                .command(&json!({"operation": "cancel", "operation_id": "x"}))
                .unwrap_err(),
            "FILE_REQUEST_NOT_FOUND"
        );
    }
}
