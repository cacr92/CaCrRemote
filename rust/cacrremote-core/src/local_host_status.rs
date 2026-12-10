//! `gui/runtime/local_host_status.h`: which advertised sections still need to
//! be applied.
//!
//! Pending sections survive deferred settings and failed local persistence;
//! callers clear a flag only after its section was applied.

use serde_json::{Map, Value};

#[derive(Debug)]
pub struct LocalHostStatus {
    pub values: Map<String, Value>,
    /// Retained across detach so a host crash can be diagnosed.
    pub diagnostic_log_directory: String,
    pub diagnostic_component_directory: String,
    pub config_dirty: bool,
    pub identity_dirty: bool,
    pub controllers_dirty: bool,
    pub trusted_dirty: bool,
}

impl Default for LocalHostStatus {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalHostStatus {
    pub fn new() -> Self {
        Self {
            values: Map::new(),
            diagnostic_log_directory: String::new(),
            diagnostic_component_directory: String::new(),
            config_dirty: true,
            identity_dirty: true,
            controllers_dirty: true,
            trusted_dirty: true,
        }
    }

    pub fn reset(&mut self) {
        self.values.clear();
        self.config_dirty = true;
        self.identity_dirty = true;
        self.controllers_dirty = true;
        self.trusted_dirty = true;
    }

    pub fn merge(&mut self, update: &Value) {
        let Some(update) = update.as_object() else {
            return;
        };
        if update.contains_key("diagnostic_log_directory") {
            self.diagnostic_log_directory = string(update, "diagnostic_log_directory");
            self.diagnostic_component_directory =
                string(update, "diagnostic_component_log_directory");
        }
        let changed = |values: &Map<String, Value>, field: &str| {
            update
                .get(field)
                .is_some_and(|new| values.get(field) != Some(new))
        };
        self.config_dirty |= changed(&self.values, "config");
        self.identity_dirty |=
            changed(&self.values, "identity") || changed(&self.values, "self_hosted");
        self.controllers_dirty |= changed(&self.values, "controllers");
        self.trusted_dirty |= changed(&self.values, "trusted");
        merge_into(&mut self.values, update);
    }
}

fn string(object: &Map<String, Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `nlohmann::json::update`: recurse into objects, replace everything else.
fn merge_into(target: &mut Map<String, Value>, update: &Map<String, Value>) {
    for (key, value) in update {
        match (target.get_mut(key), value) {
            (Some(Value::Object(target)), Value::Object(update)) => merge_into(target, update),
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LocalHostStatus;
    use serde_json::json;

    #[test]
    fn only_changed_sections_are_republished() {
        let mut status = LocalHostStatus::new();
        status.merge(&json!({
            "config": {"a": 1},
            "identity": {"name": "me"},
            "self_hosted": false,
            "controllers": [],
            "trusted": [],
        }));
        assert!(status.config_dirty);
        status.config_dirty = false;
        status.identity_dirty = false;
        status.controllers_dirty = false;
        status.trusted_dirty = false;

        status.merge(&json!({"config": {"a": 1}}));
        assert!(!status.config_dirty);
        status.merge(&json!({"self_hosted": true}));
        assert!(status.identity_dirty);
        assert!(!status.controllers_dirty);
    }

    #[test]
    fn diagnostics_are_retained_and_values_merge_recursively() {
        let mut status = LocalHostStatus::new();
        status.merge(&json!({
            "diagnostic_log_directory": "/logs",
            "diagnostic_component_log_directory": "/components",
            "config": {"a": 1, "b": {"c": 2}},
        }));
        assert_eq!(status.diagnostic_log_directory, "/logs");
        assert_eq!(status.diagnostic_component_directory, "/components");

        status.merge(&json!({"config": {"b": {"d": 3}}}));
        assert_eq!(status.values["config"]["b"], json!({"c": 2, "d": 3}));
        status.reset();
        assert!(status.values.is_empty());
        assert!(status.config_dirty && status.identity_dirty);
        // Reset keeps the diagnostic paths for crash reports.
        assert_eq!(status.diagnostic_log_directory, "/logs");
    }
}
