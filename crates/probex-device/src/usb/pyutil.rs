//! Small helpers that reproduce Python semantics the reference implementation relies
//! on (`str()` of JSON values, `str.strip()`, `int(text, base)`), so ported code can
//! say what the original said without each call site re-deriving the edge cases.

use serde_json::Value;

/// `str.strip()`: Python treats the ASCII separators 0x1C-0x1F as whitespace too.
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `str(value)` for a JSON-decoded value.
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Python truthiness of a JSON-decoded value.
pub(crate) fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `int(text, base)` for bases 10 and 16: surrounding whitespace, a sign, a `0x`
/// prefix (base 16 only) and single underscores between digits are accepted.
pub(crate) fn py_int(text: &str, base: u32) -> Option<i64> {
    let mut body = py_strip(text);
    let negative = body.starts_with('-');
    if body.starts_with('+') || body.starts_with('-') {
        body = &body[1..];
    }
    if base == 16 {
        if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            body = rest.strip_prefix('_').unwrap_or(rest);
        }
    }
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let digits: String = body.chars().filter(|c| *c != '_').collect();
    let value = i64::from_str_radix(&digits, base).ok()?;
    Some(if negative { -value } else { value })
}

/// Strip the ` (os error N)` suffix Rust adds, leaving what Python's `strerror` says.
pub(crate) fn strerror(err: &std::io::Error) -> String {
    let text = err.to_string();
    match text.rfind(" (os error ") {
        Some(index) if text.ends_with(')') => text[..index].to_string(),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_parsing_matches_python() {
        assert_eq!(py_int("2c7c", 16), Some(0x2c7c));
        assert_eq!(py_int(" 0x10\n", 16), Some(16));
        assert_eq!(py_int(" 2", 10), Some(2));
        assert_eq!(py_int("", 10), None);
        assert_eq!(py_int("??", 16), None);
        assert_eq!(py_int("1_0", 10), Some(10));
    }
}
