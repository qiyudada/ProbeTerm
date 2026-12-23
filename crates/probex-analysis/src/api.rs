//! Desktop HTTP API response bodies, ported from app-server.js.
//!
//! Every function returns exactly the JSON body the Node server sent (same
//! keys, casing and nesting), so `renderer.js` can consume it unchanged.
//! Errors carry the codes/messages app-server used: a thrown `Error` became
//! `500 APP_ERROR` with the message, explicit `errorPayload(...)` calls keep
//! their status (see [`ProbeXError::details`] `legacyCode` where the legacy
//! code has no [`ErrorCode`] equivalent).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDateTime};
use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError};
use regex::Regex;
use serde_json::{json, Value};

use crate::export::{build_ai_prompt_from_log, PromptOptions};
use crate::models::{LogRecord, SessionMetadata};
use crate::observe::{format_report_markdown, parse_observe_yaml_str, ObserveEngine, VerifyRunner};
use crate::patterns::LIVE_FAILURE_PATTERNS;
use crate::sms::{decode_pdu, encode_pdu, parse_int_base0, SmsError};
use crate::util::{
    js_len, js_line_count, js_slice_prefix, js_split_lines, js_string, js_string_or_empty, js_trim,
    js_truthy, py_splitlines, universal_newlines,
};

fn field<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
    body.get(key)
}

/// `requiredString(value, name)`.
fn required_string(body: &Value, key: &str) -> Result<String, ProbeXError> {
    let text = js_trim(&js_string_or_empty(field(body, key))).to_string();
    if text.is_empty() {
        return Err(ProbeXError::app(format!("Missing required field: {key}")));
    }
    Ok(text)
}

/// `String(body.key || '')`.
fn string_or_empty(body: &Value, key: &str) -> String {
    js_string_or_empty(field(body, key))
}

fn sms_error(err: SmsError) -> ProbeXError {
    let message = if err.kind == "ValueError" {
        err.message
    } else {
        format!("{}: {}", err.kind, err.message)
    };
    ProbeXError::app(message).with_source("sms")
}

fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// SMS
// ---------------------------------------------------------------------------

/// `POST /api/sms/encode` (`smsEncode` → `probex sms pdu encode --json`).
pub fn sms_encode(body: &Value) -> Result<Value, ProbeXError> {
    let da = required_string(body, "da")?;
    let text = required_string(body, "text")?;
    let smsc = match field(body, "smsc") {
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
    };
    let dcs = match field(body, "dcs") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(value) => {
            let raw = js_string(value);
            if raw.trim().is_empty() {
                None
            } else {
                Some(
                    parse_int_base0(&raw)
                        .ok_or_else(|| ProbeXError::app(format!("Invalid integer value: {raw}")))?,
                )
            }
        }
    };
    let result = encode_pdu(&da, &text, &smsc, 0, dcs).map_err(sms_error)?;
    Ok(result.to_json())
}

/// `POST /api/sms/decode` (`smsDecode` → `probex sms pdu decode --json`).
pub fn sms_decode(body: &Value) -> Result<Value, ProbeXError> {
    let pdu_hex = required_string(body, "pduHex")?;
    let result = decode_pdu(&pdu_hex).map_err(sms_error)?;
    Ok(result.to_json())
}

// ---------------------------------------------------------------------------
// Observe
// ---------------------------------------------------------------------------

/// `POST /api/observe/run` (`runObserve`).
///
/// Writes `observe.yaml`, `observe-input.log` and `observe-report.md` into
/// `output_dir` (upstream: a temp directory), replays `logText` through the
/// observe engine and returns `{ executed, stdout, report, reportPath }`.
pub fn observe_run(
    body: &Value,
    output_dir: &Path,
    runner: Option<&dyn VerifyRunner>,
) -> Result<Value, ProbeXError> {
    let yaml_text = string_or_empty(body, "yamlText");
    let log_text = string_or_empty(body, "logText");
    if js_trim(&yaml_text).is_empty() {
        return Err(ProbeXError::app("yamlText is empty"));
    }
    if js_trim(&log_text).is_empty() {
        return Err(ProbeXError::app("logText is empty"));
    }
    std::fs::create_dir_all(output_dir)?;
    let yaml_path = output_dir.join("observe.yaml");
    let log_path = output_dir.join("observe-input.log");
    let report_path = output_dir.join("observe-report.md");
    std::fs::write(&yaml_path, &yaml_text)?;
    std::fs::write(&log_path, &log_text)?;

    let config_dir = std::fs::canonicalize(output_dir).unwrap_or_else(|_| output_dir.to_path_buf());
    let mut config = parse_observe_yaml_str(
        &yaml_text,
        &yaml_path.display().to_string(),
        config_dir.clone(),
    )
    .map_err(|error| ProbeXError::app(format!("Config error: {}", error.message)))?;
    let input_path = config_dir.join("observe-input.log");
    config.full_log = input_path.display().to_string();
    let watch_count = config.watch.len();

    let mut engine = ObserveEngine::new(config).without_full_log_writer();
    engine.start();
    for line in py_splitlines(&universal_newlines(&log_text)) {
        engine.on_line(LogRecord::new(Local::now().naive_local(), line));
    }
    engine.stop();
    let report = engine.generate_report(runner);
    let markdown = format_report_markdown(&report);
    std::fs::write(&report_path, &markdown)?;

    let overall = if report.passed() { "PASS" } else { "FAIL" };
    let stdout = format!(
        "Observing {} — {} watch item(s)\n\nObservation stopped.\nHits: {} | Lines: {}\nReport saved to: {}\nOverall: {}\n",
        input_path.display(),
        watch_count,
        engine.hit_count(),
        engine.line_count(),
        report_path.display(),
        overall
    );
    Ok(json!({
        "executed": true,
        "stdout": js_slice_prefix(&stdout, 4000),
        "report": js_slice_prefix(&markdown, 100_000),
        "reportPath": report_path.display().to_string(),
    }))
}

// ---------------------------------------------------------------------------
// Analysis
// ---------------------------------------------------------------------------

static SESSION_PART_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-zA-Z0-9_.-]").expect("re"));

/// `addOption(args, flag, value)`: present unless undefined/null/`''`.
fn option_value(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => {
            let text = js_string(value);
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
    }
}

/// Python `int(text)` as click parses an `int` option.
fn parse_cli_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (sign, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let plain: String = digits.chars().filter(|c| *c != '_').collect();
    plain.parse::<i64>().ok().map(|v| sign * v)
}

/// Writes `<session>_<ms>.log` and `<session>_<ms>_prompt.md` into
/// `output_dir`. `workspace_paths` lists the SDK source paths included in the prompt.
pub fn build_prompt(
    body: &Value,
    output_dir: &Path,
    workspace_paths: &[PathBuf],
) -> Result<Value, ProbeXError> {
    build_prompt_at(body, output_dir, workspace_paths, Local::now())
}

/// [`build_prompt`] with an explicit clock (file names and `Exported:`).
pub fn build_prompt_at(
    body: &Value,
    output_dir: &Path,
    workspace_paths: &[PathBuf],
    now: DateTime<Local>,
) -> Result<Value, ProbeXError> {
    let log_text = string_or_empty(body, "logText");
    let session_part = match field(body, "sessionId") {
        Some(value) if js_truthy(value) => SESSION_PART_RE
            .replace_all(&js_string(value), "_")
            .into_owned(),
        _ => "adhoc".to_string(),
    };
    let stamp = now.timestamp_millis();
    let log_path = output_dir.join(format!("{session_part}_{stamp}.log"));
    let prompt_path = output_dir.join(format!("{session_part}_{stamp}_prompt.md"));
    std::fs::create_dir_all(output_dir)?;
    std::fs::write(&log_path, &log_text)?;

    let empty = json!({});
    let metadata = match field(body, "metadata") {
        Some(value) if js_truthy(value) => value,
        _ => &empty,
    };
    let meta = |key: &str| option_value(metadata.get(key));
    let sdk_version = match metadata.get("sdkVersion") {
        Some(value) if js_truthy(value) => option_value(Some(value)),
        _ => meta("sdk_version"),
    };
    let baudrate = match meta("baudrate") {
        None => None,
        Some(raw) => Some(parse_cli_int(&raw).ok_or_else(|| {
            ProbeXError::app(format!(
                "Invalid value for '--baudrate': '{raw}' is not a valid integer."
            ))
        })?),
    };
    let options = PromptOptions {
        metadata: SessionMetadata {
            module: meta("module"),
            sdk_version,
            firmware: meta("firmware"),
            port: meta("port"),
            baudrate,
            started_at: now.naive_local(),
            extra: serde_json::Map::new(),
        },
        workspace_paths: workspace_paths.to_vec(),
        exported_at: Some(now.naive_local()),
        ..PromptOptions::default()
    };
    let package = build_ai_prompt_from_log(&log_path, &options)?;
    std::fs::write(&prompt_path, &package.prompt)?;
    Ok(json!({
        "prompt": package.prompt,
        "promptPath": prompt_path.display().to_string(),
        "truncated": false,
        "lineCount": js_line_count(&log_text),
        "warnings": [],
    }))
}

/// `POST /api/analysis/scan-log` (`scanLogInput`). `context_lookup` resolves a
/// `contextId` to the stored context content.
pub fn scan_log(body: &Value, context_lookup: impl Fn(&str) -> Option<String>) -> Value {
    let mut log_text = string_or_empty(body, "logText");
    if log_text.is_empty() {
        if let Some(context_id) = field(body, "contextId").filter(|v| js_truthy(v)) {
            if let Some(content) = context_lookup(&js_string(context_id)) {
                log_text = content;
            }
        }
    }
    let lines = js_split_lines(&log_text);
    let mut events = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        for pattern in LIVE_FAILURE_PATTERNS.iter() {
            if pattern.is_match(line) {
                events.push(json!({
                    "patternId": pattern.id,
                    "name": pattern.name,
                    "severity": pattern.severity,
                    "lineNumber": index + 1,
                    "line": line,
                    "hint": pattern.hint,
                }));
            }
        }
    }
    json!({
        "sessionId": string_or_empty(body, "sessionId"),
        "scannedLines": lines.len(),
        "events": events,
    })
}

// ---------------------------------------------------------------------------
// Live failure detection (`detectAndBroadcastFailures`)
// ---------------------------------------------------------------------------

/// Minimum buffered text (UTF-16 units, like JS `length`) before a scan.
pub const LIVE_SCAN_THRESHOLD: usize = 2048;

/// Per-session state behind `failure.detected` WebSocket events.
///
/// Mirrors app-server.js: chunks accumulate in an unchecked tail; once it
/// reaches 2048 characters the tail is split into lines and scanned. Each
/// pattern alerts at most once per session, and a line raises at most one
/// *new* alert (already-alerted patterns are skipped, not counted).
#[derive(Debug, Clone, Default)]
pub struct LiveFailureDetector {
    unchecked_tail: String,
    seen: HashSet<String>,
}

impl LiveFailureDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append freshly received text and return the `failure.detected` events
    /// to broadcast (possibly none).
    pub fn push(&mut self, session_id: &str, text: &str) -> Vec<Value> {
        self.unchecked_tail.push_str(text);
        self.detect(session_id)
    }

    /// Scan the pending tail if it is large enough (`detectAndBroadcastFailures`).
    pub fn detect(&mut self, session_id: &str) -> Vec<Value> {
        if self.unchecked_tail.is_empty() || js_len(&self.unchecked_tail) < LIVE_SCAN_THRESHOLD {
            return Vec::new();
        }
        let tail = std::mem::take(&mut self.unchecked_tail);
        let mut out = Vec::new();
        for (index, line) in js_split_lines(&tail).into_iter().enumerate() {
            for pattern in LIVE_FAILURE_PATTERNS.iter() {
                if !pattern.is_match(line) {
                    continue;
                }
                let key = format!("{session_id}:{}", pattern.id);
                if self.seen.contains(&key) {
                    continue;
                }
                self.seen.insert(key);
                out.push(json!({
                    "type": "failure.detected",
                    "sessionId": session_id,
                    "pattern": {
                        "patternId": pattern.id,
                        "name": pattern.name,
                        "severity": pattern.severity,
                        "lineNumber": index + 1,
                        "line": line,
                        "hint": pattern.hint,
                    },
                }));
                break;
            }
        }
        out
    }

    /// Text still waiting for the threshold.
    pub fn pending(&self) -> &str {
        &self.unchecked_tail
    }
}

// ---------------------------------------------------------------------------
// Tracker report
// ---------------------------------------------------------------------------

/// `expandHomeDir` + project-root resolution of the `trackReportDir` setting.
/// `None` when the setting is blank (the route then answers `NO_REPORT_DIR`).
pub fn resolve_tracker_report_dir(
    setting: &str,
    project_root: &Path,
    home: &Path,
) -> Option<PathBuf> {
    let dir = js_trim(setting);
    if dir.is_empty() {
        return None;
    }
    let expanded = if dir == "~" {
        home.to_path_buf()
    } else if let Some(rest) = dir.strip_prefix("~/").or_else(|| dir.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        PathBuf::from(dir)
    };
    Some(if expanded.is_absolute() {
        expanded
    } else {
        project_root.join(expanded)
    })
}

/// Node `path.basename` of a user-supplied file name; both separators count,
/// and `.`/`..` are rejected so a report never escapes its directory.
fn safe_basename(name: &str) -> String {
    let trimmed = name.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if base == "." || base == ".." {
        String::new()
    } else {
        base.to_string()
    }
}

/// `POST /api/tracker/report`. `report_dir` is the resolved `trackReportDir`
/// ([`resolve_tracker_report_dir`]); `None` reproduces `NO_REPORT_DIR`.
pub fn tracker_report(body: &Value, report_dir: Option<&Path>) -> Result<Value, ProbeXError> {
    let content = string_or_empty(body, "content");
    if js_trim(&content).is_empty() {
        return Err(ProbeXError::bad_request("report content is required"));
    }
    let Some(report_dir) = report_dir else {
        return Err(ProbeXError::new(
            ErrorCode::BadConfig,
            "No tracker report directory configured.",
        )
        .with_details(json!({"legacyCode": "NO_REPORT_DIR"})));
    };
    let requested = js_trim(&string_or_empty(body, "filename")).to_string();
    let mut name = safe_basename(&requested);
    if name.is_empty() {
        name = format!("monitor-report-{}.md", now_ms());
    }
    let output_path = report_dir.join(name);
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output_path, &content)?;
    Ok(json!({
        "ok": true,
        "outputPath": output_path.display().to_string(),
        "bytes": content.len(),
    }))
}

// ---------------------------------------------------------------------------
// Log save / export helpers (pure parts of /api/log/save and /api/export/log)
// ---------------------------------------------------------------------------

static ANSI_CSI_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("re"));
static ANSI_OSC_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\][^\x07]*\x07").expect("re"));

/// app-server.js `stripAnsi`: CSI sequences, then BEL-terminated OSC.
pub fn strip_ansi(text: &str) -> String {
    let without_csi = ANSI_CSI_RE.replace_all(text, "");
    ANSI_OSC_RE.replace_all(&without_csi, "").into_owned()
}

/// `sanitizeFileToken`.
pub fn sanitize_file_token(value: &str) -> String {
    static NON_TOKEN: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-zA-Z0-9._-]").expect("re"));
    static DASHES: Lazy<Regex> = Lazy::new(|| Regex::new(r"-+").expect("re"));
    static EDGES: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[-_.]+|[-_.]+$").expect("re"));
    let slashes = value.replace(['\\', '/'], "-");
    let replaced = NON_TOKEN.replace_all(&slashes, "-");
    let collapsed = DASHES.replace_all(&replaced, "-");
    EDGES.replace_all(&collapsed, "").into_owned()
}

/// `formatFileTimestamp`: local `YYYYMMDD-HHMMSS`.
pub fn format_file_timestamp(moment: &NaiveDateTime) -> String {
    moment.format("%Y%m%d-%H%M%S").to_string()
}

/// Node `path.basename` (POSIX semantics).
fn node_basename(value: &str) -> &str {
    let trimmed = value.trim_end_matches('/');
    if trimmed.is_empty() {
        return if value.is_empty() { "" } else { "/" };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// `defaultExportLogFileName(serialPort)`.
pub fn default_export_log_file_name(serial_port: &str, now: &NaiveDateTime) -> String {
    let port = if serial_port.is_empty() {
        "serial"
    } else {
        serial_port
    };
    let mut base = sanitize_file_token(node_basename(port));
    if base.is_empty() {
        base = "serial".to_string();
    }
    format!("{base}-{}.log", format_file_timestamp(now))
}

/// `ensureLogFileName(name)`: strip the last extension, sanitize, add `.log`.
pub fn ensure_log_file_name(name: &str) -> String {
    static EXT: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.[^.]*$").expect("re"));
    let raw = js_trim(name);
    let without_ext = EXT.replace(raw, "");
    let mut normalized = sanitize_file_token(&without_ext);
    if normalized.is_empty() {
        normalized = "serial".to_string();
    }
    format!("{normalized}.log")
}

/// `ensureUniqueOutputPath`: `name-1.ext`, `name-2.ext`, ... when taken.
pub fn ensure_unique_output_path(target: &Path, now_ms: i64) -> PathBuf {
    if !target.exists() {
        return target.to_path_buf();
    }
    let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Node path.parse: a leading dot is part of the name, not the extension.
    let (stem, ext) = match file_name.rfind('.') {
        Some(index) if index > 0 => (
            file_name[..index].to_string(),
            file_name[index..].to_string(),
        ),
        _ => (file_name.clone(), String::new()),
    };
    for i in 1..=9999 {
        let candidate = dir.join(format!("{stem}-{i}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{now_ms}{ext}"))
}

/// `resolveExportLogOutputPath(body, userDataPath)` for `/api/export/log`
/// when no explicit `outputPath` is given. Relative `outputDir` values are
/// resolved against `cwd`.
pub fn resolve_export_log_output_path(
    body: &Value,
    user_data_path: &Path,
    cwd: &Path,
    now: DateTime<Local>,
) -> PathBuf {
    let output_dir_raw = match field(body, "outputDir") {
        Some(Value::String(dir)) => js_trim(dir).to_string(),
        _ => String::new(),
    };
    let output_dir = if output_dir_raw.is_empty() {
        user_data_path.join("exports")
    } else {
        cwd.join(output_dir_raw)
    };
    let serial_port = match field(body, "serialPort").filter(|v| js_truthy(v)) {
        Some(value) => js_string(value),
        None => match field(body, "port").filter(|v| js_truthy(v)) {
            Some(value) => js_string(value),
            None => "serial".to_string(),
        },
    };
    let requested = js_trim(&string_or_empty(body, "fileName")).to_string();
    let file_name = if requested.is_empty() {
        default_export_log_file_name(&serial_port, &now.naive_local())
    } else {
        ensure_log_file_name(&requested)
    };
    ensure_unique_output_path(&output_dir.join(file_name), now.timestamp_millis())
}

/// Response body of `/api/export/log` once `text` was written to `output_path`.
pub fn export_log_response(output_path: &Path, text: &str) -> Value {
    json!({
        "ok": true,
        "outputPath": output_path.display().to_string(),
        "fileName": output_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "bytes": text.len(),
        "lineCount": js_line_count(text),
    })
}

/// Validated `filePath` of `/api/log/save` (`requiredString(body.filePath)`).
pub fn save_log_file_path(body: &Value) -> Result<String, ProbeXError> {
    required_string(body, "filePath")
}

/// Response body of `/api/log/save` once `content` was written to `file_path`.
pub fn save_log_response(file_path: &str, content: &str) -> Value {
    json!({ "saved": true, "filePath": file_path, "bytes": content.len() })
}
