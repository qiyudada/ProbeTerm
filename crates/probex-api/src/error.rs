use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use probex_domain::{ErrorCode, ProbeXError};

/// Handler error: renders the legacy `{ error: { code, message, details } }`.
#[derive(Debug)]
pub struct ApiError(pub ProbeXError);

impl From<ProbeXError> for ApiError {
    fn from(err: ProbeXError) -> Self {
        Self(err)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        Self(ProbeXError::from(err))
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        Self(ProbeXError::from(err))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // A ported module may pin the legacy status (e.g. iperf's 422/502).
        let legacy_status = self
            .0
            .details
            .as_ref()
            .and_then(|d| d.get("httpStatus"))
            .and_then(serde_json::Value::as_u64)
            .map(|s| s as u16);
        let status =
            StatusCode::from_u16(legacy_status.unwrap_or_else(|| self.0.code.http_status()))
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        crate::body::json_response(status, &self.0.to_payload())
    }
}

pub type ApiResult<T = Response> = Result<T, ApiError>;

pub fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError(ProbeXError::bad_request(message))
}

pub fn legacy(status_code: ErrorCode, wire: &str, message: impl Into<String>) -> ApiError {
    ApiError(ProbeXError::legacy(status_code, wire, message))
}
