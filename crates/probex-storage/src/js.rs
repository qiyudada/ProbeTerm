//! Just enough JavaScript value semantics to port app-server.js faithfully.
//!
//! The desktop profile used to be sanitised by plain JS (`String(x)`,
//! `Number(x)`, `x || fallback`, `JSON.stringify(x, null, 2)`). Profiles on disk
//! were written by that code and hand-edited by users, so the Rust port has to
//! coerce odd values (strings for numbers, arrays for objects, `null`s) the same
//! way, and write the file back byte-for-byte as JS did.
//!
//! `Option<&Value>` models a JS value where `None` is `undefined`.

use probex_domain::{ProbeXError, Result};
use serde_json::{Map, Value};

/// JS truthiness.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// `typeof v === 'object' && v !== null` (arrays included, as in JS).
pub fn is_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_)) | Some(Value::Array(_)))
}

/// Optional-chaining property read (`v?.key`): never fails.
pub fn get<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    match value? {
        Value::Object(map) => map.get(key),
        Value::Array(items) => array_index(key).and_then(|i| items.get(i)),
        _ => None,
    }
}

/// Strict property read (`v.key`): a TypeError when `v` is null/undefined.
pub fn prop<'a>(value: Option<&'a Value>, key: &str) -> Result<Option<&'a Value>> {
    match value {
        None | Some(Value::Null) => Err(type_error(key, value)),
        other => Ok(get(other, key)),
    }
}

fn type_error(key: &str, value: Option<&Value>) -> ProbeXError {
    let what = if value.is_none() { "undefined" } else { "null" };
    ProbeXError::bad_request(format!(
        "TypeError: Cannot read properties of {what} (reading '{key}')"
    ))
}

fn array_index(key: &str) -> Option<usize> {
    if key == "0" {
        return Some(0);
    }
    if key.starts_with('0') || key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    (n < u32::MAX as u64).then_some(n as usize)
}

/// `a || b`.
pub fn or<'a>(a: Option<&'a Value>, b: &'a Value) -> &'a Value {
    match a {
        Some(v) if truthy(Some(v)) => v,
        _ => b,
    }
}

/// `String(v)`.
pub fn to_js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => to_js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `String(v || '')`, the most common coercion in app-server.js.
pub fn str_or_empty(value: Option<&Value>) -> String {
    if truthy(value) {
        to_js_string(value)
    } else {
        String::new()
    }
}

/// `Number(v)`.
pub fn to_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => string_to_number(s),
        Some(arr @ Value::Array(_)) => string_to_number(&to_js_string(Some(arr))),
        Some(Value::Object(_)) => f64::NAN,
    }
}

fn string_to_number(text: &str) -> f64 {
    let s = trim(text);
    if s.is_empty() {
        return 0.0;
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let lower = s.get(..2).map(str::to_ascii_lowercase);
    let radix = match lower.as_deref() {
        Some("0x") => Some(16),
        Some("0o") => Some(8),
        Some("0b") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &s[2..];
        if digits.is_empty() {
            return f64::NAN;
        }
        let mut acc = 0f64;
        for ch in digits.chars() {
            match ch.to_digit(radix) {
                Some(d) => acc = acc * f64::from(radix) + f64::from(d),
                None => return f64::NAN,
            }
        }
        return acc;
    }
    static DECIMAL: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"^[+-]?([0-9]+\.?[0-9]*|\.[0-9]+)([eE][+-]?[0-9]+)?$").unwrap()
    });
    if !DECIMAL.is_match(s) {
        return f64::NAN;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Number.prototype.toString()` for finite and non-finite numbers.
pub fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // `{:e}` is the shortest round-trip representation: "1.2345e3".
    let exp_form = format!("{:e}", x.abs());
    let (mantissa, exp) = exp_form.split_once('e').unwrap_or((&exp_form, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().unwrap_or(0) + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e >= 0 { "+" } else { "-" };
        if k == 1 {
            format!("{digits}e{e_sign}{}", e.abs())
        } else {
            format!("{}.{}e{e_sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

/// A JS number as a JSON value: integral values become integers so that both
/// serde and [`stringify_pretty`] print `9600`, not `9600.0`.
pub fn number_value(x: f64) -> Value {
    if x == 0.0 {
        return Value::from(0);
    }
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        return Value::from(x as i64);
    }
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim()` (JS whitespace set, which differs from Rust's).
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `str.slice(0, n)` counted in UTF-16 code units, as JS does.
pub fn utf16_prefix(s: &str, n: usize) -> String {
    let mut units = 0;
    let mut end = 0;
    for (i, ch) in s.char_indices() {
        let len = ch.len_utf16();
        if units + len > n {
            break;
        }
        units += len;
        end = i + ch.len_utf8();
    }
    s[..end].to_string()
}

/// `{ ...value }` for a JSON value.
pub fn spread(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        Some(Value::String(s)) => s
            .chars()
            .enumerate()
            .map(|(i, c)| (i.to_string(), Value::String(c.to_string())))
            .collect(),
        _ => Map::new(),
    }
}

/// Assign into a map with JS semantics for `undefined` (removes the key).
pub fn assign(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    match value {
        Some(v) => {
            map.insert(key.to_string(), v.clone());
        }
        None => {
            map.shift_remove(key);
        }
    }
}

/// `JSON.stringify(value, null, 2)`, byte-for-byte.
pub fn stringify_pretty(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                out.push_str(&number_to_string(f));
            } else {
                out.push_str("null");
            }
        }
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                write_value(out, item, depth + 1);
            }
            newline(out, depth);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (key, item)) in js_key_order(map).into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                write_string(out, key);
                out.push_str(": ");
                write_value(out, item, depth + 1);
            }
            newline(out, depth);
            out.push('}');
        }
    }
}

/// JS objects list integer-like keys first, ascending, then the rest in
/// insertion order.
fn js_key_order(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(usize, &String, &Value)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in map {
        match array_index(k) {
            Some(i) => indexed.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    indexed.sort_by_key(|(i, _, _)| *i);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

fn newline(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn number_formatting_matches_js() {
        for (x, s) in [
            (1.0, "1"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1.5e-7, "1.5e-7"),
            (0.000001, "0.000001"),
            (-2.5, "-2.5"),
            (123456789.125, "123456789.125"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
        ] {
            assert_eq!(number_to_string(x), s, "{x}");
        }
    }

    #[test]
    fn number_coercion_matches_js() {
        let cases = [
            (json!(" 12 "), 12.0),
            (json!(""), 0.0),
            (json!("0x10"), 16.0),
            (json!("1e3"), 1000.0),
            (json!([5]), 5.0),
            (json!([]), 0.0),
            (json!(true), 1.0),
            (json!(null), 0.0),
            (json!(".5"), 0.5),
            (json!("5."), 5.0),
        ];
        for (v, n) in cases {
            assert_eq!(to_number(Some(&v)), n, "{v}");
        }
        for v in [
            json!("12px"),
            json!({}),
            json!("inf"),
            json!("1_000"),
            json!([1, 2]),
        ] {
            assert!(to_number(Some(&v)).is_nan(), "{v}");
        }
        assert_eq!(to_number(Some(&json!("Infinity"))), f64::INFINITY);
    }

    #[test]
    fn string_coercion_matches_js() {
        assert_eq!(
            to_js_string(Some(&json!([1, null, [2, 3], {}]))),
            "1,,2,3,[object Object]"
        );
        assert_eq!(to_js_string(Some(&json!(1e21))), "1e+21");
        assert_eq!(trim("\u{feff} a\u{a0}"), "a");
        assert_eq!(trim("\u{85}a"), "\u{85}a");
        assert_eq!(utf16_prefix("a😀b", 2), "a");
    }

    #[test]
    fn stringify_orders_integer_keys_first() {
        let v: Value = serde_json::from_str(r#"{"b":1,"10":2,"2":[],"a":{}}"#).unwrap();
        assert_eq!(
            stringify_pretty(&v),
            "{\n  \"2\": [],\n  \"10\": 2,\n  \"b\": 1,\n  \"a\": {}\n}"
        );
    }
}
