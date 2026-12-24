//! Runtime storage status and on-demand housekeeping.
//!
//! Automatic housekeeping runs at boot. These endpoints let the Settings page
//! show where the space is going and run the same policy immediately without
//! restarting. Export files, downloaded models, knowledge and Work Memory are
//! deliberately outside this cleanup path.

use std::path::PathBuf;

use axum::extract::State;
use axum::response::Response;
use probex_storage::maintenance::{
    run_housekeeping, storage_report, MaintenancePolicy, StorageReport,
};
use serde_json::{json, Value};

use crate::body::ok;
use crate::ApiState;

pub async fn status(State(state): State<ApiState>) -> Response {
    let report = storage_report(&state.ctx.paths);
    ok(report_value(&state, report))
}

pub async fn cleanup(State(state): State<ApiState>) -> Response {
    let protected = protected_paths(&state);
    let report = run_housekeeping(&state.ctx.paths, &MaintenancePolicy::default(), &protected);
    let mut value = serde_json::to_value(report).unwrap_or_else(|_| json!({}));
    attach_context(&state, &mut value);
    ok(value)
}

fn report_value(state: &ApiState, report: StorageReport) -> Value {
    let mut value = serde_json::to_value(report).unwrap_or_else(|_| json!({}));
    attach_context(state, &mut value);
    value
}

fn attach_context(state: &ApiState, value: &mut Value) {
    value["portable"] = json!(state.ctx.portable);
    value["dataDir"] = json!(state.ctx.user_data_dir.display().to_string());
    value["outputDir"] = json!(state.ctx.output_dir.display().to_string());
}

fn protected_paths(state: &ApiState) -> Vec<PathBuf> {
    let mut out = Vec::new();
    out.push(
        state
            .ctx
            .paths
            .temp_dir()
            .join(format!("staging-{}", std::process::id())),
    );
    for session in state.service.sessions() {
        if let Some(path) = session.capture_path() {
            if let Some(parent) = path.parent() {
                out.push(parent.to_path_buf());
            }
        }
    }
    for recording in state.service.recordings() {
        if let Some(directory) = recording.get("directory").and_then(Value::as_str) {
            if !directory.trim().is_empty() {
                out.push(PathBuf::from(directory));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}
