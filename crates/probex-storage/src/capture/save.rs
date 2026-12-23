//! Log/capture save helpers from app-server.js (`saveSessionCapture`,
//! `exportLogToPath`, `saveLogFile` and their path helpers).
//!
//! Request bodies are taken as `serde_json::Value` and coerced with JS rules.

use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use probex_domain::{ProbeXError, Result};
use regex::Regex;
use serde_json::{json, Value};

use crate::fsutil::{node_basename, resolve_path};
use crate::js::{get, str_or_empty, to_js_string, trim, truthy};

/// `text ? text.split(/\r\n|\r|\n/).length : 0`.
pub fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let mut count = 1;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                count += 1;
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
            }
            b'\n' => count += 1,
            _ => {}
        }
        i += 1;
    }
    count
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)?;
    Ok(())
}

/// `saveSessionCapture`: write a session's text log. Returns
/// `{ ok, sessionId, outputPath, bytes, lineCount }`.
pub fn save_session_capture(
    session_id: &str,
    log_text: &str,
    output_path: Option<&Value>,
    user_data_dir: &Path,
) -> Result<Value> {
    save_session_capture_for_port(session_id, None, log_text, output_path, user_data_dir)
}

/// Save a session log under a port-led default name when the port is known.
pub fn save_session_capture_for_port(
    session_id: &str,
    port: Option<&str>,
    log_text: &str,
    output_path: Option<&Value>,
    user_data_dir: &Path,
) -> Result<Value> {
    let path = resolve_capture_output_path_for_port(output_path, user_data_dir, session_id, port);
    write_text(&path, log_text)?;
    Ok(json!({
        "ok": true,
        "sessionId": session_id,
        "outputPath": path.to_string_lossy(),
        "bytes": log_text.len(),
        "lineCount": count_lines(log_text),
    }))
}

/// `exportLogToPath`: body `{ content, outputPath? | outputDir?, fileName?,
/// serialPort?|port? }`. Returns `{ ok, outputPath, fileName, bytes, lineCount }`.
pub fn export_log_to_path(body: &Value, user_data_dir: &Path) -> Result<Value> {
    let b = Some(body);
    let output_path = if truthy(get(b, "outputPath")) {
        resolve_path(Path::new(&to_js_string(get(b, "outputPath"))))
    } else {
        resolve_export_log_output_path(body, user_data_dir)
    };
    let text = str_or_empty(get(b, "content"));
    write_text(&output_path, &text)?;
    Ok(json!({
        "ok": true,
        "outputPath": output_path.to_string_lossy(),
        "fileName": output_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "bytes": text.len(),
        "lineCount": count_lines(&text),
    }))
}

/// `resolveExportLogOutputPath`: `<outputDir or user data/exports>/<name>.log`,
/// made unique.
pub fn resolve_export_log_output_path(body: &Value, user_data_dir: &Path) -> PathBuf {
    let b = Some(body);
    let output_dir_raw = match get(b, "outputDir") {
        Some(Value::String(s)) => trim(s).to_string(),
        _ => String::new(),
    };
    let output_dir = if output_dir_raw.is_empty() {
        user_data_dir.join("exports")
    } else {
        resolve_path(Path::new(&output_dir_raw))
    };
    let port_value = if truthy(get(b, "serialPort")) {
        get(b, "serialPort")
    } else {
        get(b, "port")
    };
    let serial_port = if truthy(port_value) {
        to_js_string(port_value)
    } else {
        "serial".to_string()
    };
    let requested = trim(&str_or_empty(get(b, "fileName"))).to_string();
    let file_name = if requested.is_empty() {
        default_export_log_file_name(&serial_port)
    } else {
        ensure_log_file_name(&requested)
    };
    ensure_unique_output_path(&output_dir.join(file_name))
}

/// `<port basename>-<YYYYmmdd-HHMMSS>.log` in local time.
pub fn default_export_log_file_name(serial_port: &str) -> String {
    default_export_log_file_name_at(serial_port, &chrono::Local::now().naive_local())
}

pub fn default_export_log_file_name_at(serial_port: &str, now: &chrono::NaiveDateTime) -> String {
    let port = if serial_port.is_empty() {
        "serial"
    } else {
        serial_port
    };
    let base = sanitize_file_token(&node_basename(port));
    let base = if base.is_empty() {
        "serial".to_string()
    } else {
        base
    };
    format!("{base}-{}.log", format_file_timestamp(now))
}

/// Replace the extension with `.log` and sanitise the stem.
pub fn ensure_log_file_name(name: &str) -> String {
    static EXT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.[^.]*$").unwrap());
    let raw = trim(name);
    let without_ext = EXT.replace(raw, "");
    let normalized = sanitize_file_token(&without_ext);
    let normalized = if normalized.is_empty() {
        "serial".to_string()
    } else {
        normalized
    };
    format!("{normalized}.log")
}

/// `name.ext`, else `name-1.ext` ... `name-9999.ext`, else `name-<ms>.ext`.
pub fn ensure_unique_output_path(target: &Path) -> PathBuf {
    if !target.exists() {
        return target.to_path_buf();
    }
    let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // node's path.parse: a leading dot is part of the name, not an extension.
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    for i in 1..=9999 {
        let candidate = dir.join(format!("{stem}-{i}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!(
        "{stem}-{}{ext}",
        chrono::Utc::now().timestamp_millis()
    ))
}

/// `YYYYmmdd-HHMMSS`.
pub fn format_file_timestamp(date: &chrono::NaiveDateTime) -> String {
    date.format("%Y%m%d-%H%M%S").to_string()
}

/// Keep `[A-Za-z0-9._-]`, collapse dashes, trim leading/trailing `-_.`.
pub fn sanitize_file_token(value: &str) -> String {
    static RUNS: Lazy<Regex> = Lazy::new(|| Regex::new(r"-+").unwrap());
    static EDGES: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[-_.]+|[-_.]+$").unwrap());
    let replaced: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = RUNS.replace_all(&replaced, "-");
    EDGES.replace_all(&collapsed, "").into_owned()
}

/// `sanitizeContextKind`: lower-case `[a-z0-9_.-]`, else `unknown`.
pub fn sanitize_context_kind(value: &str) -> String {
    let raw = if value.is_empty() { "unknown" } else { value };
    let cleaned: String = trim(raw)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
        .collect();
    if cleaned.is_empty() {
        "unknown".into()
    } else {
        cleaned
    }
}

/// `resolveCaptureOutputPath`: the explicit path, else
/// `<user data>/captures/capture_<session>_<ms>.log`.
pub fn resolve_capture_output_path(
    output_path: Option<&Value>,
    user_data_dir: &Path,
    session_id: &str,
) -> PathBuf {
    resolve_capture_output_path_for_port(output_path, user_data_dir, session_id, None)
}

/// Like [`resolve_capture_output_path`], but prefers a readable
/// `<port>-<YYYYmmdd-HHMMSS>.log` name when the session port is known.
pub fn resolve_capture_output_path_for_port(
    output_path: Option<&Value>,
    user_data_dir: &Path,
    session_id: &str,
    port: Option<&str>,
) -> PathBuf {
    if truthy(output_path) {
        let text = to_js_string(output_path);
        if !trim(&text).is_empty() {
            return resolve_path(Path::new(&text));
        }
    }
    let file = match port.map(str::trim).filter(|value| !value.is_empty()) {
        Some(port) => default_export_log_file_name(port),
        None => format!(
            "capture_{}_{}.log",
            sanitize_context_kind(session_id),
            chrono::Utc::now().timestamp_millis()
        ),
    };
    user_data_dir.join("captures").join(file)
}

/// `saveLogFile`: body `{ filePath, content }`. Returns `{ saved, filePath, bytes }`.
pub fn save_log_file(body: &Value) -> Result<Value> {
    let file_path = trim(&str_or_empty(get(Some(body), "filePath"))).to_string();
    if file_path.is_empty() {
        return Err(ProbeXError::bad_request("Missing required field: filePath"));
    }
    let content = str_or_empty(get(Some(body), "content"));
    write_text(Path::new(&file_path), &content)?;
    Ok(json!({ "saved": true, "filePath": file_path, "bytes": content.len() }))
}
