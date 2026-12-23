//! The desktop profile (`desktop-profile.json`), ported from app-server.js.
//!
//! Everything operates on `serde_json::Value` with JS coercion rules (see
//! [`crate::js`]) so a hand-edited or legacy profile sanitises exactly as the
//! Electron app did, and the file is written back byte-for-byte the same.
//! Where JS would throw a `TypeError` (e.g. `"serial": null`), the sanitiser
//! returns an error and [`read_profile`] falls back to [`default_profile`], as
//! `readProfile`'s `catch` did.

use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError, Result};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::fsutil::{node_basename, normalize_lexical, write_atomic};
use crate::js::{
    self, get, is_object, number_value, or, prop, spread, str_or_empty, to_js_string, to_number,
    trim, truthy,
};

pub const PROFILE_FILE: &str = "desktop-profile.json";
pub const MIN_WEBVIEW_SCROLLBACK: i64 = 1000;
pub const DEFAULT_WEBVIEW_SCROLLBACK: i64 = 30000;
pub const MAX_WEBVIEW_SCROLLBACK: i64 = 200000;
pub const MIN_WEBVIEW_FONT_SIZE: i64 = 8;
pub const MAX_WEBVIEW_FONT_SIZE: i64 = 32;
pub const DEFAULT_WEBVIEW_FONT_SIZE: i64 = 12;
pub const MIN_TRACK_WINDOW_SIZE: i64 = 1;
pub const MAX_TRACK_WINDOW_SIZE: i64 = 500;
pub const DEFAULT_TRACK_WINDOW_SIZE: i64 = 10;
pub const DEFAULT_EXPLORER_DRAG_STAGE_MB: i64 = 16;
pub const MAX_EXPLORER_DRAG_STAGE_MB: i64 = 512;
pub const MIN_RECORDING_MAX_MB: i64 = 16;
pub const MAX_RECORDING_MAX_MB: i64 = 4096;
pub const DEFAULT_RECORDING_MAX_MB: i64 = 512;
pub const DEFAULT_ANALYSIS_DOCK_HEIGHT: i64 = 280;
pub const MIN_ANALYSIS_DOCK_HEIGHT: i64 = 140;
pub const MAX_ANALYSIS_DOCK_HEIGHT: i64 = 900;
pub const AUTO_REPLY_MAX_RULES: usize = 50;
pub const AUTO_REPLY_MAX_REPLIES: usize = 20;
pub const AUTO_REPLY_MAX_MEMORY_ENTRIES: usize = 200;
pub const AUTO_REPLY_MAX_DELAY_MS: f64 = 60000.0;
pub const HIGHLIGHT_MAX_RULES: usize = 50;
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_OPENAI_BASE_URL: &str = "http://127.0.0.1:8080";
pub const MIN_LOCAL_CONTEXT_LENGTH: i64 = 1024;
pub const MAX_LOCAL_CONTEXT_LENGTH: i64 = 131_072;
/// Semantic highlight presets, mirrored from the renderer.
pub const HIGHLIGHT_STYLE_NAMES: &[&str] =
    &["danger", "warning", "success", "info", "accent", "muted"];
/// `kind` markers accepted on import, in preference order; exports write the first.
pub const CONFIG_BUNDLE_KINDS: &[&str] = &["probex-config", "ai-serial-config"];
pub const EDITORS: &[&str] = &["nano", "vi", "vim", "emacs", "gedit", "kate", "code"];
pub const DEFAULT_FALLBACK_CHAIN: &[&str] = &["vim", "nano", "gedit"];
pub const THEMES: &[&str] = &[
    "default", "red", "orange", "yellow", "green", "blue", "indigo", "violet",
];
/// App background modes. Dark is the established default for existing profiles.
pub const APPEARANCES: &[&str] = &["dark", "light"];
/// UI languages; the first is the default.
pub const LANGUAGES: &[&str] = &["en", "zh"];
pub const TRACKER_GROUP_COLORS: &[&str] = &[
    "#ff4d4f", "#40a9ff", "#73d13d", "#b37feb", "#ffc53d", "#36cfc9", "#ff85c0", "#ff9c6e",
];

/// Profile fields mapped onto the VS Code extension's `probex.*` settings.
pub const CONFIG_BUNDLE_SETTING_MAP: &[(&str, &str, &str)] = &[
    ("defaultBaudrate", "serial", "baudrate"),
    ("defaultBytesize", "serial", "bytesize"),
    ("defaultParity", "serial", "parity"),
    ("defaultStopbits", "serial", "stopbits"),
    ("defaultLineEnding", "serial", "lineEnding"),
    ("defaultXonxoff", "serial", "xonxoff"),
    ("defaultRtscts", "serial", "rtscts"),
    ("defaultDsrdtr", "serial", "dsrdtr"),
    ("defaultDtr", "serial", "dtr"),
    ("defaultRts", "serial", "rts"),
    ("webviewScrollback", "settings", "scrollback"),
    ("webviewFontSize", "settings", "fontSize"),
    ("trackWindowSize", "settings", "trackWindowSize"),
    ("trackReportDir", "settings", "trackReportDir"),
];

pub fn profile_path(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join(PROFILE_FILE)
}

/// `readProfile`: the sanitised profile, or the defaults when the file is
/// missing, unparsable or would make the JS sanitiser throw.
pub fn read_profile(user_data_dir: &Path) -> Value {
    std::fs::read(profile_path(user_data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok())
        .and_then(|value| sanitize_profile(&value).ok())
        .unwrap_or_else(default_profile)
}

/// `writeProfile`: sanitise and write. Returns what was written.
pub fn write_profile(user_data_dir: &Path, profile: &Value) -> Result<Value> {
    let sanitized = sanitize_profile(profile)?;
    write_atomic(
        &profile_path(user_data_dir),
        js::stringify_pretty(&sanitized).as_bytes(),
    )?;
    Ok(sanitized)
}

/// `POST /api/profile`.
pub fn save_profile(user_data_dir: &Path, body: &Value) -> Result<Value> {
    let profile = sanitize_profile(body)?;
    write_profile(user_data_dir, &profile)?;
    Ok(profile)
}

pub fn default_profile() -> Value {
    json!({
        "serial": {
            "port": "",
            "baudrate": 115200,
            "bytesize": 8,
            "parity": "N",
            "stopbits": 1,
            "lineEnding": "crlf",
            "dtr": false,
            "rts": false,
            "xonxoff": false,
            "rtscts": false,
            "dsrdtr": false,
            "autoReconnect": true,
            "reconnectDelayMs": 2200,
            "reconnectMaxAttempts": 5,
            "recentPorts": [],
        },
        "exports": { "logDir": "" },
        "settings": {
            "appearance": "dark",
            "theme": "default",
            "language": "en",
            "rawInputEnabled": true,
            "autoOpenAtPanel": true,
            "atPanelVisible": false,
            "autoOpenQuickCommandsAtPort": true,
            "terminalTimestamps": false,
            "recordingMaxMb": DEFAULT_RECORDING_MAX_MB,
            "highlightRulesCollapsed": true,
            "scrollback": DEFAULT_WEBVIEW_SCROLLBACK,
            "fontSize": DEFAULT_WEBVIEW_FONT_SIZE,
            "trackWindowSize": DEFAULT_TRACK_WINDOW_SIZE,
            "terminalMarkersVisible": true,
            "logMonitorKeywords": [],
            "trackReportDir": "",
            "explorerDragStageMb": DEFAULT_EXPLORER_DRAG_STAGE_MB,
            "localModelProvider": "ollama",
            "localModelBaseUrl": DEFAULT_OLLAMA_BASE_URL,
            "localModelName": "",
            "useOllamaByDefault": false,
            "analysisPanelOpen": false,
            "analysisPanelHeight": DEFAULT_ANALYSIS_DOCK_HEIGHT,
            "autoReplyEnabled": false,
            "autoReplyRules": [],
        },
        "editor": default_editor(),
        "quickCommands": [],
    })
}

fn default_editor() -> Value {
    json!({
        "default": "",
        "customPath": "",
        "fallbackChain": DEFAULT_FALLBACK_CHAIN,
        "lastUsed": [],
        "available": {},
        "detectedAt": 0,
    })
}

/// `value && typeof value[key] === 'object' ? value[key] : {}`; a `null`
/// section is returned as-is so the following property read throws, like JS.
fn section<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    if !truthy(Some(value)) {
        return None;
    }
    match get(Some(value), key) {
        Some(v @ (Value::Null | Value::Object(_) | Value::Array(_))) => Some(v),
        _ => None,
    }
}

/// Property read on a section that JS defaulted to `{}`.
fn field<'a>(section: Option<&'a Value>, key: &str) -> Result<Option<&'a Value>> {
    match section {
        None => Ok(None),
        some => prop(some, key),
    }
}

fn includes_str(list: &[&str], value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(s)) if list.contains(&s.as_str()))
}

fn is_true(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

fn is_false(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(false)))
}

/// `arr.map((x) => String(x).trim()).filter(Boolean).slice(0, n)`.
fn trimmed_strings(items: &[Value], limit: usize) -> Vec<Value> {
    items
        .iter()
        .map(|item| trim(&to_js_string(Some(item))).to_string())
        .filter(|s| !s.is_empty())
        .take(limit)
        .map(Value::String)
        .collect()
}

fn truthy_items(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Array(items)) => {
            Value::Array(items.iter().filter(|v| truthy(Some(v))).cloned().collect())
        }
        _ => Value::Array(Vec::new()),
    }
}

/// Quick Command category order. Only the three known categories are kept;
/// duplicates are ignored and categories absent from an older profile are
/// appended in their default order so the renderer always gets a total order.
fn sanitize_quick_command_group_order(value: Option<&Value>) -> Value {
    const DEFAULT_ORDER: &[&str] = &["at", "linux", "custom"];
    let mut order: Vec<String> = Vec::new();
    if let Some(Value::Array(items)) = value {
        for item in items {
            let raw = to_js_string(Some(item));
            let category = trim(&raw).to_lowercase();
            if DEFAULT_ORDER.contains(&category.as_str()) && !order.contains(&category) {
                order.push(category);
            }
        }
    }
    for category in DEFAULT_ORDER {
        if !order.iter().any(|item| item == category) {
            order.push((*category).to_string());
        }
    }
    Value::Array(order.into_iter().map(Value::String).collect())
}

const SESSION_ALIAS_MAX_LENGTH: usize = 64;
const SESSION_ALIAS_MAX_ENTRIES: usize = 200;

/// User-given session names keyed by target ("serial:/dev/ttyUSB0"). Keys and
/// names are trimmed, names capped in length, blanks dropped.
fn sanitize_session_aliases(value: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(Value::Object(items)) = value else {
        return out;
    };
    for (key, name) in items {
        if out.len() >= SESSION_ALIAS_MAX_ENTRIES {
            break;
        }
        let key = key.trim();
        let Value::String(name) = name else { continue };
        let name: String = name.trim().chars().take(SESSION_ALIAS_MAX_LENGTH).collect();
        let name = name.trim_end();
        if key.is_empty() || name.is_empty() {
            continue;
        }
        out.insert(key.to_string(), Value::String(name.to_string()));
    }
    out
}

pub fn sanitize_profile(value: &Value) -> Result<Value> {
    let defaults = default_profile();
    let serial = section(value, "serial");
    let exports_profile = section(value, "exports");
    let settings_profile = section(value, "settings");
    let quick_commands = match get(Some(value), "quickCommands") {
        Some(Value::Array(items)) => Value::Array(
            items
                .iter()
                .filter_map(|item| sanitize_quick_command(item).transpose())
                .collect::<Result<Vec<_>>>()?,
        ),
        _ => defaults["quickCommands"].clone(),
    };

    let f = |key: &str| field(serial, key);
    let parity_raw = str_or_empty(f("parity")?).to_uppercase();
    let bytesize = to_number(f("bytesize")?);
    let stopbits = to_number(f("stopbits")?);
    let line_ending = to_js_string(f("lineEnding")?);
    let serial_out = json!({
        "port": to_js_string(Some(or(f("port")?, &defaults["serial"]["port"]))),
        "baudrate": number_value(sanitize_number(f("baudrate")?, 115200.0)),
        "bytesize": if [5.0, 6.0, 7.0, 8.0].contains(&bytesize) { number_value(bytesize) } else { json!(8) },
        "parity": if ["N", "E", "O", "M", "S"].contains(&parity_raw.as_str()) {
            Value::String(to_js_string(f("parity")?).to_uppercase())
        } else {
            json!("N")
        },
        "stopbits": if [1.0, 1.5, 2.0].contains(&stopbits) { number_value(stopbits) } else { json!(1) },
        "lineEnding": if ["none", "lf", "cr", "crlf"].contains(&line_ending.as_str()) { json!(line_ending) } else { json!("crlf") },
        "dtr": is_true(f("dtr")?),
        "rts": is_true(f("rts")?),
        "xonxoff": is_true(f("xonxoff")?),
        "rtscts": is_true(f("rtscts")?),
        "dsrdtr": is_true(f("dsrdtr")?),
        "autoReconnect": !is_false(f("autoReconnect")?),
        "reconnectDelayMs": number_value(sanitize_bounded_number(f("reconnectDelayMs")?, 2200.0, 250.0, 60000.0)),
        "reconnectMaxAttempts": number_value(sanitize_bounded_number(f("reconnectMaxAttempts")?, 5.0, 1.0, 30.0)),
        "recentPorts": match f("recentPorts")? {
            Some(Value::Array(items)) => Value::Array(trimmed_strings(items, 12)),
            _ => json!([]),
        },
    });

    let exports_out = json!({
        "logDir": trim(&str_or_empty(field(exports_profile, "logDir")?)),
    });

    let s = |key: &str| field(settings_profile, key);
    let mut settings_out = Map::new();
    let appearance = s("appearance")?;
    settings_out.insert(
        "appearance".into(),
        if includes_str(APPEARANCES, appearance) {
            appearance.cloned().unwrap()
        } else {
            json!(APPEARANCES[0])
        },
    );
    let theme = s("theme")?;
    settings_out.insert(
        "theme".into(),
        if includes_str(THEMES, theme) {
            theme.cloned().unwrap()
        } else {
            json!("default")
        },
    );
    let language = s("language")?;
    settings_out.insert(
        "language".into(),
        if includes_str(LANGUAGES, language) {
            language.cloned().unwrap()
        } else {
            json!(LANGUAGES[0])
        },
    );
    settings_out.insert(
        "rawInputEnabled".into(),
        json!(!is_false(s("rawInputEnabled")?)),
    );
    settings_out.insert(
        "autoOpenAtPanel".into(),
        json!(!is_false(s("autoOpenAtPanel")?)),
    );
    settings_out.insert(
        "atPanelVisible".into(),
        json!(is_true(s("atPanelVisible")?)),
    );
    settings_out.insert(
        "autoOpenQuickCommandsAtPort".into(),
        json!(!is_false(s("autoOpenQuickCommandsAtPort")?)),
    );
    settings_out.insert(
        "terminalTimestamps".into(),
        json!(is_true(s("terminalTimestamps")?)),
    );
    settings_out.insert(
        "recordingMaxMb".into(),
        json!(clamp_recording_max_mb(s("recordingMaxMb")?)),
    );
    settings_out.insert(
        "sidebarCollapsedBlocks".into(),
        truthy_items(s("sidebarCollapsedBlocks")?),
    );
    settings_out.insert(
        "highlightRulesCollapsed".into(),
        json!(!is_false(s("highlightRulesCollapsed")?)),
    );
    settings_out.insert("sessionOrder".into(), truthy_items(s("sessionOrder")?));
    // Optional for compatibility with profiles written before group ordering
    // existed; the renderer supplies the same default when the key is absent.
    if let Some(order @ Value::Array(_)) = s("quickCommandGroupOrder")? {
        settings_out.insert(
            "quickCommandGroupOrder".into(),
            sanitize_quick_command_group_order(Some(order)),
        );
    }
    // Absent unless the user named a session, so existing profiles round-trip
    // unchanged.
    let aliases = sanitize_session_aliases(s("sessionAliases")?);
    if !aliases.is_empty() {
        settings_out.insert("sessionAliases".into(), Value::Object(aliases));
    }
    if let Some(rules @ Value::Array(_)) = s("highlightRules")? {
        settings_out.insert(
            "highlightRules".into(),
            sanitize_highlight_rules(Some(rules)),
        );
    }
    settings_out.insert(
        "scrollback".into(),
        json!(clamp_scrollback(s("scrollback")?)),
    );
    settings_out.insert(
        "fontSize".into(),
        json!(clamp_webview_font_size(s("fontSize")?)),
    );
    settings_out.insert(
        "trackWindowSize".into(),
        json!(clamp_track_window_size(s("trackWindowSize")?)),
    );
    settings_out.insert(
        "terminalMarkersVisible".into(),
        json!(!is_false(s("terminalMarkersVisible")?)),
    );
    settings_out.insert(
        "logMonitorKeywords".into(),
        normalize_tracker_strings(s("logMonitorKeywords")?)?,
    );
    settings_out.insert(
        "trackReportDir".into(),
        json!(trim(&str_or_empty(s("trackReportDir")?))),
    );
    settings_out.insert(
        "explorerDragStageMb".into(),
        json!(clamp_explorer_drag_stage_mb(s("explorerDragStageMb")?)),
    );
    let local_model_provider_value = str_or_empty(s("localModelProvider")?);
    let local_model_provider = if local_model_provider_value.trim() == "openai" {
        "openai"
    } else {
        "ollama"
    };
    let local_base_fallback = if local_model_provider == "openai" {
        DEFAULT_OPENAI_BASE_URL
    } else {
        DEFAULT_OLLAMA_BASE_URL
    };
    settings_out.insert("localModelProvider".into(), json!(local_model_provider));
    settings_out.insert(
        "localModelBaseUrl".into(),
        json!(normalize_local_base_url(
            s("localModelBaseUrl")?,
            local_base_fallback
        )),
    );
    settings_out.insert(
        "localModelName".into(),
        json!(sanitize_ollama_model_name(s("localModelName")?)),
    );
    settings_out.insert(
        "useOllamaByDefault".into(),
        json!(is_true(s("useOllamaByDefault")?)),
    );
    // Optional, so profiles written before the setting existed stay identical.
    let context_length = sanitize_local_context_length(s("localContextLength")?);
    if context_length > 0 {
        settings_out.insert("localContextLength".into(), json!(context_length));
    }
    if let Some(value) = s("aiIncludeLog")? {
        settings_out.insert("aiIncludeLog".into(), json!(!is_false(Some(value))));
    }
    if let Some(value) = s("aiIncludeKnowledge")? {
        settings_out.insert("aiIncludeKnowledge".into(), json!(!is_false(Some(value))));
    }
    settings_out.insert(
        "analysisPanelOpen".into(),
        json!(is_true(s("analysisPanelOpen")?)),
    );
    settings_out.insert(
        "analysisPanelHeight".into(),
        json!(clamp_analysis_dock_height(s("analysisPanelHeight")?)),
    );
    settings_out.insert(
        "autoReplyEnabled".into(),
        json!(is_true(s("autoReplyEnabled")?)),
    );
    settings_out.insert(
        "autoReplyRules".into(),
        sanitize_auto_reply_rules(s("autoReplyRules")?),
    );
    // The choice memory is absent on older profiles. Omitting it until the
    // feature records its first choice keeps old snapshots byte-identical.
    if let Some(memory) = s("autoReplyMemory")?.filter(|value| value.is_object()) {
        settings_out.insert("autoReplyMemory".into(), sanitize_auto_reply_memory(memory));
    }

    Ok(json!({
        "serial": serial_out,
        "exports": exports_out,
        "settings": Value::Object(settings_out),
        "editor": sanitize_editor(get(Some(value), "editor")),
        "quickCommands": quick_commands,
    }))
}

fn sanitize_quick_command(item: &Value) -> Result<Option<Value>> {
    if is_object(Some(item)) {
        let g = |key: &str| get(Some(item), key);
        let category = g("category");
        let tags = match g("tags") {
            Some(Value::Array(items)) => Value::Array(trimmed_strings(items, 10)),
            _ => json!([]),
        };
        let last_used = g("lastUsed")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(Value::Null);
        return Ok(Some(json!({
            "id": str_or_empty(g("id")),
            "name": str_or_empty(g("name")),
            "category": if includes_str(&["at", "linux", "custom"], category) { category.cloned().unwrap() } else { json!("custom") },
            "command": str_or_empty(g("command")),
            "description": str_or_empty(g("description")),
            "tags": tags,
            "favorite": is_true(g("favorite")),
            "lastUsed": last_used,
        })));
    }
    // `String((item || '').toString()).trim()`, then `.filter(Boolean)`.
    let text = trim(&str_or_empty(Some(item))).to_string();
    Ok((!text.is_empty()).then_some(Value::String(text)))
}

pub fn sanitize_editor(value: Option<&Value>) -> Value {
    let editor = value.filter(|v| is_object(Some(v)));
    let g = |key: &str| get(editor, key);
    let mut available_map = Map::new();
    if let Some(available) = g("available").filter(|v| is_object(Some(v))) {
        for (name, resolved) in spread(Some(available)) {
            if let Value::String(resolved) = resolved {
                let resolved = trim(&resolved);
                if EDITORS.contains(&name.as_str()) && !resolved.is_empty() {
                    available_map.insert(name, json!(resolved));
                }
            }
        }
    }
    let trimmed_or = |v: Option<&Value>, fallback: &str| match v {
        Some(Value::String(s)) => trim(s).to_string(),
        _ => fallback.to_string(),
    };
    json!({
        "default": trimmed_or(g("default"), ""),
        "customPath": trimmed_or(g("customPath"), ""),
        "fallbackChain": match g("fallbackChain") {
            Some(Value::Array(items)) if !items.is_empty() => Value::Array(trimmed_strings(items, 8)),
            _ => json!(DEFAULT_FALLBACK_CHAIN),
        },
        "lastUsed": match g("lastUsed") {
            Some(Value::Array(items)) => Value::Array(trimmed_strings(items, 3)),
            _ => json!([]),
        },
        "available": Value::Object(available_map),
        "detectedAt": number_value(sanitize_number(g("detectedAt"), 0.0)),
    })
}

fn unset(value: Option<&Value>) -> bool {
    matches!(value, None | Some(Value::Null))
        || matches!(value, Some(Value::String(s)) if s.is_empty())
}

fn clamp_with(
    value: Option<&Value>,
    default: i64,
    min: f64,
    max: f64,
    round: fn(f64) -> f64,
) -> i64 {
    let n = to_number(value);
    if unset(value) || !n.is_finite() {
        return default;
    }
    round(n).max(min).min(max) as i64
}

/// JS `Math.round`: halves round towards +Infinity.
fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

pub fn clamp_scrollback(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_WEBVIEW_SCROLLBACK,
        MIN_WEBVIEW_SCROLLBACK as f64,
        MAX_WEBVIEW_SCROLLBACK as f64,
        f64::floor,
    )
}

pub fn clamp_webview_font_size(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_WEBVIEW_FONT_SIZE,
        MIN_WEBVIEW_FONT_SIZE as f64,
        MAX_WEBVIEW_FONT_SIZE as f64,
        f64::floor,
    )
}

/// 0 is meaningful (turns drag-out staging off), so it is clamped, not defaulted.
pub fn clamp_explorer_drag_stage_mb(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_EXPLORER_DRAG_STAGE_MB,
        0.0,
        MAX_EXPLORER_DRAG_STAGE_MB as f64,
        f64::floor,
    )
}

/// 0 means "follow the runtime's own context setting"; anything positive is the
/// `num_ctx` sent to Ollama.
pub fn sanitize_local_context_length(value: Option<&Value>) -> i64 {
    let n = to_number(value);
    if unset(value) || !n.is_finite() || n <= 0.0 {
        return 0;
    }
    (n.round() as i64).clamp(MIN_LOCAL_CONTEXT_LENGTH, MAX_LOCAL_CONTEXT_LENGTH)
}

/// `clamp_recording_max_mb` floors values, matching the JS helper.
pub fn clamp_recording_max_mb(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_RECORDING_MAX_MB,
        MIN_RECORDING_MAX_MB as f64,
        MAX_RECORDING_MAX_MB as f64,
        f64::floor,
    )
}

pub fn clamp_track_window_size(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_TRACK_WINDOW_SIZE,
        MIN_TRACK_WINDOW_SIZE as f64,
        MAX_TRACK_WINDOW_SIZE as f64,
        f64::floor,
    )
}

pub fn clamp_analysis_dock_height(value: Option<&Value>) -> i64 {
    clamp_with(
        value,
        DEFAULT_ANALYSIS_DOCK_HEIGHT,
        MIN_ANALYSIS_DOCK_HEIGHT as f64,
        MAX_ANALYSIS_DOCK_HEIGHT as f64,
        js_round,
    )
}

pub fn sanitize_bounded_number(value: Option<&Value>, fallback: f64, min: f64, max: f64) -> f64 {
    let number = to_number(value);
    if !number.is_finite() {
        return fallback;
    }
    min.max(max.min(number))
}

pub fn sanitize_number(value: Option<&Value>, fallback: f64) -> f64 {
    let number = to_number(value);
    if number.is_finite() && number > 0.0 {
        number
    } else {
        fallback
    }
}

/// Auto Reply rules. `response` keeps its escapes (`\n` stays two characters)
/// and remains the first choice for compatibility. New profiles also carry
/// `replies`, each with an id the per-device choice memory can name.
pub fn sanitize_auto_reply_rules(value: Option<&Value>) -> Value {
    let Some(Value::Array(items)) = value else {
        return json!([]);
    };
    let rules: Vec<Value> = items
        .iter()
        .filter(|item| is_object(Some(item)))
        .filter_map(sanitize_auto_reply_rule)
        .filter(|rule| rule["pattern"].as_str().is_some_and(|p| !p.is_empty()))
        .take(AUTO_REPLY_MAX_RULES)
        .collect();
    Value::Array(rules)
}

fn sanitize_auto_reply_rule(item: &Value) -> Option<Value> {
    let g = |key: &str| get(Some(item), key);
    let pattern = match g("pattern") {
        Some(Value::String(s)) => trim(s).to_string(),
        _ => String::new(),
    };
    if pattern.is_empty() {
        return None;
    }

    let mut replies = Vec::new();
    if let Some(Value::Array(items)) = g("replies") {
        for reply in items.iter().take(AUTO_REPLY_MAX_REPLIES) {
            if !is_object(Some(reply)) {
                continue;
            }
            let response = match get(Some(reply), "response") {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            if response.is_empty() {
                continue;
            }
            let mut out = Map::new();
            if let Some(Value::String(id)) = get(Some(reply), "id") {
                let id = trim(id);
                if !id.is_empty() {
                    out.insert("id".into(), json!(id.chars().take(80).collect::<String>()));
                }
            }
            out.insert("response".into(), json!(response));
            replies.push(Value::Object(out));
        }
    }
    let response = match g("response") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => replies
            .first()
            .and_then(|reply| reply.get("response"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };

    let mut rule = Map::new();
    if let Some(Value::String(id)) = g("id") {
        let id = trim(id);
        if !id.is_empty() {
            rule.insert("id".into(), json!(id.chars().take(80).collect::<String>()));
        }
    }
    rule.insert("pattern".into(), json!(pattern));
    rule.insert("response".into(), json!(response));
    if g("replies").is_some() {
        rule.insert("replies".into(), Value::Array(replies));
    }
    rule.insert("isRegex".into(), json!(is_true(g("isRegex"))));
    rule.insert("caseSensitive".into(), json!(is_true(g("caseSensitive"))));
    rule.insert(
        "delayMs".into(),
        number_value(sanitize_bounded_number(
            g("delayMs"),
            0.0,
            0.0,
            AUTO_REPLY_MAX_DELAY_MS,
        )),
    );
    rule.insert("enabled".into(), json!(!is_false(g("enabled"))));
    rule.insert("autoSend".into(), json!(is_true(g("autoSend"))));
    Some(Value::Object(rule))
}

/// `{ deviceKey: { ruleId: { replyId, updatedAt } } }`. The profile stores the
/// option id only; the reply text remains solely in the rule.
pub fn sanitize_auto_reply_memory(value: &Value) -> Value {
    let Some(scopes) = value.as_object() else {
        return json!({});
    };
    let mut out = Map::new();
    let mut count = 0usize;
    for (raw_key, raw_scope) in scopes {
        let key = trim(raw_key).chars().take(240).collect::<String>();
        let Some(scope) = raw_scope.as_object() else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let mut clean_scope = Map::new();
        for (raw_rule_id, raw_entry) in scope {
            let rule_id = trim(raw_rule_id).chars().take(80).collect::<String>();
            let Some(entry) = raw_entry.as_object() else {
                continue;
            };
            let reply_id = match entry.get("replyId") {
                Some(Value::String(value)) => trim(value).chars().take(80).collect::<String>(),
                _ => String::new(),
            };
            if rule_id.is_empty() || reply_id.is_empty() {
                continue;
            }
            let updated_at = entry
                .get("updatedAt")
                .map(|value| to_number(Some(value)))
                .filter(|value| value.is_finite() && *value >= 0.0)
                .unwrap_or(0.0);
            clean_scope.insert(
                rule_id,
                json!({ "replyId": reply_id, "updatedAt": number_value(updated_at) }),
            );
            count += 1;
            if count >= AUTO_REPLY_MAX_MEMORY_ENTRIES {
                break;
            }
        }
        if !clean_scope.is_empty() {
            out.insert(key, Value::Object(clean_scope));
        }
        if count >= AUTO_REPLY_MAX_MEMORY_ENTRIES {
            break;
        }
    }
    Value::Object(out)
}

pub fn sanitize_highlight_rules(value: Option<&Value>) -> Value {
    let Some(Value::Array(items)) = value else {
        return json!([]);
    };
    Value::Array(
        items
            .iter()
            .filter_map(|item| {
                let g = |key: &str| get(Some(item), key);
                let Some(Value::String(text)) = g("text").filter(|_| is_object(Some(item))) else {
                    return None;
                };
                let text = trim(text);
                if text.is_empty() {
                    return None;
                }
                let mut rule = Map::new();
                rule.insert("text".into(), json!(text));
                if includes_str(HIGHLIGHT_STYLE_NAMES, g("style")) {
                    rule.insert("style".into(), g("style").cloned().unwrap());
                }
                for key in ["foreground", "background"] {
                    if let Some(Value::String(s)) = g(key) {
                        if !trim(s).is_empty() {
                            rule.insert(key.into(), json!(trim(s)));
                        }
                    }
                }
                if is_true(g("bold")) {
                    rule.insert("bold".into(), json!(true));
                }
                for key in ["caseSensitive", "wholeWord"] {
                    if let Some(Value::Bool(b)) = g(key) {
                        rule.insert(key.into(), json!(b));
                    }
                }
                Some(Value::Object(rule))
            })
            .take(HIGHLIGHT_MAX_RULES)
            .collect(),
    )
}

/// Only loopback `http:` origins are accepted; anything else is the fallback.
pub fn normalize_ollama_base_url(value: Option<&Value>, fallback: &str) -> String {
    let fallback_value = Value::String(fallback.to_string());
    let text = to_js_string(Some(or(value, &fallback_value)));
    let Ok(parsed) = url::Url::parse(trim(&text)) else {
        return fallback.to_string();
    };
    let hostname = parsed.host_str().unwrap_or("").to_lowercase();
    let hostname = hostname.trim_start_matches('[').trim_end_matches(']');
    let loopback = hostname == "localhost" || hostname == "::1" || hostname.starts_with("127.");
    let non_empty = |s: Option<&str>| s.is_some_and(|s| !s.is_empty());
    if parsed.scheme() != "http"
        || !loopback
        || !parsed.username().is_empty()
        || non_empty(parsed.password())
        || (parsed.path() != "/" && !parsed.path().is_empty())
        || non_empty(parsed.query())
        || non_empty(parsed.fragment())
    {
        return fallback.to_string();
    }
    parsed.origin().ascii_serialization()
}

/// Local OpenAI-compatible servers may expose `/v1`; only loopback HTTP is
/// accepted because prompts include terminal output and imported documents.
pub fn normalize_local_base_url(value: Option<&Value>, fallback: &str) -> String {
    let fallback_value = Value::String(fallback.to_string());
    let text = to_js_string(Some(or(value, &fallback_value)));
    let trimmed = trim(&text);
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return fallback.to_string();
    };
    let hostname = parsed.host_str().unwrap_or("").to_lowercase();
    let hostname = hostname.trim_start_matches('[').trim_end_matches(']');
    let loopback = hostname == "localhost" || hostname == "::1" || hostname.starts_with("127.");
    let non_empty = |s: Option<&str>| s.is_some_and(|s| !s.is_empty());
    let path = parsed.path().trim_end_matches('/');
    if parsed.scheme() != "http"
        || !loopback
        || !parsed.username().is_empty()
        || non_empty(parsed.password())
        || !matches!(path, "" | "/v1")
        || non_empty(parsed.query())
        || non_empty(parsed.fragment())
    {
        return fallback.to_string();
    }
    parsed.set_path(if path == "/v1" { "/v1" } else { "" });
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.as_str().trim_end_matches('/').to_string()
}

pub fn sanitize_ollama_model_name(value: Option<&Value>) -> String {
    static NAME: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,199}$").unwrap());
    let name = trim(&str_or_empty(value)).to_string();
    if NAME.is_match(&name) {
        name
    } else {
        String::new()
    }
}

// ── Keyword tracker strings (tracker-model.js) ───────────────────────────

/// `groupColor(index)` from tracker-model.js.
pub fn tracker_group_color(index: usize) -> String {
    if index < TRACKER_GROUP_COLORS.len() {
        return TRACKER_GROUP_COLORS[index].to_string();
    }
    let hue = (index as f64 * 137.508) % 360.0;
    let channel = |n: f64| {
        let k = (n + hue / 30.0) % 12.0;
        let v = js_round(255.0 * (0.65 - 0.28 * (-1f64).max((k - 3.0).min(9.0 - k).min(1.0))));
        format!("{:02x}", v as i64)
    };
    format!("#{}{}{}", channel(0.0), channel(8.0), channel(4.0))
}

fn normalize_tracker_groups(value: Option<&Value>) -> Vec<Map<String, Value>> {
    static COLOR: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^#[0-9a-f]{6}$").unwrap());
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    let mut groups = Vec::new();
    for (index, entry) in items.iter().take(100).enumerate() {
        if !is_object(Some(entry)) {
            continue;
        }
        let g = |key: &str| get(Some(entry), key);
        let sources: Vec<Value> = match g("patterns") {
            Some(Value::Array(p)) => p.clone(),
            _ => vec![g("text").cloned().unwrap_or(Value::Null)],
        };
        let mut patterns: Vec<String> = Vec::new();
        for source in &sources {
            if let Value::String(s) = source {
                let t = trim(s).to_string();
                if !t.is_empty() && !patterns.contains(&t) {
                    patterns.push(t);
                }
            }
        }
        patterns.truncate(100);
        if patterns.is_empty() {
            continue;
        }
        let mut id = match g("id") {
            Some(Value::String(s)) if !s.is_empty() && !ids.contains(s) => s.clone(),
            _ => format!("group-{}", index + 1),
        };
        let mut suffix = 1;
        while ids.contains(&id) {
            id = format!("group-{}-{suffix}", index + 1);
            suffix += 1;
        }
        ids.push(id.clone());
        let first = Value::String(patterns[0].clone());
        let name = js::utf16_prefix(&to_js_string(Some(or(g("name"), &first))), 100);
        let empty = Value::String(String::new());
        let color = if COLOR.is_match(&to_js_string(Some(or(g("color"), &empty)))) {
            g("color").cloned().unwrap()
        } else {
            Value::String(tracker_group_color(index))
        };
        let mut group = Map::new();
        group.insert("id".into(), json!(id));
        group.insert("name".into(), json!(name));
        group.insert("text".into(), json!(patterns.join(", ")));
        group.insert("patterns".into(), json!(patterns));
        group.insert("color".into(), color);
        group.insert("isRegex".into(), json!(is_true(g("isRegex"))));
        group.insert("caseSensitive".into(), json!(is_true(g("caseSensitive"))));
        groups.push(group);
    }
    groups
}

/// `normalizeStrings` from tracker-model.js: one entry per keyword string.
pub fn normalize_tracker_strings(value: Option<&Value>) -> Result<Value> {
    let mut used_colors: Vec<String> = Vec::new();
    let mut used_ids: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for group in normalize_tracker_groups(value) {
        let group_id = group["id"].as_str().unwrap_or_default().to_string();
        let patterns: Vec<String> = group["patterns"]
            .as_array()
            .map(|p| {
                p.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        for (index, text) in patterns.into_iter().enumerate() {
            let Value::String(mut color) = group["color"].clone() else {
                // An array colour slips through the regex test via String(),
                // and `color.toLowerCase()` then throws in JS.
                return Err(ProbeXError::bad_request(
                    "TypeError: color.toLowerCase is not a function",
                ));
            };
            let mut color_index = 0;
            while used_colors.contains(&color.to_lowercase()) {
                color = tracker_group_color(color_index);
                color_index += 1;
            }
            used_colors.push(color.to_lowercase());
            let base_id = if index == 0 {
                group_id.clone()
            } else {
                format!("{group_id}-string-{}", index + 1)
            };
            let mut id = base_id.clone();
            let mut suffix = 1;
            while used_ids.contains(&id) {
                id = format!("{base_id}-{suffix}");
                suffix += 1;
            }
            used_ids.push(id.clone());
            let mut entry = group.clone();
            entry.insert("id".into(), json!(id));
            entry.insert("name".into(), json!(text));
            entry.insert("text".into(), json!(text));
            entry.insert("patterns".into(), json!([text]));
            entry.insert("color".into(), json!(color));
            out.push(Value::Object(entry));
        }
    }
    out.truncate(100);
    Ok(Value::Array(out))
}

// ── Config bundles ───────────────────────────────────────────────────────

/// `exportConfigBundle`.
pub fn export_config_bundle(profile: &Value) -> Value {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    export_config_bundle_at(profile, &now)
}

pub fn export_config_bundle_at(profile: &Value, exported_at: &str) -> Value {
    let p = Some(profile);
    let mut settings = Map::new();
    for (key, section, field) in CONFIG_BUNDLE_SETTING_MAP {
        let sec = get(p, section);
        let value = if truthy(sec) { get(sec, field) } else { None };
        if let Some(v) = value.filter(|v| !v.is_null()) {
            settings.insert((*key).into(), v.clone());
        }
    }
    let quick_commands: Vec<Value> = match get(p, "quickCommands") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|cmd| is_object(Some(cmd)))
            .map(|cmd| {
                let g = |key: &str| get(Some(cmd), key);
                json!({
                    "name": or(g("name"), &json!("")),
                    "command": or(g("command"), &json!("")),
                    "group": or(g("category"), &json!("custom")),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let rules = or(get(get(p, "settings"), "highlightRules"), &json!([])).clone();
    let mut desktop = Map::new();
    for key in ["serial", "exports", "settings"] {
        js::assign(&mut desktop, key, get(p, key));
    }
    json!({
        "kind": CONFIG_BUNDLE_KINDS[0],
        "version": 1,
        "exportedAt": exported_at,
        "quickCommands": quick_commands,
        "webviewHighlightRules": rules,
        "settings": Value::Object(settings),
        "desktop": Value::Object(desktop),
    })
}

/// The import route's marker check (`CONFIG_BUNDLE_KINDS.includes(body.kind)`).
pub fn is_config_bundle(body: &Value) -> bool {
    is_object(Some(body)) && includes_str(CONFIG_BUNDLE_KINDS, get(Some(body), "kind"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigImport {
    pub profile: Value,
    /// `{ quickCommands, highlightRules, settings: [keys] }`.
    pub summary: Value,
}

/// `applyConfigBundle`, with random `imported-xxxxxxxx` ids for quick commands
/// that carry none.
pub fn apply_config_bundle(current: &Value, bundle: &Value) -> Result<ConfigImport> {
    apply_config_bundle_with(current, bundle, &mut || {
        format!("imported-{}", hex::encode(rand::random::<[u8; 4]>()))
    })
}

pub fn apply_config_bundle_with(
    current: &Value,
    bundle: &Value,
    new_id: &mut dyn FnMut() -> String,
) -> Result<ConfigImport> {
    let cur = Some(current);
    let mut summary_settings: Vec<Value> = Vec::new();
    let mut next = spread(cur);
    let current_serial = prop(cur, "serial")?;
    next.insert("serial".into(), Value::Object(spread(current_serial)));
    next.insert(
        "exports".into(),
        Value::Object(spread(prop(cur, "exports")?)),
    );
    next.insert(
        "settings".into(),
        Value::Object(spread(prop(cur, "settings")?)),
    );

    let b = Some(bundle);
    let desktop = prop(b, "desktop")?.filter(|d| truthy(Some(d)) && is_object(Some(d)));
    if let Some(desktop) = desktop {
        let d = Some(desktop);
        if let Some(ds) = get(d, "serial").filter(|v| truthy(Some(v)) && is_object(Some(v))) {
            let mut merged = spread(next.get("serial"));
            merged.extend(spread(Some(ds)));
            js::assign(
                &mut merged,
                "recentPorts",
                prop(current_serial, "recentPorts")?,
            );
            next.insert("serial".into(), Value::Object(merged));
        }
        if let Some(de) = get(d, "exports").filter(|v| truthy(Some(v)) && is_object(Some(v))) {
            let mut merged = spread(next.get("exports"));
            merged.extend(spread(Some(de)));
            next.insert("exports".into(), Value::Object(merged));
        }
        if let Some(dset) = get(d, "settings").filter(|v| truthy(Some(v)) && is_object(Some(v))) {
            let prev = spread(next.get("settings"));
            let mut merged = prev.clone();
            merged.extend(spread(Some(dset)));
            for key in [
                "sidebarCollapsedBlocks",
                "highlightRulesCollapsed",
                "sessionOrder",
                "sessionAliases",
                "quickCommandGroupOrder",
            ] {
                js::assign(&mut merged, key, prev.get(key));
            }
            next.insert("settings".into(), Value::Object(merged));
        }
    }

    let bundle_settings = prop(b, "settings")?;
    for (key, section, field) in CONFIG_BUNDLE_SETTING_MAP {
        let Some(value) = (if truthy(bundle_settings) {
            get(bundle_settings, key)
        } else {
            None
        }) else {
            continue;
        };
        if desktop.is_some() {
            continue;
        }
        if let Some(Value::Object(target)) = next.get_mut(*section) {
            target.insert((*field).into(), value.clone());
        }
        summary_settings.push(json!(key));
    }

    let mut quick_count = 0usize;
    if let Some(Value::Array(commands)) = prop(b, "quickCommands")? {
        let imported: Vec<Value> = commands
            .iter()
            .filter(|cmd| {
                is_object(Some(cmd)) && !trim(&str_or_empty(get(Some(cmd), "command"))).is_empty()
            })
            .map(|cmd| {
                let g = |key: &str| get(Some(cmd), key);
                let group = trim(&str_or_empty(g("group"))).to_lowercase();
                let id = if truthy(g("id")) { to_js_string(g("id")) } else { new_id() };
                let name_source = if truthy(g("name")) { g("name") } else { g("command") };
                json!({
                    "id": id,
                    "name": trim(&str_or_empty(name_source)),
                    "category": if group == "at" || group == "linux" { group } else { "custom".into() },
                    "command": trim(&to_js_string(g("command"))),
                    "description": trim(&str_or_empty(g("description"))),
                    "tags": [],
                    "favorite": false,
                    "lastUsed": null,
                })
            })
            .collect();
        quick_count = imported.len();
        next.insert("quickCommands".into(), Value::Array(imported));
    }

    let mut rule_count = 0usize;
    if let Some(rules @ Value::Array(items)) = prop(b, "webviewHighlightRules")? {
        rule_count = items.len();
        if let Some(Value::Object(settings)) = next.get_mut("settings") {
            settings.insert("highlightRules".into(), rules.clone());
        }
    }

    Ok(ConfigImport {
        profile: sanitize_profile(&Value::Object(next))?,
        summary: json!({
            "quickCommands": quick_count,
            "highlightRules": rule_count,
            "settings": summary_settings,
        }),
    })
}

/// `writeConfigBackup`: `<user data>/backups/pre-import-<iso stamp>.json`.
pub fn write_config_backup(user_data_dir: &Path, profile: &Value) -> Result<PathBuf> {
    let backup_dir = user_data_dir.join("backups");
    std::fs::create_dir_all(&backup_dir)?;
    let stamp = chrono::Utc::now()
        .format("%Y-%m-%dT%H-%M-%S-%3fZ")
        .to_string();
    let mut path = backup_dir.join(format!("pre-import-{stamp}.json"));
    // Two imports in the same millisecond must not clobber the first backup.
    let mut n = 1;
    while path.exists() {
        path = backup_dir.join(format!("pre-import-{stamp}-{n}.json"));
        n += 1;
    }
    write_atomic(&path, js::stringify_pretty(profile).as_bytes())?;
    Ok(path)
}

/// `POST /api/config/import`: validate the marker, back up, apply, write.
/// Returns `{ ok, backupPath, imported, profile }`.
pub fn import_config_bundle(user_data_dir: &Path, body: &Value) -> Result<Value> {
    if !is_config_bundle(body) {
        return Err(ProbeXError::new(
            ErrorCode::BadConfig,
            "Unsupported config file (missing probex-config marker).",
        ));
    }
    let current = read_profile(user_data_dir);
    let backup_path = write_config_backup(user_data_dir, &current)?;
    let ConfigImport { profile, summary } = apply_config_bundle(&current, body)?;
    write_profile(user_data_dir, &profile)?;
    Ok(json!({
        "ok": true,
        "backupPath": backup_path.to_string_lossy(),
        "imported": summary,
        "profile": profile,
    }))
}

/// `expandHomeDir`: `~`, `~/x` and `~\x` against the home directory.
pub fn expand_home_dir(value: &str) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    expand_home_dir_in(value, &home)
}

pub fn expand_home_dir_in(value: &str, home: &Path) -> String {
    let dir = trim(value);
    if dir == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = dir.strip_prefix("~/").or_else(|| dir.strip_prefix("~\\")) {
        return normalize_lexical(&home.join(rest))
            .to_string_lossy()
            .into_owned();
    }
    dir.to_string()
}

/// `resolveTrackerReportPath`: `~`, absolute, or relative to `project_root`;
/// the file name is reduced to its basename so it cannot leave the directory.
pub fn resolve_tracker_report_path(
    report_dir: &str,
    filename: Option<&Value>,
    project_root: &Path,
) -> PathBuf {
    let expanded = PathBuf::from(expand_home_dir(report_dir));
    let dir = if expanded.is_absolute() {
        expanded
    } else {
        normalize_lexical(&crate::fsutil::resolve_path(project_root).join(expanded))
    };
    let base = node_basename(trim(&str_or_empty(filename)));
    let safe_name = if base.is_empty() || base == "." || base == ".." {
        format!(
            "monitor-report-{}.md",
            chrono::Utc::now().timestamp_millis()
        )
    } else {
        base
    };
    normalize_lexical(&dir.join(safe_name))
}

/// `recordEditorUsage`: most-recent-first, at most three names.
pub fn record_editor_usage(user_data_dir: &Path, name: &str) -> Result<()> {
    if name.is_empty() {
        return Ok(());
    }
    let mut profile = read_profile(user_data_dir);
    let editor = profile
        .get("editor")
        .filter(|e| truthy(Some(e)))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut next = vec![Value::String(name.to_string())];
    if let Some(Value::Array(items)) = editor.get("lastUsed") {
        next.extend(
            items
                .iter()
                .filter(|item| item.as_str() != Some(name))
                .cloned(),
        );
    }
    next.truncate(3);
    let mut merged = spread(Some(&editor));
    merged.insert("lastUsed".into(), Value::Array(next));
    profile["editor"] = Value::Object(merged);
    write_profile(user_data_dir, &profile)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn local_provider_accepts_loopback_openai_v1_endpoint() {
        let profile = sanitize_profile(&json!({
            "settings": {
                "localModelProvider": "openai",
                "localModelBaseUrl": "http://127.0.0.1:8080/v1/"
            }
        }))
        .unwrap();
        assert_eq!(profile["settings"]["localModelProvider"], "openai");
        assert_eq!(
            profile["settings"]["localModelBaseUrl"],
            "http://127.0.0.1:8080/v1"
        );
        let rejected = sanitize_profile(&json!({
            "settings": {
                "localModelProvider": "openai",
                "localModelBaseUrl": "https://example.com/v1"
            }
        }))
        .unwrap();
        assert_eq!(
            rejected["settings"]["localModelBaseUrl"],
            DEFAULT_OPENAI_BASE_URL
        );
    }

    #[test]
    fn local_context_length_is_optional_and_clamped() {
        let absent = sanitize_profile(&json!({ "settings": {} })).unwrap();
        assert!(absent["settings"].get("localContextLength").is_none());

        let set = sanitize_profile(&json!({
            "settings": {
                "localContextLength": 8192,
                "aiIncludeLog": false,
                "aiIncludeKnowledge": true,
            }
        }))
        .unwrap();
        assert_eq!(set["settings"]["localContextLength"], 8192);
        assert_eq!(set["settings"]["aiIncludeLog"], false);
        assert_eq!(set["settings"]["aiIncludeKnowledge"], true);

        assert_eq!(
            sanitize_local_context_length(Some(&json!(0))),
            0,
            "0 follows Ollama's own setting"
        );
        assert_eq!(
            sanitize_local_context_length(Some(&json!(64))),
            MIN_LOCAL_CONTEXT_LENGTH
        );
        assert_eq!(
            sanitize_local_context_length(Some(&json!(999_999))),
            MAX_LOCAL_CONTEXT_LENGTH
        );
    }

    #[test]
    fn clamp_edges() {
        let c = |f: fn(Option<&Value>) -> i64, text: &str| f(Some(&v(text)));
        // Unset values take the default; anything numeric is clamped.
        for unset in ["null", "\"\"", "\"12px\"", "{}", "[1,2]", "\"Infinity\""] {
            assert_eq!(
                c(clamp_scrollback, unset),
                DEFAULT_WEBVIEW_SCROLLBACK,
                "{unset}"
            );
            assert_eq!(
                c(clamp_explorer_drag_stage_mb, unset),
                DEFAULT_EXPLORER_DRAG_STAGE_MB,
                "{unset}"
            );
            assert_eq!(
                c(clamp_recording_max_mb, unset),
                DEFAULT_RECORDING_MAX_MB,
                "{unset}"
            );
        }
        assert_eq!(clamp_scrollback(None), DEFAULT_WEBVIEW_SCROLLBACK);
        assert_eq!(c(clamp_scrollback, "\"  \""), MIN_WEBVIEW_SCROLLBACK);
        assert_eq!(c(clamp_scrollback, "[]"), MIN_WEBVIEW_SCROLLBACK);
        assert_eq!(c(clamp_scrollback, "999"), 1000);
        assert_eq!(c(clamp_scrollback, "\"5000.9\""), 5000);
        assert_eq!(c(clamp_scrollback, "[5000]"), 5000);
        assert_eq!(c(clamp_scrollback, "\"0x2710\""), 10000);
        assert_eq!(c(clamp_scrollback, "200001"), MAX_WEBVIEW_SCROLLBACK);
        assert_eq!(c(clamp_webview_font_size, "7.9"), 8);
        assert_eq!(c(clamp_webview_font_size, "32.5"), 32);
        assert_eq!(c(clamp_webview_font_size, "true"), 8);
        assert_eq!(c(clamp_track_window_size, "0"), 1);
        assert_eq!(c(clamp_track_window_size, "500.9"), 500);
        assert_eq!(c(clamp_track_window_size, "501"), 500);
        assert_eq!(c(clamp_explorer_drag_stage_mb, "0"), 0);
        assert_eq!(c(clamp_explorer_drag_stage_mb, "-0.5"), 0);
        assert_eq!(c(clamp_explorer_drag_stage_mb, "512.7"), 512);
        assert_eq!(c(clamp_recording_max_mb, "15.9"), MIN_RECORDING_MAX_MB);
        assert_eq!(c(clamp_recording_max_mb, "768.9"), 768);
        assert_eq!(c(clamp_recording_max_mb, "4097"), MAX_RECORDING_MAX_MB);
        assert_eq!(c(clamp_analysis_dock_height, "140.5"), 141);
        assert_eq!(c(clamp_analysis_dock_height, "139.5"), 140);
        assert_eq!(c(clamp_analysis_dock_height, "900.5"), 900);
        assert_eq!(c(clamp_analysis_dock_height, "-0.5"), 140);
        assert_eq!(
            sanitize_bounded_number(Some(&v("100")), 2200.0, 250.0, 60000.0),
            250.0
        );
        assert_eq!(
            sanitize_bounded_number(Some(&v("\"x\"")), 2200.0, 250.0, 60000.0),
            2200.0
        );
        assert_eq!(
            sanitize_bounded_number(Some(&v("99.5")), 5.0, 1.0, 30.0),
            30.0
        );
        assert_eq!(sanitize_number(Some(&v("0")), 115200.0), 115200.0);
        assert_eq!(sanitize_number(Some(&v("\"9600\"")), 115200.0), 9600.0);
        assert_eq!(sanitize_number(Some(&v("-5")), 115200.0), 115200.0);
    }

    #[test]
    fn language_falls_back_to_english() {
        let lang = |text: &str| sanitize_profile(&v(text)).unwrap()["settings"]["language"].clone();
        assert_eq!(lang(r#"{"settings":{"language":"zh"}}"#), "zh");
        assert_eq!(lang(r#"{"settings":{"language":"fr"}}"#), "en");
        assert_eq!(lang(r#"{"settings":{"language":1}}"#), "en");
        assert_eq!(lang(r#"{}"#), "en");
    }

    #[test]
    fn appearance_defaults_to_dark_and_round_trips() {
        let appearance =
            |text: &str| sanitize_profile(&v(text)).unwrap()["settings"]["appearance"].clone();
        assert_eq!(appearance(r#"{}"#), "dark");
        assert_eq!(
            appearance(r#"{"settings":{"appearance":"light"}}"#),
            "light"
        );
        assert_eq!(appearance(r#"{"settings":{"appearance":"white"}}"#), "dark");
        assert_eq!(appearance(r#"{"settings":{"appearance":true}}"#), "dark");

        let dir = crate::test_support::test_dir();
        let profile = sanitize_profile(&json!({"settings": {"appearance": "light"}})).unwrap();
        write_profile(dir.path(), &profile).unwrap();
        assert_eq!(read_profile(dir.path())["settings"]["appearance"], "light");
    }

    #[test]
    fn session_aliases_are_sanitized_and_survive_a_save() {
        let dir = crate::test_support::test_dir();
        assert!(default_profile()["settings"]
            .get("sessionAliases")
            .is_none());
        let long = "x".repeat(80);
        let profile = sanitize_profile(&json!({"settings": {"sessionAliases": {
            " serial:/dev/ttyUSB0 ": "  Board A  ",
            "ssh:10.0.0.5:22:root": long,
            "telnet:h:23": "   ",
            "": "orphan",
            "serial:COM3": 5,
        }}}))
        .unwrap();
        let aliases = &profile["settings"]["sessionAliases"];
        assert_eq!(aliases["serial:/dev/ttyUSB0"], "Board A");
        assert_eq!(aliases["ssh:10.0.0.5:22:root"].as_str().unwrap().len(), 64);
        assert_eq!(aliases.as_object().unwrap().len(), 2);
        write_profile(dir.path(), &profile).unwrap();
        assert_eq!(
            read_profile(dir.path())["settings"]["sessionAliases"]["serial:/dev/ttyUSB0"],
            "Board A"
        );
        let empty = sanitize_profile(&json!({"settings": {"sessionAliases": {"k": ""}}})).unwrap();
        assert!(empty["settings"].get("sessionAliases").is_none());
    }

    #[test]
    fn terminal_timestamps_round_trip_through_profile_and_config() {
        let dir = crate::test_support::test_dir();
        assert_eq!(default_profile()["settings"]["terminalTimestamps"], false);
        assert_eq!(
            sanitize_profile(&json!({"settings": {"terminalTimestamps": "true"}})).unwrap()
                ["settings"]["terminalTimestamps"],
            false
        );
        for enabled in [true, false] {
            let profile =
                sanitize_profile(&json!({"settings": {"terminalTimestamps": enabled}})).unwrap();
            write_profile(dir.path(), &profile).unwrap();
            let saved = read_profile(dir.path());
            assert_eq!(saved["settings"]["terminalTimestamps"], enabled);
            let current =
                sanitize_profile(&json!({"settings": {"terminalTimestamps": !enabled}})).unwrap();
            let restored = apply_config_bundle(&current, &export_config_bundle(&saved)).unwrap();
            assert_eq!(restored.profile["settings"]["terminalTimestamps"], enabled);
        }
    }

    #[test]
    fn at_port_quick_commands_round_trip_and_default_on() {
        let dir = crate::test_support::test_dir();
        assert_eq!(
            default_profile()["settings"]["autoOpenQuickCommandsAtPort"],
            true
        );
        assert_eq!(
            sanitize_profile(&json!({"settings": {"autoOpenQuickCommandsAtPort": "false"}}))
                .unwrap()["settings"]["autoOpenQuickCommandsAtPort"],
            true
        );
        for enabled in [false, true] {
            let profile = sanitize_profile(&json!({
                "settings": {"autoOpenQuickCommandsAtPort": enabled}
            }))
            .unwrap();
            write_profile(dir.path(), &profile).unwrap();
            let saved = read_profile(dir.path());
            assert_eq!(saved["settings"]["autoOpenQuickCommandsAtPort"], enabled);
            let current = sanitize_profile(&json!({
                "settings": {"autoOpenQuickCommandsAtPort": !enabled}
            }))
            .unwrap();
            let restored = apply_config_bundle(&current, &export_config_bundle(&saved)).unwrap();
            assert_eq!(
                restored.profile["settings"]["autoOpenQuickCommandsAtPort"],
                enabled
            );
        }
    }

    #[test]
    fn null_sections_fail_like_js_and_read_falls_back() {
        for text in [
            r#"{"serial":null}"#,
            r#"{"exports":null}"#,
            r#"{"settings":null}"#,
        ] {
            assert!(sanitize_profile(&v(text)).is_err(), "{text}");
        }
        assert!(sanitize_profile(&Value::Null).is_ok());
        let dir = crate::test_support::test_dir();
        std::fs::write(profile_path(dir.path()), r#"{"serial":null}"#).unwrap();
        assert_eq!(read_profile(dir.path()), default_profile());
        std::fs::write(profile_path(dir.path()), "{not json").unwrap();
        assert_eq!(read_profile(dir.path()), default_profile());
    }

    #[test]
    fn editor_usage_is_most_recent_first() {
        let dir = crate::test_support::test_dir();
        for name in ["vim", "code", "nano", "vim", "kate"] {
            record_editor_usage(dir.path(), name).unwrap();
        }
        record_editor_usage(dir.path(), "").unwrap();
        assert_eq!(
            read_profile(dir.path())["editor"]["lastUsed"],
            json!(["kate", "vim", "nano"])
        );
    }

    #[test]
    fn tracker_report_path_cannot_escape() {
        let root = Path::new("/project");
        let p = resolve_tracker_report_path("/reports", Some(&json!("../../x.md")), root);
        assert_eq!(p, PathBuf::from("/reports/x.md"));
        let p = resolve_tracker_report_path("rel", Some(&json!("..")), root);
        assert!(p.starts_with("/project/rel"));
        assert!(p
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("monitor-report-"));
    }

    #[test]
    fn tracker_colors_beyond_the_palette() {
        assert_eq!(tracker_group_color(0), "#ff4d4f");
        let c = tracker_group_color(8);
        assert!(Regex::new("^#[0-9a-f]{6}$").unwrap().is_match(&c), "{c}");
    }
}
