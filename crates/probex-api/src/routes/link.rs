//! Agent links: one URL is the whole hand-over.
//!
//! * `GET /agent/<token>` — plain-text instructions an agent with a shell can
//!   follow with `curl`;
//! * `POST /mcp/<token>` — the same tools as `probeterm mcp`, over MCP's
//!   Streamable HTTP transport (stateless JSON replies, no SSE stream), so an
//!   MCP client needs only the URL: `claude mcp add --transport http probeterm <url>`.
//!
//! The token is an attachment token, checked by the auth gate (the master token
//! is refused in a path), so everything an agent does through a link stays inside
//! its attachment: its sessions, its access level, its expiry.

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::Extension;
use probex_mcp::{McpServer, SessionRouting, SessionTarget};
use probex_runtime::agent::{agent_guide, Attachment, GuideLanguage};
use probex_runtime::Caller;
use serde_json::{json, Value};

use crate::ApiState;

fn attachment_of(caller: Caller) -> Option<Box<Attachment>> {
    match caller {
        Caller::Attachment(attachment) => Some(attachment),
        _ => None,
    }
}

fn plain(status: StatusCode, content_type: &str, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap()
}

/// The `Host` the caller used, so the guide's commands work verbatim through an
/// SSH tunnel as well as locally. Anything that does not look like host:port is
/// ignored.
fn base_url(headers: &HeaderMap, fallback_port: u16) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']'))
        })
        .map(str::to_string)
        .unwrap_or_else(|| format!("127.0.0.1:{fallback_port}"));
    format!("http://{host}")
}

/// `GET /agent/<token>`
#[derive(serde::Deserialize)]
pub struct GuideQuery {
    lang: Option<String>,
}

pub async fn guide(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Query(query): Query<GuideQuery>,
) -> Response {
    let Some(attachment) = attachment_of(caller) else {
        return plain(
            StatusCode::UNAUTHORIZED,
            "text/plain",
            "Unauthorized\n".into(),
        );
    };
    state.service.touch_attachment(&attachment.attach_id);
    let sessions = state.service.guide_sessions(&attachment);
    let fallback_port = probex_runtime::agent::endpoint_port(&state.service.endpoint())
        .unwrap_or(crate::DEFAULT_PORT);
    plain(
        StatusCode::OK,
        "text/markdown; charset=utf-8",
        agent_guide(
            &attachment,
            &base_url(&headers, fallback_port),
            &sessions,
            GuideLanguage::from_code(query.lang.as_deref().unwrap_or("en")),
        ),
    )
}

fn routing_for(state: &ApiState, attachment: &Attachment) -> SessionRouting {
    let targets: Vec<SessionTarget> = attachment
        .session_ids
        .iter()
        .filter_map(|id| state.service.session(id))
        .map(|session| {
            let info = session.info();
            SessionTarget::new(
                session.id.clone(),
                info.port.unwrap_or_default(),
                info.baudrate.map(i64::from),
            )
            .with_note(attachment.note_for(&session.id))
        })
        .collect();
    let mut routing = SessionRouting::new(state.service.endpoint(), attachment.session_id.clone());
    routing.token = attachment.token.clone();
    routing.agent_id = attachment.attach_id.clone();
    if let Some(first) = targets
        .iter()
        .find(|t| t.session_id == attachment.session_id)
        .or(targets.first())
    {
        routing.port = first.port.clone();
        routing.baudrate = first.baudrate;
    }
    routing.targets = targets;
    routing.memory_access = attachment.memory_access;
    routing.memory_board_ids = attachment.memory_board_ids.clone();
    routing.memory_file_access = attachment.remote.is_none() && attachment.tunnel.is_none();
    routing
}

fn rpc_error(status: StatusCode, code: i64, message: &str) -> Response {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": Value::Null,
        "error": { "code": code, "message": message },
    });
    plain(status, "application/json", payload.to_string())
}

/// `POST /mcp/<token>`
pub async fn mcp_post(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    body: Bytes,
) -> Response {
    let Some(attachment) = attachment_of(caller) else {
        return rpc_error(StatusCode::UNAUTHORIZED, -32001, "Unauthorized");
    };
    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return rpc_error(
                StatusCode::BAD_REQUEST,
                -32700,
                &format!("Parse error: {err}"),
            );
        }
    };
    let routing = routing_for(&state, &attachment);
    // The server blocks on its own small runtime for each tool call, so it is
    // built, used and dropped on a blocking thread.
    let outcome = tokio::task::spawn_blocking(move || {
        let server = McpServer::new(Some(routing))?;
        let reply = match &request {
            Value::Array(items) => {
                let replies: Vec<Value> = items
                    .iter()
                    .filter_map(|item| server.handle_request(item))
                    .collect();
                (!replies.is_empty()).then_some(Value::Array(replies))
            }
            single => server.handle_request(single),
        };
        Ok::<_, String>(reply)
    })
    .await;
    match outcome {
        Ok(Ok(Some(reply))) => plain(StatusCode::OK, "application/json", reply.to_string()),
        // Notifications and responses carry no reply.
        Ok(Ok(None)) => plain(StatusCode::ACCEPTED, "application/json", String::new()),
        Ok(Err(message)) => rpc_error(StatusCode::INTERNAL_SERVER_ERROR, -32603, &message),
        Err(err) => rpc_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            -32603,
            &format!("MCP handler failed: {err}"),
        ),
    }
}

/// `GET`/`DELETE /mcp/<token>`: this server keeps no sessions and opens no
/// server-to-client stream.
pub async fn mcp_other() -> Response {
    let mut response = rpc_error(StatusCode::METHOD_NOT_ALLOWED, -32000, "Use POST");
    response
        .headers_mut()
        .insert(header::ALLOW, "POST".parse().unwrap());
    response
}
