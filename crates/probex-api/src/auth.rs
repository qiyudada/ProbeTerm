//! Token gate. Every route but `/api/health` needs the master token or a
//! scoped attachment token, and an attachment token only reaches the three
//! agent session routes of its own sessions.

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use probex_domain::{ErrorCode, ProbeXError};
use probex_runtime::Caller;

use crate::body::json_response;
use crate::ApiState;

pub fn presented_token(req: &Request) -> Option<String> {
    req.headers()
        .get("x-probex-token")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The token in `/mcp/<token>` and `/agent/<token>`.
fn link_token(path: &str) -> Option<&str> {
    path.strip_prefix("/mcp/")
        .or_else(|| path.strip_prefix("/agent/"))
        .filter(|token| !token.is_empty() && !token.contains('/'))
}

pub async fn gate(State(state): State<ApiState>, mut req: Request, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        let mut response = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(axum::body::Body::empty())
            .unwrap();
        crate::body::add_cors(response.headers_mut());
        return response;
    }
    let path = req.uri().path().to_string();
    // The WebSocket carries its token in the query string (browsers cannot set
    // headers on the handshake); it is checked in the upgrade handler.
    if path == "/ws" {
        return next.run(req).await;
    }
    // Agent links carry an attachment token in the path (an agent is handed
    // one URL). Only attachment tokens are accepted there: a master token in a
    // URL would end up in logs and history.
    if let Some(token) = link_token(&path) {
        return match state.service.authorize(Some(token)) {
            caller @ Caller::Attachment(_) => {
                req.extensions_mut().insert(caller);
                next.run(req).await
            }
            _ => json_response(
                StatusCode::UNAUTHORIZED,
                &ProbeXError::new(
                    ErrorCode::Unauthorized,
                    "This link is not valid: the authorisation was revoked, has expired or never existed.",
                )
                .to_payload(),
            ),
        };
    }
    let caller = state.service.authorize(presented_token(&req).as_deref());
    if path == "/api/health" {
        req.extensions_mut().insert(caller);
        return next.run(req).await;
    }
    match &caller {
        Caller::Anonymous => {
            return json_response(
                StatusCode::UNAUTHORIZED,
                &ProbeXError::new(
                    ErrorCode::Unauthorized,
                    "Missing or invalid x-probex-token. This API drives real hardware and is not open to local callers that cannot present the token.",
                )
                .to_payload(),
            )
        }
        Caller::Attachment(attachment) => {
            if !attachment.allows_route(req.method().as_str(), &path) {
                let access = if attachment.mode == "write" { "read/write" } else { "read-only" };
                return json_response(
                    StatusCode::FORBIDDEN,
                    &ProbeXError::new(
                        ErrorCode::AttachScope,
                        format!(
                            "Attachment {} is limited to {access} access on sessions {}.",
                            attachment.attach_id,
                            attachment.session_ids.join(", ")
                        ),
                    )
                    .to_payload(),
                );
            }
        }
        Caller::Master => {}
    }
    req.extensions_mut().insert(caller);
    next.run(req).await
}
