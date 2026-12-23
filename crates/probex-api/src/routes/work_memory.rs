//! Work Memory board profiles, timeline access and scoped Agent queries.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::Extension;
use probex_domain::{ErrorCode, ProbeXError};
use probex_runtime::Caller;
use probex_storage::work_memory::SearchQuery;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

fn memory(state: &ApiState) -> Result<&probex_storage::WorkMemory, ApiError> {
    state
        .service
        .memory()
        .ok_or_else(|| ApiError(ProbeXError::app("Work Memory is unavailable")))
}

fn board_from_body(caller: &Caller, body: &Value) -> Result<String, ApiError> {
    let requested = s(body, "boardId");
    if !requested.is_empty() {
        if !allowed(caller, &requested) {
            return Err(ApiError(ProbeXError::new(
                ErrorCode::AttachScope,
                format!("This attachment is not authorised for Work Memory board {requested}"),
            )));
        }
        return Ok(requested);
    }
    match caller {
        Caller::Attachment(attachment) if attachment.memory_board_ids.len() == 1 => {
            Ok(attachment.memory_board_ids[0].clone())
        }
        Caller::Attachment(_) => Err(ApiError(ProbeXError::bad_request(
            "boardId is required when an attachment covers several boards",
        ))),
        _ => Err(ApiError(ProbeXError::bad_request("boardId is required"))),
    }
}

fn allowed(caller: &Caller, board_id: &str) -> bool {
    match caller {
        Caller::Master => true,
        Caller::Attachment(attachment) => {
            attachment.memory_access && attachment.memory_board_ids.iter().any(|id| id == board_id)
        }
        Caller::Anonymous => false,
    }
}

fn local_memory_file_allowed(caller: &Caller) -> bool {
    match caller {
        Caller::Attachment(attachment) => {
            attachment.remote.is_none() && attachment.tunnel.is_none()
        }
        _ => true,
    }
}

fn attach_local_pointer(info: &mut Value, state: &ApiState, board_id: &str, caller: &Caller) {
    if !local_memory_file_allowed(caller) {
        return;
    }
    let Ok(store) = memory(state) else { return };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let today_file = store.day_file_path(board_id, &today).display().to_string();
    info["todayDate"] = json!(today);
    info["todayFile"] = json!(today_file);
    info["grepHint"] = json!(
        "For local history, grep todayFile (for example: grep -n <pattern> <file>). Never read the whole file; cite #<seq> when you use a line."
    );
    info["dayTextTool"] = json!("work_memory_day");
    let pointer_text = format!(
        "Work Memory board {board_id}: {} days, {} resets/24h, {} crashes/24h. Today: {today_file} — grep this file, never read it whole; #seq is the event id.",
        info["days"], info["resets24h"], info["crashes24h"]
    );
    info["grepPointer"] = json!(pointer_text.chars().take(400).collect::<String>());
}

fn require_master(caller: &Caller) -> Result<(), ApiError> {
    if matches!(caller, Caller::Master) {
        Ok(())
    } else {
        Err(ApiError(ProbeXError::new(
            ErrorCode::Forbidden,
            "Only the desktop app may manage Work Memory boards",
        )))
    }
}

pub async fn boards(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
) -> ApiResult {
    require_master(&caller)?;
    Ok(ok(state.service.memory_boards()?))
}

pub async fn update_board(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
    JsonBody(mut body): JsonBody,
) -> ApiResult {
    require_master(&caller)?;
    body["id"] = json!(board_id);
    let profile = memory(&state)?.set_board(body)?;
    Ok(ok(json!({ "board": profile })))
}

pub async fn pause_board(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
) -> ApiResult {
    require_master(&caller)?;
    let profile = memory(&state)?.set_enabled(&board_id, false)?;
    Ok(ok(json!({ "board": profile })))
}

pub async fn resume_board(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
) -> ApiResult {
    require_master(&caller)?;
    let profile = memory(&state)?.set_enabled(&board_id, true)?;
    Ok(ok(json!({ "board": profile })))
}

pub async fn clear_board(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
) -> ApiResult {
    require_master(&caller)?;
    memory(&state)?.clear(&board_id)?;
    Ok(ok(json!({ "ok": true, "boardId": board_id })))
}

pub async fn info(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let board_id = board_from_body(&caller, &body)?;
    let mut info = state.service.memory_info(&board_id)?;
    attach_local_pointer(&mut info, &state, &board_id, &caller);
    Ok(ok(info))
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DayTextBody {
    #[serde(default)]
    board_id: String,
    date: Option<String>,
    limit: Option<usize>,
}

/// `POST /api/work-memory/day-text` — compact, grep-friendly text for one day.
pub async fn day_text(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let query: DayTextBody = serde_json::from_value(body).map_err(|error| {
        ApiError(ProbeXError::bad_request(format!(
            "invalid day-text query: {error}"
        )))
    })?;
    let board_id = board_from_body(&caller, &json!({ "boardId": query.board_id.clone() }))?;
    let limit = query.limit.unwrap_or(2000).min(5000);
    Ok(ok(memory(&state)?.day_text(
        &board_id,
        query.date.as_deref(),
        limit,
    )?))
}

/// `GET /api/work-memory/boards/{id}/days/{date}/text` — desktop/master view.
pub async fn day_text_get(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path((board_id, date)): Path<(String, String)>,
    Query(query): Query<TimelineQuery>,
) -> ApiResult {
    require_master(&caller)?;
    let limit = query.limit.unwrap_or(2000).min(5000);
    Ok(ok(memory(&state)?.day_text(
        &board_id,
        Some(&date),
        limit,
    )?))
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchBody {
    #[serde(default)]
    board_id: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    is_regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    source: Option<String>,
    kind: Option<String>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<usize>,
    context: Option<usize>,
}

pub async fn search(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let query: SearchBody = serde_json::from_value(body)
        .map_err(|error| ApiError(ProbeXError::bad_request(format!("invalid search: {error}"))))?;
    let board_id = board_from_body(&caller, &json!({ "boardId": query.board_id.clone() }))?;
    let result = state.service.memory_search(SearchQuery {
        board_id,
        query: query.query,
        is_regex: query.is_regex,
        case_sensitive: query.case_sensitive,
        source: query.source.filter(|value| !value.is_empty()),
        kind: query.kind.filter(|value| !value.is_empty()),
        from: query.from.filter(|value| !value.is_empty()),
        to: query.to.filter(|value| !value.is_empty()),
        limit: query.limit.unwrap_or(50).clamp(1, 200),
        context: query.context.unwrap_or(3).min(20),
    })?;
    Ok(ok(result))
}

pub async fn context(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let event_id = s(&body, "eventId");
    let Some((board_id, _)) = event_id.rsplit_once(':') else {
        return Err(ApiError(ProbeXError::bad_request(
            "eventId must have the form <board-id>:<sequence>",
        )));
    };
    if !allowed(&caller, board_id) {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::AttachScope,
            "The event belongs to a board outside this attachment's Work Memory scope",
        )));
    }
    let before = body.get("before").and_then(Value::as_u64).unwrap_or(5) as usize;
    let after = body.get("after").and_then(Value::as_u64).unwrap_or(5) as usize;
    Ok(ok(state.service.memory_context(
        &event_id,
        before.min(200),
        after.min(200),
    )?))
}

#[derive(Debug, Deserialize, Default)]
pub struct TimelineQuery {
    from: Option<String>,
    to: Option<String>,
    before: Option<u64>,
    limit: Option<usize>,
}

pub async fn timeline(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
    Query(query): Query<TimelineQuery>,
) -> ApiResult {
    if !allowed(&caller, &board_id) {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::Forbidden,
            "Work Memory timeline is outside this caller's scope",
        )));
    }
    let limit = query.limit.unwrap_or(200).clamp(1, 2000);
    let store = memory(&state)?;
    let events = if let Some(before) = query.before {
        store.events_before(
            &board_id,
            before,
            query.from.as_deref(),
            query.to.as_deref(),
            limit,
        )?
    } else {
        store.events(&board_id, query.from.as_deref(), query.to.as_deref(), limit)?
    };
    Ok(ok(json!({ "boardId": board_id, "events": events })))
}

pub async fn export(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(board_id): Path<String>,
) -> ApiResult {
    if !allowed(&caller, &board_id) {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::Forbidden,
            "Work Memory export is outside this caller's scope",
        )));
    }
    let body = memory(&state)?.export(&board_id)?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{board_id}-work-memory.jsonl\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap())
}
