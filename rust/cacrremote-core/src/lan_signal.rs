//! LAN signal envelope validation, from `network/lan/lan_session_manager.cpp`.
//!
//! Only the portable message rules: version, capability and peer-id checks,
//! auth request/result fields and auth error replies. Session phases, the
//! transport and MiniRTC stay with the LAN session unit.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

pub const SIGNAL_VERSION: u64 = 2;
pub const MAX_CAPABILITIES: usize = 16;
pub const MAX_ERROR_LENGTH: usize = 80;
pub const MAX_RETRY_AFTER: u64 = 900;
pub const MAX_SIGNAL_SIZE: usize = 256 * 1024;
pub const MAX_QUEUED_SIGNALS: usize = 256;
pub const MAX_QUEUED_BYTES: usize = 1024 * 1024;
pub const MAX_RETRY_ENDPOINTS: usize = 64;
pub const INVALID_MESSAGE: &str = "Invalid LAN protocol message";
pub const REQUIRED_CAPABILITIES: [&str; 2] = ["dtls-srtp-all", "password-auth-v1"];

/// Locally advertised capabilities, in the original order.
pub const CAPABILITIES: [&str; 4] = [
    "host-only-ipv4",
    "host-only-ipv6",
    "dtls-srtp-all",
    "password-auth-v1",
];

/// Bounded outbound signal queue fed by RTC workers.
#[derive(Debug, Default)]
pub struct SignalQueue {
    items: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
}

impl SignalQueue {
    /// Empty payloads and oversized messages are refused, as in the original.
    pub fn push(&mut self, data: &[u8]) -> bool {
        if self.closed
            || data.is_empty()
            || data.len() > MAX_SIGNAL_SIZE
            || self.items.len() >= MAX_QUEUED_SIGNALS
            || self.bytes + data.len() > MAX_QUEUED_BYTES
        {
            return false;
        }
        self.items.push_back(data.to_vec());
        self.bytes += data.len();
        true
    }

    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let item = self.items.pop_front()?;
        self.bytes -= item.len();
        Some(item)
    }

    /// Closing drops every queued signal and refuses later pushes.
    pub fn close(&mut self) {
        self.closed = true;
        self.items.clear();
        self.bytes = 0;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Endpoint cooldowns learned from `AuthenticationRateLimited` / `Busy`
/// replies. A full table refuses new endpoints instead of evicting live ones.
#[derive(Debug, Default)]
pub struct RetryTable {
    entries: HashMap<String, Instant>,
}

impl RetryTable {
    pub fn defer(&mut self, endpoint: &str, seconds: u64, now: Instant) {
        self.prune(now);
        if self.entries.len() < MAX_RETRY_ENDPOINTS || self.entries.contains_key(endpoint) {
            self.entries
                .insert(endpoint.to_string(), now + Duration::from_secs(seconds));
        }
    }

    pub fn retry_after(&self, endpoint: &str, now: Instant) -> u32 {
        self.entries
            .get(endpoint)
            .filter(|expires| **expires > now)
            .map_or(0, |expires| {
                ceil_seconds(expires.saturating_duration_since(now))
            })
    }

    pub fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, expires| *expires > now);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn ceil_seconds(duration: Duration) -> u32 {
    let seconds = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthRequest {
    pub request_id: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthResult {
    pub session_id: String,
    pub host_peer_id: String,
    pub controller_peer_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthError {
    pub error: String,
    /// Present only for rate-limited or busy failures, in 1..=900 seconds.
    pub retry_after: Option<u64>,
}

/// A 32-character lowercase hex peer/session id.
pub fn is_peer_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.len() == 32
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// Parses the shared envelope: object, version 2, string type, and no cloud
/// identity fields.
pub fn parse_envelope(text: &str) -> Result<Value, &'static str> {
    let value: Value = serde_json::from_str(text).map_err(|_| INVALID_MESSAGE)?;
    let object = value.as_object().ok_or(INVALID_MESSAGE)?;
    if object.get("version").and_then(Value::as_u64) != Some(SIGNAL_VERSION)
        || !object.get("type").is_some_and(Value::is_string)
        || object.contains_key("user_id")
        || object.contains_key("remote_user_id")
    {
        return Err(INVALID_MESSAGE);
    }
    Ok(value)
}

pub fn message_type(value: &Value) -> Option<&str> {
    value.get("type").and_then(Value::as_str)
}

pub fn capabilities_ok(value: &Value, ipv6: bool) -> bool {
    let Some(capabilities) = value.get("capabilities").and_then(Value::as_array) else {
        return false;
    };
    if capabilities.len() > MAX_CAPABILITIES {
        return false;
    }
    let has = |required: &str| {
        capabilities
            .iter()
            .any(|capability| capability.as_str() == Some(required))
    };
    has(if ipv6 {
        "host-only-ipv6"
    } else {
        "host-only-ipv4"
    }) && REQUIRED_CAPABILITIES.iter().all(|required| has(required))
}

/// Fields of an `auth` request: no sequencing, a hex request id, a string
/// password and no upgrade share/proof fields. The caller still validates the
/// password format.
pub fn parse_auth_request(value: &Value, ipv6: bool) -> Result<AuthRequest, &'static str> {
    if message_type(value) != Some("auth")
        || value.get("session_id").is_some()
        || value.get("seq").is_some()
        || value.get("share").is_some()
        || value.get("proof").is_some()
        || !value.get("request_id").is_some_and(is_peer_id)
    {
        return Err(INVALID_MESSAGE);
    }
    let password = value
        .get("password")
        .and_then(Value::as_str)
        .ok_or(INVALID_MESSAGE)?;
    if !capabilities_ok(value, ipv6) {
        return Err(INVALID_MESSAGE);
    }
    Ok(AuthRequest {
        request_id: value["request_id"].as_str().unwrap_or_default().to_string(),
        password: password.to_string(),
    })
}

/// `auth_result`: matching request id, no sequence, and distinct hex peer ids.
pub fn parse_auth_result(value: &Value, request_id: &str) -> Result<AuthResult, &'static str> {
    if message_type(value) != Some("auth_result")
        || value.get("request_id").and_then(Value::as_str) != Some(request_id)
        || value.get("seq").is_some()
    {
        return Err(INVALID_MESSAGE);
    }
    if value.get("success").and_then(Value::as_bool) != Some(true) {
        return Err("InvalidCredentials");
    }
    if !["session_id", "host_peer_id", "controller_peer_id"]
        .iter()
        .all(|field| value.get(*field).is_some_and(is_peer_id))
        || value["controller_peer_id"] == value["host_peer_id"]
    {
        return Err(INVALID_MESSAGE);
    }
    let field = |name: &str| value[name].as_str().unwrap_or_default().to_string();
    Ok(AuthResult {
        session_id: field("session_id"),
        host_peer_id: field("host_peer_id"),
        controller_peer_id: field("controller_peer_id"),
    })
}

/// An `error` reply to our auth request, before a session is established.
/// Retry fields are only meaningful for outgoing sessions; an incoming reply
/// may carry one, and the original ignores it there.
pub fn parse_auth_error(
    value: &Value,
    request_id: &str,
    allow_retry: bool,
) -> Result<AuthError, &'static str> {
    if message_type(value) != Some("error")
        || value.get("session_id").is_some()
        || value.get("seq").is_some()
        || value.get("request_id").and_then(Value::as_str) != Some(request_id)
    {
        return Err(INVALID_MESSAGE);
    }
    let error = value
        .get("error")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty() && error.len() <= MAX_ERROR_LENGTH)
        .ok_or(INVALID_MESSAGE)?;
    let retry_after = match value.get("retry_after") {
        Some(raw) if allow_retry && matches!(error, "AuthenticationRateLimited" | "Busy") => {
            match raw.as_u64() {
                Some(retry) if (1..=MAX_RETRY_AFTER).contains(&retry) => Some(retry),
                _ => return Err(INVALID_MESSAGE),
            }
        }
        _ => None,
    };
    Ok(AuthError {
        error: error.to_string(),
        retry_after,
    })
}

/// The `error`/`error_code` pair sent before closing a failed session.
pub fn failure_reply(error: &str, retry_after: i32) -> Value {
    let mut reply = serde_json::json!({"type": "error", "error": error});
    reply["error_code"] = match error {
        "InvalidCredentials" => Value::String("AUTHENTICATION_FAILED".into()),
        "AuthenticationRateLimited" => Value::String("AUTHENTICATION_THROTTLED".into()),
        "Busy" => Value::String("CREDENTIAL_SERVICE_BUSY".into()),
        _ => Value::Null,
    };
    if retry_after > 0 {
        reply["retry_after"] = retry_after.into();
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REQUEST: &str = "0123456789abcdef0123456789abcdef";

    fn auth(request: &str) -> Value {
        json!({
            "version": 2,
            "type": "auth",
            "request_id": request,
            "password": "Ab3d9Z",
            "capabilities": CAPABILITIES,
        })
    }

    #[test]
    fn envelope_rejects_version_type_and_cloud_fields() {
        let good = auth(REQUEST);
        assert_eq!(
            parse_envelope(&good.to_string()).map(|v| v["type"].clone()),
            Ok(json!("auth"))
        );
        for bad in [
            json!({"version": 1, "type": "auth"}),
            json!({"version": "2", "type": "auth"}),
            json!({"version": 2, "type": 7}),
            json!({"version": 2}),
            json!({"version": 2, "type": "auth", "user_id": "u"}),
            json!({"version": 2, "type": "auth", "remote_user_id": "u"}),
            json!([]),
        ] {
            assert_eq!(
                parse_envelope(&bad.to_string()),
                Err(INVALID_MESSAGE),
                "{bad}"
            );
        }
        assert_eq!(parse_envelope("not json"), Err(INVALID_MESSAGE));
    }

    #[test]
    fn auth_request_requires_capabilities_and_clean_fields() {
        assert_eq!(
            parse_auth_request(&auth(REQUEST), true),
            Ok(AuthRequest {
                request_id: REQUEST.into(),
                password: "Ab3d9Z".into()
            })
        );
        let ipv4_only = auth(REQUEST);
        assert!(parse_auth_request(&ipv4_only, false).is_ok());
        let mut missing = auth(REQUEST);
        missing["capabilities"] = json!(["dtls-srtp-all"]);
        assert!(parse_auth_request(&missing, true).is_err());
        let mut too_many = auth(REQUEST);
        too_many["capabilities"] = Value::Array(vec![json!("x"); 17]);
        assert!(parse_auth_request(&too_many, false).is_err());
        for field in ["session_id", "seq", "share", "proof"] {
            let mut bad = auth(REQUEST);
            bad[field] = json!(1);
            assert!(parse_auth_request(&bad, true).is_err(), "{field}");
        }
        let mut bad_id = auth(REQUEST);
        bad_id["request_id"] = json!("ABCDEF0123456789ABCDEF0123456789");
        assert!(parse_auth_request(&bad_id, true).is_err());
        let mut no_password = auth(REQUEST);
        no_password.as_object_mut().unwrap().remove("password");
        assert!(parse_auth_request(&no_password, true).is_err());
    }

    #[test]
    fn auth_result_checks_request_and_distinct_peer_ids() {
        let result = json!({
            "version": 2,
            "type": "auth_result",
            "request_id": REQUEST,
            "success": true,
            "session_id": "a".repeat(32),
            "host_peer_id": "b".repeat(32),
            "controller_peer_id": "c".repeat(32),
        });
        assert_eq!(
            parse_auth_result(&result, REQUEST),
            Ok(AuthResult {
                session_id: "a".repeat(32),
                host_peer_id: "b".repeat(32),
                controller_peer_id: "c".repeat(32),
            })
        );
        assert_eq!(
            parse_auth_result(&result, &"0".repeat(32)),
            Err(INVALID_MESSAGE)
        );
        let mut rejected = result.clone();
        rejected["success"] = json!(false);
        assert_eq!(
            parse_auth_result(&rejected, REQUEST),
            Err("InvalidCredentials")
        );
        let mut same_peer = result.clone();
        same_peer["controller_peer_id"] = same_peer["host_peer_id"].clone();
        assert_eq!(parse_auth_result(&same_peer, REQUEST), Err(INVALID_MESSAGE));
        let mut uppercase = result;
        uppercase["session_id"] = json!("A".repeat(32));
        assert_eq!(parse_auth_result(&uppercase, REQUEST), Err(INVALID_MESSAGE));
    }

    #[test]
    fn auth_error_validates_retry_window() {
        let error = json!({
            "version": 2,
            "type": "error",
            "request_id": REQUEST,
            "error": "AuthenticationRateLimited",
            "retry_after": 30,
        });
        assert_eq!(
            parse_auth_error(&error, REQUEST, true),
            Ok(AuthError {
                error: "AuthenticationRateLimited".into(),
                retry_after: Some(30),
            })
        );
        let mut no_retry = error.clone();
        no_retry.as_object_mut().unwrap().remove("retry_after");
        assert_eq!(
            parse_auth_error(&no_retry, REQUEST, true).map(|e| e.retry_after),
            Ok(None)
        );
        for bad in [json!(0), json!(901), json!("30"), json!(1.5)] {
            let mut invalid = error.clone();
            invalid["retry_after"] = bad.clone();
            assert!(parse_auth_error(&invalid, REQUEST, true).is_err());
            // Incoming sessions ignore the field entirely, as in the original.
            let incoming = parse_auth_error(&invalid, REQUEST, false);
            assert_eq!(incoming.map(|e| e.retry_after), Ok(None));
        }
        let mut sequenced = error;
        sequenced["seq"] = json!(1);
        assert!(parse_auth_error(&sequenced, REQUEST, true).is_err());
        let long = json!({
            "version": 2,
            "type": "error",
            "request_id": REQUEST,
            "error": "x".repeat(81),
        });
        assert!(parse_auth_error(&long, REQUEST, true).is_err());
    }

    #[test]
    fn signal_queue_is_bounded_and_clears_on_close() {
        let mut queue = SignalQueue::default();
        assert!(!queue.push(&[]));
        assert!(!queue.push(&vec![0u8; MAX_SIGNAL_SIZE + 1]));
        assert!(queue.push(b"first"));
        assert!(queue.push(b"second"));
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.bytes(), 11);
        assert_eq!(queue.pop().as_deref(), Some(&b"first"[..]));
        assert_eq!(queue.bytes(), 6);
        queue.close();
        assert_eq!(queue.pop(), None);
        assert!(!queue.push(b"late"));
        assert_eq!(queue.len(), 0);
        assert!(queue.is_closed());

        let mut many = SignalQueue::default();
        for _ in 0..MAX_QUEUED_SIGNALS {
            assert!(many.push(&[1]));
        }
        assert!(!many.push(&[1]));
        let mut big = SignalQueue::default();
        // Four 256 KiB messages fit; the fifth would cross one MiB.
        for _ in 0..4 {
            assert!(big.push(&vec![2u8; MAX_SIGNAL_SIZE]));
        }
        assert!(!big.push(&[3]));
    }

    #[test]
    fn retry_table_counts_down_and_prunes() {
        let now = Instant::now();
        let mut table = RetryTable::default();
        table.defer("198.51.100.7:52888", 30, now);
        assert_eq!(table.retry_after("198.51.100.7:52888", now), 30);
        assert_eq!(
            table.retry_after("198.51.100.7:52888", now + Duration::from_secs(10)),
            20
        );
        assert_eq!(
            table.retry_after("198.51.100.7:52888", now + Duration::from_secs(30)),
            0
        );
        assert_eq!(table.retry_after("other:1", now), 0);
        table.prune(now + Duration::from_secs(30));
        assert!(table.is_empty());
        for index in 0..MAX_RETRY_ENDPOINTS {
            table.defer(&format!("host-{index}:1"), 5, now);
        }
        table.defer("late:1", 5, now);
        assert_eq!(table.len(), MAX_RETRY_ENDPOINTS);
        assert_eq!(table.retry_after("late:1", now), 0);
    }

    #[test]
    fn failure_reply_maps_codes_and_retry() {
        assert_eq!(
            failure_reply("InvalidCredentials", 0)["error_code"],
            "AUTHENTICATION_FAILED"
        );
        assert_eq!(
            failure_reply("AuthenticationRateLimited", 7)["error_code"],
            "AUTHENTICATION_THROTTLED"
        );
        assert_eq!(
            failure_reply("AuthenticationRateLimited", 7)["retry_after"],
            7
        );
        assert_eq!(
            failure_reply("Busy", 1)["error_code"],
            "CREDENTIAL_SERVICE_BUSY"
        );
        assert!(failure_reply("Busy", 0).get("retry_after").is_none());
        assert_eq!(failure_reply("Other", 0)["error_code"], Value::Null);
    }
}
