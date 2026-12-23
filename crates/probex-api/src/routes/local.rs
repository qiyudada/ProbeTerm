//! Local PTY sessions: a local shell or an in-app Agent tab.
//!
//! These sessions are deliberately not hardware boards. They never create a
//! Work Memory board or a capture bundle, and only the desktop/master caller
//! can open or drive them.

use axum::extract::{Path, State};
use axum::Extension;
use probex_domain::{Actor, ProbeXError};
use serde_json::{json, Value};

use crate::body::{ok, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;
use probex_runtime::Caller;

fn is_local_kind(kind: &str) -> bool {
    matches!(kind, "local" | "agent")
}

fn require_master(caller: &Caller) -> Result<(), ApiError> {
    if matches!(caller, Caller::Master) {
        Ok(())
    } else {
        Err(ApiError(ProbeXError::new(
            probex_domain::ErrorCode::Forbidden,
            "Only the desktop app may open or resize local PTY sessions",
        )))
    }
}

fn session_of_local(
    state: &ApiState,
    id: &str,
) -> Result<std::sync::Arc<probex_runtime::Session>, ApiError> {
    let session = state.service.session_or_err(id)?;
    if !is_local_kind(&session.kind()) {
        return Err(ApiError(ProbeXError::bad_request(format!(
            "Session {id} is not a local shell or Agent session"
        ))));
    }
    Ok(session)
}

/// `POST /api/local/connect` — open a local shell in a PTY tab.
pub async fn connect(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    require_master(&caller)?;
    let _admission = state.service.admit_session()?;
    let service = state.service.clone();
    let session = tokio::task::spawn_blocking(move || service.connect_local(&body))
        .await
        .map_err(|error| ApiError(ProbeXError::app(error.to_string())))??;
    Ok(ok(session))
}

/// `POST /api/local/{id}/send-raw` — write bytes straight into the PTY.
pub async fn send_raw(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    require_master(&caller)?;
    let _session = session_of_local(&state, &id)?;
    let payload = crate::routes::sessions::decode_raw_payload(&body)?;
    let result = state.service.write(&id, &Actor::Ui, payload).await?;
    Ok(ok(result))
}

/// `POST /api/local/{id}/resize` — match the PTY grid to the xterm viewport.
pub async fn resize(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    require_master(&caller)?;
    let session = session_of_local(&state, &id)?;
    let dim = |key: &str| {
        body.get(key)
            .and_then(Value::as_u64)
            .filter(|value| (1..=1000).contains(value))
            .map(|value| value as u16)
    };
    let (Some(cols), Some(rows)) = (dim("cols"), dim("rows")) else {
        return Err(ApiError(ProbeXError::bad_request(
            "cols and rows must be integers in [1, 1000]",
        )));
    };
    session.resize(cols, rows);
    Ok(ok(json!({ "ok": true, "cols": cols, "rows": rows })))
}
