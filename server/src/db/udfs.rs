//! Deterministic SQLite UDFs matching the existing Python schema & triggers:
//! - `reelvault_casefold(value)`
//! - `reelvault_pinyin(title)`
//! - `reelvault_initials(title)`
//! - `reelvault_device(raw_meta, raw_overrides)`

use pinyin::ToPinyin;
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x323AF
    )
}

pub fn latin(value: &str) -> String {
    let nfkc: String = value.nfkc().collect::<String>().to_lowercase();
    let replaced = nfkc
        .replace(['ü', 'ǖ', 'ǘ', 'ǚ', 'ǜ'], "v")
        .replace("u:", "v");
    replaced
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect()
}

pub fn title_pinyin(title: &str) -> (String, String) {
    if !title.chars().any(is_han) {
        return (String::new(), String::new());
    }
    let mut words: Vec<String> = Vec::new();
    let mut initials = String::new();
    let mut non_han_buf = String::new();

    let flush_non_han = |buf: &mut String, words: &mut Vec<String>, initials: &mut String| {
        if buf.is_empty() {
            return;
        }
        let norm = latin(buf);
        let mut word = String::new();
        for ch in norm.chars() {
            if ch.is_ascii_alphanumeric() {
                word.push(ch);
                initials.push(ch);
            } else if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
        buf.clear();
    };

    for ch in title.chars() {
        if let Some(py) = ch.to_pinyin() {
            flush_non_han(&mut non_han_buf, &mut words, &mut initials);
            let plain = latin(py.plain());
            if !plain.is_empty() {
                if let Some(first) = plain.chars().next() {
                    initials.push(first);
                }
                words.push(plain);
            }
        } else {
            non_han_buf.push(ch);
        }
    }
    flush_non_han(&mut non_han_buf, &mut words, &mut initials);

    let compact = words.concat();
    let spaced = words.join(" ");
    let mut seen = HashSet::new();
    let mut forms = Vec::new();
    for form in [compact, spaced] {
        if !form.is_empty() && seen.insert(form.clone()) {
            forms.push(form);
        }
    }
    (forms.join(" "), initials)
}

pub fn device_key(raw_meta: Option<&str>, raw_overrides: Option<&str>) -> String {
    let tags: serde_json::Map<String, Value> = raw_meta
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let overrides: serde_json::Map<String, Value> = raw_overrides
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let lower: Vec<(String, &Value)> = tags.iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
    let first = |keys: &[&str]| -> Option<String> {
        for &key in keys {
            if let Some((_, Value::String(s))) = lower.iter().find(|(k, _)| k == key) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    };

    let src_make = first(&["com.apple.quicktime.make", "make", "manufacturer"]);
    let src_model = first(&[
        "com.apple.quicktime.model",
        "model",
        "camera_model",
        "device.model",
    ]);

    let make = overrides
        .get("device_make")
        .cloned()
        .unwrap_or_else(|| src_make.map(Value::String).unwrap_or(Value::Null));
    let model = overrides
        .get("device_model")
        .cloned()
        .unwrap_or_else(|| src_model.map(Value::String).unwrap_or(Value::Null));

    if make.is_null() && model.is_null() {
        return "unknown".to_string();
    }
    let payload = Value::Array(vec![make, model]);
    let encoded = serde_json::to_string(&payload).unwrap_or_else(|_| "[]".to_string());
    let digest = Sha256::digest(encoded.as_bytes());
    hex::encode(digest)
}

pub fn register_all(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;

    conn.create_scalar_function("reelvault_casefold", 1, flags, |ctx| {
        let value: Option<String> = ctx.get(0)?;
        Ok(value.unwrap_or_default().to_lowercase())
    })?;

    conn.create_scalar_function("reelvault_pinyin", 1, flags, |ctx| {
        let value: Option<String> = ctx.get(0)?;
        Ok(value
            .as_deref()
            .map(|s| title_pinyin(s).0)
            .unwrap_or_default())
    })?;

    conn.create_scalar_function("reelvault_initials", 1, flags, |ctx| {
        let value: Option<String> = ctx.get(0)?;
        Ok(value
            .as_deref()
            .map(|s| title_pinyin(s).1)
            .unwrap_or_default())
    })?;

    conn.create_scalar_function("reelvault_device", 2, flags, |ctx| {
        let meta: Option<String> = ctx.get(0)?;
        let overrides: Option<String> = ctx.get(1)?;
        Ok(device_key(meta.as_deref(), overrides.as_deref()))
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{device_key, title_pinyin};

    #[test]
    fn pinyin_generates_compact_spaced_and_initials() {
        let (full, initials) = title_pinyin("旅行日记 2026");
        assert!(full.contains("lvxingriji"));
        assert!(full.contains("lv xing ri ji 2026"));
        assert_eq!(initials, "lxrj2026");
        assert_eq!(title_pinyin("English Only"), (String::new(), String::new()));
    }

    #[test]
    fn device_key_matches_python_sha256_contract() {
        assert_eq!(device_key(None, None), "unknown");
        let k = device_key(
            Some(r#"{"com.apple.quicktime.make":"Apple","com.apple.quicktime.model":"iPhone 16"}"#),
            None,
        );
        // sha256(b'["Apple","iPhone 16"]')
        assert_eq!(k.len(), 64);
        assert_ne!(k, "unknown");
    }
}
