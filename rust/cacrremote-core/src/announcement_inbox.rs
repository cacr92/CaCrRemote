//! `gui/runtime/announcement_inbox.*`: server announcements with local read
//! and dismissed state.
//!
//! The inbox is a request/response state machine: the UI asks
//! `take_pending_request` and feeds the reply back through `receive`. Local
//! state is scoped to `[host, port, device_id]` and stored as `<sha256>.json`.
//!
//! shortcut: host normalization is `MiniRtcParseSignalServerAddress` (unit 9);
//! callers pass the normalized `host + target` string. The desktop's mutex is
//! left to the caller (the Tauri state holder), so methods take `&mut self`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const PAGE_SIZE: usize = 20;
const VISIBLE_PAGE: usize = 20;
const MAX_LOCAL_BYTES: u64 = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub items: Vec<Value>,
    pub total: usize,
    pub unread: usize,
    pub loaded: bool,
    pub loading: bool,
    pub failed: bool,
    pub read_save_failed: bool,
    pub delete_failed: bool,
    pub version: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Catalog,
    Page,
}

#[derive(Debug)]
pub struct AnnouncementInbox {
    state: Snapshot,
    directory: PathBuf,
    read_file: PathBuf,
    scope: String,
    request_id: String,
    reads: BTreeMap<i64, i64>,
    dismissed: BTreeMap<i64, i64>,
    catalog: BTreeMap<i64, i64>,
    pending_catalog: BTreeMap<i64, i64>,
    page_ids: BTreeMap<usize, Vec<i64>>,
    page_bodies: BTreeMap<usize, Vec<Value>>,
    pending_page_offset: usize,
    visible_limit: usize,
    catalog_revision: i64,
    pending_revision: i64,
    pending_total: usize,
    phase: Phase,
    connected: bool,
    refresh: bool,
    local_catalog: bool,
    detail_id: i64,
    detail_revision: i64,
    serial: u64,
    deadline: Option<Instant>,
}

impl Default for AnnouncementInbox {
    fn default() -> Self {
        Self {
            state: Snapshot::default(),
            directory: PathBuf::new(),
            read_file: PathBuf::new(),
            scope: String::new(),
            request_id: String::new(),
            reads: BTreeMap::new(),
            dismissed: BTreeMap::new(),
            catalog: BTreeMap::new(),
            pending_catalog: BTreeMap::new(),
            page_ids: BTreeMap::new(),
            page_bodies: BTreeMap::new(),
            pending_page_offset: 0,
            visible_limit: VISIBLE_PAGE,
            catalog_revision: -1,
            pending_revision: -1,
            pending_total: 0,
            phase: Phase::Catalog,
            connected: false,
            refresh: false,
            local_catalog: false,
            detail_id: 0,
            detail_revision: 0,
            serial: 0,
            deadline: None,
        }
    }
}

impl AnnouncementInbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self) -> Snapshot {
        self.state.clone()
    }

    pub fn version(&self) -> u64 {
        self.state.version
    }

    pub fn set_storage_directory(&mut self, directory: impl Into<PathBuf>) {
        self.directory = directory.into();
    }

    /// Configure for a device. `host` is the already-normalized
    /// `host + target` string.
    pub fn configure(&mut self, host: &str, port: i32, device_id: &str) {
        if self.directory.as_os_str().is_empty()
            || host.is_empty()
            || port <= 0
            || device_id.is_empty()
        {
            return;
        }
        let mut normalized = host.to_string();
        normalized.make_ascii_lowercase();
        if normalized.ends_with('.') {
            normalized.pop();
        }
        let scope = json!([normalized, port, device_id]).to_string();
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.read_file = self.directory.join(scope_filename(&self.scope));
        self.reset_for_scope();
        self.load_local_state();
        self.begin_catalog();
    }

    pub fn reset(&mut self) {
        let version = self.state.version + 1;
        self.state = Snapshot {
            version,
            ..Snapshot::default()
        };
        self.scope.clear();
        self.read_file.clear();
        self.reads.clear();
        self.dismissed.clear();
        self.page_ids.clear();
        self.page_bodies.clear();
        self.visible_limit = VISIBLE_PAGE;
        self.catalog.clear();
        self.catalog_revision = -1;
        self.connected = false;
        self.begin_catalog();
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
        self.begin_catalog();
    }

    pub fn refresh(&mut self, reset_pages: bool) {
        if reset_pages {
            self.page_ids.clear();
            self.page_bodies.clear();
        }
        self.begin_catalog();
    }

    pub fn load_more(&mut self) {
        if !self.connected
            || self.state.loading
            || self.refresh
            || self.state.failed
            || self.catalog_revision < 0
            || self.visible_limit >= self.state.total
        {
            return;
        }
        self.visible_limit += PAGE_SIZE.min(self.state.total - self.visible_limit);
        self.rebuild_visible_items();
        self.state.version += 1;
    }

    pub fn read(&mut self, id: i64, revision: i64) -> bool {
        let Some(position) = self.item_position(id, revision) else {
            return false;
        };
        if self.connected
            && self
                .string_field(position, "body")
                .unwrap_or_default()
                .is_empty()
        {
            self.detail_id = id;
            self.detail_revision = revision;
            self.refresh = true;
        }
        if self.bool_field(position, "read") == Some(true) {
            return true;
        }
        let mut updated = self.reads.clone();
        updated.insert(id, revision);
        if !self.save_local_state(&updated, &self.dismissed) {
            self.state.read_save_failed = true;
            self.state.version += 1;
            return false;
        }
        self.reads = updated;
        self.state.read_save_failed = false;
        self.state.delete_failed = false;
        self.update_reading_state();
        self.state.version += 1;
        true
    }

    pub fn read_all(&mut self) -> bool {
        if self.catalog_revision < 0 {
            return false;
        }
        let mut updated = self.reads.clone();
        // Use the complete catalog, including bodies that have not paged in.
        for (id, revision) in &self.catalog {
            if !self.is_dismissed(*id, *revision) {
                updated.insert(*id, *revision);
            }
        }
        if updated == self.reads {
            return true;
        }
        if !self.save_local_state(&updated, &self.dismissed) {
            self.state.read_save_failed = true;
            self.state.version += 1;
            return false;
        }
        self.reads = updated;
        self.state.read_save_failed = false;
        self.state.delete_failed = false;
        self.update_reading_state();
        self.state.version += 1;
        true
    }

    pub fn dismiss(&mut self, id: i64, revision: i64) -> bool {
        if self.item_position(id, revision).is_none() {
            // The confirmation may refer to an announcement updated while open.
            self.state.delete_failed = true;
            self.state.version += 1;
            return false;
        }
        let mut updated = self.dismissed.clone();
        updated.insert(id, revision);
        if !self.save_local_state(&self.reads, &updated) {
            self.state.delete_failed = true;
            self.state.version += 1;
            return false;
        }
        self.dismissed = updated;
        self.state.delete_failed = false;
        self.state.read_save_failed = false;
        // An index refresh already in flight must finish before reusing its order.
        if self.phase == Phase::Catalog && (self.state.loading || self.refresh) {
            let visible: Vec<Value> = self
                .state
                .items
                .iter()
                .filter(|item| !self.value_is_dismissed(item))
                .cloned()
                .collect();
            self.state.items = visible;
            self.update_reading_state();
        } else {
            self.request_id.clear();
            self.state.loading = false;
            self.rebuild_visible_items();
        }
        self.state.version += 1;
        true
    }

    pub fn take_pending_request(&mut self, now: Instant) -> Option<Value> {
        if !self.connected || self.scope.is_empty() {
            return None;
        }
        if self.state.loading && self.deadline.is_some_and(|deadline| now >= deadline) {
            self.fail();
        }
        if !self.refresh {
            return None;
        }
        self.refresh = false;
        self.serial += 1;
        self.request_id = self.serial.to_string();
        self.state.loading = true;
        self.state.failed = false;
        self.state.version += 1;
        self.deadline = Some(now + REQUEST_TIMEOUT);
        if self.detail_id != 0 {
            let id = self.detail_id;
            self.detail_id = 0;
            return Some(json!({
                "type": "announcements_list",
                "request_id": self.request_id,
                "detail_id": id,
                "revision": self.detail_revision,
            }));
        }
        Some(json!({
            "type": "announcements_list",
            "request_id": self.request_id,
            "summary_only": self.phase == Phase::Catalog,
            "offset": if self.phase == Phase::Catalog {
                self.pending_catalog.len()
            } else {
                self.pending_page_offset
            },
        }))
    }

    pub fn failed(&mut self, request_id: &str) {
        if request_id == self.request_id {
            self.fail();
        }
    }

    pub fn receive(&mut self, message: &Value) {
        let Some(request_id) = message.get("request_id").and_then(Value::as_str) else {
            return;
        };
        if request_id != self.request_id || self.request_id.is_empty() {
            return;
        }
        if message.get("pending_catalog").and_then(Value::as_bool) == Some(true) {
            self.request_id.clear();
            self.deadline = None;
            self.state.loading = true;
            self.state.failed = false;
            self.state.version += 1;
            return;
        }
        if message.get("body_ready").and_then(Value::as_bool) == Some(true) {
            self.page_bodies.clear();
            self.begin_catalog();
            return;
        }
        if message.get("error").is_some() {
            self.fail();
            return;
        }
        let summary = self.phase == Phase::Catalog;
        let limit: usize = if summary { 200 } else { 20 };
        let offset = integer(message, "offset", 0, i32::MAX as i64);
        let total = integer(message, "total", 0, i32::MAX as i64);
        let revision = integer(message, "catalog_revision", 0, i64::MAX);
        let summary_only = message.get("summary_only").and_then(Value::as_bool);
        let items = message.get("items").and_then(Value::as_array);
        let (Some(offset), Some(total), Some(revision), Some(items)) =
            (offset, total, revision, items)
        else {
            self.fail();
            return;
        };
        if summary_only != Some(summary) || items.len() > limit {
            self.fail();
            return;
        }
        let offset = offset as usize;
        let total = total as usize;
        if offset > total || items.len() != limit.min(total - offset) {
            self.fail();
            return;
        }
        let expected_revision = if summary {
            self.pending_revision
        } else {
            self.catalog_revision
        };
        if expected_revision >= 0 && expected_revision != revision {
            self.begin_catalog();
            return;
        }
        for item in items {
            if !item.is_object()
                || integer(item, "id", 1, i64::MAX).is_none()
                || integer(item, "revision", 1, i64::MAX).is_none()
            {
                self.fail();
                return;
            }
            if !summary {
                if integer(item, "updated_at", 1, 32_503_680_000).is_none() {
                    self.fail();
                    return;
                }
                for (key, maximum) in [("title", 240), ("body", 8000)] {
                    let Some(text) = item.get(key).and_then(Value::as_str) else {
                        self.fail();
                        return;
                    };
                    if text.len() > maximum {
                        self.fail();
                        return;
                    }
                }
                let id = item["id"].as_i64().unwrap_or_default();
                if self.catalog.get(&id) != Some(&item["revision"].as_i64().unwrap_or_default()) {
                    self.fail();
                    return;
                }
            }
        }
        self.request_id.clear();
        self.state.loading = false;
        if summary {
            if self.pending_revision < 0 {
                self.pending_revision = revision;
                self.pending_total = total;
            }
            if self.pending_total != total || offset != self.pending_catalog.len() {
                self.fail();
                return;
            }
            for item in items {
                let id = item["id"].as_i64().unwrap_or_default();
                let revision = item["revision"].as_i64().unwrap_or_default();
                if self.pending_catalog.insert(id, revision).is_some() {
                    self.fail();
                    return;
                }
            }
            if self.pending_catalog.len() < total {
                self.refresh = true;
                self.state.version += 1;
                return;
            }
            let local = message.get("local_catalog").and_then(Value::as_bool) == Some(true);
            if self.catalog_revision != revision || local != self.local_catalog {
                self.page_ids.clear();
                self.page_bodies.clear();
            }
            self.local_catalog = local;
            self.catalog = std::mem::take(&mut self.pending_catalog);
            self.catalog_revision = revision;
            // Prune expired records in memory; the next local action persists them.
            self.reads.retain(|id, _| self.catalog.contains_key(id));
            self.dismissed.retain(|id, _| self.catalog.contains_key(id));
        } else {
            if total != self.catalog.len() || offset != self.pending_page_offset {
                self.fail();
                return;
            }
            let mut unique = BTreeSet::new();
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                let id = item["id"].as_i64().unwrap_or_default();
                if !unique.insert(id) {
                    self.fail();
                    return;
                }
                ids.push(id);
            }
            self.page_ids.insert(offset, ids);
            self.page_bodies.insert(offset, items.clone());
        }
        self.rebuild_visible_items();
        self.state.failed = false;
        self.state.version += 1;
    }

    fn reset_for_scope(&mut self) {
        let version = self.state.version + 1;
        self.state = Snapshot {
            version,
            ..Snapshot::default()
        };
        self.catalog.clear();
        self.catalog_revision = -1;
        self.page_ids.clear();
        self.page_bodies.clear();
        self.visible_limit = VISIBLE_PAGE;
    }

    fn begin_catalog(&mut self) {
        self.detail_id = 0;
        self.pending_catalog.clear();
        self.pending_revision = -1;
        self.pending_total = 0;
        self.phase = Phase::Catalog;
        self.request_id.clear();
        self.state.loading = false;
        self.refresh = self.connected;
        self.state.version += 1;
    }

    fn update_reading_state(&mut self) {
        self.state.total = 0;
        self.state.unread = 0;
        for (id, revision) in &self.catalog {
            if self.is_dismissed(*id, *revision) {
                continue;
            }
            self.state.total += 1;
            if self.reads.get(id) != Some(revision) {
                self.state.unread += 1;
            }
        }
        for item in &mut self.state.items {
            let id = item["id"].as_i64().unwrap_or_default();
            let revision = item["revision"].as_i64().unwrap_or_default();
            let read = self.reads.get(&id) == Some(&revision);
            item["read"] = Value::Bool(read);
        }
    }

    fn is_dismissed(&self, id: i64, revision: i64) -> bool {
        self.dismissed.get(&id) == Some(&revision)
    }

    fn value_is_dismissed(&self, item: &Value) -> bool {
        self.is_dismissed(
            item["id"].as_i64().unwrap_or_default(),
            item["revision"].as_i64().unwrap_or_default(),
        )
    }

    fn rebuild_visible_items(&mut self) {
        self.update_reading_state();
        let wanted = self.visible_limit.min(self.state.total);
        let mut visible = Vec::new();
        let mut retained_pages = BTreeSet::new();
        let mut position = 0usize;
        self.phase = Phase::Page;
        self.refresh = false;
        let mut physical = 0usize;
        while wanted > 0 && physical < self.catalog.len() {
            let Some(ids) = self.page_ids.get(&physical) else {
                self.pending_page_offset = physical;
                self.refresh = self.connected;
                break;
            };
            let mut page_selection = BTreeSet::new();
            for id in ids {
                let Some(revision) = self.catalog.get(id) else {
                    continue;
                };
                if self.is_dismissed(*id, *revision) {
                    continue;
                }
                if position < wanted {
                    page_selection.insert(*id);
                }
                position += 1;
            }
            if page_selection.is_empty() {
                self.page_bodies.remove(&physical);
                physical += PAGE_SIZE;
                continue;
            }
            retained_pages.insert(physical);
            let Some(bodies) = self.page_bodies.get(&physical) else {
                self.pending_page_offset = physical;
                self.refresh = self.connected;
                break;
            };
            for item in bodies {
                let id = item["id"].as_i64().unwrap_or_default();
                if page_selection.contains(&id) {
                    visible.push(item.clone());
                }
            }
            if visible.len() == wanted {
                break;
            }
            physical += PAGE_SIZE;
        }
        if visible.len() == wanted {
            self.page_bodies
                .retain(|offset, _| retained_pages.contains(offset));
        }
        // A failed body fetch must not erase announcements already received.
        if visible.len() < wanted {
            let mut retained_ids: BTreeSet<i64> = visible
                .iter()
                .map(|item| item["id"].as_i64().unwrap_or_default())
                .collect();
            let previous = std::mem::take(&mut self.state.items);
            for item in previous {
                let id = item["id"].as_i64().unwrap_or_default();
                let revision = item["revision"].as_i64().unwrap_or_default();
                let Some(current) = self.catalog.get(&id) else {
                    continue;
                };
                if *current != revision
                    || self.is_dismissed(id, *current)
                    || !retained_ids.insert(id)
                {
                    continue;
                }
                visible.push(item);
                if visible.len() == wanted {
                    break;
                }
            }
        }
        self.state.items = visible;
        self.state.loaded = true;
        self.update_reading_state();
    }

    fn fail(&mut self) {
        self.request_id.clear();
        self.refresh = false;
        self.state.loading = false;
        self.state.failed = true;
        self.state.version += 1;
    }

    fn item_position(&self, id: i64, revision: i64) -> Option<usize> {
        self.state.items.iter().position(|item| {
            item["id"].as_i64() == Some(id) && item["revision"].as_i64() == Some(revision)
        })
    }

    fn string_field(&self, position: usize, key: &str) -> Option<&str> {
        self.state.items[position].get(key).and_then(Value::as_str)
    }

    fn bool_field(&self, position: usize, key: &str) -> Option<bool> {
        self.state.items[position].get(key).and_then(Value::as_bool)
    }

    fn load_local_state(&mut self) {
        self.reads.clear();
        self.dismissed.clear();
        let Ok(metadata) = std::fs::metadata(&self.read_file) else {
            return;
        };
        if metadata.len() > MAX_LOCAL_BYTES {
            return;
        }
        let Ok(bytes) = std::fs::read(&self.read_file) else {
            return;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let version = data.get("version").and_then(Value::as_i64);
        if data.get("scope").and_then(Value::as_str) != Some(self.scope.as_str())
            || !matches!(version, Some(1 | 2))
            || !data.get("reads").is_some_and(Value::is_object)
        {
            return;
        }
        self.reads = load_revisions(data.get("reads"));
        if let Some(dismissed) = data.get("dismissed") {
            self.dismissed = load_revisions(Some(dismissed));
        }
    }

    fn save_local_state(&self, reads: &BTreeMap<i64, i64>, dismissed: &BTreeMap<i64, i64>) -> bool {
        if self.read_file.as_os_str().is_empty()
            || std::fs::create_dir_all(&self.directory).is_err()
        {
            return false;
        }
        let payload = json!({
            "version": 2,
            "scope": self.scope,
            "reads": encode_revisions(reads),
            "dismissed": encode_revisions(dismissed),
        })
        .to_string();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let temporary = PathBuf::from(format!("{}.tmp-{stamp}", self.read_file.display()));
        if std::fs::write(&temporary, payload.as_bytes()).is_err() {
            let _ = std::fs::remove_file(&temporary);
            return false;
        }
        if std::fs::rename(&temporary, &self.read_file).is_err() {
            let _ = std::fs::remove_file(&temporary);
            return false;
        }
        true
    }

    pub fn read_file(&self) -> &Path {
        &self.read_file
    }
}

fn integer(object: &Value, key: &str, low: i64, high: i64) -> Option<i64> {
    let value = object.get(key)?.as_i64()?;
    (low..=high).contains(&value).then_some(value)
}

fn scope_filename(scope: &str) -> String {
    let digest = Sha256::digest(scope.as_bytes());
    let mut name = String::with_capacity(digest.len() * 2 + 5);
    for byte in digest {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".json");
    name
}

fn encode_revisions(records: &BTreeMap<i64, i64>) -> Map<String, Value> {
    let mut entries = Map::new();
    for (id, revision) in records {
        entries.insert(id.to_string(), json!(revision));
    }
    entries
}

fn load_revisions(entries: Option<&Value>) -> BTreeMap<i64, i64> {
    let mut records = BTreeMap::new();
    let Some(Value::Object(entries)) = entries else {
        return records;
    };
    for (key, value) in entries {
        let Ok(id) = key.parse::<i64>() else {
            continue;
        };
        let Some(revision) = value.as_i64() else {
            continue;
        };
        if id > 0 && revision > 0 {
            records.insert(id, revision);
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::AnnouncementInbox;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "cacrremote-announcements-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn item(id: i64, revision: i64, title: &str, body: &str) -> Value {
        json!({
            "id": id,
            "revision": revision,
            "updated_at": 1_760_000_000,
            "title": title,
            "body": body,
        })
    }

    fn inbox(directory: &PathBuf) -> AnnouncementInbox {
        let mut inbox = AnnouncementInbox::new();
        inbox.set_storage_directory(directory);
        inbox.configure("Signal.Example.COM.", 9099, "device-1");
        inbox
    }

    /// Runs catalog and page requests until the inbox is idle.
    fn drive(
        inbox: &mut AnnouncementInbox,
        now: Instant,
        catalog: &[(i64, i64)],
        bodies: &[Value],
    ) {
        let summary: Vec<Value> = catalog
            .iter()
            .map(|(id, revision)| json!({"id": id, "revision": revision}))
            .collect();
        // First summary request.
        let request = inbox.take_pending_request(now).unwrap();
        assert_eq!(request["summary_only"], true);
        assert_eq!(request["offset"], 0);
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": catalog.len(),
            "catalog_revision": 7,
            "summary_only": true,
            "items": summary,
        }));
        // Page request.
        let request = inbox.take_pending_request(now).unwrap();
        assert_eq!(request["summary_only"], false);
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": catalog.len(),
            "catalog_revision": 7,
            "summary_only": false,
            "items": bodies,
        }));
    }

    #[test]
    fn catalog_and_page_requests_fill_the_inbox() {
        let directory = directory("flow");
        let mut inbox = inbox(&directory);
        inbox.set_connected(true);
        // The connection change queued a fresh catalog request.
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        assert_eq!(request["summary_only"], true);
        let request_id = request["request_id"].as_str().unwrap().to_string();
        let catalog = [(1, 1), (2, 1), (3, 1)];
        let summary: Vec<Value> = catalog
            .iter()
            .map(|(id, revision)| json!({"id": id, "revision": revision}))
            .collect();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 3,
            "catalog_revision": 7,
            "summary_only": true,
            "items": summary,
        }));
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        assert_eq!(request["summary_only"], false);
        assert_eq!(request["offset"], 0);
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 3,
            "catalog_revision": 7,
            "summary_only": false,
            "items": [
                item(1, 1, "one", "body one"),
                item(2, 1, "two", "body two"),
                item(3, 1, "three", ""),
            ],
        }));
        let snapshot = inbox.get();
        assert_eq!(snapshot.total, 3);
        assert_eq!(snapshot.unread, 3);
        assert_eq!(snapshot.items.len(), 3);
        assert_eq!(snapshot.items[0]["read"], false);
        assert!(snapshot.loaded);
        assert!(!snapshot.loading);
        assert!(inbox.take_pending_request(Instant::now()).is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn read_read_all_and_dismiss_persist_across_restarts() {
        let directory = directory("state");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        drive(
            &mut inbox,
            Instant::now(),
            &[(1, 1), (2, 1)],
            &[item(1, 1, "one", "body one"), item(2, 1, "two", "body two")],
        );
        assert!(inbox.read(1, 1));
        assert_eq!(inbox.get().unread, 1);
        assert!(inbox.read_all());
        assert_eq!(inbox.get().unread, 0);
        assert!(inbox.dismiss(2, 1));
        assert_eq!(inbox.get().total, 1);
        assert!(!inbox.dismiss(99, 1));

        // A new instance for the same scope loads the saved reads/dismissals.
        let mut restarted = self::inbox(&directory);
        restarted.set_connected(true);
        let request = restarted.take_pending_request(Instant::now()).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        restarted.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 2,
            "catalog_revision": 7,
            "summary_only": true,
            "items": [{"id": 1, "revision": 1}, {"id": 2, "revision": 1}],
        }));
        let request = restarted.take_pending_request(Instant::now()).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        restarted.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 2,
            "catalog_revision": 7,
            "summary_only": false,
            "items": [item(1, 1, "one", "body one"), item(2, 1, "two", "body two")],
        }));
        let snapshot = restarted.get();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.unread, 0);
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0]["id"], 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn reading_an_announcement_without_a_body_requests_the_detail() {
        let directory = directory("detail");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        drive(
            &mut inbox,
            Instant::now(),
            &[(1, 1)],
            &[item(1, 1, "one", "")],
        );
        assert!(inbox.read(1, 1));
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        assert_eq!(request["detail_id"], 1);
        assert_eq!(request["revision"], 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn summaries_span_multiple_requests_until_total_is_reached() {
        let directory = directory("paged");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        let first = inbox.take_pending_request(Instant::now()).unwrap();
        let request_id = first["request_id"].as_str().unwrap().to_string();
        // A summary page is up to 200 entries; total 201 needs a second one.
        let items: Vec<Value> = (1..=200)
            .map(|id| json!({"id": id, "revision": 1}))
            .collect();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 201,
            "catalog_revision": 3,
            "summary_only": true,
            "items": items,
        }));
        let second = inbox.take_pending_request(Instant::now()).unwrap();
        assert_eq!(second["summary_only"], true);
        assert_eq!(second["offset"], 200);
        let request_id = second["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 200,
            "total": 201,
            "catalog_revision": 3,
            "summary_only": true,
            "items": [{"id": 201, "revision": 1}],
        }));
        let page = inbox.take_pending_request(Instant::now()).unwrap();
        assert_eq!(page["summary_only"], false);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn protocol_violations_fail_the_request() {
        let directory = directory("invalid");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        // Item count must be min(limit, total - offset).
        inbox.receive(&json!({
            "request_id": request_id,
            "offset": 0,
            "total": 2,
            "catalog_revision": 3,
            "summary_only": true,
            "items": [{"id": 1, "revision": 1}],
        }));
        assert!(inbox.get().failed);
        assert!(!inbox.get().loading);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn body_ready_and_errors_restart_or_fail() {
        let directory = directory("signals");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({"request_id": request_id, "error": "boom"}));
        assert!(inbox.get().failed);

        inbox.refresh(false);
        let request = inbox.take_pending_request(Instant::now()).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({"request_id": request_id, "body_ready": true}));
        assert!(!inbox.get().failed);
        assert!(inbox.take_pending_request(Instant::now()).is_some());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn pending_catalog_keeps_loading_without_a_deadline() {
        let directory = directory("timeout");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        let now = Instant::now();
        let request = inbox.take_pending_request(now).unwrap();
        let request_id = request["request_id"].as_str().unwrap().to_string();
        inbox.receive(&json!({"request_id": request_id, "pending_catalog": true}));
        assert!(inbox.get().loading);
        // The server acknowledged and will push the catalog; there is no deadline.
        assert!(inbox
            .take_pending_request(now + Duration::from_secs(13))
            .is_none());
        assert!(!inbox.get().failed);
        assert!(inbox.get().loading);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn an_unanswered_request_fails_after_twelve_seconds() {
        let directory = directory("deadline");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        let now = Instant::now();
        let _ = inbox.take_pending_request(now).unwrap();
        assert!(inbox
            .take_pending_request(now + Duration::from_secs(12))
            .is_none());
        let snapshot = inbox.get();
        assert!(snapshot.failed);
        assert!(!snapshot.loading);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn corrupt_local_state_is_ignored() {
        let directory = directory("corrupt");
        let mut inbox = self::inbox(&directory);
        inbox.set_connected(true);
        drive(
            &mut inbox,
            Instant::now(),
            &[(1, 1)],
            &[item(1, 1, "one", "body")],
        );
        std::fs::write(inbox.read_file(), "not json").unwrap();
        let mut restarted = self::inbox(&directory);
        restarted.set_connected(true);
        assert_eq!(restarted.get().unread, 0);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
