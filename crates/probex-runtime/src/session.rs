//! Sessions: one device channel, one owner of its byte stream.
//!
//! Every byte read from a device goes through [`Session::ingest`], which fans
//! it out to (in order of importance):
//! 1. the capture queue — lossless, written to disk on its own thread;
//! 2. the bounded in-memory tail used for agent orientation and quick saves;
//! 3. in-process collectors (agent `exec`/`capture` windows);
//! 4. the live failure scanner;
//! 5. the event bus for the UI (lossy under pressure, sequence-numbered).
//!
//! Every write goes through [`Session::write`], which takes the session's FIFO
//! write lock, so a human typing, a script, a file transfer and an MCP agent
//! can never interleave inside one frame.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use probex_device::protocols::rdp::RdpClientHandle;
use probex_domain::{redact_args, Actor, ErrorCode, ProbeXError};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

use crate::bus::EventBus;
use crate::capture::CaptureHandle;
use probex_storage::work_memory::{InputRecord, LifecycleRecord, OutputRecord};
use probex_storage::WorkMemory;

/// Bytes kept in memory per session for tails and quick saves. The complete
/// stream is on disk in the capture.
pub const LOG_TAIL_CAPACITY: usize = 8 * 1024 * 1024;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A connected remote byte stream (SSH shell, Telnet, ...).
pub trait RemoteTransport: Send + Sync {
    fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>>;
    fn resize(&self, _cols: u16, _rows: u16) {}
    fn close(&self);
    /// Downcast hook so protocol-specific routes (SFTP over the SSH session,
    /// cwd tracking) can reach the concrete handle.
    fn as_any(&self) -> &dyn std::any::Any;
}

#[derive(Clone)]
pub enum Transport {
    Serial(Arc<probex_device::serial::SerialLink>),
    Remote(Arc<dyn RemoteTransport>),
    /// A local process running in a real PTY (local shell or in-app Agent).
    Local(Arc<crate::local_pty::LocalPty>),
    /// An in-process RDP protocol client (embedded remote desktop).
    Rdp(Arc<RdpClientHandle>),
}

/// Per-session live failure detector: `(session_id, new_text)` → the
/// `failure.detected` events to broadcast. Owns its buffering/dedup state.
pub type FailureDetector = Box<dyn FnMut(&str, &str) -> Vec<Value> + Send>;
/// Builds one detector per session.
pub type FailureMatcher = Arc<dyn Fn() -> FailureDetector + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct SessionInfo {
    pub kind: String,
    pub state: String,
    pub port: Option<String>,
    pub baudrate: Option<u32>,
    pub bytesize: Option<u8>,
    pub parity: Option<String>,
    pub stopbits: Option<f64>,
    pub line_ending: Option<String>,
    pub flow_control: Option<Value>,
    pub started_at: String,
    pub last_error: String,
    pub module_hint: String,
    pub host: Option<String>,
    pub remote_port: Option<u16>,
    pub username: Option<String>,
    pub command: Option<String>,
    pub file_transfer_ready: Option<bool>,
    pub exit_code: Option<i32>,
    /// Shell or command name for a local/agent PTY session.
    pub shell: Option<String>,
    /// Initial working directory for a local/agent PTY session.
    pub cwd: Option<String>,
    /// Agent run that owns this PTY session, when it is an in-app Agent tab.
    pub agent_run_id: Option<String>,
    /// Human-readable tab label (e.g. "Claude Code · COM5").
    pub label: Option<String>,
    /// Stable Work Memory board identity. When absent the service derives one
    /// from the endpoint and records that mapping in the board profile.
    pub board_id: Option<String>,
}

struct LogTail {
    bytes: VecDeque<u8>,
    total: u64,
}

pub struct Session {
    pub id: String,
    info: Mutex<SessionInfo>,
    transport: Mutex<Option<Transport>>,
    write_lock: tokio::sync::Mutex<()>,
    log: Mutex<LogTail>,
    taps: Mutex<HashMap<u64, mpsc::UnboundedSender<Bytes>>>,
    next_tap: AtomicU64,
    sequence: AtomicU64,
    /// Whether the first received byte promotes `connecting` to `connected`.
    /// Off for transports whose bytes can precede a usable session (an SSH
    /// `login as:` prompt), which announce readiness themselves instead.
    connect_on_data: AtomicBool,
    scan: Mutex<Option<FailureDetector>>,
    capture: Mutex<Option<CaptureHandle>>,
    recording: Mutex<Option<Arc<crate::recording::Recording>>>,
    bus: EventBus,
    audit: Option<crate::audit::AuditSink>,
    memory: Option<WorkMemory>,
    screen: Mutex<Value>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("id", &self.id).finish()
    }
}

impl Session {
    pub fn new(
        id: String,
        info: SessionInfo,
        bus: EventBus,
        matcher: Option<FailureMatcher>,
        audit: Option<crate::audit::AuditSink>,
    ) -> Arc<Self> {
        Self::new_with_memory(id, info, bus, matcher, audit, None)
    }

    pub fn new_with_memory(
        id: String,
        info: SessionInfo,
        bus: EventBus,
        matcher: Option<FailureMatcher>,
        audit: Option<crate::audit::AuditSink>,
        memory: Option<WorkMemory>,
    ) -> Arc<Self> {
        let is_local = matches!(info.kind.as_str(), "local" | "agent");
        Arc::new(Self {
            id,
            info: Mutex::new(info),
            transport: Mutex::new(None),
            write_lock: tokio::sync::Mutex::new(()),
            log: Mutex::new(LogTail {
                bytes: VecDeque::new(),
                total: 0,
            }),
            taps: Mutex::new(HashMap::new()),
            next_tap: AtomicU64::new(1),
            sequence: AtomicU64::new(0),
            connect_on_data: AtomicBool::new(true),
            // Local shells and Agent CLIs print their own diagnostics; the
            // hardware failure scanner belongs to board sessions only.
            scan: Mutex::new(if is_local {
                None
            } else {
                matcher.as_ref().map(|factory| factory())
            }),
            capture: Mutex::new(None),
            recording: Mutex::new(None),
            bus,
            audit,
            memory,
            screen: Mutex::new(json!({
                "supported": false,
                "text": "",
                "rows": 0,
                "cols": 0,
                "updatedAt": Value::Null,
            })),
        })
    }

    pub fn info(&self) -> SessionInfo {
        self.info.lock().unwrap().clone()
    }

    pub fn update_info(&self, f: impl FnOnce(&mut SessionInfo)) {
        f(&mut self.info.lock().unwrap());
    }

    pub fn kind(&self) -> String {
        self.info.lock().unwrap().kind.clone()
    }

    pub fn state(&self) -> String {
        self.info.lock().unwrap().state.clone()
    }

    /// Keeps the session `connecting` until the transport calls
    /// [`Session::set_state`] with `connected` itself, however much it prints
    /// before then (login and password prompts).
    pub fn require_explicit_ready(&self) {
        self.connect_on_data.store(false, Ordering::SeqCst);
    }

    pub fn set_transport(&self, transport: Transport) {
        *self.transport.lock().unwrap() = Some(transport);
    }

    pub fn transport(&self) -> Option<Transport> {
        self.transport.lock().unwrap().clone()
    }

    pub fn set_capture(&self, capture: CaptureHandle) {
        *self.capture.lock().unwrap() = Some(capture);
    }

    pub fn set_recording(&self, recording: Option<Arc<crate::recording::Recording>>) {
        *self.recording.lock().unwrap() = recording;
    }

    pub fn recording(&self) -> Option<Arc<crate::recording::Recording>> {
        self.recording.lock().unwrap().clone()
    }

    pub fn set_screen(&self, screen: Value) {
        *self.screen.lock().unwrap() = screen;
    }

    pub fn screen(&self) -> Value {
        self.screen.lock().unwrap().clone()
    }

    pub fn memory_board_id(&self) -> Option<String> {
        self.info.lock().unwrap().board_id.clone()
    }

    pub fn capture_path(&self) -> Option<std::path::PathBuf> {
        self.capture.lock().unwrap().as_ref().map(|c| c.raw_path())
    }

    /// Change state and announce it with the legacy `session.state` event.
    pub fn set_state(&self, state: &str, extra: Option<Map<String, Value>>) {
        {
            let mut info = self.info.lock().unwrap();
            if info.state == state && extra.is_none() {
                return;
            }
            info.state = state.to_string();
        }
        let mut payload = json!({ "type": "session.state", "sessionId": self.id, "state": state });
        if let Some(extra) = extra {
            for (k, v) in extra {
                payload[k] = v;
            }
        }
        self.record_lifecycle_for_state(state);
        self.bus.publish(payload);
    }

    fn record_lifecycle_for_state(&self, state: &str) {
        if self.memory.is_none() || self.memory_board_id().is_none() {
            return;
        }
        let (kind, text) = match state {
            "connected" => ("connect", "session connected"),
            "failed" => ("failure", "session failed"),
            "closed" | "disconnected" => ("disconnect", "session closed"),
            "connecting" => return,
            _ => return,
        };
        self.record_memory_event("app", kind, text);
    }

    pub fn record_memory_event(&self, source: &str, kind: &str, text: &str) {
        let (Some(memory), Some(board_id)) = (&self.memory, self.memory_board_id()) else {
            return;
        };
        let info = self.info.lock().unwrap();
        memory.record_lifecycle(LifecycleRecord {
            board_id,
            session_id: self.id.clone(),
            channel: info.kind.clone(),
            endpoint: info
                .port
                .clone()
                .or_else(|| info.host.clone())
                .unwrap_or_else(|| self.id.clone()),
            source: source.into(),
            kind: kind.into(),
            actor: None,
            text: text.into(),
            flags: Vec::new(),
        });
    }

    pub fn record_error(&self, message: &str) {
        let clean = strip_ansi_sgr(message);
        let mut info = self.info.lock().unwrap();
        let combined = format!("{}{}", info.last_error, clean);
        let trimmed = combined.trim();
        let chars: Vec<char> = trimmed.chars().collect();
        let start = chars.len().saturating_sub(2000);
        info.last_error = chars[start..].iter().collect();
    }

    /// Notice text the device layer produced (legacy `session.stderr`).
    pub fn notice(&self, message: &str) {
        self.record_error(message);
        self.bus.publish(json!({
            "type": "session.stderr",
            "sessionId": self.id,
            "message": message,
        }));
    }

    /// Accept bytes from the device. Called from reader threads/tasks.
    pub fn ingest(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let bytes = Bytes::copy_from_slice(chunk);
        if let Some(capture) = self.capture.lock().unwrap().as_ref() {
            capture.write(bytes.clone());
        }
        if let Some(recording) = self.recording.lock().unwrap().as_ref() {
            recording.write(&bytes);
        }
        if let Some(memory) = &self.memory {
            if let Some(board_id) = self.memory_board_id() {
                let info = self.info.lock().unwrap();
                let raw_offset = self.log.lock().unwrap().total;
                memory.record_output(OutputRecord {
                    board_id,
                    session_id: self.id.clone(),
                    channel: info.kind.clone(),
                    endpoint: info
                        .port
                        .clone()
                        .or_else(|| info.host.clone())
                        .unwrap_or_else(|| self.id.clone()),
                    capture_id: None,
                    raw_offset: Some(raw_offset),
                    text: String::from_utf8_lossy(chunk).into_owned(),
                });
            }
        }
        {
            let mut log = self.log.lock().unwrap();
            log.total += chunk.len() as u64;
            log.bytes.extend(chunk.iter().copied());
            let overflow = log.bytes.len().saturating_sub(LOG_TAIL_CAPACITY);
            if overflow > 0 {
                log.bytes.drain(..overflow);
            }
        }
        {
            let mut taps = self.taps.lock().unwrap();
            taps.retain(|_, tx| tx.send(bytes.clone()).is_ok());
        }
        self.scan_failures(chunk);
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let was_connecting =
            self.connect_on_data.load(Ordering::SeqCst) && self.state() == "connecting";
        self.bus.publish_data(&self.id, sequence, bytes);
        if was_connecting {
            self.set_state("connected", None);
        }
    }

    fn scan_failures(&self, chunk: &[u8]) {
        let mut scan = self.scan.lock().unwrap();
        let Some(detector) = scan.as_mut() else {
            return;
        };
        for event in detector(&self.id, &String::from_utf8_lossy(chunk)) {
            self.bus.publish(event);
        }
    }

    /// Total bytes received without cloning the in-memory tail.
    pub fn log_total(&self) -> u64 {
        self.log.lock().unwrap().total
    }

    /// Total bytes received and the in-memory tail.
    pub fn log_snapshot(&self) -> (u64, Vec<u8>) {
        let log = self.log.lock().unwrap();
        (log.total, log.bytes.iter().copied().collect())
    }

    /// The complete received stream: the on-disk capture when there is one,
    /// otherwise the in-memory tail.
    pub fn full_log(&self) -> Vec<u8> {
        if let Some(capture) = self.capture.lock().unwrap().as_ref() {
            capture.flush();
            if let Ok(bytes) = std::fs::read(capture.raw_path()) {
                return bytes;
            }
        }
        self.log_snapshot().1
    }

    /// Register an in-process consumer of the live stream.
    pub fn tap(&self) -> (u64, mpsc::UnboundedReceiver<Bytes>) {
        let id = self.next_tap.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::unbounded_channel();
        self.taps.lock().unwrap().insert(id, tx);
        (id, rx)
    }

    pub fn untap(&self, id: u64) {
        self.taps.lock().unwrap().remove(&id);
    }

    /// Serialized write. Audits non-UI writers.
    pub async fn write(&self, actor: &Actor, bytes: Vec<u8>) -> Result<usize, ProbeXError> {
        let _guard = self.write_lock.lock().await;
        self.write_locked(actor, bytes).await
    }

    /// Hold the write lock across several writes (scripts, file streaming).
    pub async fn lock_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// Write while the caller already holds [`Session::lock_writes`].
    pub async fn write_locked(&self, actor: &Actor, bytes: Vec<u8>) -> Result<usize, ProbeXError> {
        let transport = self.transport().ok_or_else(|| {
            ProbeXError::new(
                ErrorCode::SessionNotConnected,
                format!("Session {} is not writable", self.id),
            )
        })?;
        let len = bytes.len();
        let write_bytes = bytes.clone();
        let audit_preview = if matches!(actor, Actor::Ui) {
            None
        } else {
            Some(String::from_utf8_lossy(&bytes[..len.min(512)]).into_owned())
        };
        let result = match transport {
            Transport::Serial(link) => tokio::task::spawn_blocking(move || link.write_all(&bytes))
                .await
                .map_err(|e| ProbeXError::app(format!("Serial writer panicked: {e}")))?,
            Transport::Remote(remote) => remote.write(bytes).await,
            Transport::Local(local) => local.write(bytes).await,
            Transport::Rdp(_) => Err(ProbeXError::bad_request(
                "RDP sessions accept keyboard and mouse input, not raw bytes",
            )),
        };
        if let (Some(audit), Some(preview)) = (&self.audit, audit_preview) {
            audit.record(
                actor,
                "session.write",
                Some(&self.id),
                redact_args(&json!({ "bytes": len, "preview": preview })),
                match &result {
                    Ok(_) => "ok".into(),
                    Err(err) => format!("error:{}", err.code),
                },
            );
        }
        if result.is_ok() {
            if let (Some(memory), Some(board_id)) = (&self.memory, self.memory_board_id()) {
                let info = self.info.lock().unwrap();
                let (source, actor_id) = match actor {
                    Actor::Ui | Actor::Cli => ("human", None),
                    Actor::Agent(id) => ("agent", Some(id.clone())),
                    Actor::Api => ("agent", Some("api".into())),
                };
                memory.record_input(InputRecord {
                    board_id,
                    session_id: self.id.clone(),
                    channel: info.kind.clone(),
                    endpoint: info
                        .port
                        .clone()
                        .or_else(|| info.host.clone())
                        .unwrap_or_else(|| self.id.clone()),
                    source: source.into(),
                    actor: actor_id,
                    text: String::from_utf8_lossy(&write_bytes).into_owned(),
                    hidden: false,
                });
            }
        }
        result
    }

    /// Record a decision about this session in the audit trail.
    pub fn audit(&self, actor: &Actor, action: &str, args: Value, result: &str) {
        if let Some(audit) = &self.audit {
            audit.record(
                actor,
                action,
                Some(&self.id),
                redact_args(&args),
                result.to_string(),
            );
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        match self.transport() {
            Some(Transport::Remote(remote)) => remote.resize(cols, rows),
            Some(Transport::Local(local)) => local.resize(cols, rows),
            _ => {}
        }
    }

    /// Stop the transport and flush the capture. Idempotent.
    pub fn stop(&self) {
        if let Some(memory) = &self.memory {
            let _ = memory.flush_session(&self.id);
        }
        self.record_memory_event("app", "disconnect", "session stopped");
        let transport = self.transport.lock().unwrap().take();
        match transport {
            Some(Transport::Serial(link)) => link.close(),
            Some(Transport::Remote(remote)) => remote.close(),
            Some(Transport::Local(local)) => local.close(),
            Some(Transport::Rdp(rdp)) => {
                let confirmed = rdp.close_and_wait(std::time::Duration::from_secs(2));
                if confirmed {
                    tracing::debug!(session_id = %self.id, "RDP client closed cleanly");
                } else {
                    tracing::warn!(session_id = %self.id, "RDP client did not confirm shutdown in time");
                }
            }
            None => {}
        }
        self.taps.lock().unwrap().clear();
        if let Some(recording) = self.recording.lock().unwrap().take() {
            recording.detach("session_closed");
        }
        if let Some(capture) = self.capture.lock().unwrap().take() {
            self.record_memory_event("capture", "capture_stop", "capture closed");
            capture.finish();
        }
    }

    /// The legacy `publicSession` shape.
    pub fn public(&self) -> Value {
        let info = self.info();
        let mut base = json!({
            "sessionId": self.id,
            "type": info.kind,
            "state": info.state,
            "port": info.port,
            "baudrate": info.baudrate,
            "bytesize": info.bytesize,
            "parity": info.parity,
            "stopbits": info.stopbits,
            "lineEnding": info.line_ending,
            "flowControl": info.flow_control,
            "startedAt": info.started_at,
            "lastError": info.last_error,
            "boardId": info.board_id,
        });
        let obj = base.as_object_mut().unwrap();
        // JSON.stringify drops undefined; mirror that for fields a kind never sets.
        for key in [
            "port",
            "baudrate",
            "bytesize",
            "parity",
            "stopbits",
            "lineEnding",
            "flowControl",
        ] {
            if obj.get(key).is_some_and(Value::is_null) {
                obj.remove(key);
            }
        }
        if info.kind == "ssh" {
            obj.insert("host".into(), json!(info.host));
            obj.insert("sshPort".into(), json!(info.remote_port));
            obj.insert("username".into(), json!(info.username));
            obj.insert("command".into(), json!(info.command));
            obj.insert(
                "fileTransferReady".into(),
                json!(info.file_transfer_ready.unwrap_or(false)),
            );
        }
        if info.kind == "adb" {
            obj.insert("host".into(), json!(info.host));
            obj.insert("adbSerial".into(), json!(info.host));
            obj.insert("command".into(), json!(info.command));
        }
        if info.kind == "telnet" {
            obj.insert("host".into(), json!(info.host));
            obj.insert("sshPort".into(), json!(info.remote_port));
            obj.insert("username".into(), json!(info.username));
            obj.insert("command".into(), json!(info.command));
        }
        if info.kind == "rdp" {
            obj.insert("host".into(), json!(info.host));
            obj.insert("rdpPort".into(), json!(info.remote_port));
            obj.insert("sshPort".into(), json!(info.remote_port));
            obj.insert("username".into(), json!(info.username));
        }
        if matches!(info.kind.as_str(), "local" | "agent") {
            obj.insert("shell".into(), json!(info.shell));
            obj.insert("cwd".into(), json!(info.cwd));
            if let Some(run_id) = &info.agent_run_id {
                obj.insert("agentRunId".into(), json!(run_id));
            }
            if let Some(label) = &info.label {
                obj.insert("label".into(), json!(label));
            }
            for key in ["boardId", "shell", "cwd", "agentRunId", "label"] {
                if obj.get(key).is_some_and(Value::is_null) {
                    obj.remove(key);
                }
            }
        }
        base
    }
}

pub fn strip_ansi_sgr(text: &str) -> String {
    static RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap());
    RE.replace_all(text, "").into_owned()
}

/// Split on `\r\n`, `\r` or `\n` (JS `split(/\r\n|\r|\n/)`).
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                lines.push(&text[start..i]);
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 1;
                }
                start = i + 1;
            }
            b'\n' => {
                lines.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    lines.push(&text[start..]);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_matches_js() {
        assert_eq!(split_lines("a\r\nb\rc\nd"), vec!["a", "b", "c", "d"]);
        assert_eq!(split_lines(""), vec![""]);
        assert_eq!(split_lines("a\n"), vec!["a", ""]);
    }

    #[tokio::test]
    async fn ingest_fans_out_and_sequences() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let session = Session::new(
            "s1".into(),
            SessionInfo {
                kind: "serial".into(),
                state: "connecting".into(),
                ..Default::default()
            },
            bus,
            None,
            None,
        );
        let (_tap, mut tap_rx) = session.tap();
        session.ingest(b"hello");
        session.ingest(b" world");
        assert_eq!(tap_rx.recv().await.unwrap(), Bytes::from_static(b"hello"));
        let mut seqs = Vec::new();
        let mut states = Vec::new();
        for _ in 0..3 {
            match rx.recv().await.unwrap() {
                crate::bus::BusEvent::Data { sequence, .. } => seqs.push(sequence),
                crate::bus::BusEvent::Json(v) => states.push(v["state"].clone()),
                crate::bus::BusEvent::RdpFrame { .. } => {}
            }
        }
        assert_eq!(seqs, vec![1, 2]);
        assert_eq!(states, vec![json!("connected")]);
        let (total, tail) = session.log_snapshot();
        assert_eq!(session.log_total(), total);
        assert_eq!(total, 11);
        assert_eq!(tail, b"hello world");
    }

    #[test]
    fn explicit_ready_sessions_stay_connecting_through_prompts() {
        let session = Session::new(
            "ssh1".into(),
            SessionInfo {
                kind: "ssh".into(),
                state: "connecting".into(),
                ..Default::default()
            },
            EventBus::default(),
            None,
            None,
        );
        session.require_explicit_ready();
        session.ingest(b"login as: ");
        assert_eq!(session.state(), "connecting");
        session.set_state("connected", None);
        assert_eq!(session.state(), "connected");
    }

    #[test]
    fn log_tail_is_bounded() {
        let session = Session::new(
            "s".into(),
            SessionInfo::default(),
            EventBus::default(),
            None,
            None,
        );
        let chunk = vec![b'x'; 1024 * 1024];
        for _ in 0..12 {
            session.ingest(&chunk);
        }
        let (total, tail) = session.log_snapshot();
        assert_eq!(total, 12 * 1024 * 1024);
        assert_eq!(tail.len(), LOG_TAIL_CAPACITY);
    }

    #[test]
    fn public_shape_for_serial() {
        let session = Session::new(
            "s".into(),
            SessionInfo {
                kind: "serial".into(),
                state: "connected".into(),
                port: Some("/dev/ttyUSB0".into()),
                baudrate: Some(115200),
                ..Default::default()
            },
            EventBus::default(),
            None,
            None,
        );
        let public = session.public();
        assert_eq!(public["port"], "/dev/ttyUSB0");
        assert!(public.get("host").is_none());
        assert_eq!(public["lastError"], "");
    }
}
