//! DeskHub device-wall workspace, from
//! `apps/desktop/src/gui/features/gallery/gallery_workspace.h`.
//!
//! The file holds group assignments, wall enrollment, card order and the
//! persisted stream presets. It never holds credentials: LAN passwords and
//! fingerprints stay with the recent-connection history.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::gallery::{register_lan_endpoint, write_atomically, StreamSettings};
use crate::recent_connection_ids::is_lan_record_id;

/// One group assignment for a device. A device may appear once per group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub group: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupNameError {
    Ok,
    Empty,
    TooLong,
    Reserved,
    NotFound,
    Duplicate,
}

pub const MAX_GROUP_NAME_LENGTH: usize = 64;

/// The persisted device wall: memberships, groups, order and stream presets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub members: Vec<Member>,
    pub groups: Vec<String>,
    pub selected: BTreeSet<String>,
    pub page: i32,
    pub capacity: i32,
    pub stream_settings: StreamSettings,
    /// Dialable endpoints only; passwords and fingerprints belong to history.
    pub lan_endpoints: BTreeMap<String, String>,
    wall_ids: BTreeSet<String>,
    device_order: Vec<String>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            groups: Vec::new(),
            selected: BTreeSet::new(),
            page: 0,
            capacity: 6,
            stream_settings: StreamSettings::default(),
            lan_endpoints: BTreeMap::new(),
            wall_ids: BTreeSet::new(),
            device_order: Vec::new(),
        }
    }
}

impl Workspace {
    pub fn new() -> Self {
        Self::default()
    }

    /// Strips ASCII whitespace, U+3000 and converts full-width digits.
    pub fn normalize_id(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut result = String::with_capacity(input.len());
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b' ' || byte == b'\t' || byte == b'\r' || byte == b'\n' {
                index += 1;
                continue;
            }
            if index + 2 < bytes.len()
                && byte == 0xEF
                && bytes[index + 1] == 0xBC
                && (0x90..=0x99).contains(&bytes[index + 2])
            {
                result.push(char::from(b'0' + bytes[index + 2] - 0x90));
                index += 3;
                continue;
            }
            if input[index..].starts_with('\u{3000}') {
                index += '\u{3000}'.len_utf8();
                continue;
            }
            let ch = input[index..].chars().next().unwrap_or('\u{FFFD}');
            result.push(ch);
            index += ch.len_utf8();
        }
        result
    }

    /// A nine-digit CaCrRemote remote id.
    pub fn valid_id(id: &str) -> bool {
        id.len() == 9 && id.bytes().all(|byte| byte.is_ascii_digit())
    }

    pub fn valid_member_id(id: &str) -> bool {
        Self::valid_id(id) || is_lan_record_id(id)
    }

    /// Registers a dialable LAN endpoint and returns its history key.
    pub fn register_endpoint(&mut self, input: &str) -> Result<String, String> {
        register_lan_endpoint(&mut self.lan_endpoints, input)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.wall_ids.contains(id)
    }

    pub fn add(&mut self, id: &str, group: &str) -> bool {
        if !Self::valid_id(id) && !self.lan_endpoints.contains_key(id) {
            return false;
        }
        let joined = self.wall_ids.insert(id.to_string());
        // A device grouped earlier in history joins at the end when explicitly
        // added, while retaining its existing group assignments.
        if joined {
            self.members.sort_by_key(|member| member.id == id);
        }
        if group.is_empty() && self.has_assignments(id) {
            return joined;
        }
        self.add_assignment(id, group) || joined
    }

    /// Wall ids in display order, optionally filtered to one group.
    pub fn ids(&self, group: &str) -> Vec<String> {
        let mut ids = Vec::new();
        let mut seen = BTreeSet::new();
        for member in &self.members {
            if self.wall_ids.contains(&member.id)
                && (group.is_empty() || member.group == group)
                && seen.insert(member.id.clone())
            {
                ids.push(member.id.clone());
            }
        }
        self.order_ids(ids)
    }

    /// Order is independent of membership, group assignments and live
    /// sessions.
    pub fn order_ids(&self, ids: Vec<String>) -> Vec<String> {
        if self.device_order.is_empty() {
            return ids;
        }
        let mut remaining: BTreeSet<String> = ids.iter().cloned().collect();
        let mut ordered = Vec::with_capacity(ids.len());
        for id in &self.device_order {
            if remaining.remove(id) {
                ordered.push(id.clone());
            }
        }
        for id in ids {
            if remaining.remove(&id) {
                ordered.push(id);
            }
        }
        ordered
    }

    pub fn swap_positions(&mut self, source: &str, target: &str, visible_ids: &[String]) -> bool {
        if source == target
            || !Self::valid_member_id(source)
            || !Self::valid_member_id(target)
            || !visible_ids.iter().any(|id| id == source)
            || !visible_ids.iter().any(|id| id == target)
        {
            return false;
        }
        let mut ordered = self.device_order.clone();
        let mut known: BTreeSet<String> = ordered.iter().cloned().collect();
        // Include hidden groups before applying a swap in a filtered view.
        for id in self.ids("") {
            if known.insert(id.clone()) {
                ordered.push(id);
            }
        }
        // Active-only devices can be arranged without enrolling them in the
        // wall.
        for id in visible_ids {
            if Self::valid_member_id(id) && known.insert(id.clone()) {
                ordered.push(id.clone());
            }
        }
        let source_index = ordered.iter().position(|id| id == source);
        let target_index = ordered.iter().position(|id| id == target);
        if let (Some(source_index), Some(target_index)) = (source_index, target_index) {
            ordered.swap(source_index, target_index);
        }
        self.device_order = ordered;
        true
    }

    /// History filtering uses group assignments, independently of wall
    /// enrollment. `None` means all devices; `Some("")` means no named group.
    pub fn matches_group(&self, id: &str, group: Option<&str>) -> bool {
        match group {
            None => true,
            Some("") => !self
                .members
                .iter()
                .any(|member| member.id == id && !member.group.is_empty()),
            Some(group) => self
                .members
                .iter()
                .any(|member| member.id == id && member.group == group),
        }
    }

    pub fn add_many(&mut self, ids: &[String], group: &str) -> usize {
        let mut added = 0;
        for id in ids {
            // Without a target group, an existing membership already puts the
            // device on the wall. An explicit group may reuse that same
            // device/session.
            if group.is_empty() && self.wall_ids.contains(id) {
                continue;
            }
            if self.add(id, group) {
                added += 1;
            }
        }
        added
    }

    /// Replaces the group assignments of one device without changing wall
    /// enrollment. Devices already on the wall keep their card position.
    pub fn set_groups(&mut self, id: &str, names: &[String]) -> bool {
        if !Self::valid_member_id(id) {
            return false;
        }
        let mut replacements = Vec::new();
        let mut seen = BTreeSet::new();
        for name in names {
            if !name.is_empty() && seen.insert(name.clone()) {
                replacements.push(Member {
                    id: id.to_string(),
                    group: name.clone(),
                });
            }
        }
        if replacements.is_empty() {
            replacements.push(Member {
                id: id.to_string(),
                group: String::new(),
            });
        }
        let mut updated = Vec::with_capacity(self.members.len() + replacements.len());
        let mut inserted = false;
        for member in &self.members {
            if member.id != id {
                updated.push(member.clone());
            } else if !inserted {
                updated.extend(replacements.iter().cloned());
                inserted = true;
            }
        }
        if !inserted {
            updated.extend(replacements.iter().cloned());
        }
        self.members = updated;
        for member in &replacements {
            if !member.group.is_empty() && !self.groups.contains(&member.group) {
                self.groups.push(member.group.clone());
            }
        }
        self.prune_groups();
        true
    }

    pub fn has_assignments(&self, id: &str) -> bool {
        self.members.iter().any(|member| member.id == id)
    }

    pub fn trim_group_name(input: &str) -> String {
        input
            .trim_matches(|ch: char| is_group_space(ch))
            .to_string()
    }

    pub fn group_name_length(name: &str) -> usize {
        name.chars().count()
    }

    pub fn has_control_characters(name: &str) -> bool {
        name.chars().any(|ch| ch < '\u{20}' || ch == '\u{7F}')
    }

    pub fn is_reserved_group_name(name: &str, extra_reserved: &[String]) -> bool {
        if matches!(name, "全部设备" | "未分组" | "All devices" | "Ungrouped") {
            return true;
        }
        extra_reserved
            .iter()
            .any(|reserved| !reserved.is_empty() && name == reserved)
    }

    pub fn validate_group_name(
        &self,
        candidate: &str,
        extra_reserved: &[String],
    ) -> GroupNameError {
        let trimmed = Self::trim_group_name(candidate);
        if trimmed.is_empty() || Self::has_control_characters(&trimmed) {
            return GroupNameError::Empty;
        }
        if Self::group_name_length(&trimmed) > MAX_GROUP_NAME_LENGTH {
            return GroupNameError::TooLong;
        }
        if Self::is_reserved_group_name(&trimmed, extra_reserved) {
            return GroupNameError::Reserved;
        }
        GroupNameError::Ok
    }

    pub fn has_group(&self, name: &str) -> bool {
        self.groups.iter().any(|group| group == name)
    }

    /// Reuses persisted names verbatim, including names older clients
    /// accepted.
    pub fn resolve_assignment_group(
        &self,
        name: &mut String,
        extra_reserved: &[String],
    ) -> GroupNameError {
        if name.is_empty() || self.has_group(name) {
            return GroupNameError::Ok;
        }
        *name = Self::trim_group_name(name);
        if self.has_group(name) {
            return GroupNameError::Ok;
        }
        self.validate_group_name(name, extra_reserved)
    }

    pub fn validate_rename_group(
        &self,
        old_name: &str,
        new_name: &str,
        extra_reserved: &[String],
    ) -> GroupNameError {
        if old_name.is_empty() || !self.has_group(old_name) {
            return GroupNameError::NotFound;
        }
        let error = self.validate_group_name(new_name, extra_reserved);
        if error != GroupNameError::Ok {
            return error;
        }
        let trimmed = Self::trim_group_name(new_name);
        if trimmed != old_name && self.has_group(&trimmed) {
            return GroupNameError::Duplicate;
        }
        GroupNameError::Ok
    }

    pub fn rename_group(&mut self, old_name: &str, new_name: &str) -> bool {
        if self.validate_rename_group(old_name, new_name, &[]) != GroupNameError::Ok {
            return false;
        }
        let trimmed = Self::trim_group_name(new_name);
        if trimmed == old_name {
            return true;
        }
        if let Some(group) = self.groups.iter_mut().find(|group| *group == old_name) {
            *group = trimmed.clone();
        }
        let mut updated = Vec::with_capacity(self.members.len());
        let mut seen_renamed = BTreeSet::new();
        for mut member in std::mem::take(&mut self.members) {
            if member.group == old_name {
                member.group = trimmed.clone();
            }
            if member.group == trimmed && !seen_renamed.insert(member.id.clone()) {
                continue;
            }
            updated.push(member);
        }
        self.members = updated;
        true
    }

    pub fn delete_group(&mut self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let Some(index) = self.groups.iter().position(|group| group == name) else {
            return false;
        };
        self.groups.remove(index);
        // The first assignment determines the default wall order. Keep its
        // slot even if the device's remaining named assignments occur further
        // down.
        let mut remaining = Vec::with_capacity(self.members.len());
        let mut seen = BTreeSet::new();
        let mut empty_assignments = BTreeSet::new();
        for mut member in std::mem::take(&mut self.members) {
            let first = seen.insert(member.id.clone());
            if member.group == name {
                if !first {
                    continue;
                }
                member.group.clear();
            }
            if member.group.is_empty() && !empty_assignments.insert(member.id.clone()) {
                continue;
            }
            remaining.push(member);
        }
        self.members = remaining;
        true
    }

    pub fn forget(&mut self, id: &str) {
        self.remove(id, "");
        self.members.retain(|member| member.id != id);
        self.prune_groups();
    }

    pub fn remove(&mut self, id: &str, group: &str) {
        if group.is_empty() {
            // Removing from the wall leaves history's group assignments
            // intact.
            self.wall_ids.remove(id);
            self.lan_endpoints.remove(id);
            self.device_order.retain(|entry| entry != id);
        } else if self.matches_group(id, Some(group)) {
            // Removing the last named group leaves an ungrouped wall member.
            let remaining: Vec<String> = self
                .members
                .iter()
                .filter(|member| member.id == id && member.group != group)
                .map(|member| member.group.clone())
                .collect();
            self.set_groups(id, &remaining);
        }
        self.selected.remove(id);
    }

    pub fn resize_page(&mut self, new_capacity: i32, count: i32) {
        let first = self.page * self.capacity;
        self.capacity = new_capacity.max(1);
        let last_page = ((count - 1) / self.capacity).max(0);
        self.page = (first / self.capacity).clamp(0, last_page);
    }

    /// The caller supplies every id in the current filter, across all pages.
    pub fn toggle_select_all(&mut self, ids: &[String]) {
        let targets: BTreeSet<String> = ids.iter().cloned().collect();
        if self.selected == targets {
            self.selected.clear();
        } else {
            self.selected = targets;
        }
    }

    /// Loads a workspace file. A missing file is an empty workspace; any
    /// parse error leaves the caller's workspace untouched.
    pub fn load(&mut self, path: &Path) -> bool {
        if !path.exists() {
            return true;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(document) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        let Some(version) = document.get("version").and_then(Value::as_i64) else {
            return false;
        };
        if version != 1 && version != 2 {
            return false;
        }
        let Some(members) = document.get("members").and_then(Value::as_array) else {
            return false;
        };
        if version == 2 && document.get("wall_ids").and_then(Value::as_array).is_none() {
            return false;
        }
        let mut loaded = Self::new();
        if let Some(endpoints) = document.get("lan_endpoints").and_then(Value::as_array) {
            for endpoint in endpoints {
                if let Some(endpoint) = endpoint.as_str() {
                    let _ = loaded.register_endpoint(endpoint);
                }
            }
        }
        if let Some(settings) = document.get("stream_settings") {
            loaded.stream_settings = StreamSettings::from_json(settings);
        }
        for member in members {
            let Some(id) = member.get("id").and_then(Value::as_str) else {
                return false;
            };
            let group = member.get("group").and_then(Value::as_str).unwrap_or("");
            loaded.add_assignment(id, group);
            // Every saved member in the old format was already on the wall.
            if version == 1 && Self::valid_id(id) {
                loaded.wall_ids.insert(id.to_string());
            }
        }
        if version == 2 {
            let Some(wall_ids) = document.get("wall_ids").and_then(Value::as_array) else {
                return false;
            };
            for value in wall_ids {
                let Some(id) = value.as_str() else {
                    return false;
                };
                if (Self::valid_id(id) || loaded.lan_endpoints.contains_key(id))
                    && loaded.has_assignments(id)
                {
                    loaded.wall_ids.insert(id.to_string());
                }
            }
        }
        if let Some(order) = document.get("device_order").and_then(Value::as_array) {
            let mut seen = BTreeSet::new();
            for value in order {
                let Some(id) = value.as_str() else {
                    continue;
                };
                if Self::valid_member_id(id) && seen.insert(id.to_string()) {
                    loaded.device_order.push(id.to_string());
                }
            }
        }
        *self = loaded;
        true
    }

    pub fn save(&self, path: &Path) -> bool {
        let mut document = Map::new();
        document.insert("version".into(), json!(2));
        document.insert(
            "members".into(),
            Value::Array(
                self.members
                    .iter()
                    .map(|member| json!({"id": member.id, "group": member.group}))
                    .collect(),
            ),
        );
        document.insert(
            "wall_ids".into(),
            Value::Array(self.wall_ids.iter().map(|id| json!(id)).collect()),
        );
        document.insert(
            "device_order".into(),
            Value::Array(self.device_order.iter().map(|id| json!(id)).collect()),
        );
        document.insert("stream_settings".into(), self.stream_settings.to_json());
        let endpoints: Vec<Value> = self
            .lan_endpoints
            .iter()
            .filter(|(id, _)| self.contains(id))
            .map(|(_, endpoint)| json!(endpoint))
            .collect();
        if !endpoints.is_empty() {
            document.insert("lan_endpoints".into(), Value::Array(endpoints));
        }
        write_atomically(
            path,
            &serde_json::to_string_pretty(&Value::Object(document))
                .unwrap_or_else(|_| "{}".to_string()),
        )
    }

    fn add_assignment(&mut self, id: &str, group: &str) -> bool {
        if !Self::valid_member_id(id) {
            return false;
        }
        if self
            .members
            .iter()
            .any(|member| member.id == id && member.group == group)
        {
            return false;
        }
        if !group.is_empty() && !self.groups.iter().any(|name| name == group) {
            self.groups.push(group.to_string());
        }
        self.members.push(Member {
            id: id.to_string(),
            group: group.to_string(),
        });
        true
    }

    fn prune_groups(&mut self) {
        self.groups
            .retain(|name| self.members.iter().any(|member| &member.group == name));
    }
}

fn is_group_space(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\n'
            | '\u{0B}'
            | '\u{0C}'
            | '\r'
            | '\u{85}'
            | '\u{A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn workspace() -> Workspace {
        let mut workspace = Workspace::new();
        assert!(workspace.add("123456789", ""));
        assert!(workspace.add("234567890", "Work"));
        assert!(workspace.add("345678901", "Work"));
        workspace
    }

    fn temporary_path(name: &str) -> PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-gallery-{}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            name
        ));
        std::fs::create_dir_all(&directory).expect("directory");
        directory.join("wall.json")
    }

    #[test]
    fn normalizes_ids_and_validates_members() {
        assert_eq!(Workspace::normalize_id(" １２３\t456\n789 "), "123456789");
        assert_eq!(Workspace::normalize_id("12\u{3000}3456789"), "123456789");
        assert!(Workspace::valid_id("123456789"));
        assert!(!Workspace::valid_id("12345678"));
        assert!(!Workspace::valid_id("12345678a"));
        assert!(Workspace::valid_member_id(
            "lan-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        assert!(!Workspace::valid_member_id("lan-xyz"));
    }

    #[test]
    fn adds_devices_and_orders_the_wall() {
        let mut workspace = workspace();
        assert_eq!(
            workspace.ids(""),
            vec!["123456789", "234567890", "345678901"]
        );
        assert_eq!(workspace.groups, vec!["Work"]);
        assert!(!workspace.add("not-an-id", ""));
        assert!(workspace.add("123456789", "Work"));
        assert_eq!(
            workspace.add_many(&["456789012".into(), "234567890".into()], ""),
            1
        );
        assert_eq!(
            workspace.ids(""),
            vec!["123456789", "234567890", "345678901", "456789012"]
        );
        assert_eq!(
            workspace.ids("Work"),
            vec!["234567890", "345678901", "123456789"]
        );
    }

    #[test]
    fn group_assignment_replaces_and_prunes() {
        let mut workspace = workspace();
        assert!(workspace.set_groups("345678901", &["Home".into(), "Work".into(), "Home".into()]));
        assert_eq!(workspace.groups, vec!["Work", "Home"]);
        assert_eq!(workspace.ids("Home"), vec!["345678901"]);
        assert!(workspace.set_groups("345678901", &[]));
        assert_eq!(workspace.ids("Home"), Vec::<String>::new());
        assert_eq!(workspace.groups, vec!["Work"]);
        assert_eq!(
            workspace.ids(""),
            vec!["123456789", "234567890", "345678901"]
        );
        assert!(workspace.delete_group("Work"));
        assert_eq!(
            workspace.ids(""),
            vec!["123456789", "234567890", "345678901"]
        );
        assert_eq!(workspace.groups, Vec::<String>::new());
        assert!(!workspace.delete_group("Work"));
    }

    #[test]
    fn renaming_moves_assignments_and_rejects_duplicates() {
        let mut workspace = workspace();
        assert_eq!(
            workspace.validate_group_name("  ", &[]),
            GroupNameError::Empty
        );
        assert_eq!(
            workspace.validate_group_name("All devices", &[]),
            GroupNameError::Reserved
        );
        assert_eq!(
            workspace.validate_group_name(&"a".repeat(65), &[]),
            GroupNameError::TooLong
        );
        assert_eq!(
            workspace.validate_rename_group("Missing", "New", &[]),
            GroupNameError::NotFound
        );
        assert!(workspace.rename_group("Work", " Office "));
        assert_eq!(workspace.groups, vec!["Office"]);
        assert_eq!(workspace.ids("Office"), vec!["234567890", "345678901"]);
        assert!(!workspace.rename_group("Other", "Office"));
        assert!(!workspace.delete_group("Missing"));
    }

    #[test]
    fn order_and_swap_include_filtered_devices() {
        let mut workspace = workspace();
        assert!(workspace.swap_positions(
            "123456789",
            "345678901",
            &["123456789".into(), "345678901".into()]
        ));
        assert_eq!(
            workspace.ids(""),
            vec!["345678901", "234567890", "123456789"]
        );
        assert!(!workspace.swap_positions("123456789", "456789012", &["123456789".into()]));
        workspace.add("456789012", "Home");
        assert!(workspace.swap_positions(
            "345678901",
            "456789012",
            &["345678901".into(), "456789012".into()]
        ));
        assert_eq!(
            workspace.ids(""),
            vec!["456789012", "234567890", "123456789", "345678901"]
        );
    }

    #[test]
    fn remove_keeps_history_assignments_until_forget() {
        let mut workspace = workspace();
        workspace.remove("234567890", "");
        assert!(!workspace.contains("234567890"));
        assert!(workspace.has_assignments("234567890"));
        assert_eq!(workspace.ids(""), vec!["123456789", "345678901"]);
        workspace.forget("234567890");
        assert!(!workspace.has_assignments("234567890"));
        assert_eq!(workspace.groups, vec!["Work"]);
    }

    #[test]
    fn page_capacity_and_selection() {
        let mut workspace = Workspace::new();
        workspace.page = 2;
        workspace.capacity = 6;
        workspace.resize_page(4, 20);
        assert_eq!((workspace.page, workspace.capacity), (3, 4));
        workspace.resize_page(0, 0);
        assert_eq!((workspace.page, workspace.capacity), (0, 1));
        let ids = vec!["1".to_string(), "2".to_string()];
        workspace.toggle_select_all(&ids);
        assert_eq!(workspace.selected.len(), 2);
        workspace.toggle_select_all(&ids);
        assert!(workspace.selected.is_empty());
    }

    #[test]
    fn group_names_trim_unicode_space_and_count_codepoints() {
        assert_eq!(Workspace::trim_group_name("\u{3000} 项目 \u{A0}"), "项目");
        assert_eq!(Workspace::group_name_length("项目"), 2);
        assert!(Workspace::has_control_characters("a\u{7F}"));
        let workspace = Workspace::new();
        assert_eq!(
            workspace.validate_group_name(" 项目 ", &[]),
            GroupNameError::Ok
        );
        assert_eq!(
            workspace.validate_group_name("a\u{1}", &[]),
            GroupNameError::Empty
        );
    }

    #[test]
    fn save_and_load_round_trip() {
        let path = temporary_path("round-trip");
        let mut workspace = workspace();
        assert!(workspace.register_endpoint("192.168.1.10:52888").is_ok());
        let lan_id = workspace
            .lan_endpoints
            .keys()
            .next()
            .cloned()
            .expect("lan id");
        assert!(workspace.add(&lan_id, "Home"));
        assert!(workspace.save(&path));
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"version\": 2"));
        assert!(text.contains("\"stream_settings\""));
        assert!(!text.contains(".tmp"));
        let mut loaded = Workspace::new();
        assert!(loaded.load(&path));
        assert_eq!(loaded.members, workspace.members);
        assert_eq!(loaded.groups, workspace.groups);
        assert_eq!(loaded.lan_endpoints, workspace.lan_endpoints);
        assert_eq!(loaded.stream_settings, workspace.stream_settings);
        assert_eq!(loaded.ids(""), workspace.ids(""));
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn load_migrates_v1_and_rejects_malformed_files() {
        let path = temporary_path("migrate");
        std::fs::write(
            &path,
            r#"{"version":1,"members":[{"id":"123456789","group":"Work"},{"id":"234567890"}]}"#,
        )
        .expect("write");
        let mut workspace = Workspace::new();
        assert!(workspace.load(&path));
        assert_eq!(workspace.ids(""), vec!["123456789", "234567890"]);
        assert_eq!(workspace.groups, vec!["Work"]);

        std::fs::write(&path, r#"{"version":3,"members":[]}"#).expect("write");
        let mut rejected = Workspace::new();
        assert!(!rejected.load(&path));
        std::fs::write(
            &path,
            r#"{"version":2,"members":[{"group":"Work"}],"wall_ids":[]}"#,
        )
        .expect("write");
        assert!(!rejected.load(&path));
        std::fs::write(&path, "not json").expect("write");
        assert!(!rejected.load(&path));
        std::fs::remove_file(&path).expect("remove");
        assert!(rejected.load(&path));
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn save_writes_sorted_json_and_skips_unenrolled_endpoints() {
        let path = temporary_path("sorted");
        let mut workspace = Workspace::new();
        assert!(workspace.register_endpoint("192.168.1.10:52888").is_ok());
        let lan_id = workspace
            .lan_endpoints
            .keys()
            .next()
            .cloned()
            .expect("lan id");
        workspace.add(&lan_id, "");
        workspace.stream_settings = StreamSettings {
            resolution: 2,
            frame_rate: 30,
            bandwidth_mbps: 20,
        };
        assert!(workspace.save(&path));
        let text = std::fs::read_to_string(&path).expect("read");
        let parsed: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(
            parsed
                .as_object()
                .expect("object")
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "device_order",
                "lan_endpoints",
                "members",
                "stream_settings",
                "version",
                "wall_ids"
            ]
        );
        assert_eq!(
            parsed["stream_settings"],
            json!({
                "bandwidth_mbps": 20,
                "frame_rate": 30,
                "resolution": 2
            })
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn save_matches_the_cpp_oracle_byte_for_byte() {
        let path = temporary_path("oracle");
        let mut workspace = Workspace::new();
        workspace.add("123456789", "");
        workspace.add("234567890", "Work");
        workspace.add("345678901", "Work");
        let lan_id = workspace
            .register_endpoint("192.168.1.10:52888")
            .expect("endpoint");
        workspace.add(&lan_id, "Home");
        workspace.stream_settings = StreamSettings::from_indices(2, 2, 3).expect("preset");
        assert!(workspace.save(&path));
        let text = std::fs::read_to_string(&path).expect("read");
        let expected = r#"{
  "device_order": [],
  "lan_endpoints": [
    "192.168.1.10:52888"
  ],
  "members": [
    {
      "group": "",
      "id": "123456789"
    },
    {
      "group": "Work",
      "id": "234567890"
    },
    {
      "group": "Work",
      "id": "345678901"
    },
    {
      "group": "Home",
      "id": "lan-30ce53c99b32847dea160a126ae2ef7f57a0e31b6e306b60dbe206a8662e4d57"
    }
  ],
  "stream_settings": {
    "bandwidth_mbps": 20,
    "frame_rate": 30,
    "resolution": 2
  },
  "version": 2,
  "wall_ids": [
    "123456789",
    "234567890",
    "345678901",
    "lan-30ce53c99b32847dea160a126ae2ef7f57a0e31b6e306b60dbe206a8662e4d57"
  ]
}"#;
        assert_eq!(text, expected);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }
}
