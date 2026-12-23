use serde::{Deserialize, Serialize};
use std::fmt;

/// Stable, machine-readable error codes. The frontend decides how to present an
/// error from `code` alone and never parses `message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    Forbidden,
    AttachScope,
    NotFound,
    SessionNotFound,
    SessionNotConnected,
    SessionBusy,
    AttachExists,
    AttachNotFound,
    AttachConfigMissing,
    AttachUnsupportedSession,
    PortNotFound,
    PortBusy,
    PermissionDenied,
    DeviceError,
    Timeout,
    Cancelled,
    ToolMissing,
    AuthFailed,
    HostKeyMismatch,
    BadConfig,
    Unsupported,
    Io,
    AppError,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "BAD_REQUEST",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::Forbidden => "FORBIDDEN",
            Self::AttachScope => "ATTACH_SCOPE",
            Self::NotFound => "NOT_FOUND",
            Self::SessionNotFound => "SESSION_NOT_FOUND",
            Self::SessionNotConnected => "SESSION_NOT_CONNECTED",
            Self::SessionBusy => "SESSION_BUSY",
            Self::AttachExists => "ATTACH_EXISTS",
            Self::AttachNotFound => "ATTACH_NOT_FOUND",
            Self::AttachConfigMissing => "ATTACH_CONFIG_MISSING",
            Self::AttachUnsupportedSession => "ATTACH_UNSUPPORTED_SESSION",
            Self::PortNotFound => "PORT_NOT_FOUND",
            Self::PortBusy => "PORT_BUSY",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::DeviceError => "DEVICE_ERROR",
            Self::Timeout => "TIMEOUT",
            Self::Cancelled => "CANCELLED",
            Self::ToolMissing => "TOOL_MISSING",
            Self::AuthFailed => "AUTH_FAILED",
            Self::HostKeyMismatch => "HOST_KEY_MISMATCH",
            Self::BadConfig => "BAD_CONFIG",
            Self::Unsupported => "UNSUPPORTED",
            Self::Io => "IO_ERROR",
            Self::AppError => "APP_ERROR",
        }
    }

    /// HTTP status used by the compatibility API, matching app-server.js.
    pub fn http_status(self) -> u16 {
        match self {
            Self::BadRequest | Self::BadConfig | Self::AttachUnsupportedSession => 400,
            Self::Unauthorized => 401,
            Self::Forbidden | Self::AttachScope | Self::PermissionDenied => 403,
            Self::NotFound | Self::SessionNotFound | Self::AttachNotFound | Self::PortNotFound => {
                404
            }
            Self::SessionNotConnected | Self::SessionBusy | Self::AttachExists | Self::PortBusy => {
                409
            }
            Self::AttachConfigMissing => 410,
            Self::Timeout => 504,
            Self::Unsupported => 501,
            _ => 500,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The one error type that crosses every boundary (Tauri, HTTP, MCP, CLI).
#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
#[error("{code}: {message}")]
pub struct ProbeXError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_hint: Option<String>,
}

pub type Result<T, E = ProbeXError> = std::result::Result<T, E>;

impl ProbeXError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            retryable: false,
            source_hint: None,
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }
    pub fn app(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AppError, message)
    }
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source_hint = Some(source.into());
        self
    }
    /// The `{ error: { code, message, details } }` envelope app-server.js used.
    pub fn to_payload(&self) -> serde_json::Value {
        let mut error = serde_json::json!({
            "code": self.wire_code(),
            "message": self.message,
            "details": self.details.clone().unwrap_or_else(|| serde_json::json!({})),
        });
        if self.retryable {
            error["retryable"] = serde_json::Value::Bool(true);
        }
        serde_json::json!({ "error": error })
    }

    /// The code on the wire. A legacy route-specific code (for example
    /// `RECENT_SESSION_NOT_FOUND`) can be carried in `details.code`.
    pub fn wire_code(&self) -> String {
        self.details
            .as_ref()
            .and_then(|d| d.get("code").or_else(|| d.get("legacyCode")))
            .and_then(|c| c.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| self.code.as_str().to_string())
    }

    /// An error whose wire code is a legacy, route-specific string.
    pub fn legacy(code: ErrorCode, wire_code: &str, message: impl Into<String>) -> Self {
        Self::new(code, message).with_details(serde_json::json!({ "code": wire_code }))
    }
}

impl From<std::io::Error> for ProbeXError {
    fn from(err: std::io::Error) -> Self {
        let code = match err.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
            std::io::ErrorKind::TimedOut => ErrorCode::Timeout,
            _ => ErrorCode::Io,
        };
        Self::new(code, err.to_string())
    }
}

impl From<serde_json::Error> for ProbeXError {
    fn from(err: serde_json::Error) -> Self {
        Self::bad_request(format!("Invalid JSON: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_matches_legacy_envelope() {
        let err = ProbeXError::new(ErrorCode::SessionNotFound, "Session not found: s1");
        let payload = err.to_payload();
        assert_eq!(payload["error"]["code"], "SESSION_NOT_FOUND");
        assert_eq!(payload["error"]["details"], serde_json::json!({}));
        let legacy = ProbeXError::legacy(ErrorCode::NotFound, "RECENT_SESSION_NOT_FOUND", "gone");
        assert_eq!(
            legacy.to_payload()["error"]["code"],
            "RECENT_SESSION_NOT_FOUND"
        );
        assert_eq!(err.code.http_status(), 404);
    }
}
