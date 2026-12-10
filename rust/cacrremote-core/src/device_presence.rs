//! `gui/runtime/device_presence_request.h`: one presence subscription message.
//!
//! Recent ids may still carry history keys (`Y`/`N` and display settings after
//! the id); only the pure id is sent.

use serde_json::{json, Map, Value};

pub fn build_device_presence_request(
    client_id: &str,
    recent_ids: &[String],
    subscribe: bool,
    probe_id: &str,
    additional_ids: &[String],
) -> Value {
    let mut devices: Vec<String> = Vec::new();
    let mut append = |id: &str| {
        let key = id.find(['Y', 'N']).unwrap_or(id.len());
        let pure_id = &id[..key];
        // LAN peers are discovered separately and are not server subscriptions.
        if pure_id.starts_with("lan-") || pure_id.starts_with("lan/") {
            return;
        }
        if !pure_id.is_empty() && !devices.iter().any(|device| device == pure_id) {
            devices.push(pure_id.to_string());
        }
    };
    for id in recent_ids.iter().chain(additional_ids) {
        append(id);
    }
    if !probe_id.is_empty() && !devices.iter().any(|device| device == probe_id) {
        devices.push(probe_id.to_string());
    }
    // Keep recent and wall devices even in a one-shot probe: older servers
    // ignore subscribe=false and replace subscriptions with this device list.
    let mut message = Map::new();
    message.insert("type".into(), json!("recent_connections_presence"));
    message.insert("user_id".into(), json!(client_id));
    message.insert("devices".into(), json!(devices));
    message.insert("subscribe".into(), json!(subscribe));
    Value::Object(message)
}

#[cfg(test)]
mod tests {
    use super::build_device_presence_request;
    use serde_json::json;

    #[test]
    fn ids_are_deduplicated_and_history_keys_stripped() {
        let message = build_device_presence_request(
            "user",
            &[
                "device-1Y1920x1080".to_string(),
                "device-2N".to_string(),
                "device-1".to_string(),
                "lan-9".to_string(),
                "lan/10".to_string(),
            ],
            true,
            "device-3",
            &["device-4".to_string(), "device-2".to_string()],
        );
        assert_eq!(
            message,
            json!({
                "type": "recent_connections_presence",
                "user_id": "user",
                "devices": ["device-1", "device-2", "device-4", "device-3"],
                "subscribe": true,
            })
        );
    }

    #[test]
    fn a_probe_still_carries_the_device_list() {
        let message = build_device_presence_request("user", &["a".to_string()], false, "", &[]);
        assert_eq!(message["devices"], json!(["a"]));
        assert_eq!(message["subscribe"], false);
        let empty = build_device_presence_request("user", &[], true, "", &[]);
        assert_eq!(empty["devices"], json!([]));
    }
}
