//! Event bus.
//!
//! Two kinds of traffic share one broadcast channel:
//! * `Json` events in the legacy WebSocket vocabulary (`session.state`,
//!   `agent.*`, `failure.detected`, ...), forwarded verbatim.
//! * `Data` chunks with a per-session monotonically increasing sequence. A slow
//!   consumer lags and loses chunks (the broadcast channel drops the oldest);
//!   the sequence gap tells it so. Evidence never travels on this bus — the
//!   capture writer has its own lossless queue.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use serde_json::Value;
use tokio::sync::broadcast;

pub const BUS_CAPACITY: usize = 8192;
/// Agent events kept for the Assistant's activity log.
pub const ACTIVITY_CAPACITY: usize = 2000;

/// Event types that describe what an external or internal agent did to a port.
/// They are stamped with `seq` and `ts` and kept in a bounded ring so a panel
/// opened after the fact can show the whole story; the durable record of
/// writes stays in the audit trail.
const ACTIVITY_TYPES: &[&str] = &[
    "agent.attached",
    "agent.detached",
    "agent.mode_changed",
    "agent.extended",
    "agent.scope_changed",
    "agent.command",
    "agent.command_result",
    "agent.command_denied",
    "agent.command_failed",
    "agent.confirm_request",
    "agent.confirm_closed",
    "agent.capture",
    "agent.session_read",
];

#[derive(Default)]
struct Activity {
    next_seq: u64,
    entries: VecDeque<Value>,
}

#[derive(Debug, Clone)]
pub enum BusEvent {
    Json(Value),
    Data {
        session_id: String,
        sequence: u64,
        bytes: Bytes,
    },
    RdpFrame {
        session_id: String,
        sequence: u64,
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        patch_width: u16,
        patch_height: u16,
        rgba: Bytes,
    },
}

impl BusEvent {
    /// The legacy WebSocket text frame for this event.
    pub fn to_legacy_json(&self) -> Value {
        match self {
            Self::Json(value) => value.clone(),
            Self::Data {
                session_id,
                sequence,
                bytes,
            } => {
                use base64::Engine;
                serde_json::json!({
                    "type": "serial.data",
                    "sessionId": session_id,
                    "encoding": "base64",
                    "sequence": sequence,
                    "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                })
            }
            Self::RdpFrame {
                session_id,
                sequence,
                width,
                height,
                x,
                y,
                patch_width,
                patch_height,
                rgba,
            } => {
                use base64::Engine;
                serde_json::json!({
                    "type": "rdp.frame",
                    "sessionId": session_id,
                    "encoding": "base64",
                    "sequence": sequence,
                    "width": width,
                    "height": height,
                    "x": x,
                    "y": y,
                    "patchWidth": patch_width,
                    "patchHeight": patch_height,
                    "data": base64::engine::general_purpose::STANDARD.encode(rgba),
                })
            }
        }
    }
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<BusEvent>,
    activity: Arc<Mutex<Activity>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(BUS_CAPACITY)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            activity: Arc::default(),
        }
    }

    pub fn publish(&self, mut payload: Value) {
        self.record_activity(&mut payload);
        let _ = self.tx.send(BusEvent::Json(payload));
    }

    fn record_activity(&self, payload: &mut Value) {
        let recorded = payload
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| ACTIVITY_TYPES.contains(&kind));
        if !recorded {
            return;
        }
        let mut activity = self.activity.lock().unwrap();
        activity.next_seq += 1;
        payload["seq"] = Value::from(activity.next_seq);
        payload["ts"] =
            Value::from(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        activity.entries.push_back(payload.clone());
        while activity.entries.len() > ACTIVITY_CAPACITY {
            activity.entries.pop_front();
        }
    }

    /// Activity entries with `seq > since` (oldest first, at most `limit`
    /// newest of them) and the latest sequence number issued so far.
    pub fn activity_since(&self, since: u64, limit: usize) -> (Vec<Value>, u64) {
        let activity = self.activity.lock().unwrap();
        let mut entries: Vec<Value> = activity
            .entries
            .iter()
            .filter(|entry| entry["seq"].as_u64().unwrap_or(0) > since)
            .cloned()
            .collect();
        if entries.len() > limit {
            entries.drain(..entries.len() - limit);
        }
        (entries, activity.next_seq)
    }

    pub fn publish_data(&self, session_id: &str, sequence: u64, bytes: Bytes) {
        let _ = self.tx.send(BusEvent::Data {
            session_id: session_id.to_string(),
            sequence,
            bytes,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn publish_rdp_frame(
        &self,
        session_id: &str,
        sequence: u64,
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        patch_width: u16,
        patch_height: u16,
        rgba: Bytes,
    ) {
        let _ = self.tx.send(BusEvent::RdpFrame {
            session_id: session_id.to_string(),
            sequence,
            width,
            height,
            x,
            y,
            patch_width,
            patch_height,
            rgba,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }
}
