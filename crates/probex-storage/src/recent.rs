//! Recent sessions (`recent-sessions.json`), ported from app-server.js.
//!
//! Entries are free-form session descriptions; what identifies one is its
//! [`recent_session_key`] (`serial:<port>:<baud>`, `ssh:<host>:<port>:<user>`,
//! `telnet:<host>:<port>`, `rdp:<host>:<port>:<user>`). Reads keep the file order (capped at
//! [`MAX_RECENT_SESSIONS`]); writes also drop duplicate keys and serial entries
//! whose "port" is really a network endpoint.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError, Result};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::fsutil::write_atomic;
use crate::js::{
    self, get, is_object, number_value, spread, str_or_empty, to_js_string, trim, truthy,
};

pub const RECENT_SESSIONS_FILE: &str = "recent-sessions.json";
pub const MAX_RECENT_SESSIONS: usize = 20;

pub fn recent_sessions_file_path(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join(RECENT_SESSIONS_FILE)
}

/// `readRecentSessions`: sanitised, capped, never failing.
pub fn read_recent_sessions(user_data_dir: &Path) -> Vec<Value> {
    let parsed = std::fs::read(recent_sessions_file_path(user_data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok());
    match parsed {
        Some(Value::Array(list)) => {
            let mut list = sanitize_recent_sessions(&list);
            list.truncate(MAX_RECENT_SESSIONS);
            list
        }
        _ => Vec::new(),
    }
}

/// `writeRecentSessions`: sanitise, dedupe, cap, write.
pub fn write_recent_sessions(user_data_dir: &Path, list: &[Value]) -> Result<()> {
    let mut trimmed = deduplicate_recent_sessions(&sanitize_recent_sessions(list));
    trimmed.truncate(MAX_RECENT_SESSIONS);
    write_atomic(
        &recent_sessions_file_path(user_data_dir),
        js::stringify_pretty(&Value::Array(trimmed)).as_bytes(),
    )
}

/// Drops non-objects, serial entries whose port is a network endpoint, and
/// secrets that must never be persisted in Recent Sessions.
pub fn sanitize_recent_sessions(list: &[Value]) -> Vec<Value> {
    list.iter()
        .filter_map(|entry| {
            if !truthy(Some(entry)) || !is_object(Some(entry)) {
                return None;
            }
            let is_serial = get(Some(entry), "type").and_then(Value::as_str) == Some("serial");
            if is_serial && is_likely_remote_endpoint(get(Some(entry), "port")) {
                return None;
            }
            let mut entry = entry.clone();
            if let Some(object) = entry.as_object_mut() {
                object.remove("password");
            }
            Some(entry)
        })
        .collect()
}

pub fn is_likely_remote_endpoint(value: Option<&Value>) -> bool {
    static PATTERNS: Lazy<[Regex; 4]> = Lazy::new(|| {
        [
            Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap(),
            Regex::new(r"(?i)^[^/\s@:]+(?:\.[^/\s@:]+)+:[0-9]{1,5}$").unwrap(),
            Regex::new(r"^[0-9]{1,3}(?:\.[0-9]{1,3}){3}:[0-9]{1,5}$").unwrap(),
            Regex::new(r"(?i)^\[[0-9a-f:]+\]:[0-9]{1,5}$").unwrap(),
        ]
    });
    let text = str_or_empty(value);
    let text = trim(&text);
    !text.is_empty() && PATTERNS.iter().any(|re| re.is_match(text))
}

/// Keeps the first entry per key; entries without a key are dropped.
pub fn deduplicate_recent_sessions(list: &[Value]) -> Vec<Value> {
    let mut seen = HashSet::new();
    list.iter()
        .filter(|entry| is_object(Some(entry)))
        .filter(|entry| {
            let key = recent_session_key(entry);
            !key.is_empty() && seen.insert(key)
        })
        .cloned()
        .collect()
}

/// `recentSessionKey`; empty when the entry cannot be identified.
pub fn recent_session_key(entry: &Value) -> String {
    let e = Some(entry);
    let g = |key: &str| get(e, key);
    let or_default = |key: &str, default: i64| {
        if truthy(g(key)) {
            to_js_string(g(key))
        } else {
            default.to_string()
        }
    };
    match g("type").and_then(Value::as_str) {
        Some("serial") => {
            let port = trim(&str_or_empty(g("port"))).to_string();
            if port.is_empty() {
                String::new()
            } else {
                format!("serial:{port}:{}", or_default("baudrate", 115200))
            }
        }
        Some("ssh") => {
            let host = trim(&str_or_empty(g("host"))).to_string();
            let user = trim(&str_or_empty(g("username"))).to_string();
            if host.is_empty() {
                String::new()
            } else {
                format!("ssh:{host}:{}:{user}", or_default("sshPort", 22))
            }
        }
        Some("adb") => {
            let serial = trim(&str_or_empty(g("adbSerial").or_else(|| g("serial")))).to_string();
            format!("adb:{serial}")
        }
        Some("telnet") => {
            let host = trim(&str_or_empty(g("host"))).to_string();
            if host.is_empty() {
                String::new()
            } else {
                format!("telnet:{host}:{}", or_default("telnetPort", 23))
            }
        }
        Some("rdp") => {
            let host = trim(&str_or_empty(g("host"))).to_string();
            let user = trim(&str_or_empty(g("username"))).to_string();
            let port = if truthy(g("rdpPort")) {
                to_js_string(g("rdpPort"))
            } else if truthy(g("sshPort")) {
                to_js_string(g("sshPort"))
            } else {
                "3389".to_string()
            };
            if host.is_empty() {
                String::new()
            } else {
                format!("rdp:{host}:{port}:{user}")
            }
        }
        _ => String::new(),
    }
}

/// JS `(x || 0) + 1`.
fn js_increment(value: Option<&Value>) -> Value {
    if !truthy(value) {
        return json!(1);
    }
    match value {
        Some(Value::Number(n)) => number_value(n.as_f64().unwrap_or(0.0) + 1.0),
        Some(Value::Bool(_)) => json!(2),
        other => Value::String(format!("{}1", to_js_string(other))),
    }
}

/// `addRecentSession`: move (or insert) the entry to the front, stamping
/// `lastConnectedAt` and bumping `connectionCount`.
pub fn add_recent_session(user_data_dir: &Path, session_public_info: &Value) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    add_recent_session_at(user_data_dir, session_public_info, &now)
}

pub fn add_recent_session_at(user_data_dir: &Path, info: &Value, now: &str) -> Result<()> {
    let list = read_recent_sessions(user_data_dir);
    let key = recent_session_key(info);
    if key.is_empty() {
        return Ok(());
    }
    let existing = list
        .iter()
        .find(|item| recent_session_key(item) == key)
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut filtered: Vec<Value> = list
        .into_iter()
        .filter(|item| recent_session_key(item) != key)
        .collect();
    let mut merged = spread(Some(&existing));
    merged.extend(spread(Some(info)));
    merged.insert("lastConnectedAt".into(), json!(now));
    merged.insert(
        "connectionCount".into(),
        js_increment(existing.get("connectionCount")),
    );
    filtered.insert(0, Value::Object(merged));
    write_recent_sessions(user_data_dir, &filtered)
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdatedRecentSession {
    pub entry: Value,
    pub key: String,
}

/// `updateRecentSession`: merge `updates` into the entry with `original_key`
/// and move it to the front. `None` when the entry is gone or the update
/// would leave it without a key.
pub fn update_recent_session(
    user_data_dir: &Path,
    original_key: &str,
    updates: &Value,
) -> Result<Option<UpdatedRecentSession>> {
    if original_key.is_empty() || !is_object(Some(updates)) {
        return Ok(None);
    }
    let list = read_recent_sessions(user_data_dir);
    let Some(index) = list
        .iter()
        .position(|item| recent_session_key(item) == original_key)
    else {
        return Ok(None);
    };
    let mut merged: Map<String, Value> = spread(Some(&list[index]));
    merged.extend(spread(Some(updates)));
    let updated = Value::Object(merged);
    let updated_key = recent_session_key(&updated);
    if updated_key.is_empty() {
        return Ok(None);
    }
    let mut filtered: Vec<Value> = list
        .into_iter()
        .enumerate()
        .filter(|(i, item)| *i != index && recent_session_key(item) != updated_key)
        .map(|(_, item)| item)
        .collect();
    filtered.insert(0, updated.clone());
    write_recent_sessions(user_data_dir, &filtered)?;
    Ok(Some(UpdatedRecentSession {
        entry: updated,
        key: updated_key,
    }))
}

/// `removeRecentSession`: drop the entry matching `info`'s key (writes only
/// when something was removed).
pub fn remove_recent_session(user_data_dir: &Path, info: &Value) -> Result<()> {
    let key = recent_session_key(info);
    if key.is_empty() {
        return Ok(());
    }
    let list = read_recent_sessions(user_data_dir);
    let filtered: Vec<Value> = list
        .iter()
        .filter(|item| recent_session_key(item) != key)
        .cloned()
        .collect();
    if filtered.len() != list.len() {
        write_recent_sessions(user_data_dir, &filtered)?;
    }
    Ok(())
}

// ── Route handlers (`/api/recent-sessions`) ──────────────────────────────

/// `GET /api/recent-sessions`: entries with `isActive` for live sessions.
/// Returns `{ recentSessions: [...] }`.
pub fn list_recent_sessions(user_data_dir: &Path, active_session_ids: &HashSet<String>) -> Value {
    let recents: Vec<Value> = read_recent_sessions(user_data_dir)
        .into_iter()
        .map(|entry| {
            let last = get(Some(&entry), "lastSessionId").filter(|v| truthy(Some(v)));
            let active = match last {
                Some(Value::String(id)) => active_session_ids.contains(id),
                Some(_) => false,
                None => active_session_ids.contains(""),
            };
            let mut map = spread(Some(&entry));
            map.insert("isActive".into(), json!(active));
            Value::Object(map)
        })
        .collect();
    json!({ "recentSessions": recents })
}

/// `PUT /api/recent-sessions/:key`. Returns `{ ok, entry, key }`, or a
/// `RECENT_SESSION_NOT_FOUND` (404) error.
pub fn put_recent_session(user_data_dir: &Path, key: &str, body: &Value) -> Result<Value> {
    match update_recent_session(user_data_dir, key, body)? {
        Some(UpdatedRecentSession { entry, key }) => {
            Ok(json!({ "ok": true, "entry": entry, "key": key }))
        }
        None => Err(
            ProbeXError::new(ErrorCode::NotFound, "The recent session no longer exists.")
                .with_details(json!({ "legacyCode": "RECENT_SESSION_NOT_FOUND" })),
        ),
    }
}

/// `DELETE /api/recent-sessions`: clears the list. Returns `{ ok: true }`.
pub fn clear_recent_sessions(user_data_dir: &Path) -> Result<Value> {
    write_recent_sessions(user_data_dir, &[])?;
    Ok(json!({ "ok": true }))
}

/// `DELETE /api/recent-sessions/:key`. Always rewrites the file, like the
/// route. Returns `{ ok: true, removed }`.
pub fn delete_recent_session_by_key(user_data_dir: &Path, key: &str) -> Result<Value> {
    let list = read_recent_sessions(user_data_dir);
    let filtered: Vec<Value> = list
        .iter()
        .filter(|item| recent_session_key(item) != key)
        .cloned()
        .collect();
    write_recent_sessions(user_data_dir, &filtered)?;
    Ok(json!({ "ok": true, "removed": filtered.len() < list.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rdp_recent_entries_are_keyed_and_stored_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let entry = json!({
            "type": "rdp",
            "host": "10.0.0.5",
            "rdpPort": 3390,
            "username": "admin",
            "password": "must-not-survive",
            "lastSessionId": "rdp_1"
        });
        assert_eq!(recent_session_key(&entry), "rdp:10.0.0.5:3390:admin");
        add_recent_session(dir.path(), &entry).unwrap();
        let stored = read_recent_sessions(dir.path());
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0]["type"], "rdp");
        assert_eq!(stored[0]["rdpPort"], 3390);
        assert!(stored[0].get("password").is_none());
    }
}
