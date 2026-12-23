//! Python-flavoured coercion of tool arguments and the `json.dumps` wire format.
//!
//! The tool handlers in `mcp_server.py` read their arguments with `int(...)`,
//! `float(...)`, `bool(...)` and `str(...)`; agents rely on the leniency that
//! gives (`"115200"` is a valid baud rate, `0` is a false flag). These helpers
//! reproduce those conversions, including the error texts.

use std::io::{self, Write};

use probex_analysis::util::{py_repr_str, py_str_json, py_truthy};
use probex_domain::{ErrorCode, ProbeXError};
use serde_json::{Map, Value};

/// A tool-level failure: reported to the caller as `isError: true` with this text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

/// An engine error surfacing through a tool. Python reported these as
/// `f"{type(exc).__name__}: {exc}"`; the validation errors that used to be
/// `ValueError`s keep that name, everything else carries its stable code.
impl From<ProbeXError> for ToolError {
    fn from(err: ProbeXError) -> Self {
        match err.code {
            ErrorCode::BadRequest | ErrorCode::BadConfig => {
                Self(format!("ValueError: {}", err.message))
            }
            code => Self(format!("{}: {}", code.as_str(), err.message)),
        }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

pub type Args = Map<String, Value>;

/// `arguments.get(key)`, with JSON `null` treated as absent.
pub fn get<'a>(args: &'a Args, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|value| !value.is_null())
}

/// Python `repr()` of a JSON value, for error messages.
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::String(text) => py_repr_str(text),
        other => py_str_json(other),
    }
}

/// `str(value)`.
pub fn py_str(value: &Value) -> String {
    py_str_json(value)
}

/// `bool(arguments.get(key, default))`.
pub fn flag(args: &Args, key: &str, default: bool) -> bool {
    match args.get(key) {
        None => default,
        Some(value) => py_truthy(value),
    }
}

/// `_require`: present and not blank once stringified.
pub fn require(args: &Args, key: &str) -> ToolResult<String> {
    match get(args, key) {
        Some(value) if !py_str(value).trim().is_empty() => Ok(py_str(value)),
        _ => Err(ToolError::new(format!("Missing required argument: {key}"))),
    }
}

/// `str(arguments.get(key) or "")`: the value when truthy, else empty.
pub fn truthy_str(args: &Args, key: &str) -> String {
    match args.get(key) {
        Some(value) if py_truthy(value) => py_str(value),
        _ => String::new(),
    }
}

fn parse_py_float(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let lowered = trimmed.to_ascii_lowercase();
    let unsigned = lowered.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "infinity" | "nan") {
        return lowered.parse::<f64>().ok().or(Some(f64::NAN));
    }
    if trimmed.is_empty() || trimmed.contains("__") {
        return None;
    }
    trimmed.replace('_', "").parse::<f64>().ok()
}

fn value_as_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::String(text) => parse_py_float(text),
        _ => None,
    }
}

/// `_opt_float`: `None`/`""` are absent, anything else must be a number.
pub fn opt_float(args: &Args, key: &str) -> ToolResult<Option<f64>> {
    match get(args, key) {
        None => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(value) => value_as_float(value).map(Some).ok_or_else(|| {
            ToolError::new(format!(
                "Argument {} must be a number, got {}",
                py_repr_str(key),
                py_repr(value)
            ))
        }),
    }
}

/// `_opt_int`: `_opt_float` truncated toward zero.
pub fn opt_int(args: &Args, key: &str) -> ToolResult<Option<i64>> {
    Ok(opt_float(args, key)?.map(|value| value.trunc() as i64))
}

/// `int(value)`.
pub fn py_int(value: &Value) -> ToolResult<i64> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))
            .ok_or_else(|| {
                ToolError::new("OverflowError: cannot convert float infinity to integer")
            }),
        Value::String(text) => {
            let trimmed = text.trim();
            let digits = trimmed.trim_start_matches(['+', '-']);
            let valid = !digits.is_empty()
                && !digits.starts_with('_')
                && !digits.ends_with('_')
                && !digits.contains("__")
                && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
            valid
                .then(|| trimmed.replace('_', "").parse::<i64>().ok())
                .flatten()
                .ok_or_else(|| {
                    ToolError::new(format!(
                        "ValueError: invalid literal for int() with base 10: {}",
                        py_repr_str(text)
                    ))
                })
        }
        other => Err(ToolError::new(format!(
            "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type_name(other)
        ))),
    }
}

/// `float(value)`.
pub fn py_float(value: &Value) -> ToolResult<f64> {
    value_as_float(value).ok_or_else(|| match value {
        Value::String(text) => ToolError::new(format!(
            "ValueError: could not convert string to float: {}",
            py_repr_str(text)
        )),
        other => ToolError::new(format!(
            "TypeError: float() argument must be a string or a real number, not '{}'",
            py_type_name(other)
        )),
    })
}

/// `int(arguments.get(key, default))`.
pub fn int_or(args: &Args, key: &str, default: i64) -> ToolResult<i64> {
    get(args, key).map(py_int).unwrap_or(Ok(default))
}

/// `float(arguments.get(key, default))`.
pub fn float_or(args: &Args, key: &str, default: f64) -> ToolResult<f64> {
    get(args, key).map(py_float).unwrap_or(Ok(default))
}

fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `serde_json` formatter producing Python's `json.dumps` default separators
/// (`", "` and `": "`), so each JSON-RPC line matches the Python server's bytes.
struct PySeparators;

impl serde_json::ser::Formatter for PySeparators {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps_line(value: &Value) -> String {
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, PySeparators);
    serde::Serialize::serialize(value, &mut serializer).expect("serializing a Value cannot fail");
    String::from_utf8(out).expect("serde_json emits UTF-8")
}

/// `json.dumps(value, ensure_ascii=False, indent=2)`.
pub fn dumps_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("serializing a Value cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> Args {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn dumps_line_uses_python_separators() {
        let line = dumps_line(&json!({"a": [1, 2], "b": {"c": "雪"}}));
        assert_eq!(line, r#"{"a": [1, 2], "b": {"c": "雪"}}"#);
    }

    #[test]
    fn numbers_are_coerced_like_python() {
        let a = args(json!({"b": "921600", "f": "2.5", "bad": "x", "t": true, "e": ""}));
        assert_eq!(int_or(&a, "b", 0).unwrap(), 921600);
        assert_eq!(int_or(&a, "missing", 7).unwrap(), 7);
        assert_eq!(float_or(&a, "f", 0.0).unwrap(), 2.5);
        assert_eq!(opt_float(&a, "e").unwrap(), None);
        assert_eq!(opt_int(&a, "f").unwrap(), Some(2));
        assert_eq!(int_or(&a, "t", 0).unwrap(), 1);
        assert!(int_or(&a, "bad", 0)
            .unwrap_err()
            .0
            .contains("invalid literal"));
        assert_eq!(
            opt_float(&a, "bad").unwrap_err().0,
            "Argument 'bad' must be a number, got 'x'"
        );
    }

    #[test]
    fn require_rejects_blank_values() {
        let a = args(json!({"port": "  ", "n": 3}));
        assert_eq!(
            require(&a, "port").unwrap_err().0,
            "Missing required argument: port"
        );
        assert_eq!(require(&a, "n").unwrap(), "3");
    }
}
