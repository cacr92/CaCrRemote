//! Desktop UI automation, from `apps/desktop/src/common/desktop_automation.*`.
//!
//! Remote automation requests operate on a bounded, connection-scoped snapshot
//! of the desktop UI. Element references stay valid for 30 seconds and are
//! erased by the first mutation, so every action is followed by a fresh
//! inspection. Platform providers are injected; this module owns the protocol.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

pub const SNAPSHOT_TTL: Duration = Duration::from_secs(30);
pub const MAX_SNAPSHOTS: usize = 8;
pub const MAX_ELEMENTS: usize = 128;
pub const MAX_SNAPSHOT_BYTES: usize = 48_000;
pub const MAX_ARGUMENT_BYTES: usize = 4096;
pub const MAX_VALUE_BYTES: usize = 16_384;

pub type Perform = Box<dyn FnMut(&str, &str) -> Result<Value, String>>;
pub type Inspect = Box<dyn FnMut(i32, i32) -> Result<Snapshot, String>>;

pub struct DesktopItem {
    pub data: Value,
    pub perform: Option<Perform>,
    pub inspect: Option<Inspect>,
}

impl Default for DesktopItem {
    fn default() -> Self {
        Self {
            data: Value::Object(Map::new()),
            perform: None,
            inspect: None,
        }
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub items: Vec<DesktopItem>,
    pub truncated: bool,
}

/// Native UI access for one platform. Every call runs on the desktop UI thread.
pub trait DesktopProvider {
    fn capabilities(&self) -> Value;
    fn windows(&self) -> Result<Snapshot, String>;
    fn tree(&self, pid: i32, limit: i32, depth: i32) -> Result<Snapshot, String>;
    fn launch(&self, application: &str) -> Result<Value, String>;
    fn open_url(&self, url: &str) -> Result<Value, String>;
}

/// Sanitizes UI text bound for a remote peer: truncate on a UTF-8 boundary,
/// replace control characters except newline, and substitute invalid UTF-8.
pub fn desktop_text(text: &[u8], limit: usize) -> String {
    let mut limit = limit.min(text.len());
    if text.len() > limit {
        while limit > 0 && text[limit] & 0xc0 == 0x80 {
            limit -= 1;
        }
    }
    let sanitized: Vec<u8> = text[..limit]
        .iter()
        .map(|&byte| {
            if byte < 32 && byte != b'\n' {
                b' '
            } else {
                byte
            }
        })
        .collect();
    String::from_utf8_lossy(&sanitized).into_owned()
}

struct StoredSnapshot {
    id: String,
    owner: String,
    expires: Instant,
    content: Snapshot,
}

pub struct DesktopAutomation {
    snapshots: VecDeque<StoredSnapshot>,
    sequence: u64,
}

impl Default for DesktopAutomation {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopAutomation {
    pub fn new() -> Self {
        Self {
            snapshots: VecDeque::new(),
            sequence: 0,
        }
    }

    pub fn execute(
        &mut self,
        provider: &dyn DesktopProvider,
        owner: &str,
        request: &Value,
    ) -> Result<Value, String> {
        self.execute_at(provider, owner, request, Instant::now())
    }

    pub fn execute_at(
        &mut self,
        provider: &dyn DesktopProvider,
        owner: &str,
        request: &Value,
        now: Instant,
    ) -> Result<Value, String> {
        while self
            .snapshots
            .front()
            .is_some_and(|snapshot| snapshot.expires <= now)
        {
            self.snapshots.pop_front();
        }
        let operation = request
            .get("operation")
            .and_then(Value::as_str)
            .ok_or("INVALID_ARGUMENT")?;

        if operation == "capabilities" {
            return Ok(provider.capabilities());
        }
        if operation == "launch" || operation == "open_url" {
            let field = if operation == "launch" {
                "application"
            } else {
                "url"
            };
            let value = request
                .get(field)
                .and_then(Value::as_str)
                .ok_or("INVALID_ARGUMENT")?;
            if value.is_empty()
                || value.len() > MAX_ARGUMENT_BYTES
                || value.contains(['\r', '\n', '\0'])
            {
                return Err("INVALID_ARGUMENT".into());
            }
            if operation == "launch" {
                return provider.launch(value);
            }
            if !value.starts_with("https://") && !value.starts_with("http://") {
                return Err("INVALID_URL".into());
            }
            return provider.open_url(value);
        }

        let element_index = match request.get("element_id") {
            None => None,
            Some(value) => Some(value.as_i64().ok_or("INVALID_ARGUMENT")?),
        };
        let found = self.find_snapshot(owner, request);
        if request.get("snapshot_id").is_some() && found.is_none() {
            return Err("STALE_UI_SNAPSHOT".into());
        }
        if operation == "windows" || operation == "tree" {
            let limit = match request.get("max_nodes") {
                None => 128,
                Some(value) => value.as_i64().ok_or("INVALID_ARGUMENT")?,
            };
            let depth = match request.get("max_depth") {
                None => 8,
                Some(value) => value.as_i64().ok_or("INVALID_ARGUMENT")?,
            };
            let pid = match request.get("pid") {
                None => 0,
                Some(value) => value.as_i64().ok_or("INVALID_ARGUMENT")?,
            };
            if !(1..=128).contains(&limit) || !(0..=16).contains(&depth) || pid < 0 {
                return Err("INVALID_ARGUMENT".into());
            }
            let mut content = if operation == "windows" {
                provider.windows()?
            } else if operation == "tree" && found.is_some() {
                let Some(snapshot) = found else {
                    return Err("INVALID_ELEMENT".into());
                };
                let Some(element) = element_index else {
                    return Err("INVALID_ARGUMENT".into());
                };
                let element = self
                    .checked_element(snapshot, element)
                    .ok_or("INVALID_ELEMENT")?;
                let item = &mut self.snapshots[snapshot].content.items[element];
                let Some(inspect) = item.inspect.as_mut() else {
                    return Err("UNSUPPORTED_OPERATION".into());
                };
                inspect(limit as i32, depth as i32)?
            } else {
                provider.tree(pid as i32, limit as i32, depth as i32)?
            };
            return self.publish(owner, &mut content, now);
        }

        if !matches!(operation, "activate" | "press" | "focus" | "set_value") {
            return Err("UNSUPPORTED_OPERATION".into());
        }
        let Some(snapshot) = found else {
            return Err("INVALID_ELEMENT".into());
        };
        let Some(element) = element_index else {
            return Err("INVALID_ARGUMENT".into());
        };
        let element = self
            .checked_element(snapshot, element)
            .ok_or("INVALID_ELEMENT")?;
        let value = match request.get("value") {
            None => "",
            Some(value) => value.as_str().ok_or("INVALID_ARGUMENT")?,
        };
        if value.len() > MAX_VALUE_BYTES || value.contains('\0') {
            return Err("INVALID_ARGUMENT".into());
        }
        let item = &self.snapshots[snapshot].content.items[element];
        if item.data.get("secure").and_then(Value::as_bool) == Some(true) {
            return Err("SECURE_ELEMENT".into());
        }
        if item.perform.is_none() {
            return Err("INVALID_ELEMENT".into());
        }
        let stored = self.snapshots.remove(snapshot).ok_or("STALE_UI_SNAPSHOT")?;
        let mut item = stored
            .content
            .items
            .into_iter()
            .nth(element)
            .ok_or("INVALID_ELEMENT")?;
        let Some(mut perform) = item.perform.take() else {
            return Err("INVALID_ELEMENT".into());
        };
        perform(operation, value)
    }

    /// Index of the snapshot named by `snapshot_id`, if the owner matches.
    fn find_snapshot(&self, owner: &str, request: &Value) -> Option<usize> {
        let id = request.get("snapshot_id")?.as_str()?;
        self.snapshots
            .iter()
            .position(|snapshot| snapshot.id == id && snapshot.owner == owner)
    }

    fn checked_element(&self, snapshot: usize, element: i64) -> Option<usize> {
        if element < 0 {
            return None;
        }
        let element = element as usize;
        (element < self.snapshots[snapshot].content.items.len()).then_some(element)
    }

    /// Builds the response, re-indexes elements, and keeps at most eight
    /// snapshots. The snapshot stores the full item data so a later action can
    /// refer back to it by element index.
    fn publish(
        &mut self,
        owner: &str,
        content: &mut Snapshot,
        now: Instant,
    ) -> Result<Value, String> {
        let mut elements = Vec::new();
        let mut bytes = 0usize;
        for index in 0..content.items.len() {
            let value = match &mut content.items[index].data {
                Value::Object(data) => {
                    data.insert("element_id".into(), json!(index));
                    Value::Object(data.clone())
                }
                other => other.clone(),
            };
            bytes += value.to_string().len();
            if bytes > MAX_SNAPSHOT_BYTES || index >= MAX_ELEMENTS {
                content.truncated = true;
                content.items.truncate(index);
                break;
            }
            elements.push(value);
        }
        self.sequence += 1;
        let id = format!("ui_{}", self.sequence);
        if self.snapshots.len() >= MAX_SNAPSHOTS {
            self.snapshots.pop_front();
        }
        let truncated = content.truncated;
        self.snapshots.push_back(StoredSnapshot {
            id: id.clone(),
            owner: owner.to_string(),
            expires: now + SNAPSHOT_TTL,
            content: std::mem::take(content),
        });
        Ok(json!({
            "snapshot_id": id,
            "expires_in_ms": SNAPSHOT_TTL.as_millis() as u64,
            "elements": elements,
            "truncated": truncated,
            "coordinate_space": "desktop_native",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture;

    impl DesktopProvider for Fixture {
        fn capabilities(&self) -> Value {
            json!({"available": true})
        }

        fn windows(&self) -> Result<Snapshot, String> {
            Ok(Snapshot {
                items: vec![
                    DesktopItem {
                        data: json!({"role": "window", "title": "A"}),
                        ..Default::default()
                    },
                    DesktopItem {
                        data: json!({"role": "window", "title": "B"}),
                        perform: Some(Box::new(|operation, value| {
                            Ok(json!({"performed": operation, "value": value}))
                        })),
                        ..Default::default()
                    },
                ],
                truncated: false,
            })
        }

        fn tree(&self, pid: i32, limit: i32, depth: i32) -> Result<Snapshot, String> {
            Ok(Snapshot {
                items: vec![DesktopItem {
                    data: json!({"pid": pid, "limit": limit, "depth": depth}),
                    ..Default::default()
                }],
                truncated: false,
            })
        }

        fn launch(&self, application: &str) -> Result<Value, String> {
            Ok(json!({"launched": application}))
        }

        fn open_url(&self, url: &str) -> Result<Value, String> {
            Ok(json!({"opened": url}))
        }
    }

    fn request(value: Value) -> Value {
        value
    }

    #[test]
    fn desktop_text_truncates_on_a_boundary_and_replaces_controls() {
        assert_eq!(desktop_text(b"abc", 8), "abc");
        assert_eq!(desktop_text(b"a\x01b\nc", 8), "a b\nc");
        assert_eq!(desktop_text("é".as_bytes(), 1), "");
        assert_eq!(desktop_text("aéb".as_bytes(), 2), "a");
        assert_eq!(desktop_text(b"a\xffb", 8), "a\u{fffd}b");
    }

    #[test]
    fn capabilities_launch_and_url_validation() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        assert_eq!(
            automation
                .execute(
                    &fixture,
                    "owner",
                    &request(json!({"operation": "capabilities"}))
                )
                .unwrap(),
            json!({"available": true})
        );
        assert_eq!(
            automation
                .execute(
                    &fixture,
                    "owner",
                    &request(json!({"operation": "launch", "application": "App"}))
                )
                .unwrap(),
            json!({"launched": "App"})
        );
        assert_eq!(
            automation
                .execute(
                    &fixture,
                    "owner",
                    &request(json!({"operation": "open_url", "url": "https://example.com"}))
                )
                .unwrap(),
            json!({"opened": "https://example.com"})
        );
        for bad in [
            json!({"operation": "open_url", "url": "file:///etc/passwd"}),
            json!({"operation": "launch", "application": ""}),
            json!({"operation": "launch", "application": "a\rb"}),
            json!({"operation": "launch"}),
            json!({"operation": "nope"}),
        ] {
            assert!(
                automation.execute(&fixture, "owner", &bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn windows_snapshot_reindexes_and_actions_erase_it() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        let response = automation
            .execute(&fixture, "owner", &request(json!({"operation": "windows"})))
            .unwrap();
        assert_eq!(response["snapshot_id"], "ui_1");
        assert_eq!(response["expires_in_ms"], 30000);
        assert_eq!(response["coordinate_space"], "desktop_native");
        assert_eq!(response["elements"][0]["element_id"], 0);
        assert_eq!(response["elements"][1]["element_id"], 1);

        let action = json!({
            "operation": "activate",
            "snapshot_id": "ui_1",
            "element_id": 1,
            "value": "go"
        });
        assert_eq!(
            automation.execute(&fixture, "owner", &action).unwrap(),
            json!({"performed": "activate", "value": "go"})
        );
        // A mutation consumes the snapshot.
        assert_eq!(
            automation.execute(&fixture, "owner", &action).unwrap_err(),
            "STALE_UI_SNAPSHOT"
        );
    }

    #[test]
    fn snapshot_ids_are_scoped_to_their_owner() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        automation
            .execute(&fixture, "owner", &request(json!({"operation": "windows"})))
            .unwrap();
        assert_eq!(
            automation
                .execute(
                    &fixture,
                    "other",
                    &request(json!({
                        "operation": "activate",
                        "snapshot_id": "ui_1",
                        "element_id": 1
                    }))
                )
                .unwrap_err(),
            "STALE_UI_SNAPSHOT"
        );
    }

    #[test]
    fn element_bounds_secure_items_and_missing_handlers_are_checked() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        let response = automation
            .execute(&fixture, "owner", &request(json!({"operation": "windows"})))
            .unwrap();
        let id = response["snapshot_id"].as_str().unwrap().to_string();

        for (element, expected) in [(5, "INVALID_ELEMENT"), (-1, "INVALID_ELEMENT")] {
            assert_eq!(
                automation
                    .execute(
                        &fixture,
                        "owner",
                        &request(json!({
                            "operation": "press",
                            "snapshot_id": id,
                            "element_id": element
                        }))
                    )
                    .unwrap_err(),
                expected
            );
        }
        // The first window has no perform handler.
        assert_eq!(
            automation
                .execute(
                    &fixture,
                    "owner",
                    &request(json!({
                        "operation": "focus",
                        "snapshot_id": id,
                        "element_id": 0
                    }))
                )
                .unwrap_err(),
            "INVALID_ELEMENT"
        );
    }

    #[test]
    fn tree_validation_and_inspection_through_a_snapshot() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        let tree = automation
            .execute(
                &fixture,
                "owner",
                &request(json!({"operation": "tree", "pid": 7, "max_nodes": 4, "max_depth": 2})),
            )
            .unwrap();
        assert_eq!(tree["elements"][0]["pid"], 7);
        assert_eq!(tree["elements"][0]["limit"], 4);
        assert_eq!(tree["elements"][0]["depth"], 2);

        for bad in [
            json!({"operation": "windows", "max_nodes": 0}),
            json!({"operation": "windows", "max_nodes": 129}),
            json!({"operation": "windows", "max_depth": 17}),
            json!({"operation": "tree", "pid": -1}),
        ] {
            assert_eq!(
                automation.execute(&fixture, "owner", &bad).unwrap_err(),
                "INVALID_ARGUMENT"
            );
        }
    }

    #[test]
    fn expired_and_evicted_snapshots_are_unusable() {
        let mut automation = DesktopAutomation::new();
        let fixture = Fixture;
        let start = Instant::now();
        let first = automation
            .execute_at(
                &fixture,
                "owner",
                &request(json!({"operation": "windows"})),
                start,
            )
            .unwrap();
        // Expiry is checked when the next request runs.
        let later = start + SNAPSHOT_TTL + Duration::from_millis(1);
        assert_eq!(
            automation
                .execute_at(
                    &fixture,
                    "owner",
                    &request(json!({
                        "operation": "activate",
                        "snapshot_id": first["snapshot_id"],
                        "element_id": 1
                    })),
                    later
                )
                .unwrap_err(),
            "STALE_UI_SNAPSHOT"
        );

        // Only the newest eight snapshots survive; one more evicts ui_2.
        for _ in 0..MAX_SNAPSHOTS + 1 {
            automation
                .execute_at(
                    &fixture,
                    "owner",
                    &request(json!({"operation": "windows"})),
                    later,
                )
                .unwrap();
        }
        assert_eq!(
            automation
                .execute_at(
                    &fixture,
                    "owner",
                    &request(json!({
                        "operation": "press",
                        "snapshot_id": format!("ui_{}", 2),
                        "element_id": 1
                    })),
                    later
                )
                .unwrap_err(),
            "STALE_UI_SNAPSHOT"
        );
    }

    #[test]
    fn snapshots_truncate_to_the_byte_and_element_budgets() {
        let mut automation = DesktopAutomation::new();
        let many = Snapshot {
            items: (0..MAX_ELEMENTS + 10)
                .map(|index| DesktopItem {
                    data: json!({"index": index}),
                    ..Default::default()
                })
                .collect(),
            truncated: false,
        };
        let mut content = many;
        let response = automation
            .publish("owner", &mut content, Instant::now())
            .unwrap();
        assert_eq!(response["truncated"], true);
        assert_eq!(response["elements"].as_array().unwrap().len(), MAX_ELEMENTS);
    }
}
