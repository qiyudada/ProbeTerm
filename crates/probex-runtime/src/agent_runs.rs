//! In-app Agent runs: an external coding-agent CLI running in a local PTY tab
//! and bound to one or more board sessions through a scoped MCP attachment.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRun {
    pub run_id: String,
    pub cli: String,
    pub label: String,
    pub pty_session_id: String,
    pub attach_id: String,
    pub target_session_ids: Vec<String>,
    pub board_ids: Vec<String>,
    pub cwd: Option<String>,
    pub command: String,
    pub state: String,
    pub created_at: String,
    pub exit_code: Option<i32>,
}

impl AgentRun {
    pub fn public(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}
