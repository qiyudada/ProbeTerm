use std::io::Read;

use axum::extract::{Path, State};
use axum::response::Response;
use axum::Extension;
use base64::Engine;
use probex_device::serial::{encode_text_payload, parse_hex_payload};
use probex_domain::{Actor, ErrorCode, ProbeXError};
use probex_runtime::Caller;
use serde_json::{json, Value};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

/// Chunk size for streaming a file into a session (matches the old bridge).
pub const SERIAL_FILE_CHUNK_SIZE: usize = 1024;

pub fn actor_for(caller: &Caller) -> Actor {
    match caller {
        Caller::Attachment(a) => Actor::Agent(a.attach_id.clone()),
        _ => Actor::Ui,
    }
}

pub async fn list(State(state): State<ApiState>) -> Response {
    let sessions: Vec<Value> = state
        .service
        .sessions()
        .iter()
        .map(|s| s.public())
        .collect();
    ok(json!({ "sessions": sessions }))
}

pub async fn detail(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    Ok(ok(state.service.session_or_err(&id)?.public()))
}

pub async fn remove(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    ok(state.service.delete_session(&id))
}

pub async fn connect_serial(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let service = state.service.clone();
    // Opening a port can block on the OS for a moment; keep it off the reactor.
    let session = tokio::task::spawn_blocking(move || service.connect_serial(&body))
        .await
        .map_err(|e| ApiError(ProbeXError::app(e.to_string())))??;
    Ok(ok(session))
}

pub async fn send_text(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let line_ending = {
        let v = s(&body, "lineEnding");
        if v.is_empty() {
            "crlf".to_string()
        } else {
            v
        }
    };
    let payload = encode_text_payload(&s(&body, "text"), &line_ending);
    Ok(ok(state
        .service
        .write(&id, &actor_for(&caller), payload)
        .await?))
}

pub async fn send_hex(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    state.service.session_or_err(&id)?;
    let payload = parse_hex_payload(&s(&body, "hex"))?;
    Ok(ok(state
        .service
        .write(&id, &actor_for(&caller), payload)
        .await?))
}

pub fn decode_raw_payload(body: &Value) -> Result<Vec<u8>, ProbeXError> {
    if let Some(encoded) = body
        .get("base64")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
    {
        return base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded.trim()))
            .map_err(|e| ProbeXError::bad_request(format!("Invalid base64 payload: {e}")));
    }
    if let Some(text) = body.get("text").and_then(Value::as_str) {
        return Ok(text.as_bytes().to_vec());
    }
    Err(ProbeXError::bad_request(
        "send-raw requires base64 or text payload",
    ))
}

pub async fn send_raw(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    state.service.session_or_err(&id)?;
    let payload = decode_raw_payload(&body)?;
    Ok(ok(state
        .service
        .write(&id, &actor_for(&caller), payload)
        .await?))
}

pub async fn send_script(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    Ok(ok(state
        .service
        .send_script(&id, &actor_for(&caller), &body)
        .await?))
}

/// Stream a local file into a live session, reporting SSE progress.
pub async fn send_file(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let path = std::path::absolute(s(&body, "path")).unwrap_or_default();
    let total = match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => {
            return Err(crate::error::legacy(
                ErrorCode::BadRequest,
                "FILE_NOT_FOUND",
                format!("Cannot read file: {} (not a regular file)", path.display()),
            ))
        }
        Err(err) => {
            return Err(crate::error::legacy(
                ErrorCode::BadRequest,
                "FILE_NOT_FOUND",
                format!("Cannot read file: {} ({err})", path.display()),
            ))
        }
    };
    let (emit, response) = crate::sse::channel();
    let actor = actor_for(&caller);
    state.service.audit(
        &actor,
        "session.send_file",
        Some(&id),
        json!({ "path": path.display().to_string(), "bytes": total }),
        "started",
    );
    tokio::spawn(async move {
        emit.emit(
            "start",
            json!({ "path": path.display().to_string(), "total": total }),
        )
        .await;
        let mut file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                emit.emit("error", json!({ "message": err.to_string() }))
                    .await;
                return;
            }
        };
        // The whole transfer holds the write lock: a typed command cannot land
        // in the middle of the file.
        let _guard = session.lock_writes().await;
        let mut sent: u64 = 0;
        let mut buf = vec![0u8; SERIAL_FILE_CHUNK_SIZE];
        loop {
            if emit.is_closed() {
                emit.emit("cancelled", json!({ "sent": sent, "total": total }))
                    .await;
                return;
            }
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    emit.emit("error", json!({ "message": err.to_string() }))
                        .await;
                    return;
                }
            };
            if let Err(err) = session.write_locked(&actor, buf[..n].to_vec()).await {
                let message = if session.transport().is_none() {
                    "Serial connection closed during transfer.".to_string()
                } else {
                    err.message
                };
                emit.emit("error", json!({ "message": message })).await;
                return;
            }
            sent += n as u64;
            emit.emit("progress", json!({ "sent": sent, "total": total }))
                .await;
        }
        emit.emit("done", json!({ "sent": sent, "total": total }))
            .await;
    });
    Ok(response)
}

/// Protocol transfer (raw / xmodem / ymodem / zmodem) as SSE.
pub async fn transfer_file(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    crate::routes::remote::serial_transfer(state, actor_for(&caller), body).await
}

pub async fn capture(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let bytes = session.full_log();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let port = session.info().port;
    let output = probex_storage::capture::resolve_capture_output_path_for_port(
        body.get("outputPath"),
        &state.ctx.user_data_dir,
        &id,
        port.as_deref(),
    );
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output, &text)?;
    let line_count = if text.is_empty() {
        0
    } else {
        probex_runtime::session::split_lines(&text).len()
    };
    Ok(ok(json!({
        "ok": true,
        "sessionId": id,
        "outputPath": output.display().to_string(),
        "bytes": text.len(),
        "lineCount": line_count,
        "rawCapturePath": session.capture_path().map(|p| p.display().to_string()),
    })))
}

pub async fn disconnect(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    state.service.disconnect(&id)?;
    Ok(ok(json!({ "ok": true })))
}

/// The renderer reports the viewport xterm actually paints, including an
/// alternate screen. This is an observation cache for Agents; capture remains
/// the evidence path.
pub async fn update_screen(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let text = s(&body, "text");
    if text.len() > 512 * 1024 {
        return Err(ApiError(ProbeXError::bad_request(
            "terminal screen snapshot exceeds 512 KiB",
        )));
    }
    let rows = body
        .get("rows")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(1000);
    let cols = body
        .get("cols")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(1000);
    let screen = json!({
        "supported": true,
        "source": "xterm",
        "text": text,
        "rows": rows,
        "cols": cols,
        "alternate": body.get("alternate") == Some(&Value::Bool(true)),
        "cursorRow": body.get("cursorRow").cloned().unwrap_or(Value::Null),
        "cursorCol": body.get("cursorCol").cloned().unwrap_or(Value::Null),
        "updatedAt": probex_runtime::ids::now_iso(),
    });
    session.set_screen(screen.clone());
    Ok(ok(json!({ "ok": true, "screen": screen })))
}

pub async fn recordings(State(state): State<ApiState>) -> Response {
    ok(json!({ "recordings": state.service.recordings() }))
}

/// `POST /api/recordings` `{ sessionId, maxBytes? }` — record the session's
/// stream to a `.bin`, sealing it automatically at the optional byte ceiling.
pub async fn start_recording(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let max_bytes = body.get("maxBytes").and_then(Value::as_u64);
    Ok(ok(state.service.start_recording_with_limit(
        &s(&body, "sessionId"),
        max_bytes,
    )?))
}

pub async fn stop_recording(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    let service = state.service.clone();
    // Stopping joins the writer thread after its final flush.
    let snapshot = tokio::task::spawn_blocking(move || service.stop_recording(&id))
        .await
        .map_err(|e| ApiError(ProbeXError::app(e.to_string())))??;
    Ok(ok(snapshot))
}

/// DTR/RTS control on a live serial session (`{ dtr?: bool, rts?: bool }`).
pub async fn modem_lines(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let Some(probex_runtime::Transport::Serial(link)) = session.transport() else {
        return Err(ApiError(ProbeXError::bad_request(
            "Session is not a connected serial session",
        )));
    };
    let dtr = body.get("dtr").and_then(Value::as_bool);
    let rts = body.get("rts").and_then(Value::as_bool);
    tokio::task::spawn_blocking(move || link.set_modem_lines(dtr, rts))
        .await
        .map_err(|e| ApiError(ProbeXError::app(e.to_string())))??;
    state.service.audit(
        &Actor::Ui,
        "session.modem",
        Some(&id),
        json!({ "dtr": dtr, "rts": rts }),
        "ok",
    );
    Ok(ok(json!({ "ok": true, "dtr": dtr, "rts": rts })))
}
