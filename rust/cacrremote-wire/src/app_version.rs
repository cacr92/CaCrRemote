//! Release parsing and version comparison, from `app_version.h` /
//! `app_version.cpp`.

use serde_json::Value;

/// Release metadata shared by desktop and mobile controllers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionInfo {
    pub version: String,
    pub release_name: String,
    pub release_notes: String,
    pub release_date: String,
    /// `-1` when the release carries no patch metadata.
    pub patch: i32,
    /// Filled by the desktop updater for the installed package variant.
    pub download_url: String,
    /// Opaque signed desktop artifact envelope; ignored by mobile controllers.
    pub update_envelope: String,
}

const MAX_INLINE_PATCH_DIGITS: usize = 4;
const I32_MAX: i64 = i32::MAX as i64;

#[derive(Debug, Default)]
struct ParsedVersion {
    numbers: Vec<i32>,
    date: String,
    has_patch: bool,
    patch: i32,
}

fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

fn is_alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

fn is_all_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(is_digit)
}

/// Parses an all-digit string as a non-negative `i32`; `None` on overflow.
fn try_parse_non_negative_int(value: &str) -> Option<i32> {
    if !is_all_digits(value) {
        return None;
    }
    let parsed: i128 = value.parse().ok()?;
    if parsed > i128::from(I32_MAX) {
        None
    } else {
        Some(parsed as i32)
    }
}

fn try_parse_inline_patch(value: &str) -> Option<i32> {
    if value.len() > MAX_INLINE_PATCH_DIGITS {
        return None;
    }
    try_parse_non_negative_int(value)
}

fn find_numeric_start(version: &str) -> usize {
    version.bytes().position(is_digit).unwrap_or(version.len())
}

fn find_numeric_end(version: &str, start: usize) -> usize {
    let bytes = version.as_bytes();
    let mut end = start;
    while end < bytes.len() && (is_digit(bytes[end]) || bytes[end] == b'.') {
        end += 1;
    }
    end
}

fn has_digit_boundary(value: &str, pos: usize, len: usize) -> bool {
    let bytes = value.as_bytes();
    let before_ok = pos == 0 || !is_digit(bytes[pos - 1]);
    let end = pos + len;
    let after_ok = end >= bytes.len() || !is_digit(bytes[end]);
    before_ok && after_ok
}

fn is_compact_date_at(value: &str, pos: usize) -> bool {
    let bytes = value.as_bytes();
    if pos + 8 > bytes.len() || !has_digit_boundary(value, pos, 8) {
        return false;
    }
    bytes[pos..pos + 8].iter().all(|&c| is_digit(c))
}

fn compact_date_to_iso(compact: &str) -> String {
    format!("{}-{}-{}", &compact[0..4], &compact[4..6], &compact[6..8])
}

fn extract_date_from_text(value: &str) -> Option<(String, usize)> {
    for i in 0..value.len() {
        if is_compact_date_at(value, i) {
            return Some((compact_date_to_iso(&value[i..i + 8]), i + 8));
        }
    }
    None
}

/// Mirrors `std::stoi`: leading whitespace, optional sign, digits; overflow
/// throws, which `SplitVersion` turns into 0.
fn stoi_or_zero(token: &str) -> i32 {
    let bytes = token.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut negative = false;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        negative = bytes[i] == b'-';
        i += 1;
    }
    let start = i;
    while i < bytes.len() && is_digit(bytes[i]) {
        i += 1;
    }
    if start == i {
        return 0;
    }
    match token[start..i].parse::<i64>() {
        Ok(value) => {
            let signed = if negative { -value } else { value };
            if signed < i64::from(i32::MIN) || signed > I32_MAX {
                0
            } else {
                signed as i32
            }
        }
        Err(_) => 0,
    }
}

/// Splits a numeric version like `1.2.3` into its integer parts.
///
/// Mirrors `std::getline`-based splitting: a trailing delimiter yields no final
/// empty token, so `""` is empty and `"1.2."` is `[1, 2]`.
pub fn split_version(ver: &str) -> Vec<i32> {
    let mut parts: Vec<&str> = ver.split('.').collect();
    if parts.last() == Some(&"") {
        parts.pop();
    }
    parts.into_iter().map(stoi_or_zero).collect()
}

fn parse_version(version: &str) -> ParsedVersion {
    let numeric_start = find_numeric_start(version);
    let numeric_end = find_numeric_end(version, numeric_start);
    let mut parsed = ParsedVersion {
        numbers: split_version(&version[numeric_start..numeric_end]),
        ..ParsedVersion::default()
    };

    let suffix = &version[numeric_end..];
    let bytes = suffix.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && !is_alnum(bytes[pos]) {
            pos += 1;
        }
        let token_start = pos;
        while pos < bytes.len() && is_alnum(bytes[pos]) {
            pos += 1;
        }
        if token_start == pos {
            continue;
        }
        let token = &suffix[token_start..pos];
        if parsed.date.is_empty() && is_compact_date_at(token, 0) {
            parsed.date = compact_date_to_iso(token);
            continue;
        }
        if !parsed.has_patch {
            if let Some(patch) = try_parse_inline_patch(token) {
                parsed.has_patch = true;
                parsed.patch = patch;
            }
        }
    }
    parsed
}

fn compare_numeric_version(current: &[i32], latest: &[i32]) -> i32 {
    let len = current.len().max(latest.len());
    for i in 0..len {
        let c = current.get(i).copied().unwrap_or(0);
        let l = latest.get(i).copied().unwrap_or(0);
        if l > c {
            return 1;
        }
        if l < c {
            return -1;
        }
    }
    0
}

fn read_patch_field(json: &Value) -> Option<i32> {
    let patch_value = json.get("patch")?;
    if let Some(unsigned) = patch_value.as_u64() {
        if unsigned > i32::MAX as u64 {
            return None;
        }
        return Some(unsigned as i32);
    }
    if let Some(integer) = patch_value.as_i64() {
        if !(0..=I32_MAX).contains(&integer) {
            return None;
        }
        return Some(integer as i32);
    }
    if let Some(text) = patch_value.as_str() {
        return try_parse_non_negative_int(text);
    }
    None
}

/// The numeric part of a version string (`1.2.3-abc` -> `1.2.3`).
pub fn extract_numeric_part(ver: &str) -> String {
    let start = find_numeric_start(ver);
    let end = find_numeric_end(ver, start);
    ver[start..end].to_string()
}

/// Extracts a compact `YYYYMMDD` date from a version suffix, as `YYYY-MM-DD`.
pub fn extract_date_from_version(version: &str) -> String {
    let numeric_start = find_numeric_start(version);
    let numeric_end = find_numeric_end(version, numeric_start);
    let suffix = &version[numeric_end..];
    extract_date_from_text(suffix)
        .map(|(date, _)| date)
        .unwrap_or_default()
}

/// True when `date2` is later than `date1` (ISO `YYYY-MM-DD`). Empty is never newer.
pub fn is_newer_date(date1: &str, date2: &str) -> bool {
    if date1.is_empty() || date2.is_empty() {
        return false;
    }
    date2 > date1
}

/// True when `latest` is a newer release than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    is_newer_version_with_metadata(current, latest, "", -1)
}

/// Version comparison that also considers patch metadata. `latest_date` is
/// accepted for API compatibility but does not participate in ordering.
pub fn is_newer_version_with_metadata(
    current: &str,
    latest: &str,
    latest_date: &str,
    latest_patch: i32,
) -> bool {
    let _ = latest_date;
    let current_version = parse_version(current);
    let latest_version = parse_version(latest);

    let numeric_compare =
        compare_numeric_version(&current_version.numbers, &latest_version.numbers);
    if numeric_compare > 0 {
        return true;
    }
    if numeric_compare < 0 {
        return false;
    }

    let metadata_has_patch = latest_patch >= 0;
    let latest_has_patch = metadata_has_patch || latest_version.has_patch;
    if latest_has_patch || current_version.has_patch {
        let resolved_latest_patch = if metadata_has_patch {
            latest_patch
        } else if latest_version.has_patch {
            latest_version.patch
        } else {
            0
        };
        let resolved_current_patch = if current_version.has_patch {
            current_version.patch
        } else {
            0
        };
        return resolved_latest_patch > resolved_current_patch;
    }
    false
}

fn read_string(json: &Value, key: &str) -> String {
    json.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

/// Parses release metadata from an already-decoded JSON value.
pub fn parse_version_info(json: &Value) -> Option<VersionInfo> {
    if !json.is_object() {
        return None;
    }
    let mut info = VersionInfo {
        version: read_string(json, "latest_version"),
        ..VersionInfo::default()
    };
    if info.version.is_empty() {
        info.version = read_string(json, "version");
    }
    if info.version.starts_with('v') || info.version.starts_with('V') {
        info.version.remove(0);
    }
    // Invalid/missing version data is a failed check, never "up to date".
    let numeric_end = find_numeric_end(&info.version, 0);
    let bytes = info.version.as_bytes();
    if numeric_end == 0
        || bytes[numeric_end - 1] == b'.'
        || (numeric_end < bytes.len()
            && (numeric_end + 1 == bytes.len()
                || (bytes[numeric_end] != b'-' && bytes[numeric_end] != b'+')))
    {
        return None;
    }
    for part in info.version[..numeric_end].split('.') {
        try_parse_non_negative_int(part)?;
    }
    info.release_name = read_string(json, "releaseName");
    info.release_notes = read_string(json, "releaseNotes");
    info.release_date = read_string(json, "releaseDate");
    info.patch = read_patch_field(json).unwrap_or(-1);
    Some(info)
}

/// Parses release metadata from JSON text; `None` on parse failure or invalid data.
pub fn parse_version_info_json(json: &str) -> Option<VersionInfo> {
    let value: Value = serde_json::from_str(json).ok()?;
    parse_version_info(&value)
}

/// True when `version` is a well-formed release version.
pub fn is_valid_app_version(version: &str) -> bool {
    let json = serde_json::json!({ "version": version });
    parse_version_info(&json).is_some()
}

/// The latest release label when `current` is older, otherwise `None`.
///
/// Missing or invalid peer versions are treated as legacy; the latest release
/// must still be valid.
pub fn available_app_update(current: &str, latest: &VersionInfo) -> Option<String> {
    if !is_valid_app_version(&latest.version)
        || (is_valid_app_version(current)
            && !is_newer_version_with_metadata(
                current,
                &latest.version,
                &latest.release_date,
                latest.patch,
            ))
    {
        return None;
    }
    // Include the effective patch even when it exists only in release metadata.
    // Build dates and hashes do not participate in release ordering.
    let parsed = parse_version(&latest.version);
    let mut label = extract_numeric_part(&latest.version);
    let patch = if latest.patch >= 0 {
        latest.patch
    } else {
        parsed.patch
    };
    if patch > 0 {
        label.push('-');
        label.push_str(&patch.to_string());
    }
    Some(label)
}

/// Mobile updates use `downloads[platform]`, never the desktop release at the
/// root. `None` means invalid/unavailable metadata; `Some("")` means up to date;
/// otherwise the newer release's display version.
pub fn check_platform_app_update(current: &str, json: &str, platform: &str) -> Option<String> {
    if !is_valid_app_version(current) {
        return None;
    }
    let manifest: Value = serde_json::from_str(json).ok()?;
    let latest = parse_version_info(manifest.get("downloads")?.get(platform)?)?;
    Some(available_app_update(current, &latest).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_and_patch_ordering() {
        assert!(is_newer_version_with_metadata(
            "v1.3.5-20260529",
            "v1.3.5-1-20260529",
            "",
            -1
        ));
        assert!(is_newer_version_with_metadata(
            "v1.3.5-2-20260530",
            "v1.3.5-3-20260529",
            "",
            -1
        ));
        assert!(!is_newer_version_with_metadata(
            "v1.3.5-3-20260529",
            "v1.3.5-2-20260530",
            "",
            -1
        ));
        assert!(is_newer_version_with_metadata(
            "v1.3.5-20260529-1",
            "v1.3.5-20260529-2",
            "",
            -1
        ));
        assert!(is_newer_version_with_metadata(
            "v1.3.5-9-20260530",
            "v1.3.5",
            "2026-05-31",
            10
        ));
        assert!(!is_newer_version_with_metadata(
            "v1.3.5-20260529",
            "v1.3.5-20260530",
            "",
            -1
        ));
        assert!(is_newer_version_with_metadata(
            "v1.3.5-9-20260529",
            "v1.3.6-1-20260529",
            "",
            -1
        ));
        assert!(!is_newer_version("1.3.5", "1.3.5"));
    }

    #[test]
    fn metadata_is_normalized() {
        let info = parse_version_info(&json!({
            "latest_version": "v1.3.5-20260529",
            "patch": "10",
            "releaseName": "Release",
            "releaseNotes": "Changes",
            "releaseDate": "2026-05-29"
        }))
        .expect("valid");
        assert_eq!(info.version, "1.3.5-20260529");
        assert_eq!(info.patch, 10);
        assert_eq!(info.release_name, "Release");
        assert_eq!(info.release_notes, "Changes");
        assert_eq!(info.release_date, "2026-05-29");

        let legacy = parse_version_info(&json!({ "version": "1.3.6" })).expect("valid");
        assert_eq!(legacy.version, "1.3.6");
        assert_eq!(legacy.patch, -1);
    }

    #[test]
    fn invalid_responses_fail() {
        for value in [
            json!(null),
            json!([]),
            json!({}),
            json!({ "version": false }),
            json!({ "version": "" }),
            json!({ "version": "unknown" }),
            json!({ "version": "1..2" }),
            json!({ "version": ".1.2" }),
            json!({ "version": "1.2." }),
            json!({ "version": "1.2-" }),
            json!({ "version": "999999999999999999999.2" }),
        ] {
            assert!(parse_version_info(&value).is_none(), "{value}");
        }
    }

    #[test]
    fn bad_optional_metadata_does_not_leak() {
        let info = parse_version_info(&json!({
            "version": "1.3.5",
            "patch": u64::MAX,
            "releaseName": null,
            "releaseNotes": 123
        }))
        .expect("valid");
        assert_eq!(info.patch, -1);
        assert!(info.release_name.is_empty());
        assert!(info.release_notes.is_empty());
        assert!(!is_newer_version("1.3.5", "1.3.5"));
    }

    #[test]
    fn available_update_labels() {
        let release = parse_version_info_json(r#"{"latest_version":"v1.5.3-20260928","patch":2}"#)
            .expect("valid");
        for version in ["1.5.3-2-20260927", "1.5.3-3-20260928", "1.6.0"] {
            assert!(
                available_app_update(version, &release).is_none(),
                "{version}"
            );
        }
        for version in ["", " ", "unknown", "ios-native", "1..5", "1.5-"] {
            assert!(!is_valid_app_version(version), "{version}");
            assert_eq!(
                available_app_update(version, &release).as_deref(),
                Some("1.5.3-2")
            );
        }
        for version in [
            "1.5.2",
            "v1.5.3-20260928",
            "1.5.3-1-20260929",
            "1.5.3-20260928-1",
        ] {
            assert_eq!(
                available_app_update(version, &release).as_deref(),
                Some("1.5.3-2"),
                "{version}"
            );
        }
        assert!(available_app_update("", &VersionInfo::default()).is_none());
    }

    #[test]
    fn invalid_release_json_gives_no_update() {
        for response in [
            "",
            "not JSON",
            "{}",
            "[]",
            r#"{"version":null}"#,
            r#"{"version":"unknown"}"#,
        ] {
            assert!(parse_version_info_json(response).is_none(), "{response}");
        }
    }

    #[test]
    fn platform_updates() {
        let manifest = r#"{"latest_version":"99.0.0","patch":99,
            "downloads":{"ios-arm64":{"version":"0.0.2-20261002"},
                         "android-arm64":{"version":"1.6.0-2-20261002"}}}"#;
        assert_eq!(
            check_platform_app_update("0.0.1", manifest, "ios-arm64").as_deref(),
            Some("0.0.2")
        );
        assert_eq!(
            check_platform_app_update("1.6.0", manifest, "android-arm64").as_deref(),
            Some("1.6.0-2")
        );
        for version in ["1.6.0-2", "1.6.0-3", "1.7.0"] {
            assert_eq!(
                check_platform_app_update(version, manifest, "android-arm64").as_deref(),
                Some(""),
                "{version}"
            );
        }
        assert_eq!(
            check_platform_app_update("0.0.2-20261001", manifest, "ios-arm64").as_deref(),
            Some("")
        );
        assert!(check_platform_app_update("", manifest, "ios-arm64").is_none());
        for response in [
            "not JSON",
            "[]",
            r#"{"version":"99.0.0"}"#,
            r#"{"downloads":[]}"#,
            r#"{"downloads":{"ios-arm64":null}}"#,
            r#"{"downloads":{"android-arm64":{"version":"99.0.0"}}}"#,
            r#"{"downloads":{"ios-arm64":{"url":"https://example.com/app.zip"}}}"#,
            r#"{"downloads":{"ios-arm64":{"version":"invalid"}}}"#,
        ] {
            assert!(
                check_platform_app_update("0.0.1", response, "ios-arm64").is_none(),
                "{response}"
            );
        }
        assert_eq!(
            check_platform_app_update(
                "1.6.0-2",
                r#"{"downloads":{"android-arm64":{"version":"1.6.0","patch":3}}}"#,
                "android-arm64"
            )
            .as_deref(),
            Some("1.6.0-3")
        );
    }

    #[test]
    fn helper_functions() {
        assert_eq!(extract_numeric_part("v1.2.3-abc"), "1.2.3");
        assert_eq!(
            extract_date_from_version("v1.2.3-20251113-abc"),
            "2025-11-13"
        );
        assert_eq!(extract_date_from_version("1.2.3"), "");
        assert!(is_newer_date("2026-05-29", "2026-05-31"));
        assert!(!is_newer_date("", "2026-05-31"));
    }
}
