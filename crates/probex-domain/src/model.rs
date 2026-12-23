use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Serial,
    Usb,
    Ssh,
    Telnet,
    Adb,
    Ftp,
    Sftp,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Serial => "serial",
            Self::Usb => "usb",
            Self::Ssh => "ssh",
            Self::Telnet => "telnet",
            Self::Adb => "adb",
            Self::Ftp => "ftp",
            Self::Sftp => "sftp",
        }
    }
}

/// Session lifecycle. Serialised with the legacy vocabulary the renderer
/// understands (`connected`, `disconnected`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Created,
    Connecting,
    Connected,
    Closing,
    Disconnected,
    Failed,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Closing => "closing",
            Self::Disconnected => "disconnected",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Parity {
    #[default]
    #[serde(rename = "N", alias = "none", alias = "n")]
    None,
    #[serde(rename = "E", alias = "even", alias = "e")]
    Even,
    #[serde(rename = "O", alias = "odd", alias = "o")]
    Odd,
    #[serde(rename = "M", alias = "mark", alias = "m")]
    Mark,
    #[serde(rename = "S", alias = "space", alias = "s")]
    Space,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

/// Serial port configuration (mirror of `SerialConfig` in the Python core).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerialConfig {
    pub port: String,
    pub baudrate: u32,
    pub bytesize: u8,
    pub parity: Parity,
    /// 1, 1.5 or 2.
    pub stopbits: f32,
    pub flow_control: FlowControl,
    /// `None` keeps the platform default; `Some(false)` drives the line low
    /// right after opening, which is what the Python engine did by default so
    /// modules with DTR/RTS wired to reset/boot pins are not disturbed.
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port: String::new(),
            baudrate: 115_200,
            bytesize: 8,
            parity: Parity::None,
            stopbits: 1.0,
            flow_control: FlowControl::None,
            dtr: Some(false),
            rts: Some(false),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub channel_id: String,
    pub kind: ChannelKind,
    pub role: Option<String>,
    pub confidence: Option<String>,
    pub evidence: Vec<String>,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub device_id: String,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
    pub usb_path: Option<String>,
    pub serial_number: Option<String>,
    pub channels: Vec<Channel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureInfo {
    pub capture_id: String,
    pub session_id: Option<String>,
    pub raw_path: String,
    pub raw_sha256: Option<String>,
    pub line_index_path: Option<String>,
    pub metadata: Value,
    pub trust_warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub task_id: String,
    pub kind: String,
    pub state: TaskState,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub result: Option<Value>,
    pub error: Option<crate::ProbeXError>,
}

/// Who performed an action. Humans, the UI, external API callers and MCP
/// agents all go through the same write lock and audit trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "camelCase")]
pub enum Actor {
    Ui,
    Api,
    Agent(String),
    Cli,
}

impl Actor {
    pub fn label(&self) -> String {
        match self {
            Self::Ui => "ui".into(),
            Self::Api => "api".into(),
            Self::Agent(id) => format!("agent:{id}"),
            Self::Cli => "cli".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    pub actor: String,
    pub action: String,
    pub session_id: Option<String>,
    pub redacted_args: Value,
    pub result: String,
    pub timestamp: DateTime<Utc>,
}

/// Replace secrets in a JSON argument object before it reaches the audit log.
pub fn redact_args(value: &Value) -> Value {
    const SENSITIVE: [&str; 8] = [
        "password",
        "passwd",
        "token",
        "secret",
        "privatekey",
        "private_key",
        "passphrase",
        "key",
    ];
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let lower = k.to_ascii_lowercase().replace('-', "_");
                    if SENSITIVE.iter().any(|s| {
                        lower == *s
                            || lower.ends_with(&format!("_{s}"))
                            || lower.ends_with(s) && s.len() > 3
                    }) {
                        (k.clone(), Value::String("***".into()))
                    } else {
                        (k.clone(), redact_args(v))
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_args).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_secrets() {
        let out = redact_args(
            &json!({"host": "h", "password": "p", "nested": {"apiToken": "t", "privateKey": "k"}}),
        );
        assert_eq!(out["host"], "h");
        assert_eq!(out["password"], "***");
        assert_eq!(out["nested"]["apiToken"], "***");
        assert_eq!(out["nested"]["privateKey"], "***");
    }

    #[test]
    fn parity_accepts_legacy_spellings() {
        let p: Parity = serde_json::from_value(json!("even")).unwrap();
        assert_eq!(p, Parity::Even);
        let p: Parity = serde_json::from_value(json!("N")).unwrap();
        assert_eq!(p, Parity::None);
    }
}
