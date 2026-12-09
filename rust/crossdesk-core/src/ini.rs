//! `common/SimpleIni.h` subset used by `config.ini`.
//!
//! Parsing follows SimpleIni: `;`/`#` comments, `[section]` headers, `key = value`
//! with surrounding whitespace trimmed, ASCII case-insensitive section and key
//! lookup, and duplicate keys resolving to the last value. Saving keeps section
//! and key order, writes `key = value`, and prepends the UTF-8 BOM the desktop
//! has always written.
//!
//! shortcut: SimpleIni's optional multi-key, multi-line (`<<<TAG`) and quoted
//! value modes are off in the desktop build, so they are not implemented here.

use std::fmt::Write as _;
use std::path::Path;

pub struct Ini {
    sections: Vec<Section>,
}

struct Section {
    name: String,
    comment: Option<String>,
    entries: Vec<Entry>,
}

struct Entry {
    key: String,
    comment: Option<String>,
    value: String,
}

fn normal(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_uppercase() {
                ch.to_ascii_lowercase()
            } else {
                ch
            }
        })
        .collect()
}

impl Default for Ini {
    fn default() -> Self {
        Self::new()
    }
}

impl Ini {
    pub fn new() -> Self {
        Self {
            sections: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(path)?;
        Ok(Self::parse(&String::from_utf8_lossy(&bytes)))
    }

    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut ini = Self::new();
        let mut section: Option<usize> = None;
        let mut comment: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                comment = None;
                continue;
            }
            if trimmed.starts_with(';') || trimmed.starts_with('#') {
                match &mut comment {
                    Some(existing) => {
                        existing.push('\n');
                        existing.push_str(trimmed);
                    }
                    None => comment = Some(trimmed.to_string()),
                }
                continue;
            }
            if trimmed.starts_with('[') {
                if let Some(name) = section_name(trimmed) {
                    let index = ini.ensure_section(&name);
                    ini.sections[index].comment = comment.take();
                    section = Some(index);
                } else {
                    comment = None;
                }
                continue;
            }
            let Some(index) = section else {
                // Entries before any section header are invalid in SimpleIni.
                comment = None;
                continue;
            };
            let Some((key, value)) = trimmed.split_once('=') else {
                comment = None;
                continue;
            };
            let key = key.trim_end();
            if key.is_empty() {
                comment = None;
                continue;
            }
            let value = value.trim();
            let section = &mut ini.sections[index];
            match section
                .entries
                .iter_mut()
                .find(|entry| normal(&entry.key) == normal(key))
            {
                Some(entry) => entry.value = value.to_string(),
                None => section.entries.push(Entry {
                    key: key.to_string(),
                    comment: comment.take(),
                    value: value.to_string(),
                }),
            }
            comment = None;
        }
        ini
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.find(section, key).map(|entry| entry.value.as_str())
    }

    /// `GetLongValue`: decimal, or hex after `0x`; empty or malformed text
    /// falls back to `default` (out-of-range values saturate like `strtol`).
    pub fn get_long(&self, section: &str, key: &str, default: i64) -> i64 {
        let Some(value) = self.get(section, key) else {
            return default;
        };
        if value.is_empty() {
            return default;
        }
        parse_long(value).unwrap_or(default)
    }

    /// `GetBoolValue`: first character decides; unknown text keeps `default`.
    pub fn get_bool(&self, section: &str, key: &str, default: bool) -> bool {
        let Some(value) = self.get(section, key) else {
            return default;
        };
        match value.chars().next() {
            Some('t' | 'T' | 'y' | 'Y' | '1') => true,
            Some('f' | 'F' | 'n' | 'N' | '0') => false,
            Some('o' | 'O') => match value.chars().nth(1) {
                Some('n' | 'N') => true,
                Some('f' | 'F') => false,
                _ => default,
            },
            _ => default,
        }
    }

    pub fn get_long_value_exists(&self, section: &str, key: &str) -> bool {
        self.get(section, key).is_some()
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let index = self.ensure_section(section);
        let target = &mut self.sections[index];
        match target
            .entries
            .iter_mut()
            .find(|entry| normal(&entry.key) == normal(key))
        {
            Some(entry) => entry.value = value.to_string(),
            None => target.entries.push(Entry {
                key: key.to_string(),
                comment: None,
                value: value.to_string(),
            }),
        }
    }

    pub fn set_long(&mut self, section: &str, key: &str, value: i64) {
        self.set(section, key, &value.to_string());
    }

    pub fn set_bool(&mut self, section: &str, key: &str, value: bool) {
        self.set(section, key, if value { "true" } else { "false" });
    }

    /// Remove a key. Returns whether it existed.
    pub fn delete(&mut self, section: &str, key: &str) -> bool {
        let Some(index) = self.find_section(section) else {
            return false;
        };
        let entries = &mut self.sections[index].entries;
        let Some(position) = entries
            .iter()
            .position(|entry| normal(&entry.key) == normal(key))
        else {
            return false;
        };
        entries.remove(position);
        true
    }

    pub fn render(&self) -> String {
        let newline = if cfg!(windows) { "\r\n" } else { "\n" };
        let mut output = String::from("\u{feff}");
        let mut first = true;
        for section in &self.sections {
            if !first {
                output.push_str(newline);
            }
            first = false;
            if let Some(comment) = &section.comment {
                for line in comment.lines() {
                    output.push_str(line);
                    output.push_str(newline);
                }
            }
            let _ = writeln!(output, "[{}]", section.name);
            for entry in &section.entries {
                if let Some(comment) = &entry.comment {
                    for line in comment.lines() {
                        output.push_str(line);
                        output.push_str(newline);
                    }
                }
                let _ = write!(output, "{} = {}", entry.key, entry.value);
                output.push_str(newline);
            }
        }
        output
    }

    fn find(&self, section: &str, key: &str) -> Option<&Entry> {
        let index = self.find_section(section)?;
        self.sections[index]
            .entries
            .iter()
            .find(|entry| normal(&entry.key) == normal(key))
    }

    fn find_section(&self, name: &str) -> Option<usize> {
        self.sections
            .iter()
            .position(|section| normal(&section.name) == normal(name))
    }

    fn ensure_section(&mut self, name: &str) -> usize {
        if let Some(index) = self.find_section(name) {
            return index;
        }
        self.sections.push(Section {
            name: name.to_string(),
            comment: None,
            entries: Vec::new(),
        });
        self.sections.len() - 1
    }
}

fn section_name(line: &str) -> Option<String> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    Some(rest[..end].trim().to_string())
}

/// `strtol` semantics for base 10 (`0x` handled by the caller path): an optional
/// sign, then at least one digit, and nothing else. Overflow saturates.
fn parse_long(text: &str) -> Option<i64> {
    let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => {
            if hex.is_empty() {
                return None;
            }
            (hex, 16)
        }
        None => (text, 10),
    };
    let (negative, digits) = match digits.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, digits.strip_prefix('+').unwrap_or(digits)),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix)? as i64;
        value = match value
            .checked_mul(radix as i64)
            .and_then(|value| value.checked_add(digit))
        {
            Some(value) => value,
            None => {
                return Some(if negative { i64::MIN } else { i64::MAX });
            }
        };
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::Ini;

    const SAMPLE: &str = "\u{feff}; file comment\n[Settings]\n; key comment\nlanguage = 1\n# another\nip_direct_only = yes\n\n[Other]\nkey=value with spaces  \n";

    #[test]
    fn parses_sections_keys_and_bools() {
        let ini = Ini::parse(SAMPLE);
        assert_eq!(ini.get("settings", "LANGUAGE"), Some("1"));
        assert_eq!(ini.get_long("Settings", "language", 10), 1);
        assert!(ini.get_bool("Settings", "ip_direct_only", false));
        assert!(ini.get_bool("Settings", "missing", true));
        assert_eq!(ini.get("Other", "key"), Some("value with spaces"));
        assert_eq!(ini.get_long("Settings", "missing", 7), 7);
    }

    #[test]
    fn long_values_follow_strtol() {
        let ini = Ini::parse("[S]\na=0x10\nb=-5\nc=12x\nd=\ne=+7\n");
        assert_eq!(ini.get_long("S", "a", 0), 16);
        assert_eq!(ini.get_long("S", "b", 0), -5);
        assert_eq!(ini.get_long("S", "c", 42), 42);
        assert_eq!(ini.get_long("S", "d", 42), 42);
        assert_eq!(ini.get_long("S", "e", 42), 7);
    }

    #[test]
    fn duplicate_keys_keep_the_last_value_and_first_position() {
        let ini = Ini::parse("[S]\na=1\nb=2\na=3\n");
        assert_eq!(ini.get("S", "a"), Some("3"));
        let saved = ini.render();
        assert_eq!(saved, "\u{feff}[S]\na = 3\nb = 2\n");
    }

    #[test]
    fn saves_in_load_order_with_bom_and_comments() {
        let mut ini = Ini::parse(SAMPLE);
        ini.set("Settings", "language", "2");
        ini.set("Settings", "new_key", "x");
        assert!(ini.delete("Settings", "ip_direct_only"));
        assert!(!ini.delete("Settings", "ip_direct_only"));
        let saved = ini.render();
        assert!(saved.starts_with("\u{feff}"));
        assert!(saved.contains("[Settings]\n; key comment\nlanguage = 2\n"));
        assert!(saved.contains("new_key = x\n"));
        assert!(!saved.contains("ip_direct_only"));
    }

    #[test]
    fn creates_missing_sections_at_the_end() {
        let mut ini = Ini::parse("[A]\nx=1\n");
        ini.set("B", "y", "2");
        assert_eq!(ini.render(), "\u{feff}[A]\nx = 1\n\n[B]\ny = 2\n");
    }
}
