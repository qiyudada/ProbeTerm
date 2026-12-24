use axum::extract::{Path, State};
use axum::response::Response;
use axum::Extension;
use probex_domain::{ErrorCode, ProbeXError, APP_NAME, APP_VERSION};
use probex_runtime::{ids, Caller};
use serde_json::{json, Value};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

pub async fn health(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
) -> Response {
    let minimal = json!({ "ok": true, "appName": APP_NAME, "version": APP_VERSION });
    if !matches!(caller, Caller::Master) {
        // Anything describing this machine is withheld until the caller proves
        // it may ask; an attachment token only gets the minimal payload too.
        return ok(minimal);
    }
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let port = state
        .service
        .endpoint()
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(crate::DEFAULT_PORT);
    ok(json!({
        "ok": true,
        "appName": APP_NAME,
        "version": APP_VERSION,
        "platform": crate::node_platform(),
        "apiPort": port,
        "cliPath": exe,
        "cliBundled": true,
        "cliSource": "",
        "dataDir": state.ctx.user_data_dir.display().to_string(),
        "activeSessions": state.service.sessions().len(),
        "sessionCapacity": state.service.session_capacity(),
        "contexts": state.service.contexts().len(),
        "runtime": "rust",
    }))
}

pub async fn capabilities() -> Response {
    ok(json!({
        "serial": { "supported": true, "supportsHexSend": true, "supportsScriptRun": true, "supportsRawInput": true },
        "sessions": { "limit": probex_runtime::MAX_LIVE_SESSIONS, "warningAt": probex_runtime::SESSION_CAPACITY_WARNING },
        "workMemory": { "supported": true, "search": true, "context": true, "export": true, "dayText": true, "grepView": true },
        "localShell": { "supported": true, "pty": true },
        "inAppAgents": { "supported": true, "cli": ["claude", "codex", "custom"] },
        "adb": { "supported": true, "interactiveShell": true, "externalTool": "adb" },
        "context": {
            "supportsExternalContextImport": true,
            "supportedKinds": ["workspace", "selection", "file", "diagnostics", "remote-log", "notes"],
        },
        "analysis": { "supportsPromptExport": true, "supportsFailureScan": true, "supportsObserve": true },
        "sms": { "supported": true },
        "ssh": { "supported": true, "oneShot": true },
        "telnet": { "supported": true, "oneShot": true },
        "rdp": { "supported": true, "embedded": true, "externalClient": true },
        "ftp": { "supported": true },
        "sftp": { "supported": true },
        "iperf3": { "supported": true, "jsonReport": true, "client": true, "serverOneOff": true },
    }))
}

pub async fn list_contexts(State(state): State<ApiState>) -> Response {
    let contexts: Vec<Value> = state
        .service
        .contexts()
        .into_iter()
        .map(|item| {
            json!({
                "contextId": item.get("contextId"),
                "kind": item.get("kind"),
                "source": item.get("source").cloned().filter(|v| !v.is_null()).unwrap_or(json!("external")),
                "path": item.get("path").cloned().filter(|v| !v.is_null()).unwrap_or(json!("")),
                "receivedAt": item.get("receivedAt"),
            })
        })
        .collect();
    ok(json!({ "contexts": contexts }))
}

pub fn sanitize_context_kind(value: &str) -> String {
    let raw = value.trim().to_lowercase();
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
        .collect();
    if clean.is_empty() {
        "unknown".into()
    } else {
        clean
    }
}

pub async fn import_context(State(state): State<ApiState>, JsonBody(body): JsonBody) -> Response {
    let kind_raw = s(&body, "kind");
    let kind = sanitize_context_kind(if kind_raw.is_empty() {
        "unknown"
    } else {
        &kind_raw
    });
    let source = {
        let v = s(&body, "source");
        if v.is_empty() {
            "external".to_string()
        } else {
            v
        }
    };
    let mut record = json!({ "kind": kind, "receivedAt": ids::now_iso(), "source": source });
    if let Value::Object(fields) = &body {
        for (k, v) in fields {
            record[k] = v.clone();
        }
    }
    record["kind"] = json!(kind);
    let path = body.get("path").cloned().unwrap_or(Value::Null);
    ok(state.service.import_context(kind, record, path))
}

pub async fn import_context_kind(
    State(state): State<ApiState>,
    Path(kind): Path<String>,
    JsonBody(body): JsonBody,
) -> Response {
    let kind = sanitize_context_kind(&kind);
    let mut record = json!({ "kind": kind, "receivedAt": ids::now_iso() });
    if let Value::Object(fields) = &body {
        for (k, v) in fields {
            record[k] = v.clone();
        }
    }
    let path = body.get("path").cloned().unwrap_or(Value::Null);
    ok(state.service.import_context(kind, record, path))
}

pub async fn open_in_app(State(state): State<ApiState>, JsonBody(body): JsonBody) -> Response {
    let context_ids: Vec<Value> = body
        .get("contextIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|v| json!(probex_runtime::agent::value_string(v)))
                .collect()
        })
        .unwrap_or_default();
    let payload = json!({
        "accepted": true,
        "sessionId": s(&body, "sessionId"),
        "contextIds": context_ids,
        "analysisId": ids::new_id("ana"),
    });
    let mut event = payload.clone();
    event["type"] = json!("analysis.focus");
    state.service.bus().publish(event);
    ok(payload)
}

/// Opens one of the app's own directories, resolved by role — never an
/// arbitrary path from the caller.
pub async fn open_path(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let kind = {
        let v = s(&body, "kind").trim().to_string();
        if v.is_empty() {
            "data".to_string()
        } else {
            v
        }
    };
    let profile = probex_storage::profile::read_profile(&state.ctx.user_data_dir);
    let report_dir = profile
        .pointer("/settings/trackReportDir")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let export_dir = profile
        .pointer("/exports/logDir")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let data = state.ctx.user_data_dir.clone();
    let target = match kind.as_str() {
        "data" => data.clone(),
        "exports" => {
            if export_dir.is_empty() {
                data.join("exports")
            } else {
                export_dir.into()
            }
        }
        "backups" => data.join("backups"),
        "models" => data.join("models").join("gguf"),
        "knowledge" => data.join(probex_analysis::doc_kb::DEFAULT_KNOWLEDGE_DIR),
        "reports" => {
            if report_dir.is_empty() {
                data.join("reports")
            } else {
                report_dir.into()
            }
        }
        "project" => state.ctx.project_dir.clone(),
        "captures" => state.ctx.output_dir.join("captures"),
        "recordings" => state.ctx.output_dir.join("captures").join("recordings"),
        "output" => state.ctx.output_dir.clone(),
        other => {
            return Err(ApiError(ProbeXError::bad_request(format!(
                "Unknown directory kind: {other}"
            ))))
        }
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        state.ctx.project_dir.join(target)
    };
    std::fs::create_dir_all(&resolved)
        .map_err(|e| crate::error::legacy(ErrorCode::AppError, "OPEN_FAILED", e.to_string()))?;
    (state.ctx.open_path)(&resolved)
        .map_err(|e| crate::error::legacy(ErrorCode::AppError, "OPEN_FAILED", e))?;
    Ok(ok(
        json!({ "ok": true, "kind": kind, "path": resolved.display().to_string() }),
    ))
}
