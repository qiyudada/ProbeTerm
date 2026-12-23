//! Audit trail for every non-UI write and every authorization decision.
//! The sink is a function so the storage layer owns the file format/rotation.

use std::sync::Arc;

use probex_domain::{Actor, AuditEvent};
use serde_json::Value;

#[derive(Clone)]
pub struct AuditSink {
    writer: Arc<dyn Fn(AuditEvent) + Send + Sync>,
}

impl AuditSink {
    pub fn new(writer: impl Fn(AuditEvent) + Send + Sync + 'static) -> Self {
        Self {
            writer: Arc::new(writer),
        }
    }

    /// `args` must already be redacted (see `probex_domain::redact_args`).
    pub fn record(
        &self,
        actor: &Actor,
        action: &str,
        session_id: Option<&str>,
        args: Value,
        result: String,
    ) {
        (self.writer)(AuditEvent {
            actor: actor.label(),
            action: action.to_string(),
            session_id: session_id.map(str::to_string),
            redacted_args: args,
            result,
            timestamp: chrono::Utc::now(),
        });
    }
}
