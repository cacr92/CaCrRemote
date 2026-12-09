//! Port of `apps/mcp/src/common.ts`: tokens, constant-time equality, the
//! failure envelope and the string validators shared by every tool schema.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Map, Value};

pub type Data = Map<String, Value>;

pub fn token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn equal(a: &str, b: &str) -> bool {
    let left = a.as_bytes();
    let right = b.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (x, y) in left.iter().zip(right) {
        difference |= x ^ y;
    }
    difference == 0
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    pub side_effect: bool,
    pub retryable: bool,
    pub reason: Option<String>,
}

impl Failure {
    pub fn new(code: &str) -> Self {
        Self {
            code: code.to_string(),
            side_effect: false,
            retryable: false,
            reason: None,
        }
    }
}

pub fn failure(error: &Failure) -> Value {
    let mut value = json!({
        "code": error.code,
        "retryable": error.retryable,
        "side_effect_possible": error.side_effect,
    });
    if let Some(reason) = &error.reason {
        value["reason"] = json!(reason);
    }
    value
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `id`: 1–128 characters of `[a-zA-Z0-9_-]`.
pub fn is_id(value: &str) -> bool {
    let length = utf16_len(value);
    (1..=128).contains(&length)
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `alias`: 1–80 characters of Unicode letters, numbers, space, `_ . -`.
pub fn is_alias(value: &str) -> bool {
    let length = utf16_len(value);
    (1..=80).contains(&length)
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '.' | '-'))
}

/// `host`: 1–253 characters of `[a-zA-Z0-9.:-]`.
pub fn is_host(value: &str) -> bool {
    let length = utf16_len(value);
    (1..=253).contains(&length)
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-'))
}

/// Nine ASCII digits.
pub fn is_device_id(value: &str) -> bool {
    value.len() == 9 && value.bytes().all(|b| b.is_ascii_digit())
}

/// `^[A-Z][A-Z0-9_]{0,127}$`.
pub fn is_environment_variable(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// Unlock password: 1–256 characters, at most 256 bytes, no control separators.
pub fn is_unlock_password(value: &str) -> bool {
    let length = utf16_len(value);
    (1..=256).contains(&length) && value.len() <= 256 && !value.contains(['\0', '\r', '\n', '\t'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_32_url_safe_characters() {
        let first = token();
        assert_eq!(first.len(), 32);
        assert!(first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(first, token());
    }

    #[test]
    fn equality_is_exact() {
        assert!(equal("abc", "abc"));
        assert!(!equal("abc", "abd"));
        assert!(!equal("abc", "ab"));
    }

    #[test]
    fn identifiers_follow_the_schemas() {
        assert!(is_id("a-b_c9"));
        assert!(!is_id(""));
        assert!(!is_id("a b"));
        assert!(!is_id(&"a".repeat(129)));
        assert!(is_alias("客厅 Mac_1"));
        assert!(!is_alias("bad/slash"));
        assert!(!is_alias(""));
        assert!(is_host("api.crossdesk.cn:9099"));
        assert!(!is_host("http://host"));
        assert!(is_device_id("123456789"));
        assert!(!is_device_id("12345678"));
        assert!(!is_device_id("12345678a"));
        assert!(is_environment_variable("CROSSDESK_PASSWORD_1"));
        assert!(!is_environment_variable("lower"));
        assert!(!is_environment_variable("1ABC"));
        assert!(is_unlock_password("pässwörd"));
        assert!(!is_unlock_password(""));
        assert!(!is_unlock_password("a\tb"));
        assert!(!is_unlock_password(&"x".repeat(257)));
    }

    #[test]
    fn failure_envelope_hides_the_reason_when_empty() {
        let plain = failure(&Failure::new("AUTH_REQUIRED"));
        assert_eq!(plain["code"], "AUTH_REQUIRED");
        assert!(plain.get("reason").is_none());
        let mut retry = Failure::new("DEVICE_BUSY");
        retry.retryable = true;
        retry.reason = Some("busy".into());
        let value = failure(&retry);
        assert_eq!(value["retryable"], true);
        assert_eq!(value["reason"], "busy");
    }
}
