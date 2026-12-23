use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Events published by the core. `Json` events are forwarded verbatim to the
/// WebSocket/Tauri event stream (the legacy `{ type, ... }` vocabulary);
/// `SessionData` carries raw bytes with a monotonically increasing sequence so
/// consumers can detect gaps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CoreEvent {
    SessionData {
        session_id: String,
        sequence: u64,
        #[serde(with = "bytes_b64")]
        bytes: Vec<u8>,
    },
    Json {
        payload: Value,
    },
}

impl CoreEvent {
    pub fn json(payload: Value) -> Self {
        Self::Json { payload }
    }
}

mod bytes_b64 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(bytes)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        Vec::<u8>::deserialize(d)
    }
}
