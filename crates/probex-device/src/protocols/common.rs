//! Request-body helpers, remote listing entries and transfer control shared by
//! the SSH/SFTP/FTP route functions.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime};
use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::{json, Value};

/// `String(value || '')` from app-server.js: null/false/0/"" become empty.
pub fn body_text(body: &Value, key: &str) -> String {
    match body.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => String::new(),
        Some(other) => match other {
            Value::Bool(true) => "true".to_string(),
            Value::Number(number) => number.to_string(),
            _ => other.to_string(),
        },
    }
}

/// `requiredString(body[key], key)`: trimmed, non-empty, or `BAD_REQUEST`.
pub fn required_string(body: &Value, key: &str) -> Result<String> {
    let text = body_text(body, key).trim().to_string();
    if text.is_empty() {
        return Err(ProbeXError::bad_request(format!(
            "Missing required field: {key}"
        )));
    }
    Ok(text)
}

/// Optional trimmed string; `None` when absent or blank.
pub fn optional_string(body: &Value, key: &str) -> Option<String> {
    let text = body_text(body, key);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// JS truthiness of `body[key]`.
pub fn body_truthy(body: &Value, key: &str) -> bool {
    match body.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `body[key] === false || body[key] === 'false'`.
pub fn body_is_false(body: &Value, key: &str) -> bool {
    matches!(body.get(key), Some(Value::Bool(false)))
        || matches!(body.get(key), Some(Value::String(text)) if text == "false")
}

/// Numeric field accepting numbers or numeric strings.
pub fn body_number(body: &Value, key: &str) -> Option<f64> {
    match body.get(key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// A port from the body, `default` when absent/blank, `BAD_REQUEST` when out of range.
pub fn body_port(body: &Value, key: &str, default: u16) -> Result<u16> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(default),
        Some(_) => {
            let value = body_number(body, key).unwrap_or(f64::NAN);
            if value.fract() == 0.0 && (1.0..=65535.0).contains(&value) {
                Ok(value as u16)
            } else {
                Err(ProbeXError::bad_request(format!(
                    "{key} must be an integer between 1 and 65535."
                )))
            }
        }
    }
}

/// Connection timeout in seconds (`--timeout`, default 10 like the CLI).
pub fn body_timeout(body: &Value, default_secs: f64) -> Duration {
    let secs = body_number(body, "timeout")
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(default_secs);
    Duration::from_secs_f64(secs.max(1.0))
}

/// `transferTimeoutMs(body)` from app-server.js, as a duration.
pub fn transfer_timeout(body: &Value) -> Duration {
    let seconds = body_number(body, "transferTimeout")
        .filter(|value| *value != 0.0)
        .or_else(|| body_number(body, "timeout").filter(|value| *value != 0.0))
        .unwrap_or(600.0);
    let seconds = if seconds.is_finite() { seconds } else { 600.0 };
    Duration::from_secs_f64(seconds.clamp(30.0, 3600.0))
}

/// Default `runCli` timeout used by list/delete style routes.
pub const CLI_DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs `future` under `limit`, mapping expiry to `TIMEOUT`.
pub async fn with_timeout<T>(
    limit: Duration,
    what: &str,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    match tokio::time::timeout(limit, future).await {
        Ok(result) => result,
        Err(_) => Err(ProbeXError::new(
            ErrorCode::Timeout,
            format!("{what} timed out after {}s", limit.as_secs()),
        )
        .retryable()),
    }
}

/// One FTP/SFTP listing entry (`RemotePathEntry` in models.py).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified_at: Option<NaiveDateTime>,
}

impl RemoteEntry {
    /// The entry object `_print_remote_entries_json` emitted.
    pub fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "type": if self.is_dir { "dir" } else { "file" },
            "isDir": self.is_dir,
            "size": self.size,
            "modifiedAt": self
                .modified_at
                .map(|stamp| stamp.format("%Y-%m-%dT%H:%M:%S").to_string()),
        })
    }

    /// Final path component, ignoring a trailing slash.
    pub fn name(&self) -> &str {
        let trimmed = self.path.trim_end_matches('/');
        trimmed.rsplit('/').next().unwrap_or(trimmed)
    }
}

/// Local naive time for a unix timestamp, like `datetime.fromtimestamp`.
pub fn local_naive_from_unix(secs: i64) -> Option<NaiveDateTime> {
    DateTime::from_timestamp(secs, 0).map(|utc| utc.with_timezone(&Local).naive_local())
}

/// `{ protocol, path, entries }` exactly as `tool sftp|ftp ls --json` printed it.
pub fn listing_json(protocol: &str, path: &str, entries: &[RemoteEntry]) -> Value {
    json!({
        "protocol": protocol,
        "path": path,
        "entries": entries.iter().map(RemoteEntry::to_json).collect::<Vec<_>>(),
    })
}

/// The `/api/{sftp,ftp}/list` response.
pub fn list_response(protocol: &str, path: &str, entries: &[RemoteEntry]) -> Value {
    let listing = listing_json(protocol, path, entries);
    let output = serde_json::to_string_pretty(&listing).unwrap_or_default() + "\n";
    json!({
        "ok": true,
        "output": output,
        "entries": listing["entries"].clone(),
        "path": path,
    })
}

/// `_join_remote_path` from sftp_engine.py.
pub fn join_remote_path(base: &str, name: &str) -> String {
    if name.starts_with('/') {
        return name.to_string();
    }
    if base.is_empty() || base == "." {
        return name.to_string();
    }
    if base == "/" {
        return format!("/{name}");
    }
    format!("{}/{}", base.trim_end_matches('/'), name)
}

/// `_join_remote_path` from ftp_engine.py (no absolute-name rule).
pub fn join_ftp_path(base: &str, name: &str) -> String {
    if base.is_empty() || base == "." {
        return name.to_string();
    }
    if base.ends_with('/') {
        return format!("{base}{name}");
    }
    format!("{base}/{name}")
}

/// `_directory_chain`: `/a/b/c` -> `['/a', '/a/b', '/a/b/c']`.
pub fn directory_chain(remote_path: &str) -> Vec<String> {
    let trimmed = remote_path.trim_end_matches('/');
    let normalized = if trimmed.is_empty() { "/" } else { trimmed };
    let prefix = if normalized.starts_with('/') { "/" } else { "" };
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    (0..parts.len())
        .map(|index| format!("{prefix}{}", parts[..=index].join("/")))
        .collect()
}

/// Splits a remote path into `(parent, name)` like `posixpath.split`.
pub fn split_remote(path: &str) -> (String, String) {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => ("/".to_string(), trimmed[1..].to_string()),
        Some(index) => (
            trimmed[..index].to_string(),
            trimmed[index + 1..].to_string(),
        ),
        None => (String::new(), trimmed.to_string()),
    }
}

/// `posixpath.basename(path.rstrip('/'))`.
pub fn remote_basename(path: &str) -> String {
    split_remote(path).1
}

/// POSIX single-quoting for a remote shell word (`shlex.quote`).
pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c));
    if safe {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// Removes ANSI CSI/OSC sequences, like `stripAnsi` in app-server.js.
pub fn strip_ansi(text: &str) -> String {
    static CSI: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07").expect("valid regex")
    });
    CSI.replace_all(text, "").into_owned()
}

/// Events streamed by an interactive SSH/Telnet session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Terminal output (`serial.data`).
    Data(Vec<u8>),
    /// SSH: authenticated and file transfer is available (`ssh.ready`).
    /// Telnet: the TCP connection is up.
    Ready,
    /// The session ended. `code` is the remote exit status when known
    /// (255 for SSH connection/auth failures, like the `ssh` client).
    Closed { code: Option<u32>, message: String },
    /// Out-of-band diagnostics (`session.stderr`).
    Stderr(String),
}

/// Progress of a file transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgress {
    /// Bytes moved so far across the whole operation.
    pub bytes_done: u64,
    /// Total bytes when known (0 when not).
    pub bytes_total: u64,
    /// The file currently being moved.
    pub current: String,
}

/// Progress callback for uploads/downloads.
pub type ProgressFn = Arc<dyn Fn(&TransferProgress) + Send + Sync>;

/// Cooperative cancellation flag shared between a transfer and its caller.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    /// `Err(CANCELLED)` once cancelled.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(ProbeXError::new(ErrorCode::Cancelled, "Transfer cancelled"));
        }
        Ok(())
    }
}

/// Progress reporting plus cancellation for one transfer.
#[derive(Clone, Default)]
pub struct TransferControl {
    pub progress: Option<ProgressFn>,
    pub cancel: CancelFlag,
}

impl std::fmt::Debug for TransferControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferControl")
            .field("progress", &self.progress.is_some())
            .field("cancel", &self.cancel)
            .finish()
    }
}

impl TransferControl {
    pub fn report(&self, bytes_done: u64, bytes_total: u64, current: &str) {
        if let Some(progress) = &self.progress {
            progress(&TransferProgress {
                bytes_done,
                bytes_total,
                current: current.to_string(),
            });
        }
    }
}

/// Local user name, the default SSH login like OpenSSH uses.
pub fn local_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_remote_path_matches_python() {
        assert_eq!(join_remote_path(".", "a"), "a");
        assert_eq!(join_remote_path("/", "a"), "/a");
        assert_eq!(join_remote_path("/x/", "a"), "/x/a");
        assert_eq!(join_remote_path("/x", "/abs"), "/abs");
        assert_eq!(join_ftp_path("x/", "a"), "x/a");
        assert_eq!(join_ftp_path("", "a"), "a");
    }

    #[test]
    fn directory_chain_lists_parents_first() {
        assert_eq!(directory_chain("/a/b/c/"), vec!["/a", "/a/b", "/a/b/c"]);
        assert_eq!(directory_chain("a/b"), vec!["a", "a/b"]);
        assert!(directory_chain("/").is_empty());
    }

    #[test]
    fn split_and_quote() {
        assert_eq!(split_remote("/a/b/"), ("/a".into(), "b".into()));
        assert_eq!(split_remote("/a"), ("/".into(), "a".into()));
        assert_eq!(split_remote("a"), ("".into(), "a".into()));
        assert_eq!(shell_quote("plain/path.txt"), "plain/path.txt");
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn body_helpers_follow_js_coercion() {
        let body = json!({"host": " h ", "port": "2222", "n": 0, "f": "false", "t": 30});
        assert_eq!(required_string(&body, "host").unwrap(), "h");
        let err = required_string(&body, "missing").unwrap_err();
        assert_eq!(err.message, "Missing required field: missing");
        assert_eq!(body_port(&body, "port", 22).unwrap(), 2222);
        assert_eq!(body_port(&body, "none", 22).unwrap(), 22);
        assert!(body_port(&json!({"port": 70000}), "port", 22).is_err());
        assert!(!body_truthy(&body, "n"));
        assert!(body_is_false(&body, "f"));
        assert_eq!(transfer_timeout(&json!({"timeout": 5})).as_secs(), 30);
        assert_eq!(transfer_timeout(&json!({})).as_secs(), 600);
        assert_eq!(
            transfer_timeout(&json!({"transferTimeout": 99999})).as_secs(),
            3600
        );
    }

    #[test]
    fn listing_json_shapes_entries() {
        let entry = RemoteEntry {
            path: "dir/a.txt".into(),
            is_dir: false,
            size: Some(3),
            modified_at: NaiveDateTime::parse_from_str("2024-01-02 03:04:05", "%Y-%m-%d %H:%M:%S")
                .ok(),
        };
        let payload = list_response("sftp", "dir", &[entry]);
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["path"], "dir");
        assert_eq!(
            payload["entries"][0],
            json!({"path": "dir/a.txt", "type": "file", "isDir": false, "size": 3, "modifiedAt": "2024-01-02T03:04:05"})
        );
        let output: Value = serde_json::from_str(payload["output"].as_str().unwrap()).unwrap();
        assert_eq!(output["protocol"], "sftp");
    }

    #[test]
    fn strip_ansi_removes_sequences() {
        assert_eq!(strip_ansi("\x1b[32mok\x1b[0m\x1b]0;t\x07!"), "ok!");
    }
}
