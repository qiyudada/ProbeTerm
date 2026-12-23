//! `/ws?token=` — the realtime event stream in the legacy vocabulary.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use probex_domain::Actor;
use probex_runtime::{BusEvent, Caller};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;

use crate::ApiState;

#[derive(Deserialize)]
pub struct WsQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputFrame {
    #[serde(rename = "type")]
    kind: String,
    session_id: String,
    encoding: Option<String>,
    data: Option<String>,
    text: Option<String>,
}

pub async fn upgrade(
    State(state): State<ApiState>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    // Master token only: an attachment cannot watch every session's traffic.
    if !matches!(
        state.service.authorize(query.token.as_deref()),
        Caller::Master
    ) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| pump(socket, state))
}

async fn pump(socket: WebSocket, state: ApiState) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.service.bus().subscribe();
    let hello = serde_json::json!({ "type": "app.ready", "appName": "ProbeTerm" });
    if sender
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    // Output can be large while input remains interactive. A dedicated writer
    // keeps bus delivery moving; input is handled sequentially so terminal
    // bytes cannot be reordered.
    let mut output = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let text = legacy_text(&event);
                    if sender.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                // A slow socket loses display frames, never evidence; the
                // sequence numbers on serial.data let the client see the gap.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    loop {
        tokio::select! {
            incoming = receiver.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if let Err(message) = handle_input(&state, text.as_str()).await {
                        state.service.bus().publish(serde_json::json!({
                            "type": "session.input_error",
                            "message": message,
                        }));
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
            _ = &mut output => break,
        }
    }
    output.abort();
}

async fn handle_input(state: &ApiState, text: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("Invalid WebSocket input frame: {error}"))?;
    let frame: InputFrame = serde_json::from_value(value)
        .map_err(|error| format!("Invalid WebSocket input frame: {error}"))?;
    if frame.kind != "session.input" {
        return Ok(());
    }
    let data = frame
        .text
        .or(frame.data)
        .ok_or_else(|| "Input frame has no data".to_string())?;
    if data.len() > 128 * 1024 {
        return Err("Input frame is too large".into());
    }
    let bytes = match frame.encoding.as_deref().unwrap_or("utf8") {
        "base64" => base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| format!("Invalid base64 input: {error}"))?,
        "" | "utf8" | "text" => data.into_bytes(),
        other => return Err(format!("Unsupported input encoding: {other}")),
    };
    if bytes.is_empty() {
        return Ok(());
    }
    let session = state
        .service
        .session_or_err(&frame.session_id)
        .map_err(|error| error.message)?;
    session
        .write(&Actor::Ui, bytes)
        .await
        .map(|_| ())
        .map_err(|error| error.message)
}

pub fn legacy_text(event: &BusEvent) -> String {
    event.to_legacy_json().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn input_frames_decode_before_session_lookup() {
        let frame = serde_json::json!({
            "type": "session.input",
            "sessionId": "adb_1",
            "encoding": "base64",
            "data": "bHM=",
        });
        let parsed: InputFrame = serde_json::from_value(frame).unwrap();
        assert_eq!(parsed.kind, "session.input");
        assert_eq!(parsed.session_id, "adb_1");
        assert_eq!(parsed.encoding.as_deref(), Some("base64"));
        assert_eq!(parsed.data.as_deref(), Some("bHM="));
    }
}
