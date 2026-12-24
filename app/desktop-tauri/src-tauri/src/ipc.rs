//! UI ⇄ core transport over Tauri IPC.
//!
//! `api_request` runs a request through the same axum router the loopback
//! server uses (master token injected — the page is the trusted UI) and streams
//! the response back over a Channel: a JSON `head`, raw body chunks, a JSON
//! `end`. Streaming bodies (SSE) therefore work unchanged, and dropping the
//! request (`api_abort`) cancels the producer exactly like a closed socket.
//!
//! `events_subscribe` forwards the event bus: JSON events as text, serial data
//! as compact binary frames `[1][u64 seq][u16 len][session id][bytes]`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request};
use base64::Engine;
use http_body_util::BodyExt;
use probex_domain::Actor;
use probex_runtime::BusEvent;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;
use tokio::sync::broadcast::error::RecvError;
use tower::ServiceExt;

use crate::Core;

#[derive(Default)]
pub struct RequestRegistry {
    inner: Mutex<HashMap<String, tauri::async_runtime::JoinHandle<()>>>,
}

#[derive(Default)]
pub struct SubscriptionRegistry {
    next: AtomicU64,
    inner: Mutex<HashMap<u64, tauri::async_runtime::JoinHandle<()>>>,
}

fn send_json(channel: &Channel<InvokeResponseBody>, value: serde_json::Value) -> bool {
    channel
        .send(InvokeResponseBody::Json(value.to_string()))
        .is_ok()
}

pub fn decode_session_input(encoding: &str, data: &str) -> Result<Vec<u8>, String> {
    if data.len() > 128 * 1024 {
        return Err("Input frame is too large".into());
    }
    match encoding {
        "" | "utf8" | "text" => Ok(data.as_bytes().to_vec()),
        "base64" => base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| format!("Invalid base64 input: {error}")),
        other => Err(format!("Unsupported input encoding: {other}")),
    }
}

/// Immediate terminal input for the trusted desktop page. This bypasses the
/// HTTP-shaped API request path so a keystroke only crosses Tauri IPC and the
/// session transport instead of also allocating an HTTP request and response.
#[tauri::command]
pub async fn session_input(
    core: State<'_, Arc<Core>>,
    session_id: String,
    encoding: String,
    data: String,
) -> Result<(), String> {
    let bytes = decode_session_input(&encoding, &data)?;
    if bytes.is_empty() {
        return Ok(());
    }
    let session = core
        .api
        .service
        .session_or_err(&session_id)
        .map_err(|error| error.message)?;
    session
        .write(&Actor::Ui, bytes)
        .await
        .map(|_| ())
        .map_err(|error| error.message)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn api_request(
    core: State<'_, Arc<Core>>,
    request_id: String,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    on_event: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    if !path.starts_with("/api/") {
        return Err("Only /api/* routes are reachable over IPC".into());
    }
    let mut builder = Request::builder().method(method.as_str()).uri(path);
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if lower == "x-probex-token" || lower == "host" || lower == "content-length" {
            continue;
        }
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(lower), HeaderValue::from_str(&value)) {
            builder = builder.header(n, v);
        }
    }
    let token = core.api.service.config().api_token.clone();
    builder = builder
        .header("x-probex-token", token)
        .header("x-probex-transport", "ipc");
    let request = builder
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .map_err(|e| e.to_string())?;

    let router = core.router.clone();
    let core_for_task = core.inner().clone();
    let id_for_task = request_id.clone();
    let task = tauri::async_runtime::spawn(async move {
        let response = match router.oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let (parts, body) = response.into_parts();
        let headers: serde_json::Map<String, serde_json::Value> = parts
            .headers
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|v| (k.to_string(), serde_json::Value::String(v.to_string())))
            })
            .collect();
        if !send_json(
            &on_event,
            serde_json::json!({ "kind": "head", "status": parts.status.as_u16(), "headers": headers }),
        ) {
            return;
        }
        let mut body = body;
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        if !data.is_empty()
                            && on_event
                                .send(InvokeResponseBody::Raw(data.to_vec()))
                                .is_err()
                        {
                            break;
                        }
                    }
                }
                Some(Err(err)) => {
                    send_json(
                        &on_event,
                        serde_json::json!({ "kind": "error", "message": err.to_string() }),
                    );
                    break;
                }
                None => {
                    send_json(&on_event, serde_json::json!({ "kind": "end" }));
                    break;
                }
            }
        }
        core_for_task
            .requests
            .inner
            .lock()
            .unwrap()
            .remove(&id_for_task);
    });
    core.requests.inner.lock().unwrap().insert(request_id, task);
    Ok(())
}

/// Abort an in-flight request: dropping its body cancels SSE producers.
#[tauri::command]
pub fn api_abort(core: State<'_, Arc<Core>>, request_id: String) {
    if let Some(task) = core.requests.inner.lock().unwrap().remove(&request_id) {
        task.abort();
    }
}

pub fn encode_data_frame(session_id: &str, sequence: u64, bytes: &[u8]) -> Vec<u8> {
    let sid = session_id.as_bytes();
    let mut out = Vec::with_capacity(11 + sid.len() + bytes.len());
    out.push(1);
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&(sid.len() as u16).to_le_bytes());
    out.extend_from_slice(sid);
    out.extend_from_slice(bytes);
    out
}

#[allow(clippy::too_many_arguments)]
pub fn encode_rdp_frame(
    session_id: &str,
    sequence: u64,
    width: u16,
    height: u16,
    x: u16,
    y: u16,
    patch_width: u16,
    patch_height: u16,
    rgba: &[u8],
) -> Vec<u8> {
    let sid = session_id.as_bytes();
    let mut out = Vec::with_capacity(27 + sid.len() + rgba.len());
    out.push(2);
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&(sid.len() as u16).to_le_bytes());
    out.extend_from_slice(sid);
    for value in [width, height, x, y, patch_width, patch_height] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(rgba);
    out
}

#[tauri::command]
pub fn events_subscribe(core: State<'_, Arc<Core>>, on_event: Channel<InvokeResponseBody>) -> u64 {
    let id = core.subscriptions.next.fetch_add(1, Ordering::SeqCst) + 1;
    let mut rx = core.api.service.bus().subscribe();
    let task = tauri::async_runtime::spawn(async move {
        if !send_json(
            &on_event,
            serde_json::json!({ "type": "app.ready", "appName": "ProbeTerm" }),
        ) {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(BusEvent::Json(value)) => {
                    if !send_json(&on_event, value) {
                        break;
                    }
                }
                Ok(BusEvent::Data {
                    session_id,
                    sequence,
                    bytes,
                }) => {
                    let frame = encode_data_frame(&session_id, sequence, &bytes);
                    if on_event.send(InvokeResponseBody::Raw(frame)).is_err() {
                        break;
                    }
                }
                Ok(BusEvent::RdpFrame {
                    session_id,
                    sequence,
                    width,
                    height,
                    x,
                    y,
                    patch_width,
                    patch_height,
                    rgba,
                }) => {
                    let frame = encode_rdp_frame(
                        &session_id,
                        sequence,
                        width,
                        height,
                        x,
                        y,
                        patch_width,
                        patch_height,
                        &rgba,
                    );
                    if on_event.send(InvokeResponseBody::Raw(frame)).is_err() {
                        break;
                    }
                }
                // Display frames only; the gap shows up as a sequence jump.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    core.subscriptions.inner.lock().unwrap().insert(id, task);
    id
}

#[tauri::command]
pub fn events_unsubscribe(core: State<'_, Arc<Core>>, id: u64) {
    if let Some(task) = core.subscriptions.inner.lock().unwrap().remove(&id) {
        task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::decode_session_input;

    #[test]
    fn data_frame_layout() {
        let frame = super::encode_data_frame("s1", 7, b"hi");
        assert_eq!(frame[0], 1);
        assert_eq!(u64::from_le_bytes(frame[1..9].try_into().unwrap()), 7);
        assert_eq!(u16::from_le_bytes(frame[9..11].try_into().unwrap()), 2);
        assert_eq!(&frame[11..13], b"s1");
        assert_eq!(&frame[13..], b"hi");
    }

    #[test]
    fn rdp_frame_layout_carries_region_and_rgba() {
        let frame = super::encode_rdp_frame(
            "rdp_1",
            3,
            1280,
            800,
            10,
            20,
            2,
            1,
            &[1, 2, 3, 4, 5, 6, 7, 8],
        );
        assert_eq!(frame[0], 2);
        assert_eq!(u64::from_le_bytes(frame[1..9].try_into().unwrap()), 3);
        let sid_len = usize::from(u16::from_le_bytes(frame[9..11].try_into().unwrap()));
        assert_eq!(&frame[11..11 + sid_len], b"rdp_1");
        let fields = 11 + sid_len;
        let values: Vec<u16> = (0..6)
            .map(|index| {
                let start = fields + index * 2;
                u16::from_le_bytes(frame[start..start + 2].try_into().unwrap())
            })
            .collect();
        assert_eq!(values, [1280, 800, 10, 20, 2, 1]);
        assert_eq!(&frame[fields + 12..], &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn terminal_input_decoding_is_bounded_and_explicit() {
        assert_eq!(decode_session_input("base64", "aGk=").unwrap(), b"hi");
        assert_eq!(decode_session_input("utf8", "aGk=").unwrap(), b"aGk=");
        assert!(decode_session_input("raw", "aGk=").is_err());
        assert!(decode_session_input("base64", "not base64").is_err());
    }
}
