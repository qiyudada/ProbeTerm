//! Small helpers that reproduce Python / JavaScript string semantics exactly.
//!
//! The legacy pipeline was Python called from Node; several observable outputs
//! depend on the precise behaviour of `str.splitlines()`, `isoformat()`,
//! `String(value)` or `text.split(/\r\n|\r|\n/)`.  Keeping these in one place
//! makes the ported modules read like the originals.

use chrono::{NaiveDateTime, Timelike};
use serde_json::Value;

/// Python `str.splitlines()` (no `keepends`).
pub fn py_splitlines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    let mut pending = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(std::mem::take(&mut current));
                pending = false;
            }
            '\n' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                out.push(std::mem::take(&mut current));
                pending = false;
            }
            _ => {
                current.push(ch);
                pending = true;
            }
        }
    }
    if pending {
        out.push(current);
    }
    out
}

/// Python text-mode read translation (`newline=None`): `\r\n` and `\r` become `\n`.
pub fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python `datetime.isoformat()` with `timespec="auto"` for a naive datetime.
pub fn py_isoformat(moment: &NaiveDateTime) -> String {
    let micros = moment.nanosecond() / 1000;
    if micros == 0 {
        moment.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        format!("{}.{:06}", moment.format("%Y-%m-%dT%H:%M:%S"), micros)
    }
}

/// Python `datetime.isoformat(timespec="milliseconds")`.
pub fn py_isoformat_ms(moment: &NaiveDateTime) -> String {
    let millis = moment.nanosecond() / 1_000_000;
    format!(
        "{}.{:03}",
        moment.format("%Y-%m-%dT%H:%M:%S"),
        millis.min(999)
    )
}

/// Python `datetime.isoformat(timespec="seconds")`.
pub fn py_isoformat_s(moment: &NaiveDateTime) -> String {
    moment.format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Naive datetime reduced to float seconds. Only differences are ever used, so
/// treating the wall clock as UTC is equivalent to Python's local-time reading.
pub fn naive_seconds(moment: &NaiveDateTime) -> f64 {
    let utc = moment.and_utc();
    utc.timestamp() as f64 + f64::from(utc.timestamp_subsec_micros()) / 1_000_000.0
}

/// Python `round(value, ndigits)` (correctly rounded, half-to-even on the exact value).
pub fn py_round(value: f64, ndigits: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{value:.ndigits$}").parse().unwrap_or(value)
}

/// Python `str(value)` for scalars that come out of YAML/JSON.
pub fn py_str_json(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(int) = number.as_u64() {
                int.to_string()
            } else {
                py_float_repr(number.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(py_repr_json).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", py_repr_str(key), py_repr_json(item)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

fn py_repr_json(value: &Value) -> String {
    match value {
        Value::String(text) => py_repr_str(text),
        other => py_str_json(other),
    }
}

/// Python `float.__repr__`.
pub fn py_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if value == value.trunc() && value.abs() < 1e16 {
        return format!("{value:.1}");
    }
    let text = format!("{value}");
    if value.abs() >= 1e16 || (value != 0.0 && value.abs() < 1e-4) {
        let formatted = format!("{value:e}");
        // Rust: 1e20 / 1.5e-7; Python: 1e+20 / 1.5e-07
        if let Some((mantissa, exponent)) = formatted.split_once('e') {
            let (sign, digits) = match exponent.strip_prefix('-') {
                Some(rest) => ('-', rest),
                None => ('+', exponent),
            };
            return format!("{mantissa}e{sign}{digits:0>2}");
        }
    }
    text
}

/// Python `repr(str)` (enough for error messages).
pub fn py_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if (0x80..0xa0).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python truthiness of a JSON value.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// JavaScript truthiness of a JSON value.
pub fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number
            .as_f64()
            .map(|n| n != 0.0 && !n.is_nan())
            .unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JavaScript `String(value)`.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(int) = number.as_u64() {
                int.to_string()
            } else {
                let float = number.as_f64().unwrap_or(0.0);
                if float == float.trunc() && float.abs() < 1e21 {
                    format!("{float:.0}")
                } else {
                    format!("{float}")
                }
            }
        }
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JavaScript `String(value || '')` for an optional field.
pub fn js_string_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
    }
}

fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// JavaScript `String.prototype.trim()`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// JavaScript `text.split(/\r\n|\r|\n/)` (keeps a trailing empty piece).
pub fn js_split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                out.push(&text[start..index]);
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
                start = index + 1;
            }
            b'\n' => {
                out.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    out.push(&text[start..]);
    out
}

/// `text ? text.split(/\r\n|\r|\n/).length : 0` as used by app-server.js.
pub fn js_line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        js_split_lines(text).len()
    }
}

/// JavaScript `string.length` (UTF-16 code units).
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// JavaScript `string.slice(0, n)` counted in UTF-16 code units. A surrogate
/// pair straddling the cut is dropped rather than split.
pub fn js_slice_prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if used + width > units {
            return &text[..index];
        }
        used += width;
    }
    text
}

/// Python `text[:n]` (code points).
pub fn py_prefix(text: &str, chars: usize) -> &str {
    match text.char_indices().nth(chars) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Python `text[-n:]` (code points).
pub fn py_suffix(text: &str, chars: usize) -> &str {
    let total = text.chars().count();
    if chars >= total {
        return text;
    }
    match text.char_indices().nth(total - chars) {
        Some((index, _)) => &text[index..],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(py_splitlines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(py_splitlines("a\r\nb\rc"), vec!["a", "b", "c"]);
        assert_eq!(py_splitlines("a\n\nb"), vec!["a", "", "b"]);
        assert_eq!(py_splitlines("a\u{0c}b"), vec!["a", "b"]);
        assert!(py_splitlines("").is_empty());
    }

    #[test]
    fn js_split_keeps_trailing_piece() {
        assert_eq!(js_split_lines("a\r\nb\n"), vec!["a", "b", ""]);
        assert_eq!(js_line_count(""), 0);
        assert_eq!(js_line_count("x"), 1);
    }

    #[test]
    fn py_float_repr_matches() {
        assert_eq!(py_float_repr(1.0), "1.0");
        assert_eq!(py_float_repr(1.5), "1.5");
        assert_eq!(py_float_repr(1e20), "1e+20");
        assert_eq!(py_float_repr(1.5e-7), "1.5e-07");
    }

    #[test]
    fn js_string_matches() {
        assert_eq!(js_string(&serde_json::json!(8)), "8");
        assert_eq!(js_string(&serde_json::json!(8.0)), "8");
        assert_eq!(js_string(&serde_json::json!(8.5)), "8.5");
        assert_eq!(js_string_or_empty(Some(&serde_json::json!(0))), "");
    }
}
