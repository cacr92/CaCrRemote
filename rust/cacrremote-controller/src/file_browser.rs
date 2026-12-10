//! Port of `libs/controller/src/file_browser.cpp`.
//!
//! Filesystem work runs on one worker thread, serialized away from the UI and
//! RTC threads. The adapter owns connection authorization and the existing
//! reliable file transfer engine; this module only browses, pages and queues.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use cacrremote_wire::cursor::HostPlatform;
use chrono::{Local, TimeZone};
use serde_json::{json, Value};

use crate::file_transfer_core::Session;

pub type Json = Value;

const PAGE_ENTRIES: usize = 512;
const PAGE_BYTES: usize = 45000;

pub type SendFn = Arc<dyn Fn(&str, &Json) -> bool + Send + Sync>;
pub type EnqueueTrackedFn = Arc<dyn Fn(&str, &str, u32, &str, bool) -> bool + Send + Sync>;
pub type ReserveFn = Arc<dyn Fn(&str, u32, &Path) -> bool + Send + Sync>;
pub type CancelFn = Arc<dyn Fn(&str, u32) -> bool + Send + Sync>;
pub type DropDirectoryFn = Arc<dyn Fn(i32, i32) -> PathBuf + Send + Sync>;
pub type ObserveFn = Arc<dyn Fn(&str, &Json) + Send + Sync>;
pub type DropError = Arc<dyn Fn() + Send + Sync>;

/// Exactly one of the two C++ constructors: the five-argument form leaves
/// `cancel`, `drop_directory` and `observe` empty.
pub struct Callbacks {
    pub send: SendFn,
    pub enqueue: EnqueueTrackedFn,
    pub reserve: ReserveFn,
    pub cancel: Option<CancelFn>,
    pub drop_directory: Option<DropDirectoryFn>,
    pub observe: Option<ObserveFn>,
}

pub struct Event {
    pub id: u32,
    pub result: Json,
}

struct Listing {
    id: u32,
    generation: u64,
    peer: String,
    path: String,
    cursor: Mutex<String>,
    result: Mutex<Json>,
    cancelled: AtomicBool,
}

type CompleteFn = Box<dyn FnOnce(&mut Worker, Json) + Send>;
type JobFn = Box<dyn FnOnce(&mut Worker) + Send>;
type UploadPlan = (Vec<UploadItem>, String, usize, u64);

struct Pending {
    peer: String,
    generation: u64,
    deadline: Instant,
    complete: CompleteFn,
}

struct Snapshot {
    listing: Json,
    generation: u64,
    expires: Instant,
}

#[derive(Clone)]
struct UploadItem {
    id: u32,
    path: String,
    directory: String,
    size: u64,
}

struct UploadData {
    files: Vec<UploadItem>,
    next: usize,
    file_count: usize,
    total_bytes: u64,
    destination: String,
    notify_peer: bool,
    file_results: bool,
    transfer_id: String,
    drop_error: Option<DropError>,
}

struct UploadJob {
    data: Mutex<UploadData>,
}

struct Job {
    peer: String,
    generation: u64,
    work: JobFn,
}

struct SharedState {
    stopping: bool,
    jobs: VecDeque<Job>,
    generations: BTreeMap<String, u64>,
    events: BTreeMap<String, Vec<Event>>,
    listings: BTreeMap<u32, Arc<Listing>>,
}

struct Shared {
    state: Mutex<SharedState>,
    wake: Condvar,
    next_id: AtomicU32,
    callbacks: Callbacks,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn failure(reason: &str) -> Json {
    json!({ "ok": false, "error": reason })
}

fn is_unsigned(value: &Value) -> bool {
    value.as_u64().is_some()
}

fn value_bool(value: &Json, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn value_unsigned(value: &Json, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .map(|number| number as usize)
        .unwrap_or(default)
}

fn utf8(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn generic_path(path: &Path) -> String {
    let value = utf8(path);
    if std::path::MAIN_SEPARATOR == '\\' {
        value.replace('\\', "/")
    } else {
        value
    }
}

fn filename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn has_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn has_root_prefix(relative: &str) -> bool {
    if relative.starts_with('/') {
        return true;
    }
    if std::path::MAIN_SEPARATOR == '\\' {
        return has_windows_drive(relative) || relative.starts_with('\\');
    }
    false
}

fn home() -> PathBuf {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

pub fn wire_directory(relative: &Path, windows_destination: bool) -> Result<String, String> {
    // Only manifest directories cross filesystem boundaries. Source paths and
    // the absolute destination are interpreted by their owning platform.
    let value = generic_path(relative);
    // A literal POSIX backslash cannot be represented in a Windows folder name.
    if windows_destination && value.contains('\\') {
        return Err("incompatible_directory_name".into());
    }
    Ok(value)
}

pub fn parse_cursor(cursor: &str) -> Result<(String, usize), String> {
    if cursor.len() > 64 {
        return Err("invalid_listing".into());
    }
    let split = cursor.find(':').ok_or("invalid_listing")?;
    if split == 0 {
        return Err("invalid_listing".into());
    }
    let digits = &cursor[split + 1..];
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid_listing".into());
    }
    let offset = digits
        .parse::<usize>()
        .map_err(|_| "invalid_listing".to_string())?;
    Ok((cursor[..split].to_string(), offset))
}

fn entry_bytes(entry: &Json) -> usize {
    serde_json::to_string(entry)
        .map(|text| text.len())
        .unwrap_or(0)
        .saturating_add(1)
}

/// One page of a directory listing; the cursor names the stored snapshot.
pub fn page(listing: &Json, offset: usize, snapshot: &str) -> Result<Json, String> {
    let entries = listing
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("invalid_listing")?;
    if offset > entries.len() {
        return Err("invalid_listing".into());
    }
    let mut page_entries = Vec::new();
    let mut next = offset;
    let mut bytes = 0usize;
    while next < entries.len() && next - offset < PAGE_ENTRIES {
        let size = entry_bytes(&entries[next]);
        if size > PAGE_BYTES {
            return Err("invalid_listing".into());
        }
        if bytes + size > PAGE_BYTES {
            break;
        }
        page_entries.push(entries[next].clone());
        bytes += size;
        next += 1;
    }
    let truncated = next < entries.len();
    let next_cursor = if truncated && !snapshot.is_empty() {
        format!("{}:{}", snapshot, next)
    } else {
        String::new()
    };
    Ok(json!({
        "ok": true,
        "path": listing.get("path").cloned().unwrap_or(Value::Null),
        "parent": listing.get("parent").cloned().unwrap_or(Value::Null),
        "entries": page_entries,
        "offset": offset,
        "total": entries.len(),
        "truncated": truncated,
        "next": next_cursor,
    }))
}

fn text_value(value: &Json) -> Result<String, String> {
    let text = value.as_str().ok_or("invalid_request")?;
    if text.len() > 4096 || text.contains('\0') {
        return Err("invalid_path".into());
    }
    Ok(text.to_string())
}

pub fn text(value: &Json, key: &str) -> Result<String, String> {
    let field = value.get(key).ok_or("invalid_request")?;
    text_value(field)
}

pub fn existing_directory(value: &str) -> Result<PathBuf, String> {
    if value.is_empty() {
        return Err("invalid_path".into());
    }
    let input = PathBuf::from(value);
    if !input.is_absolute() {
        return Err("invalid_path".into());
    }
    let result = std::fs::canonicalize(&input).map_err(|_| "directory_unavailable".to_string())?;
    if !std::fs::metadata(&result)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
    {
        return Err("directory_unavailable".into());
    }
    Ok(result)
}

pub fn destination(root: &Path, relative: &str, separator: char) -> Result<PathBuf, String> {
    let mut relative = relative.to_string();
    if separator == '\\' {
        if has_windows_drive(&relative) {
            return Err("invalid_path".into());
        }
        relative = relative.replace('\\', "/");
    } else if relative.contains('\\') && (separator == '\0' || std::path::MAIN_SEPARATOR == '\\') {
        // Its meaning is ambiguous for an unidentified legacy sender.
        return Err(if separator == '\0' {
            "unknown_directory_separator"
        } else {
            "incompatible_directory_name"
        }
        .into());
    }
    if has_root_prefix(&relative) {
        return Err("invalid_path".into());
    }
    let mut result = root.to_path_buf();
    for component in relative.split('/') {
        if component.is_empty() {
            continue;
        }
        if component == "." || component == ".." {
            return Err("invalid_path".into());
        }
        result.push(component);
        // Do not follow links within a transferred folder hierarchy.
        if std::fs::symlink_metadata(&result)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err("symbolic_link".into());
        }
        match std::fs::create_dir(&result) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err("directory_not_writable".into()),
        }
        if !std::fs::metadata(&result)
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false)
        {
            return Err("directory_not_writable".into());
        }
    }
    Ok(result)
}

fn modified_fields(metadata: &std::fs::Metadata) -> (String, Json) {
    let Ok(time) = metadata.modified() else {
        return (String::new(), Value::Null);
    };
    let millis = match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    };
    let seconds = millis.div_euclid(1000);
    let nanos = (millis.rem_euclid(1000) * 1_000_000) as u32;
    let modified = Local
        .timestamp_opt(seconds, nanos)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default();
    (modified, json!(millis))
}

fn roots() -> Vec<Json> {
    let mut entries = Vec::new();
    if cfg!(windows) {
        for drive in b'A'..=b'Z' {
            let root = format!("{}:\\", char::from(drive));
            if std::fs::metadata(&root)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
            {
                entries.push(json!({
                    "name": root, "path": root, "directory": true,
                    "size": 0, "modified": "", "link": false,
                }));
            }
        }
    } else {
        entries.push(json!({
            "name": "/", "path": "/", "directory": true,
            "size": 0, "modified": "", "link": false,
        }));
    }
    entries
}

/// Lists one directory as the UI sees it. Every failure becomes
/// `directory_unavailable`; cancellation is reported as `cancelled`.
pub fn directory(value: &str, cancelled: Option<&dyn Fn() -> bool>) -> Json {
    match directory_inner(value, cancelled) {
        Ok(listing) => listing,
        Err(reason) => failure(if reason == "cancelled" {
            "cancelled"
        } else {
            "directory_unavailable"
        }),
    }
}

fn directory_inner(value: &str, cancelled: Option<&dyn Fn() -> bool>) -> Result<Json, String> {
    if value == "@roots" {
        return Ok(json!({
            "ok": true,
            "path": value,
            "parent": "",
            "entries": roots(),
            "truncated": false,
        }));
    }
    let home_path = if value.is_empty() {
        utf8(&home())
    } else {
        value.to_string()
    };
    let path = existing_directory(&home_path)?;
    let reader = std::fs::read_dir(&path).map_err(|_| "directory_unavailable".to_string())?;
    let mut entries: Vec<Json> = Vec::new();
    for entry in reader {
        if let Some(check) = cancelled {
            if check() {
                return Err("cancelled".into());
            }
        }
        let Ok(entry) = entry else {
            return Err("directory_unavailable".into());
        };
        let entry_path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".cacrremote-") {
            continue;
        }
        let Ok(link_status) = std::fs::symlink_metadata(&entry_path) else {
            continue;
        };
        let link = link_status.file_type().is_symlink();
        let followed = std::fs::metadata(&entry_path).ok();
        let is_directory = followed
            .as_ref()
            .map(|metadata| metadata.is_dir())
            .unwrap_or(false);
        let regular = followed
            .as_ref()
            .map(|metadata| metadata.is_file())
            .unwrap_or(false);
        if !is_directory && !link && !regular {
            continue;
        }
        let size = if !is_directory && !link {
            followed
                .as_ref()
                .map(|metadata| metadata.len())
                .unwrap_or(0)
        } else {
            0
        };
        let (modified, modified_ms) = followed
            .as_ref()
            .map(modified_fields)
            .unwrap_or_else(|| (String::new(), Value::Null));
        entries.push(json!({
            "name": name,
            "directory": is_directory,
            "size": size,
            "modified": modified,
            "modified_ms": modified_ms,
            "link": link,
        }));
    }
    entries.sort_by(|left, right| {
        let left_directory = left.get("directory") == Some(&Value::Bool(true));
        let right_directory = right.get("directory") == Some(&Value::Bool(true));
        if left_directory != right_directory {
            return if left_directory {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        let left_name = left.get("name").and_then(Value::as_str).unwrap_or("");
        let right_name = right.get("name").and_then(Value::as_str).unwrap_or("");
        let folded_left = left_name.to_ascii_lowercase();
        let folded_right = right_name.to_ascii_lowercase();
        match folded_left.cmp(&folded_right) {
            std::cmp::Ordering::Equal => left_name.cmp(right_name),
            other => other,
        }
    });
    Ok(json!({
        "ok": true,
        "path": utf8(&path),
        "parent": utf8(path.parent().unwrap_or(Path::new(""))),
        "entries": entries,
        "truncated": false,
    }))
}

fn add_file(
    files: &mut Vec<UploadItem>,
    visited: &mut HashSet<PathBuf>,
    path: &Path,
    relative: &Path,
    windows_destination: bool,
) -> Result<(), String> {
    if !visited.insert(path.to_path_buf()) {
        return Ok(());
    }
    if files.len() >= 4096 {
        return Err("too_many_files".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "file_unreadable".to_string())?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return Err("symbolic_link".into());
    }
    if kind.is_dir() {
        files.push(UploadItem {
            id: 0,
            path: String::new(),
            directory: wire_directory(relative, windows_destination)?,
            size: 0,
        });
    } else if kind.is_file() {
        std::fs::File::open(path).map_err(|_| "file_unreadable".to_string())?;
        files.push(UploadItem {
            id: Session::next_file_id(),
            path: utf8(path),
            directory: wire_directory(
                relative.parent().unwrap_or(Path::new("")),
                windows_destination,
            )?,
            size: metadata.len(),
        });
    } else {
        return Err("unsupported_file".into());
    }
    Ok(())
}

struct Worker {
    shared: Arc<Shared>,
    pending: BTreeMap<u32, Pending>,
    snapshots: BTreeMap<(String, String), Snapshot>,
    next_snapshot: u64,
    active_peer: String,
    active_generation: u64,
}

fn post(shared: &Arc<Shared>, peer: &str, work: JobFn) -> bool {
    let mut state = lock(&shared.state);
    if state.stopping || state.jobs.len() >= 512 {
        return false;
    }
    let generation = state.generations.get(peer).copied().unwrap_or(0);
    state.jobs.push_back(Job {
        peer: peer.to_string(),
        generation,
        work,
    });
    shared.wake.notify_one();
    true
}

impl Worker {
    fn lock_state(&self) -> MutexGuard<'_, SharedState> {
        lock(&self.shared.state)
    }

    fn next_id(&self) -> u32 {
        self.shared.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn current(&self, peer: &str, generation: u64) -> bool {
        let state = self.lock_state();
        !state.stopping && state.generations.get(peer).copied().unwrap_or(0) == generation
    }

    fn publish(&self, peer: &str, id: u32, result: Json) {
        let mut state = self.lock_state();
        let events = state.events.entry(peer.to_string()).or_default();
        if id != 0 {
            for event in events.iter_mut() {
                if event.id == id && event.result.get("loading") == Some(&Value::Bool(true)) {
                    event.result = result;
                    return;
                }
            }
        }
        if events.len() < 512 {
            events.push(Event { id, result });
        }
    }

    fn send_message(&self, peer: &str, mut message: Json) -> bool {
        {
            let state = self.lock_state();
            if state.stopping
                || (peer == self.active_peer
                    && state.generations.get(peer).copied().unwrap_or(0) != self.active_generation)
            {
                return false;
            }
        }
        message["type"] = json!("file_browser");
        message["version"] = json!(1);
        (self.shared.callbacks.send)(peer, &message)
    }

    fn report(&mut self, peer: &str, mut result: Json, notify_peer: bool, transfer_id: &str) {
        if !transfer_id.is_empty() {
            result["transfer_id"] = json!(transfer_id);
        }
        if !self.current(peer, self.active_generation) {
            return;
        }
        if !notify_peer {
            if let Some(observe) = &self.shared.callbacks.observe {
                observe(peer, &result);
            }
        }
        self.publish(peer, 0, result.clone());
        if notify_peer {
            result["op"] = json!("notice");
            result["id"] = json!(self.next_id());
            self.send_message(peer, result);
        }
    }

    fn request(&mut self, peer: &str, mut message: Json, complete: CompleteFn) {
        if self.pending.len() >= 256 {
            complete(self, failure("busy"));
            return;
        }
        let id = self.next_id();
        message["id"] = json!(id);
        self.pending.insert(
            id,
            Pending {
                peer: peer.to_string(),
                generation: self.active_generation,
                deadline: Instant::now() + Duration::from_secs(12),
                complete,
            },
        );
        if !self.send_message(peer, message) {
            if let Some(pending) = self.pending.remove(&id) {
                (pending.complete)(self, failure("disconnected"));
            }
        }
    }

    fn finish_list(&mut self, listing: &Arc<Listing>, result: Json) {
        let mut state = self.lock_state();
        if listing.cancelled.load(Ordering::Relaxed)
            || state.stopping
            || state.generations.get(&listing.peer).copied().unwrap_or(0) != listing.generation
        {
            return;
        }
        state.listings.remove(&listing.id);
        let events = state.events.entry(listing.peer.clone()).or_default();
        events.retain(|event| event.id != listing.id);
        if events.len() < 512 {
            events.push(Event {
                id: listing.id,
                result,
            });
        }
    }

    fn release_list(&mut self, peer: &str, cursor: &str) {
        if cursor.is_empty() {
            return;
        }
        self.request(
            peer,
            json!({ "op": "list_cancel", "cursor": cursor }),
            Box::new(|_, _| {}),
        );
    }

    fn list_page(&mut self, listing: &Arc<Listing>) {
        if listing.cancelled.load(Ordering::Relaxed) {
            let cursor = lock(&listing.cursor).clone();
            self.release_list(&listing.peer, &cursor);
            return;
        }
        let mut request = json!({
            "op": "list",
            "path": listing.path,
            "pagination": 1,
        });
        let cursor = lock(&listing.cursor).clone();
        if !cursor.is_empty() {
            request["cursor"] = json!(cursor);
        }
        let owned = listing.clone();
        self.request(
            &listing.peer,
            request,
            Box::new(move |worker, page| worker.accept_page(&owned, page)),
        );
    }

    fn accept_page(&mut self, listing: &Arc<Listing>, page: Json) {
        let next = match page.get("next") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => {
                self.invalid_page(listing, "");
                return;
            }
        };
        if listing.cancelled.load(Ordering::Relaxed) {
            let cursor = if next.is_empty() {
                lock(&listing.cursor).clone()
            } else {
                next
            };
            self.release_list(&listing.peer, &cursor);
            return;
        }
        if page.get("ok").and_then(Value::as_bool) != Some(true) {
            let cursor = lock(&listing.cursor).clone();
            self.release_list(&listing.peer, &cursor);
            self.finish_list(listing, page);
            return;
        }
        match self.merge_page(listing, &page, &next) {
            Ok(()) => {}
            Err(reason) => {
                let cursor = if next.is_empty() {
                    lock(&listing.cursor).clone()
                } else {
                    next
                };
                self.release_list(&listing.peer, &cursor);
                self.finish_list(listing, failure(&reason));
            }
        }
    }

    fn invalid_page(&mut self, listing: &Arc<Listing>, next: &str) {
        let cursor = if next.is_empty() {
            lock(&listing.cursor).clone()
        } else {
            next.to_string()
        };
        self.release_list(&listing.peer, &cursor);
        self.finish_list(listing, failure("invalid_listing"));
    }

    fn merge_page(
        &mut self,
        listing: &Arc<Listing>,
        page: &Json,
        next: &str,
    ) -> Result<(), String> {
        let entries = page
            .get("entries")
            .and_then(Value::as_array)
            .ok_or("invalid_listing")?;
        if entries.len() > 2000 || next.len() > 64 {
            return Err("invalid_listing".into());
        }
        if page.get("offset").is_some_and(|value| !is_unsigned(value))
            || page.get("total").is_some_and(|value| !is_unsigned(value))
            || (!next.is_empty() && !value_bool(page, "truncated", false))
        {
            return Err("invalid_listing".into());
        }
        if value_bool(page, "truncated", false) && next.is_empty() {
            return Err("pagination_unsupported".into());
        }
        let first = lock(&listing.result).is_null();
        let offset = if first {
            0
        } else {
            lock(&listing.result)
                .get("entries")
                .and_then(Value::as_array)
                .map(|all| all.len())
                .unwrap_or(0)
        };
        if value_unsigned(page, "offset", offset) != offset {
            return Err("invalid_listing".into());
        }
        if !first {
            let result = lock(&listing.result);
            if page.get("path") != result.get("path")
                || page.get("parent") != result.get("parent")
                || page.get("total") != result.get("total")
            {
                return Err("invalid_listing".into());
            }
        }
        let total = value_unsigned(page, "total", entries.len());
        if total < offset
            || entries.len() > total - offset
            || if next.is_empty() {
                offset + entries.len() != total
            } else {
                entries.is_empty() || offset + entries.len() >= total
            }
        {
            return Err("invalid_listing".into());
        }
        if !next.is_empty() && parse_cursor(next)?.1 != offset + entries.len() {
            return Err("invalid_listing".into());
        }
        {
            let mut result = lock(&listing.result);
            if first {
                *result = json!({
                    "ok": true,
                    "path": page.get("path").cloned().unwrap_or(Value::Null),
                    "parent": page.get("parent").cloned().unwrap_or(Value::Null),
                    "entries": [],
                    "total": total,
                    "truncated": false,
                });
            }
            if let Some(all) = result.get_mut("entries").and_then(Value::as_array_mut) {
                all.extend(entries.iter().cloned());
            }
        }
        if next.is_empty() {
            let result = lock(&listing.result).clone();
            self.finish_list(listing, result);
            return Ok(());
        }
        *lock(&listing.cursor) = next.to_string();
        let loaded = lock(&listing.result)
            .get("entries")
            .and_then(Value::as_array)
            .map(|all| all.len())
            .unwrap_or(0);
        self.publish(
            &listing.peer,
            listing.id,
            json!({ "ok": true, "loading": true, "loaded": loaded, "total": total }),
        );
        // Yield between pages so newer navigation and transfer work can run.
        let owned = listing.clone();
        let peer = listing.peer.clone();
        self.shared_post(&peer, Box::new(move |worker| worker.list_page(&owned)));
        Ok(())
    }

    fn shared_post(&self, peer: &str, work: JobFn) -> bool {
        post(&self.shared, peer, work)
    }

    fn directory_page(&mut self, peer: &str, message: &Json) -> Result<Json, String> {
        let now = Instant::now();
        let cursor = message.get("cursor").and_then(Value::as_str).unwrap_or("");
        if !cursor.is_empty() {
            let (token, offset) = parse_cursor(cursor)?;
            let key = (peer.to_string(), token.clone());
            let Some(snapshot) = self.snapshots.get(&key) else {
                return Ok(failure("listing_expired"));
            };
            if snapshot.generation != self.active_generation || now >= snapshot.expires {
                return Ok(failure("listing_expired"));
            }
            let page = page(&snapshot.listing, offset, &token)?;
            if page.get("next").and_then(Value::as_str) == Some("") {
                self.snapshots.remove(&key);
            } else if let Some(snapshot) = self.snapshots.get_mut(&key) {
                snapshot.expires = now + Duration::from_secs(30);
            }
            return Ok(page);
        }
        let generation = self.active_generation;
        let path = text(message, "path")?;
        let cancelled = || !self.current(peer, generation);
        let listing = directory(&path, Some(&cancelled));
        if !value_bool(&listing, "ok", false) {
            return Ok(listing);
        }
        let paginated = message.get("pagination").and_then(Value::as_u64) == Some(1);
        let token = if paginated {
            self.next_snapshot += 1;
            (self.next_snapshot - 1).to_string()
        } else {
            String::new()
        };
        let page = page(&listing, 0, &token)?;
        if paginated && page.get("next").and_then(Value::as_str) != Some("") {
            let snapshots = self
                .snapshots
                .keys()
                .filter(|(owner, _)| owner == peer)
                .count();
            if snapshots >= 16 {
                return Ok(failure("busy"));
            }
            self.snapshots.insert(
                (peer.to_string(), token),
                Snapshot {
                    listing,
                    generation: self.active_generation,
                    expires: Instant::now() + Duration::from_secs(30),
                },
            );
        }
        Ok(page)
    }

    fn serve(&mut self, peer: &str, message: &Json, sender: HostPlatform) {
        let mut result = match self.serve_op(peer, message, sender) {
            Ok(Some(result)) => result,
            Ok(None) => return,
            Err(error) => failure(&error),
        };
        if message.get("transfer_id").is_some() {
            match text(message, "transfer_id") {
                Ok(value) => result["transfer_id"] = json!(value),
                // The original lets this escape `Serve`, dropping the message.
                Err(_) => return,
            }
        }
        result["op"] = json!("reply");
        result["id"] = message.get("id").cloned().unwrap_or(Value::Null);
        self.send_message(peer, result);
    }

    fn serve_op(
        &mut self,
        peer: &str,
        message: &Json,
        sender: HostPlatform,
    ) -> Result<Option<Json>, String> {
        let op = text(message, "op")?;
        match op.as_str() {
            "list" => Ok(Some(self.directory_page(peer, message)?)),
            "drop_directory" => {
                let drop = self
                    .shared
                    .callbacks
                    .drop_directory
                    .as_ref()
                    .ok_or("unsupported")?;
                let coordinate = |key: &str| -> Result<i32, String> {
                    let value = message.get(key).ok_or("invalid_request")?;
                    let number = value.as_i64().ok_or("invalid_request")?;
                    if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&number) {
                        return Err("invalid_request".into());
                    }
                    Ok(number as i32)
                };
                let path = drop(coordinate("x")?, coordinate("y")?);
                let directory = existing_directory(&utf8(&path))?;
                Ok(Some(json!({ "ok": true, "destination": utf8(&directory) })))
            }
            "list_cancel" => {
                let (token, _) = parse_cursor(&text(message, "cursor")?)?;
                self.snapshots.remove(&(peer.to_string(), token));
                Ok(Some(json!({ "ok": true })))
            }
            "prepare" => {
                let root = existing_directory(&text(message, "destination")?)?;
                // Version 1 originally sent native relative paths. New senders
                // declare the generic format even if the handshake reported no OS.
                let separator = if message.get("directory_separator").is_some() {
                    if text(message, "directory_separator")? != "/" {
                        return Err("invalid_request".into());
                    }
                    '/'
                } else if sender == HostPlatform::Windows {
                    '\\'
                } else if sender == HostPlatform::Unknown {
                    '\0'
                } else {
                    '/'
                };
                let items = message
                    .get("items")
                    .and_then(Value::as_array)
                    .filter(|items| !items.is_empty() && items.len() <= 64)
                    .ok_or("invalid_request")?;
                for item in items {
                    if !self.current(peer, self.active_generation) {
                        return Ok(None);
                    }
                    let id = item
                        .get("file_id")
                        .and_then(Value::as_u64)
                        .ok_or("invalid_request")?;
                    if id > u64::from(u32::MAX) {
                        return Err("invalid_request".into());
                    }
                    let dir = destination(root.as_path(), &text(item, "directory")?, separator)?;
                    if id != 0 && !(self.shared.callbacks.reserve)(peer, id as u32, &dir) {
                        return Err("directory_not_writable".into());
                    }
                }
                if let Some(observe) = &self.shared.callbacks.observe {
                    observe(peer, message);
                }
                Ok(Some(json!({ "ok": true })))
            }
            "cancel" => {
                let id = message
                    .get("file_id")
                    .and_then(Value::as_u64)
                    .filter(|id| *id <= u64::from(u32::MAX) && *id != 0)
                    .ok_or("invalid_request")?;
                let cancelled = match &self.shared.callbacks.cancel {
                    Some(cancel) => cancel(peer, id as u32),
                    None => false,
                };
                if !cancelled {
                    return Err("already_finished".into());
                }
                Ok(Some(json!({ "ok": true, "message": "cancelling" })))
            }
            "copy" => {
                let paths = message
                    .get("paths")
                    .and_then(Value::as_array)
                    .filter(|paths| !paths.is_empty() && paths.len() <= 256)
                    .ok_or("invalid_request")?;
                let mut sources = Vec::with_capacity(paths.len());
                for path in paths {
                    sources.push(text_value(path)?);
                }
                let transfer_id = if message.get("transfer_id").is_some() {
                    text(message, "transfer_id")?
                } else {
                    String::new()
                };
                let file_results = value_bool(message, "file_results", false);
                self.upload(
                    peer,
                    &sources,
                    &text(message, "destination")?,
                    true,
                    &transfer_id,
                    None,
                    file_results,
                )?;
                Ok(Some(json!({ "ok": true, "message": "queued" })))
            }
            _ => Err("unsupported".into()),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "mirrors the C++ signature")]
    fn upload(
        &mut self,
        peer: &str,
        paths: &[String],
        destination: &str,
        notify_peer: bool,
        transfer_id: &str,
        drop_error: Option<DropError>,
        file_results: bool,
    ) -> Result<(), String> {
        let result = self.upload_inner(peer, paths, destination);
        let (files, destination, file_count, total_bytes) = match result {
            Ok(Some(upload)) => upload,
            // The connection went away mid-scan; the original returns silently.
            Ok(None) => return Ok(()),
            Err(error) => {
                if !notify_peer {
                    self.report(peer, failure(&error), false, transfer_id);
                }
                return Err(error);
            }
        };
        let job = Arc::new(UploadJob {
            data: Mutex::new(UploadData {
                files,
                next: 0,
                file_count,
                total_bytes,
                destination,
                notify_peer,
                file_results,
                transfer_id: transfer_id.to_string(),
                drop_error,
            }),
        });
        if !notify_peer {
            if let Some(observe) = &self.shared.callbacks.observe {
                observe(
                    peer,
                    &json!({
                        "op": "plan",
                        "transfer_id": transfer_id,
                        "file_count": file_count,
                        "total_bytes": total_bytes,
                    }),
                );
            }
        }
        self.upload_next(peer, &job);
        Ok(())
    }

    fn upload_inner(
        &mut self,
        peer: &str,
        paths: &[String],
        destination: &str,
    ) -> Result<Option<UploadPlan>, String> {
        if paths.is_empty() || paths.len() > 256 || destination.is_empty() {
            return Err("invalid_request".into());
        }
        let windows_destination = has_windows_drive(destination) || destination.starts_with("\\\\");
        let mut files = Vec::new();
        let mut visited = HashSet::new();
        for source in paths {
            let path = PathBuf::from(source);
            if !path.is_absolute() || path.file_name().is_none() {
                return Err("invalid_path".into());
            }
            let name = path.file_name().unwrap_or_default().to_os_string();
            add_file(
                &mut files,
                &mut visited,
                &path,
                Path::new(&name),
                windows_destination,
            )?;
            let is_directory = std::fs::symlink_metadata(&path)
                .map(|metadata| metadata.file_type().is_dir())
                .unwrap_or(false);
            if is_directory {
                let parent = path.parent().unwrap_or(Path::new("")).to_path_buf();
                if !self.walk(
                    &path,
                    &parent,
                    &mut files,
                    &mut visited,
                    windows_destination,
                    peer,
                )? {
                    return Ok(None);
                }
            }
        }
        let file_count = files.iter().filter(|file| file.id != 0).count();
        let total_bytes = files.iter().map(|file| file.size).sum();
        Ok(Some((
            files,
            destination.to_string(),
            file_count,
            total_bytes,
        )))
    }

    fn walk(
        &mut self,
        dir: &Path,
        root_parent: &Path,
        files: &mut Vec<UploadItem>,
        visited: &mut HashSet<PathBuf>,
        windows_destination: bool,
        peer: &str,
    ) -> Result<bool, String> {
        let entries = std::fs::read_dir(dir).map_err(|_| "file_unreadable".to_string())?;
        for entry in entries {
            if !self.current(peer, self.active_generation) {
                return Ok(false);
            }
            let entry = entry.map_err(|_| "file_unreadable".to_string())?;
            let path = entry.path();
            let relative = path
                .strip_prefix(root_parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.clone());
            add_file(files, visited, &path, &relative, windows_destination)?;
            let is_directory = std::fs::symlink_metadata(&path)
                .map(|metadata| metadata.file_type().is_dir())
                .unwrap_or(false);
            if is_directory
                && !self.walk(
                    &path,
                    root_parent,
                    files,
                    visited,
                    windows_destination,
                    peer,
                )?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn upload_next(&mut self, peer: &str, job: &Arc<UploadJob>) {
        if !self.current(peer, self.active_generation) {
            return;
        }
        let mut data = lock(&job.data);
        if data.next == data.files.len() {
            let notify = data.notify_peer;
            let transfer_id = data.transfer_id.clone();
            drop(data);
            self.report(
                peer,
                json!({ "ok": true, "message": "queued" }),
                notify,
                &transfer_id,
            );
            return;
        }
        let start = data.next;
        let mut items = Vec::new();
        let mut bytes = data.destination.len();
        while data.next < data.files.len() && items.len() < 32 {
            let file = &data.files[data.next];
            let mut item = json!({ "file_id": file.id, "directory": file.directory });
            if file.id != 0 && !data.transfer_id.is_empty() {
                item["name"] = json!(filename(&file.path));
                item["size"] = json!(file.size);
            }
            let size = serde_json::to_string(&item)
                .map(|text| text.len())
                .unwrap_or(0);
            if !items.is_empty() && bytes + size > 44000 {
                break;
            }
            bytes += size;
            items.push(item);
            data.next += 1;
        }
        let end = data.next;
        // Only one preparation batch per operation is in flight.
        let request = json!({
            "op": "prepare",
            "destination": data.destination,
            "directory_separator": "/",
            "items": items,
            "transfer_id": data.transfer_id,
            "file_count": data.file_count,
            "total_bytes": data.total_bytes,
        });
        drop(data);
        let owned = job.clone();
        let owner = peer.to_string();
        self.request(
            peer,
            request,
            Box::new(move |worker, reply| {
                worker.upload_batch(&owner, &owned, start, end, reply);
            }),
        );
    }

    fn upload_batch(
        &mut self,
        peer: &str,
        job: &Arc<UploadJob>,
        start: usize,
        end: usize,
        reply: Json,
    ) {
        let (ok, notify, file_results, transfer_id, drop_error, files) = {
            let data = lock(&job.data);
            (
                reply.get("ok").and_then(Value::as_bool) == Some(true),
                data.notify_peer,
                data.file_results,
                data.transfer_id.clone(),
                data.drop_error.clone(),
                data.files[start..end].to_vec(),
            )
        };
        if !ok {
            if let Some(error) = drop_error {
                error();
            }
            self.report(peer, reply, notify, &transfer_id);
            return;
        }
        for file in files {
            if !self.current(peer, self.active_generation) {
                return;
            }
            if file.id == 0 {
                continue;
            }
            let token = if notify && !file_results {
                String::new()
            } else {
                transfer_id.clone()
            };
            if (self.shared.callbacks.enqueue)(peer, &file.path, file.id, &token, notify) {
                continue;
            }
            if file_results {
                let id = self.next_id();
                self.send_message(
                    peer,
                    json!({
                        "op": "file_result",
                        "id": id,
                        "file_id": file.id,
                        "transfer_id": transfer_id,
                        "status": "failed",
                    }),
                );
            } else if !notify && self.shared.callbacks.observe.is_some() && !token.is_empty() {
                if let Some(observe) = &self.shared.callbacks.observe {
                    observe(
                        peer,
                        &json!({
                            "op": "enqueue_failed",
                            "transfer_id": token,
                            "file_id": file.id,
                            "name": filename(&file.path),
                            "size": file.size,
                        }),
                    );
                }
            } else {
                if let Some(error) = drop_error {
                    error();
                }
                self.report(peer, failure("file_unreadable"), notify, &transfer_id);
                return;
            }
        }
        self.upload_next(peer, job);
    }

    fn handle_job(&mut self, peer: &str, message: Json, sender: HostPlatform) {
        let Some(version) = message.get("version").and_then(Value::as_u64) else {
            return;
        };
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            return;
        };
        if version != 1 || id == 0 || id > u64::from(u32::MAX) {
            return;
        }
        let id = id as u32;
        let op = message.get("op").and_then(Value::as_str).unwrap_or("");
        if op == "notice" {
            if message.get("ok").and_then(Value::as_bool).is_some() {
                if let Some(observe) = &self.shared.callbacks.observe {
                    observe(peer, &message);
                }
                self.publish(peer, 0, message);
            }
            return;
        }
        if op == "reply" {
            let matches = self
                .pending
                .get(&id)
                .map(|pending| pending.peer == peer)
                .unwrap_or(false);
            if !matches || message.get("ok").and_then(Value::as_bool).is_none() {
                return;
            }
            let Some(pending) = self.pending.remove(&id) else {
                return;
            };
            if !self.current(peer, pending.generation) {
                return;
            }
            self.active_generation = pending.generation;
            (pending.complete)(self, message);
        } else {
            self.serve(peer, &message, sender);
        }
    }
}

fn run(shared: Arc<Shared>) {
    let mut worker = Worker {
        shared,
        pending: BTreeMap::new(),
        snapshots: BTreeMap::new(),
        next_snapshot: 1,
        active_peer: String::new(),
        active_generation: 0,
    };
    loop {
        let mut job = None;
        {
            let mut state = worker.lock_state();
            let deadline = Instant::now() + Duration::from_millis(250);
            loop {
                if state.stopping {
                    return;
                }
                if let Some(next) = state.jobs.pop_front() {
                    job = Some(next);
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, timeout) = worker
                    .shared
                    .wake
                    .wait_timeout(state, deadline - now)
                    .unwrap_or_else(|poison| poison.into_inner());
                state = guard;
                if timeout.timed_out() {
                    break;
                }
            }
        }
        if let Some(job) = job {
            let peer = job.peer.clone();
            let generation = job.generation;
            let allowed = {
                let state = worker.lock_state();
                !state.stopping && state.generations.get(&peer).copied().unwrap_or(0) == generation
            };
            if allowed {
                worker.active_peer = peer;
                worker.active_generation = generation;
                let work = job.work;
                // Invalid peer data cannot kill the worker.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    work(&mut worker);
                }));
            }
        }
        let now = Instant::now();
        worker
            .snapshots
            .retain(|_, snapshot| now < snapshot.expires);
        let expired: Vec<u32> = worker
            .pending
            .iter()
            .filter(|(_, pending)| now >= pending.deadline)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            let Some(pending) = worker.pending.remove(&id) else {
                continue;
            };
            if worker.current(&pending.peer, pending.generation) {
                worker.active_peer = pending.peer.clone();
                worker.active_generation = pending.generation;
                (pending.complete)(&mut worker, failure("timeout"));
            }
        }
    }
}

/// Serialized filesystem worker with the C++ `FileBrowser` interface.
pub struct FileBrowser {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl FileBrowser {
    pub fn new(callbacks: Callbacks) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(SharedState {
                stopping: false,
                jobs: VecDeque::new(),
                generations: BTreeMap::new(),
                events: BTreeMap::new(),
                listings: BTreeMap::new(),
            }),
            wake: Condvar::new(),
            next_id: AtomicU32::new(1),
            callbacks,
        });
        let thread_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || run(thread_shared));
        Self {
            shared,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn stop(&self) {
        {
            let mut state = lock(&self.shared.state);
            state.stopping = true;
            state.jobs.clear();
            for listing in state.listings.values() {
                listing.cancelled.store(true, Ordering::Relaxed);
            }
            state.listings.clear();
        }
        self.shared.wake.notify_all();
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    pub fn list(&self, peer: &str, path: &str, local: bool) -> u32 {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let mut state = lock(&self.shared.state);
        let generation = state.generations.get(peer).copied().unwrap_or(0);
        let listing = Arc::new(Listing {
            id,
            generation,
            peer: peer.to_string(),
            path: path.to_string(),
            cursor: Mutex::new(String::new()),
            result: Mutex::new(Value::Null),
            cancelled: AtomicBool::new(false),
        });
        state.listings.insert(id, listing.clone());
        drop(state);
        let owned = listing;
        let shared = Arc::clone(&self.shared);
        post(
            &shared,
            peer,
            Box::new(move |worker| {
                if owned.cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if local {
                    let cancelled = || owned.cancelled.load(Ordering::Relaxed);
                    let result = directory(&owned.path, Some(&cancelled));
                    worker.finish_list(&owned, result);
                } else {
                    worker.list_page(&owned);
                }
            }),
        );
        id
    }

    pub fn cancel_list(&self, peer: &str, id: u32) {
        let mut state = lock(&self.shared.state);
        let owned = state
            .listings
            .get(&id)
            .filter(|listing| listing.peer == peer)
            .cloned();
        if let Some(listing) = owned {
            listing.cancelled.store(true, Ordering::Relaxed);
            state.listings.remove(&id);
        }
        if let Some(events) = state.events.get_mut(peer) {
            events.retain(|event| event.id != id);
        }
    }

    pub fn copy(
        &self,
        peer: &str,
        paths: &[String],
        destination: &str,
        download: bool,
        transfer_id: &str,
    ) -> bool {
        let peer_owned = peer.to_string();
        let paths = paths.to_vec();
        let destination = destination.to_string();
        let transfer_id = transfer_id.to_string();
        post(
            &self.shared,
            peer,
            Box::new(move |worker| {
                if !download {
                    let _ = worker.upload(
                        &peer_owned,
                        &paths,
                        &destination,
                        false,
                        &transfer_id,
                        None,
                        false,
                    );
                    return;
                }
                let mut request = json!({
                    "op": "copy",
                    "paths": paths,
                    "destination": destination,
                });
                if !transfer_id.is_empty() {
                    request["transfer_id"] = json!(transfer_id);
                    request["file_results"] = json!(true);
                }
                let peer = peer_owned.clone();
                let id = transfer_id.clone();
                worker.request(
                    &peer_owned,
                    request,
                    Box::new(move |worker, reply| {
                        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
                            worker.report(&peer, reply, false, &id);
                        } else {
                            if worker.shared.callbacks.observe.is_some()
                                && reply.get("transfer_id").is_none()
                            {
                                if let Some(observe) = &worker.shared.callbacks.observe {
                                    observe(&peer, &json!({ "op": "legacy", "transfer_id": id }));
                                }
                            }
                            worker.publish(&peer, 0, reply);
                        }
                    }),
                );
            }),
        )
    }

    pub fn copy_to_point(
        &self,
        peer: &str,
        paths: Vec<String>,
        x: i32,
        y: i32,
        error: Option<DropError>,
        transfer_id: &str,
    ) -> bool {
        let Some(error) = error else {
            return false;
        };
        let peer_owned = peer.to_string();
        let transfer_id = transfer_id.to_string();
        post(
            &self.shared,
            peer,
            Box::new(move |worker| {
                let paths = paths;
                let error = error;
                let peer = peer_owned.clone();
                let id = transfer_id.clone();
                worker.request(
                    &peer_owned,
                    json!({ "op": "drop_directory", "x": x, "y": y }),
                    Box::new(move |worker, reply| {
                        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
                            worker.report(&peer, reply, false, &id);
                            error();
                            return;
                        }
                        match text(&reply, "destination") {
                            Ok(destination) => {
                                if worker
                                    .upload(
                                        &peer,
                                        &paths,
                                        &destination,
                                        false,
                                        &id,
                                        Some(error.clone()),
                                        false,
                                    )
                                    .is_err()
                                {
                                    error();
                                }
                            }
                            Err(_) => error(),
                        }
                    }),
                );
            }),
        )
    }

    pub fn cancel_transfer(&self, peer: &str, id: u32) {
        let peer_owned = peer.to_string();
        post(
            &self.shared,
            peer,
            Box::new(move |worker| {
                let owner = peer_owned.clone();
                worker.request(
                    &peer_owned,
                    json!({ "op": "cancel", "file_id": id }),
                    Box::new(move |worker, result| worker.publish(&owner, 0, result)),
                );
            }),
        );
    }

    pub fn handle(&self, peer: &str, message: Json, sender: HostPlatform) {
        let peer_owned = peer.to_string();
        post(
            &self.shared,
            peer,
            Box::new(move |worker| worker.handle_job(&peer_owned, message, sender)),
        );
    }

    pub fn disconnect(&self, peer: &str) {
        {
            let mut state = lock(&self.shared.state);
            *state.generations.entry(peer.to_string()).or_insert(0) += 1;
            state.events.remove(peer);
            let mut cancelled = Vec::new();
            state.listings.retain(|id, listing| {
                if listing.peer == peer {
                    listing.cancelled.store(true, Ordering::Relaxed);
                    cancelled.push(*id);
                    false
                } else {
                    true
                }
            });
            let _ = cancelled;
        }
        let peer_owned = peer.to_string();
        post(
            &self.shared,
            peer,
            Box::new(move |worker| {
                worker
                    .pending
                    .retain(|_, pending| pending.peer != peer_owned);
                worker
                    .snapshots
                    .retain(|(owner, _), _| owner != &peer_owned);
                worker.publish(&peer_owned, 0, failure("disconnected"));
            }),
        );
    }

    pub fn generation(&self, peer: &str) -> u64 {
        let state = lock(&self.shared.state);
        state.generations.get(peer).copied().unwrap_or(0)
    }

    pub fn take_events(&self, peer: &str) -> Vec<Event> {
        let mut state = lock(&self.shared.state);
        state.events.remove(peer).unwrap_or_default()
    }

    /// The static C++ helper, usable without a worker.
    pub fn directory(path: &str) -> Json {
        directory(path, None)
    }
}

impl Drop for FileBrowser {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip() {
        assert_eq!(parse_cursor("abc:12").unwrap(), ("abc".to_string(), 12));
        assert!(parse_cursor("").is_err());
        assert!(parse_cursor("abc").is_err());
        assert!(parse_cursor(":1").is_err());
        assert!(parse_cursor("abc:").is_err());
        assert!(parse_cursor("abc:-1").is_err());
        assert!(parse_cursor("abc:+1").is_err());
        assert!(parse_cursor(&"x".repeat(65)).is_err());
    }

    #[test]
    fn pages_split_by_entries_and_bytes() {
        let listing = json!({
            "path": "/a",
            "parent": "/",
            "entries": [{"name": "a"}, {"name": "b"}, {"name": "c"}],
        });
        let first = page(&listing, 0, "s").unwrap();
        assert_eq!(first["entries"].as_array().unwrap().len(), 3);
        assert_eq!(first["truncated"], false);
        assert_eq!(first["next"], "");
        let offset = page(&listing, 4, "s").unwrap_err();
        assert_eq!(offset, "invalid_listing");
    }

    #[test]
    fn destinations_create_nested_directories() {
        let root = std::env::temp_dir().join(format!("cacrremote-dest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let created = destination(&root, "a/b/c", '/').unwrap();
        assert!(created.is_dir());
        assert_eq!(destination(&root, "../x", '/').unwrap_err(), "invalid_path");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_worker_lists_a_local_directory() {
        let root = std::env::temp_dir().join(format!("cacrremote-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.txt"), b"abc").unwrap();
        let browser = FileBrowser::new(Callbacks {
            send: Arc::new(|_, _| true),
            enqueue: Arc::new(|_, _, _, _, _| false),
            reserve: Arc::new(|_, _, _| false),
            cancel: None,
            drop_directory: None,
            observe: None,
        });
        let id = browser.list("peer", &utf8(&root), true);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while Instant::now() < deadline && events.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
            events = browser.take_events("peer");
        }
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, id);
        assert_eq!(events[0].result["ok"], true);
        assert_eq!(events[0].result["entries"][0]["name"], "note.txt");
        drop(browser);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn directories_list_and_sort_entries() {
        let root = std::env::temp_dir().join(format!("cacrremote-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("beta")).unwrap();
        std::fs::write(root.join("Alpha.txt"), b"hello").unwrap();
        std::fs::write(root.join(".cacrremote-hidden"), b"x").unwrap();
        let listing = directory(&utf8(&root), None);
        assert_eq!(listing["ok"], true);
        let names: Vec<&str> = listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["beta", "Alpha.txt"]);
        assert_eq!(listing["entries"][1]["size"], 5);
        let _ = std::fs::remove_dir_all(&root);
    }
}
