//! Session routing: let the desktop app own the port.
//!
//! Standalone, every tool opens the port itself. In routed mode the port
//! belongs to the ProbeTerm desktop app, and the serial tools reach the device by
//! asking it to -- over the same `agent-exec` / `agent-capture` /
//! `agent-session` endpoints the app uses for its own agent traffic -- so every
//! write still passes through the app's single write primitive and the human
//! watching the terminal sees what the agent did.

use std::time::Duration;

use probex_analysis::util::{py_str_json, py_truthy};
use serde_json::{Map, Value};

use crate::pyargs::{ToolError, ToolResult};

/// One already-open serial session owned by the desktop app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTarget {
    pub session_id: String,
    pub port: String,
    pub baudrate: Option<i64>,
    /// What the user said this port is (e.g. which firmware image), so an
    /// agent can tell two ports of the same module apart.
    pub note: String,
}

impl SessionTarget {
    pub fn new(
        session_id: impl Into<String>,
        port: impl Into<String>,
        baudrate: Option<i64>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            port: port.into(),
            baudrate,
            note: String::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    /// `COM5` or `COM5 (image A)`.
    pub fn describe(&self) -> String {
        if self.note.is_empty() {
            self.port.clone()
        } else {
            format!("{} ({})", self.port, self.note)
        }
    }
}

/// The desktop app sessions this server is authorized to drive.
#[derive(Clone, PartialEq)]
pub struct SessionRouting {
    pub endpoint: String,
    pub session_id: String,
    pub token: String,
    pub agent_id: String,
    /// The current session's port, used to reject requests aimed at a
    /// different port rather than silently redirecting them.
    pub port: String,
    pub baudrate: Option<i64>,
    pub timeout_s: f64,
    pub targets: Vec<SessionTarget>,
    pub memory_access: bool,
    pub memory_board_ids: Vec<String>,
    /// True when the agent runs on the same host and can grep Work Memory's
    /// day files. In that mode the MCP tool list stays lean and only exposes
    /// `work_memory_info`; remote callers retain the structured query tools.
    pub memory_file_access: bool,
}

impl std::fmt::Debug for SessionRouting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRouting")
            .field("endpoint", &self.endpoint)
            .field("session_id", &self.session_id)
            .field(
                "token",
                &if self.token.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("agent_id", &self.agent_id)
            .field("port", &self.port)
            .field("baudrate", &self.baudrate)
            .field("timeout_s", &self.timeout_s)
            .field("targets", &self.targets)
            .field("memory_access", &self.memory_access)
            .field("memory_board_ids", &self.memory_board_ids)
            .field("memory_file_access", &self.memory_file_access)
            .finish()
    }
}

impl SessionRouting {
    /// Routing to one session with the Python dataclass defaults.
    pub fn new(endpoint: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            session_id: session_id.into(),
            token: String::new(),
            agent_id: String::new(),
            port: String::new(),
            baudrate: None,
            timeout_s: 300.0,
            targets: Vec::new(),
            memory_access: false,
            memory_board_ids: Vec::new(),
            memory_file_access: false,
        }
    }

    /// Resolve the board a Work Memory tool may query. A lone board is the
    /// default; with several boards the Agent must name one explicitly.
    pub fn memory_target(&self, requested: &str) -> ToolResult<String> {
        if !self.memory_access || self.memory_board_ids.is_empty() {
            return Err(ToolError::new(
                "Work Memory access was not granted for this attachment.",
            ));
        }
        let requested = requested.trim();
        if requested.is_empty() {
            if self.memory_board_ids.len() == 1 {
                return Ok(self.memory_board_ids[0].clone());
            }
            return Err(ToolError::new(format!(
                "This attachment covers several Work Memory boards: {}. Name one with `board_id`.",
                self.memory_board_ids.join(", ")
            )));
        }
        if self.memory_board_ids.iter().any(|id| id == requested) {
            Ok(requested.to_string())
        } else {
            Err(ToolError::new(format!(
                "Board {requested} is outside this attachment's Work Memory scope: {}.",
                self.memory_board_ids.join(", ")
            )))
        }
    }

    /// `_default_routed_target`: the current session among the targets (or the
    /// first target), or the session described by the flags alone.
    pub fn default_target(&self) -> SessionTarget {
        if let Some(first) = self.targets.first() {
            return self
                .targets
                .iter()
                .find(|target| target.session_id == self.session_id)
                .unwrap_or(first)
                .clone();
        }
        SessionTarget::new(self.session_id.clone(), self.port.clone(), self.baudrate)
    }

    /// `routing.targets or (_default_routed_target(),)`.
    pub fn all_targets(&self) -> Vec<SessionTarget> {
        if self.targets.is_empty() {
            vec![self.default_target()]
        } else {
            self.targets.clone()
        }
    }

    /// True when more than one port is reachable, so every call must name one.
    pub fn requires_port(&self) -> bool {
        self.targets.iter().filter(|t| !t.port.is_empty()).count() > 1
    }

    /// `_routed_target`: the session whose port matches `requested`, the
    /// current one when nothing was requested, an error otherwise.
    pub fn target_for(&self, requested: &str) -> ToolResult<SessionTarget> {
        let requested = requested.trim();
        let targets = self.all_targets();
        if requested.is_empty() {
            // With several ports a silent default is a command on the wrong
            // device; the agent has to say which one it means.
            if self.requires_port() {
                let listed = targets
                    .iter()
                    .map(SessionTarget::describe)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(ToolError::new(format!(
                    "This authorisation covers more than one serial port: {listed}. Name the target with `port`; nothing was sent."
                )));
            }
            return Ok(self.default_target());
        }
        if let Some(target) = targets
            .iter()
            .find(|target| !target.port.is_empty() && same_port(requested, &target.port))
        {
            return Ok(target.clone());
        }
        let mut available = targets
            .iter()
            .filter(|target| !target.port.is_empty())
            .map(|target| target.port.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if available.is_empty() {
            available = "（无）".into();
        }
        Err(ToolError::new(format!(
            "ProbeTerm 附件当前只包含已打开的串口：{available}。请求的端口 {requested} 不在附件范围内；请在 ProbeTerm 打开该会话后重新生成 MCP 配置。"
        )))
    }

    /// `/api/serial/<quoted session id>/<suffix>`.
    pub fn session_path(&self, suffix: &str, target: &SessionTarget) -> String {
        format!("/api/serial/{}/{suffix}", url_quote(&target.session_id))
    }
}

/// `_same_port`: exact, or `COMn` compared case-insensitively.
pub fn same_port(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let split = |text: &str| -> Option<(String, String)> {
        let head: String = text.chars().take(3).collect();
        let tail: String = text.chars().skip(3).collect();
        Some((head.to_lowercase(), tail))
    };
    let (Some((lh, lt)), Some((rh, rt))) = (split(left), split(right)) else {
        return false;
    };
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    lh == "com" && rh == "com" && digits(&lt) && digits(&rt) && lt == rt
}

/// `_check_routed_target`: reject ports and baud rates that do not match an
/// authorized session.
pub fn check_target(port: &str, baudrate: Option<i64>, target: &SessionTarget) -> ToolResult<()> {
    if !target.port.is_empty() && !port.is_empty() && !same_port(port, &target.port) {
        return Err(ToolError::new(format!(
            "选中的 ProbeTerm 会话持有的是 {}，不是 {port}。端口必须与 ProbeTerm 已打开的会话完全匹配。",
            target.port
        )));
    }
    if let (Some(requested), Some(actual)) = (baudrate, target.baudrate) {
        if actual != 0 && requested != actual {
            return Err(ToolError::new(format!(
                "ProbeTerm 会话的波特率是 {actual}，不是 {requested}。路由模式下波特率由桌面端决定，无法在这里变更。"
            )));
        }
    }
    Ok(())
}

/// `urllib.parse.quote` with its default `safe="/"`.
pub fn url_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `_parse_session_targets`: the `PROBEX_SESSION_TARGETS` / `--session-targets` JSON.
pub fn parse_session_targets(value: &str) -> Result<Vec<SessionTarget>, String> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(value)
        .map_err(|_| "--session-targets must be valid JSON".to_string())?;
    let Value::Array(items) = parsed else {
        return Err("--session-targets must be a JSON list".into());
    };
    let mut targets: Vec<SessionTarget> = Vec::new();
    for item in &items {
        let Value::Object(item) = item else {
            return Err("--session-targets entries must be objects".into());
        };
        let text = |key: &str| match item.get(key) {
            Some(value) if py_truthy(value) => py_str_json(value).trim().to_string(),
            _ => String::new(),
        };
        let session_id = text("session_id");
        let port = text("port");
        if session_id.is_empty() || port.is_empty() {
            return Err("--session-targets entries need session_id and port".into());
        }
        if targets.iter().any(|target| target.session_id == session_id) {
            return Err(format!(
                "--session-targets contains duplicate session_id: {session_id}"
            ));
        }
        let baudrate = match item.get("baudrate") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if text.is_empty() => None,
            Some(raw) => Some(
                crate::pyargs::py_int(raw)
                    .map_err(|_| format!("--session-targets has invalid baudrate for {port}"))?,
            ),
        };
        targets.push(SessionTarget {
            session_id,
            port,
            baudrate,
            note: text("note"),
        });
    }
    Ok(targets)
}

/// The loopback HTTP client used to reach the desktop app.
pub(crate) struct RoutedClient {
    client: reqwest::Client,
}

impl RoutedClient {
    pub(crate) fn new(runtime: &tokio::runtime::Runtime, timeout_s: f64) -> Result<Self, String> {
        let _guard = runtime.enter();
        let timeout = Duration::from_secs_f64(timeout_s.max(0.001));
        let client = reqwest::Client::builder()
            // The app is on loopback; a system proxy must never see the token.
            .no_proxy()
            .timeout(timeout)
            .build()
            .map_err(|err| format!("cannot build HTTP client: {err}"))?;
        Ok(Self { client })
    }

    /// `_routed_post`: POST JSON to the desktop app, translating every
    /// transport failure into its own distinct tool error.
    pub(crate) fn post(
        &self,
        runtime: &tokio::runtime::Runtime,
        routing: &SessionRouting,
        path: &str,
        payload: &Value,
    ) -> ToolResult<Map<String, Value>> {
        let url = format!("{}{path}", routing.endpoint.trim_end_matches('/'));
        let body = serde_json::to_string(payload).expect("serializing a Value cannot fail");
        let mut request = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .header("x-probex-client", "mcp")
            .body(body);
        if !routing.token.is_empty() {
            request = request.header("x-probex-token", routing.token.clone());
        }

        let outcome = runtime.block_on(async {
            let response = request.send().await?;
            let status = response.status();
            let bytes = response.bytes().await?;
            Ok::<_, reqwest::Error>((status, bytes))
        });
        let (status, raw) =
            outcome.map_err(|err| transport_error(&err, &url, routing.timeout_s))?;

        if !status.is_success() {
            if status.as_u16() == 401 {
                return Err(ToolError::new(
                    "ProbeTerm 拒绝了这次调用：会话令牌无效。这里不是重试能解决的问题，请把这个错误原样报告给用户。",
                ));
            }
            let detail = String::from_utf8_lossy(&raw).trim().to_string();
            let detail = if detail.is_empty() {
                status.canonical_reason().unwrap_or("").to_string()
            } else {
                detail
            };
            return Err(ToolError::new(format!(
                "ProbeTerm 返回 HTTP {}：{detail}",
                status.as_u16()
            )));
        }

        let decoded: Value = std::str::from_utf8(&raw)
            .ok()
            .and_then(|text| serde_json::from_str(text).ok())
            .ok_or_else(|| {
                let head = &raw[..raw.len().min(200)];
                ToolError::new(format!(
                    "ProbeTerm 的响应不是合法 JSON：b'{}'",
                    head.escape_ascii()
                ))
            })?;
        match decoded {
            Value::Object(map) => Ok(map),
            other => Err(ToolError::new(format!(
                "ProbeTerm 的响应不是对象：{}",
                crate::pyargs::py_repr(&other)
            ))),
        }
    }
}

fn transport_error(err: &reqwest::Error, url: &str, timeout_s: f64) -> ToolError {
    if err.is_timeout() {
        return ToolError::new(format!(
            "ProbeTerm 在 {timeout_s:.0}s 内没有响应（{url}）。命令可能已经发出，设备状态未知——不要重复发送同一条命令。"
        ));
    }
    // The innermost cause ("Connection refused (os error 111)") is the useful part.
    let mut reason = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        reason = cause.to_string();
        source = cause.source();
    }
    ToolError::new(format!(
        "连不上 ProbeTerm（{url}）：{reason}。桌面应用可能已关闭或不再监听该端口；请报告给用户，不要改用其它方式打开串口。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_ports_compare_case_insensitively() {
        assert!(same_port("COM3", "com3"));
        assert!(!same_port("COM3", "COM4"));
        assert!(!same_port("/dev/ttyUSB0", "/dev/ttyusb0"));
        assert!(same_port("/dev/ttyUSB0", "/dev/ttyUSB0"));
    }

    #[test]
    fn session_ids_are_url_quoted() {
        assert_eq!(url_quote("sess abc/1"), "sess%20abc/1");
        assert_eq!(url_quote("会"), "%E4%BC%9A");
    }

    #[test]
    fn session_targets_parse_for_one_mcp_server() {
        let targets = parse_session_targets(
            r#"[{"session_id":"sess_a","port":"COM3","baudrate":115200},{"session_id":"sess_b","port":"COM4","baudrate":921600}]"#,
        )
        .unwrap();
        assert_eq!(
            targets,
            vec![
                SessionTarget::new("sess_a", "COM3", Some(115200)),
                SessionTarget::new("sess_b", "COM4", Some(921600)),
            ]
        );
        // The app sends `baudrate: null` for sessions without one.
        let targets =
            parse_session_targets(r#"[{"session_id":"s","port":"COM3","baudrate":null}]"#).unwrap();
        assert_eq!(targets[0].baudrate, None);
    }

    #[test]
    fn malformed_session_targets_are_refused() {
        assert!(parse_session_targets("{")
            .unwrap_err()
            .contains("valid JSON"));
        assert!(parse_session_targets("{}")
            .unwrap_err()
            .contains("JSON list"));
        assert!(parse_session_targets(r#"[{"port":"COM3"}]"#)
            .unwrap_err()
            .contains("need session_id and port"));
        assert!(parse_session_targets(
            r#"[{"session_id":"a","port":"COM3"},{"session_id":"a","port":"COM4"}]"#
        )
        .unwrap_err()
        .contains("duplicate session_id: a"));
        assert!(
            parse_session_targets(r#"[{"session_id":"a","port":"COM3","baudrate":"x"}]"#)
                .unwrap_err()
                .contains("invalid baudrate for COM3")
        );
    }

    #[test]
    fn debug_never_prints_the_token() {
        let mut routing = SessionRouting::new("http://127.0.0.1:1", "s");
        routing.token = "tok_secret".into();
        assert!(!format!("{routing:?}").contains("tok_secret"));
    }
}
