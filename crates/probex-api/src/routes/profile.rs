//! Profile, config bundles, recent sessions and log/report writes.

use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::response::Response;
use probex_domain::{ErrorCode, ProbeXError};
use probex_storage::{capture as logs, profile, recent};
use serde_json::{json, Value};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

pub async fn get_profile(State(state): State<ApiState>) -> Response {
    ok(profile::read_profile(&state.ctx.user_data_dir))
}

pub async fn save_profile(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(profile::save_profile(&state.ctx.user_data_dir, &body)?))
}

pub async fn export_config(State(state): State<ApiState>) -> Response {
    ok(profile::export_config_bundle(&profile::read_profile(
        &state.ctx.user_data_dir,
    )))
}

pub async fn import_config(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(profile::import_config_bundle(
        &state.ctx.user_data_dir,
        &body,
    )?))
}

pub async fn recent_list(State(state): State<ApiState>) -> Response {
    let active: HashSet<String> = state
        .service
        .sessions()
        .iter()
        .map(|s| s.id.clone())
        .collect();
    ok(recent::list_recent_sessions(
        &state.ctx.user_data_dir,
        &active,
    ))
}

pub async fn recent_update(
    State(state): State<ApiState>,
    Path(key): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let key = probex_runtime::agent::percent_decode(&key);
    Ok(ok(recent::put_recent_session(
        &state.ctx.user_data_dir,
        &key,
        &body,
    )?))
}

pub async fn recent_clear(State(state): State<ApiState>) -> ApiResult {
    Ok(ok(recent::clear_recent_sessions(&state.ctx.user_data_dir)?))
}

pub async fn recent_delete(State(state): State<ApiState>, Path(key): Path<String>) -> ApiResult {
    let key = probex_runtime::agent::percent_decode(&key);
    Ok(ok(recent::delete_recent_session_by_key(
        &state.ctx.user_data_dir,
        &key,
    )?))
}

/// Writes a keyword-tracker Markdown report into the configured directory.
pub async fn tracker_report(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let content = s(&body, "content");
    if content.trim().is_empty() {
        return Err(ApiError(ProbeXError::bad_request(
            "report content is required",
        )));
    }
    let profile = profile::read_profile(&state.ctx.user_data_dir);
    let report_dir = profile
        .pointer("/settings/trackReportDir")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if report_dir.is_empty() {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "NO_REPORT_DIR",
            "No tracker report directory configured.",
        ));
    }
    let output = profile::resolve_tracker_report_path(
        &report_dir,
        body.get("filename"),
        &state.ctx.project_dir,
    );
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output, &content)?;
    Ok(ok(
        json!({ "ok": true, "outputPath": output.display().to_string(), "bytes": content.len() }),
    ))
}

pub async fn export_log(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(logs::export_log_to_path(
        &body,
        &state.ctx.user_data_dir,
    )?))
}

pub async fn save_log(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(logs::save_log_file(&body)?))
}
