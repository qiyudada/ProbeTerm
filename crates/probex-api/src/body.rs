//! JSON bodies the way app-server.js read and wrote them.

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Request};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use probex_domain::ProbeXError;
use serde_json::Value;

use crate::error::ApiError;

/// Request body parsed leniently: an empty body is `{}`.
pub struct JsonBody(pub Value);

impl<S: Send + Sync> FromRequest<S> for JsonBody {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|_| ApiError(ProbeXError::bad_request("Request body is too large")))?;
        let text = String::from_utf8_lossy(&bytes);
        if text.trim().is_empty() {
            return Ok(Self(Value::Object(Default::default())));
        }
        serde_json::from_str(&text)
            .map(Self)
            .map_err(|e| ApiError(ProbeXError::bad_request(format!("Invalid JSON: {e}"))))
    }
}

/// `JSON.stringify(payload, null, 2)` with the legacy CORS headers.
pub fn json_response(status: StatusCode, payload: &Value) -> Response {
    let body = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".into());
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(body))
        .unwrap();
    add_cors(response.headers_mut());
    response
}

pub fn ok(payload: Value) -> Response {
    json_response(StatusCode::OK, &payload)
}

pub fn created(payload: Value) -> Response {
    json_response(StatusCode::CREATED, &payload)
}

pub fn text_response(status: StatusCode, content_type: &str, body: String) -> Response {
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap();
    add_cors(response.headers_mut());
    response
}

pub fn add_cors(headers: &mut axum::http::HeaderMap) {
    headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    headers.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("GET,POST,PUT,DELETE,OPTIONS"),
    );
    headers.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("content-type,x-probex-client,x-probex-token"),
    );
}

/// `String(value || '')`.
pub fn s(body: &Value, key: &str) -> String {
    match body.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(v)) => v.clone(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(other) => probex_runtime::agent::value_string(other),
    }
}

pub fn required(body: &Value, key: &str) -> Result<String, ApiError> {
    probex_runtime::required_string(body.get(key), key).map_err(ApiError)
}
