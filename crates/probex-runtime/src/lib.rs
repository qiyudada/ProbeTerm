//! ProbeTerm runtime: the single business entry point (`ProbeXService`).
//!
//! Tauri commands, the HTTP/WS compatibility API, the MCP server and the CLI
//! all call into this service; none of them talks to a device directly.
//! Collaborators that live in other crates (storage, analysis) are injected
//! through [`Hooks`], so this crate stays a thin, testable orchestrator.

pub mod agent;
pub mod agent_runs;
pub mod audit;
pub mod bus;
pub mod capture;
pub mod ids;
pub mod local_pty;
pub mod recording;
pub mod session;
pub mod tasks;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use probex_device::serial::{SerialEvent, SerialLink, SerialOptions};
use probex_domain::{Actor, ErrorCode, ProbeXError};
use probex_storage::work_memory::{BoardRequest, SearchQuery};
use probex_storage::{BoardProfile, WorkMemory};
use serde_json::{json, Map, Value};

pub use agent::{Approvals, Attachment};
pub use audit::AuditSink;
pub use bus::{BusEvent, EventBus};
pub use capture::{CaptureBackend, CaptureHandle, RawFileBackend};
pub use recording::Recording;
pub use session::{FailureMatcher, RemoteTransport, Session, SessionInfo, Transport};
pub use tasks::{AgentTasks, McpLauncher};

pub const DEFAULT_RECORDING_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const MIN_RECORDING_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_RECORDING_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Unified live-session limit. MCP attachments share existing sessions and do
/// not consume another slot.
pub const MAX_LIVE_SESSIONS: usize = 20;
pub const SESSION_CAPACITY_WARNING: usize = 16;

/// Directories the service works in.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Writable per-user data (profile, token, mcp configs, sessions).
    pub user_data_dir: PathBuf,
    /// Project root (where `.mcp.json` goes); the cwd for external agents.
    pub project_dir: PathBuf,
    /// Runtime artifacts (`captures/`, `logs/`, `reports/`, ...).
    pub output_dir: PathBuf,
    pub api_token: String,
}

pub type CaptureFactory = Arc<
    dyn Fn(&str, &str, &Value) -> std::io::Result<(PathBuf, PathBuf, Box<dyn CaptureBackend>)>
        + Send
        + Sync,
>;

/// Callback receiving a Recent-session entry.
pub type RecentHook = Arc<dyn Fn(&Value) + Send + Sync>;

/// Collaborators injected by the composition root.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Record a connection in the Recent list (`addRecentSession`).
    pub recent_add: Option<RecentHook>,
    /// Drop a connection from the Recent list (`removeRecentSession`).
    pub recent_remove: Option<RecentHook>,
    /// Live failure-pattern matcher.
    pub failure_matcher: Option<FailureMatcher>,
    /// Build the capture backend for a session: `(session_id, kind, meta)`
    /// returns `(capture_dir, raw_path, backend)`.
    pub capture_factory: Option<CaptureFactory>,
    pub audit: Option<AuditSink>,
    /// How external agents launch our MCP server.
    pub mcp_launcher: Option<McpLauncher>,
}

struct Inner {
    config: CoreConfig,
    hooks: Hooks,
    bus: EventBus,
    sessions: RwLock<Vec<Arc<Session>>>,
    recordings: Mutex<Vec<Arc<Recording>>>,
    contexts: Mutex<Vec<(String, Value)>>,
    approvals: Approvals,
    attachments: Mutex<Vec<Attachment>>,
    /// Serialises the check-and-take step for exclusive port writers between
    /// external attachments and in-app agent tasks. The attachment list lock
    /// alone cannot cover validation followed by insertion.
    writer_admission: Mutex<()>,
    agents: AgentTasks,
    agent_runs: Mutex<Vec<agent_runs::AgentRun>>,
    endpoint: RwLock<String>,
    memory: Option<WorkMemory>,
    session_reservations: AtomicUsize,
}

/// Cheap to clone; all state is shared.
#[derive(Clone)]
pub struct ProbeXService {
    inner: Arc<Inner>,
}

/// Who presented a token.
#[derive(Debug, Clone)]
pub enum Caller {
    Master,
    Attachment(Box<Attachment>),
    Anonymous,
}

/// Reservation for one live-session slot. Dropping it releases the slot; a
/// successful connect immediately contributes its registered session instead.
pub struct SessionAdmission {
    inner: Arc<Inner>,
}

impl Drop for SessionAdmission {
    fn drop(&mut self) {
        self.inner
            .session_reservations
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl ProbeXService {
    pub fn new(config: CoreConfig, hooks: Hooks) -> Self {
        let _ = std::fs::create_dir_all(&config.user_data_dir);
        let memory = WorkMemory::open(
            config
                .user_data_dir
                .join(probex_storage::work_memory::WORK_MEMORY_DIR_NAME),
        )
        .map_err(|error| {
            tracing::warn!("work memory disabled: {error}");
            error
        })
        .ok();
        Self {
            inner: Arc::new(Inner {
                config,
                hooks,
                bus: EventBus::default(),
                sessions: RwLock::new(Vec::new()),
                recordings: Mutex::new(Vec::new()),
                contexts: Mutex::new(Vec::new()),
                approvals: Approvals::default(),
                attachments: Mutex::new(Vec::new()),
                writer_admission: Mutex::new(()),
                agents: AgentTasks::default(),
                agent_runs: Mutex::new(Vec::new()),
                endpoint: RwLock::new(String::new()),
                memory,
                session_reservations: AtomicUsize::new(0),
            }),
        }
    }

    pub fn config(&self) -> &CoreConfig {
        &self.inner.config
    }

    pub fn hooks(&self) -> &Hooks {
        &self.inner.hooks
    }

    pub fn bus(&self) -> &EventBus {
        &self.inner.bus
    }

    pub fn approvals(&self) -> &Approvals {
        &self.inner.approvals
    }

    pub fn agents(&self) -> &AgentTasks {
        &self.inner.agents
    }

    pub fn set_endpoint(&self, endpoint: String) {
        *self.inner.endpoint.write().unwrap() = endpoint;
    }

    pub fn endpoint(&self) -> String {
        self.inner.endpoint.read().unwrap().clone()
    }

    pub fn memory(&self) -> Option<&WorkMemory> {
        self.inner.memory.as_ref()
    }

    pub fn memory_pointer(&self, session: &Session) -> Value {
        self.memory_pointer_for(session, true)
    }

    /// Work Memory orientation for an Agent. `allow_file` is true only for a
    /// local caller: remote/tunnel attachments cannot read this machine's
    /// files and must use `work_memory_search/context/day`.
    pub fn memory_pointer_for(&self, session: &Session, allow_file: bool) -> Value {
        let Some(memory) = &self.inner.memory else {
            return Value::Null;
        };
        let Some(board_id) = session.memory_board_id() else {
            return Value::Null;
        };
        let Ok(mut info) = memory.info(&board_id) else {
            return Value::Null;
        };
        let mut pointer = json!({
            "boardId": info["boardId"],
            "name": info["name"],
            "since": info["since"],
            "days": info["days"],
            "eventsToday": info["eventsToday"],
            "resets24h": info["resets24h"],
            "crashes24h": info["crashes24h"],
            "mode": "tools",
            "searchTool": "work_memory_search",
            "contextTool": "work_memory_context",
            "dayTextTool": "work_memory_day",
        });
        if allow_file {
            memory.attach_grep_pointer(&board_id, &mut info);
            pointer["mode"] = json!("grep");
            for key in [
                "todayDate",
                "todayFile",
                "olderDaysHint",
                "lineFormat",
                "grepHint",
                "grepPointer",
            ] {
                pointer[key] = info[key].clone();
            }
        }
        pointer
    }

    pub fn memory_boards(&self) -> Result<Value, ProbeXError> {
        let memory = self
            .inner
            .memory
            .as_ref()
            .ok_or_else(|| ProbeXError::app("Work Memory is unavailable"))?;
        Ok(json!({
            "boards": memory.list_boards(),
            "status": memory.status(),
        }))
    }

    pub fn memory_info(&self, board_id: &str) -> Result<Value, ProbeXError> {
        self.inner
            .memory
            .as_ref()
            .ok_or_else(|| ProbeXError::app("Work Memory is unavailable"))?
            .info(board_id)
    }

    pub fn memory_search(&self, query: SearchQuery) -> Result<Value, ProbeXError> {
        let memory = self
            .inner
            .memory
            .as_ref()
            .ok_or_else(|| ProbeXError::app("Work Memory is unavailable"))?;
        let matches = memory.search(query)?;
        Ok(json!({ "matches": matches }))
    }

    pub fn memory_context(
        &self,
        event_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Value, ProbeXError> {
        self.inner
            .memory
            .as_ref()
            .ok_or_else(|| ProbeXError::app("Work Memory is unavailable"))?
            .context(event_id, before, after)
    }

    pub fn memory_board(&self, board_id: &str) -> Result<BoardProfile, ProbeXError> {
        self.inner
            .memory
            .as_ref()
            .and_then(|memory| memory.board(board_id))
            .ok_or_else(|| ProbeXError::not_found(format!("Unknown board: {board_id}")))
    }

    pub fn audit(
        &self,
        actor: &Actor,
        action: &str,
        session_id: Option<&str>,
        args: Value,
        result: &str,
    ) {
        if let Some(audit) = &self.inner.hooks.audit {
            audit.record(
                actor,
                action,
                session_id,
                probex_domain::redact_args(&args),
                result.to_string(),
            );
        }
    }

    pub fn session_capacity(&self) -> Value {
        let active = self.sessions().len();
        let reserved = self.inner.session_reservations.load(Ordering::SeqCst);
        json!({
            "active": active,
            "reserved": reserved,
            "limit": MAX_LIVE_SESSIONS,
            "warningAt": SESSION_CAPACITY_WARNING,
            "nearLimit": active + reserved >= SESSION_CAPACITY_WARNING,
            "full": active + reserved >= MAX_LIVE_SESSIONS,
        })
    }

    /// Reserve one live-session slot until the returned guard drops. Holding
    /// the guard across the hardware-open call makes the 20-session limit
    /// atomic even when connect requests arrive together.
    pub fn admit_session(&self) -> Result<SessionAdmission, ProbeXError> {
        loop {
            let reserved = self.inner.session_reservations.load(Ordering::SeqCst);
            let active = self.sessions().len();
            if active + reserved >= MAX_LIVE_SESSIONS {
                return Err(ProbeXError::new(
                    ErrorCode::SessionBusy,
                    format!(
                        "The live-session limit is {MAX_LIVE_SESSIONS}; {active} sessions are open{}. Close a session before opening another.",
                        if reserved > 0 {
                            format!(" and {reserved} more are connecting")
                        } else {
                            String::new()
                        }
                    ),
                )
                .with_details(json!({
                    "code": "SESSION_LIMIT_REACHED",
                    "activeSessions": active,
                    "reservedSessions": reserved,
                    "limit": MAX_LIVE_SESSIONS,
                })));
            }
            if self
                .inner
                .session_reservations
                .compare_exchange(reserved, reserved + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(SessionAdmission {
                    inner: self.inner.clone(),
                });
            }
        }
    }

    /// Compatibility helper for callers that only need a synchronous check.
    /// Connection routes use [`Self::admit_session`] and hold its guard instead.
    pub fn ensure_session_capacity(&self) -> Result<(), ProbeXError> {
        self.admit_session().map(|_admission| ())
    }

    // ── Authorization ────────────────────────────────────────────────────

    pub fn authorize(&self, presented: Option<&str>) -> Caller {
        let Some(presented) = presented.filter(|p| !p.is_empty()) else {
            return Caller::Anonymous;
        };
        if constant_time_eq(self.inner.config.api_token.as_bytes(), presented.as_bytes()) {
            return Caller::Master;
        }
        self.prune_expired_attachments();
        let attachments = self.inner.attachments.lock().unwrap();
        attachments
            .iter()
            .find(|a| constant_time_eq(a.token.as_bytes(), presented.as_bytes()))
            .cloned()
            .map(|a| Caller::Attachment(Box::new(a)))
            .unwrap_or(Caller::Anonymous)
    }

    // ── Sessions ─────────────────────────────────────────────────────────

    pub fn sessions(&self) -> Vec<Arc<Session>> {
        self.inner.sessions.read().unwrap().clone()
    }

    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        self.inner
            .sessions
            .read()
            .unwrap()
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    pub fn session_or_err(&self, id: &str) -> Result<Arc<Session>, ProbeXError> {
        self.session(id).ok_or_else(|| {
            ProbeXError::new(
                ErrorCode::SessionNotFound,
                format!("Session not found: {id}"),
            )
        })
    }

    pub fn new_session(&self, info: SessionInfo) -> Arc<Session> {
        self.new_session_prefixed("sess", info)
    }

    /// Session ids keep their legacy per-kind prefix (`sess_`, `ssh_`, `tel_`).
    pub fn new_session_prefixed(&self, prefix: &str, mut info: SessionInfo) -> Arc<Session> {
        let id = ids::new_id(prefix);
        let is_local = matches!(info.kind.as_str(), "local" | "agent");
        if is_local {
            // Local shells and agent tabs are not hardware boards: they must
            // not create Work Memory boards or capture bundles.
            info.board_id = None;
        } else if let Some(memory) = &self.inner.memory {
            let endpoint = info
                .port
                .clone()
                .filter(|value| !value.is_empty())
                .or_else(|| info.host.clone().filter(|value| !value.is_empty()))
                .unwrap_or_else(|| id.clone());
            let board = memory.resolve_board(BoardRequest {
                explicit_id: info.board_id.clone(),
                name: info.module_hint.clone().trim().to_string().into(),
                kind: info.kind.clone(),
                endpoint: endpoint.clone(),
                host: info.host.clone(),
                ..Default::default()
            });
            info.board_id = Some(board.id);
        }
        Session::new_with_memory(
            id,
            info,
            self.inner.bus.clone(),
            self.inner.hooks.failure_matcher.clone(),
            self.inner.hooks.audit.clone(),
            self.inner.memory.clone(),
        )
    }

    /// Register a session and announce its state.
    pub fn register_session(&self, session: Arc<Session>) {
        self.inner.sessions.write().unwrap().push(session.clone());
        self.inner.bus.publish(json!({
            "type": "session.state",
            "sessionId": session.id,
            "state": session.state(),
        }));
    }

    /// Attach the lossless capture writer to a session.
    pub fn start_capture(&self, session: &Arc<Session>, meta: &Value) {
        let Some(factory) = &self.inner.hooks.capture_factory else {
            return;
        };
        match factory(&session.id, &session.kind(), meta) {
            Ok((dir, raw, backend)) => {
                let bus = self.inner.bus.clone();
                let sid = session.id.clone();
                session.set_capture(CaptureHandle::start(dir, raw, backend, move |message| {
                    bus.publish(
                        json!({ "type": "session.stderr", "sessionId": sid, "message": message }),
                    );
                }));
                session.record_memory_event("capture", "capture_start", "capture started");
            }
            Err(err) => session.notice(&format!("Capture disabled: {err}")),
        }
    }

    pub fn recent_add(&self, entry: &Value) {
        if let Some(hook) = &self.inner.hooks.recent_add {
            hook(entry);
        }
    }

    /// `POST /api/serial/connect`
    pub fn connect_serial(&self, body: &Value) -> Result<Value, ProbeXError> {
        let port = required_string(body.get("port"), "port")?;
        let baudrate = number_or(body.get("baudrate"), 115_200.0) as u32;
        let bytesize = number_or(body.get("bytesize"), 8.0) as u8;
        let parity = match body.get("parity") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => "N".into(),
        };
        let stopbits = number_or(body.get("stopbits"), 1.0);
        let line_ending = probex_device::serial::normalize_line_ending(
            body.get("lineEnding")
                .and_then(Value::as_str)
                .unwrap_or("crlf"),
        );
        let flag = |key: &str| body.get(key) == Some(&Value::Bool(true));
        let tri = |key: &str| body.get(key).and_then(Value::as_bool);
        let flow_control = json!({ "xonxoff": flag("xonxoff"), "rtscts": flag("rtscts"), "dsrdtr": flag("dsrdtr") });

        let session = self.new_session(SessionInfo {
            kind: "serial".into(),
            state: "connecting".into(),
            port: Some(port.clone()),
            baudrate: Some(baudrate),
            bytesize: Some(bytesize),
            parity: Some(parity.clone()),
            stopbits: Some(stopbits),
            line_ending: Some(line_ending.into()),
            flow_control: Some(flow_control.clone()),
            started_at: ids::now_iso(),
            ..Default::default()
        });

        let options = SerialOptions {
            port: port.clone(),
            baudrate,
            bytesize,
            parity: parity.clone(),
            stopbits: stopbits as f32,
            xonxoff: flag("xonxoff"),
            rtscts: flag("rtscts"),
            dsrdtr: flag("dsrdtr"),
            dtr: tri("dtr"),
            rts: tri("rts"),
        };
        let weak = Arc::downgrade(&session);
        let link = SerialLink::open(
            options,
            Box::new(move |event| {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                match event {
                    SerialEvent::Data(bytes) => session.ingest(&bytes),
                    SerialEvent::Notice(message) => session.notice(&format!("{message}\n")),
                    SerialEvent::Closed { code, message } => {
                        if !message.is_empty() {
                            session.notice(&format!("{message}\n"));
                        }
                        let state = if code == 0 { "closed" } else { "failed" };
                        let mut extra = Map::new();
                        extra.insert("code".into(), json!(code));
                        extra.insert("message".into(), json!(session.info().last_error));
                        session.update_info(|info| info.exit_code = Some(code));
                        session.set_state(state, Some(extra));
                    }
                }
            }),
        )?;
        self.start_capture(
            &session,
            &json!({ "type": "serial", "port": port, "baudrate": baudrate, "sessionId": session.id }),
        );
        session.set_transport(Transport::Serial(link));
        session.update_info(|info| info.state = "connected".into());
        self.register_session(session.clone());
        self.adopt_recording(&session);
        self.audit(
            &Actor::Ui,
            "session.open",
            Some(&session.id),
            json!({ "type": "serial", "port": port, "baudrate": baudrate }),
            "ok",
        );
        self.recent_add(&json!({
            "type": "serial",
            "port": port,
            "baudrate": baudrate,
            "bytesize": bytesize,
            "parity": parity,
            "stopbits": json_number(stopbits),
            "lineEnding": line_ending,
            "flowControl": flow_control,
            "lastSessionId": session.id,
        }));
        Ok(session.public())
    }

    /// `POST /api/local/connect` — open a local shell in a real PTY.
    pub fn connect_local(&self, body: &Value) -> Result<Value, ProbeXError> {
        let shell = body
            .get("shell")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let command = local_pty::shell_command(&shell)?;
        let cwd = body
            .get("cwd")
            .and_then(Value::as_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let cols = body
            .get("cols")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(1, 1000) as u16;
        let rows = body
            .get("rows")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 1000) as u16;
        let label = body
            .get("label")
            .and_then(Value::as_str)
            .map(|value| value.trim().chars().take(80).collect::<String>())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                let name = PathBuf::from(&command.program)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("shell")
                    .to_string();
                format!("Local · {name}")
            });

        let session = self.new_session_prefixed(
            "loc",
            SessionInfo {
                kind: "local".into(),
                state: "connecting".into(),
                shell: Some(command.program.clone()),
                cwd: cwd.clone(),
                label: Some(label.clone()),
                started_at: ids::now_iso(),
                ..Default::default()
            },
        );
        let pty = local_pty::LocalPty::spawn(
            session.clone(),
            local_pty::LocalPtyOptions {
                command: command.clone(),
                args: Vec::new(),
                cwd: cwd.clone(),
                cols,
                rows,
                env: Vec::new(),
            },
            None,
        )?;
        session.set_transport(Transport::Local(pty));
        session.set_state("connected", None);
        self.register_session(session.clone());
        self.audit(
            &Actor::Ui,
            "session.open",
            Some(&session.id),
            json!({
                "type": "local",
                "shell": command.program,
                "cwd": cwd,
                "label": label,
            }),
            "ok",
        );
        Ok(session.public())
    }

    /// `POST /api/agent/launch` — run a coding agent CLI in a local PTY tab,
    /// bound to the target board(s) through a scoped MCP attachment.
    pub fn launch_agent(&self, body: &Value) -> Result<Value, ProbeXError> {
        let cli = body
            .get("cli")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("claude")
            .to_ascii_lowercase();
        let mut target_ids = Vec::new();
        if let Some(id) = body
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            target_ids.push(id.to_string());
        }
        if let Some(extra) = body.get("sessionIds").and_then(Value::as_array) {
            for id in extra.iter().filter_map(Value::as_str).map(str::trim) {
                if !id.is_empty() && !target_ids.iter().any(|existing| existing == id) {
                    target_ids.push(id.to_string());
                }
            }
        }
        if target_ids.is_empty() {
            return Err(ProbeXError::bad_request(
                "sessionId is required: choose a connected serial board for this agent",
            ));
        }
        let targets = self.serial_attach_targets(&target_ids)?;
        let first = &targets[0];
        let port_label = first
            .info()
            .port
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| first.id.clone());
        let cli_name = match cli.as_str() {
            "claude" => "Claude Code".to_string(),
            "codex" => "Codex".to_string(),
            "custom" => "Agent".to_string(),
            other => other.to_string(),
        };
        let short_port = port_label.strip_prefix("/dev/").unwrap_or(&port_label);
        let label = body
            .get("label")
            .and_then(Value::as_str)
            .map(|value| value.trim().chars().take(80).collect::<String>())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("{cli_name} · {short_port}"));
        let mode = if body.get("mode").and_then(Value::as_str) == Some("write") {
            "write"
        } else {
            "read"
        };
        let ttl = agent::clamp_int(
            body.get("ttlMinutes").unwrap_or(&Value::String("x".into())),
            agent::ATTACH_MIN_TTL_MIN,
            agent::ATTACH_MAX_TTL_MIN,
            agent::ATTACH_DEFAULT_TTL_MIN,
        );
        let approval_policy =
            agent::parse_approval_policy(body.get("approvalPolicy").and_then(Value::as_str))
                .to_string();
        let memory_access = body.get("memoryAccess") != Some(&Value::Bool(false));
        let cwd = body
            .get("cwd")
            .and_then(Value::as_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let attached = self.attach(&json!({
            "sessionId": target_ids[0],
            "sessionIds": target_ids,
            "mode": mode,
            "label": label,
            "ttlMinutes": ttl,
            "memoryAccess": memory_access,
            "approvalPolicy": approval_policy,
        }))?;
        let attach_id = attached["attachment"]["attachId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let config_path = attached["configPath"].as_str().map(PathBuf::from);
        let mcp_url = attached["links"]["mcpUrl"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let Some(attachment) = self.attachment(&attach_id) else {
            return Err(ProbeXError::app(
                "Agent attachment disappeared immediately after creation",
            ));
        };
        let board_ids = attachment.memory_board_ids.clone();

        let extra_args: Vec<String> = body
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let command_override = body
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let resolved = if let Some(command) = command_override {
            match local_pty::resolve_command(command) {
                Ok(command) => command,
                Err(error) => {
                    self.remove_attachment(&attach_id, "launch_failed");
                    return Err(error);
                }
            }
        } else if cli == "custom" {
            self.remove_attachment(&attach_id, "launch_failed");
            return Err(ProbeXError::bad_request(
                "custom agents require a command (for example: gemini or an absolute path)",
            ));
        } else {
            match local_pty::resolve_command(&cli) {
                Ok(command) => command,
                Err(error) => {
                    self.remove_attachment(&attach_id, "launch_failed");
                    return Err(error);
                }
            }
        };

        let mut args = Vec::new();
        let mut env = Vec::new();
        if !mcp_url.is_empty() {
            env.push(("PROBEX_MCP_URL".to_string(), mcp_url.clone()));
        }
        if let Some(path) = &config_path {
            env.push(("PROBEX_MCP_CONFIG".to_string(), path.display().to_string()));
        }
        match cli.as_str() {
            "claude" => {
                if let Some(path) = &config_path {
                    args.push("--mcp-config".into());
                    args.push(path.display().to_string());
                }
                args.extend(extra_args);
            }
            "codex" => {
                if !mcp_url.is_empty() {
                    args.push("-c".into());
                    args.push(format!(
                        "mcp_servers.probeterm.url={}",
                        serde_json::to_string(&mcp_url).unwrap_or_else(|_| "\"\"".into())
                    ));
                }
                args.extend(extra_args);
            }
            _ => {
                args.extend(extra_args);
            }
        }

        let run_id = ids::new_id("run");
        let cols = body
            .get("cols")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(1, 1000) as u16;
        let rows = body
            .get("rows")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 1000) as u16;
        let pty_session = self.new_session_prefixed(
            "agt",
            SessionInfo {
                kind: "agent".into(),
                state: "connecting".into(),
                shell: Some(resolved.program.clone()),
                cwd: cwd.clone(),
                agent_run_id: Some(run_id.clone()),
                label: Some(label.clone()),
                started_at: ids::now_iso(),
                ..Default::default()
            },
        );
        env.push(("PROBEX_AGENT_RUN_ID".to_string(), run_id.clone()));
        // Register the run before spawning so an instantly-exiting CLI still
        // has a stable record for the exit callback to update.
        let run = agent_runs::AgentRun {
            run_id: run_id.clone(),
            cli: cli.clone(),
            label: label.clone(),
            pty_session_id: pty_session.id.clone(),
            attach_id: attach_id.clone(),
            target_session_ids: target_ids.clone(),
            board_ids: board_ids.clone(),
            cwd: cwd.clone(),
            command: resolved.program.clone(),
            state: "starting".into(),
            created_at: ids::now_iso(),
            exit_code: None,
        };
        self.inner.agent_runs.lock().unwrap().push(run.clone());
        let service = self.clone();
        let run_for_exit = run_id.clone();
        let attach_for_exit = attach_id.clone();
        let on_exit: local_pty::OnExit = Box::new(move |code, _signal| {
            service.finish_agent_run(&run_for_exit, code);
            service.remove_attachment(&attach_for_exit, "agent_exited");
        });
        let pty = match local_pty::LocalPty::spawn(
            pty_session.clone(),
            local_pty::LocalPtyOptions {
                command: resolved.clone(),
                args,
                cwd: cwd.clone(),
                cols,
                rows,
                env,
            },
            Some(on_exit),
        ) {
            Ok(pty) => pty,
            Err(error) => {
                self.inner
                    .agent_runs
                    .lock()
                    .unwrap()
                    .retain(|item| item.run_id != run_id);
                self.remove_attachment(&attach_id, "launch_failed");
                return Err(error);
            }
        };
        pty_session.set_transport(Transport::Local(pty));
        pty_session.set_state("connected", None);
        self.register_session(pty_session.clone());
        let attachment_alive = self.attachment(&attach_id).is_some();
        let session_state = pty_session.state();
        let state = if !attachment_alive
            || matches!(session_state.as_str(), "closed" | "failed" | "disconnected")
        {
            "exited"
        } else {
            "running"
        };
        let run = {
            let mut runs = self.inner.agent_runs.lock().unwrap();
            let entry = runs
                .iter_mut()
                .find(|item| item.run_id == run_id)
                .expect("agent run registered before spawn");
            if entry.state == "starting" {
                entry.state = state.to_string();
            }
            entry.clone()
        };
        if state == "exited" && matches!(pty_session.state().as_str(), "connected" | "connecting") {
            pty_session.update_info(|info| info.exit_code = run.exit_code);
            pty_session.set_state(
                if run.exit_code == Some(0) {
                    "closed"
                } else {
                    "failed"
                },
                None,
            );
        }
        self.audit(
            &Actor::Ui,
            "agent.launch",
            Some(&pty_session.id),
            json!({
                "runId": run_id,
                "cli": cli,
                "targetSessionIds": target_ids,
                "boardIds": board_ids,
                "mode": mode,
                "approvalPolicy": approval_policy,
                "cwd": cwd,
            }),
            "ok",
        );
        self.inner.bus.publish(json!({
            "type": "agent.run.started",
            "runId": run_id,
            "cli": cli,
            "label": label,
            "ptySessionId": pty_session.id,
            "attachmentId": attach_id,
            "targetSessionIds": target_ids,
            "boardIds": board_ids,
        }));
        Ok(json!({
            "ok": true,
            "run": run.public(),
            "session": pty_session.public(),
            "attachment": attachment.public(),
            "mcpUrl": mcp_url,
        }))
    }

    pub fn agent_runs(&self) -> Vec<agent_runs::AgentRun> {
        self.inner.agent_runs.lock().unwrap().clone()
    }

    pub fn stop_agent_run(&self, run_id: &str) -> Result<Value, ProbeXError> {
        let run = self
            .inner
            .agent_runs
            .lock()
            .unwrap()
            .iter()
            .find(|run| run.run_id == run_id)
            .cloned()
            .ok_or_else(|| ProbeXError::not_found(format!("Unknown agent run: {run_id}")))?;
        if let Some(session) = self.session(&run.pty_session_id) {
            self.remove_session(&session, "agent_stopped");
        }
        self.inner
            .agent_runs
            .lock()
            .unwrap()
            .retain(|item| item.run_id != run_id);
        self.remove_attachment(&run.attach_id, "agent_stopped");
        self.audit(
            &Actor::Ui,
            "agent.stop",
            Some(&run.pty_session_id),
            json!({ "runId": run_id }),
            "ok",
        );
        self.inner.bus.publish(json!({
            "type": "agent.run.stopped",
            "runId": run_id,
            "ptySessionId": run.pty_session_id,
        }));
        Ok(json!({ "ok": true, "runId": run_id }))
    }

    fn finish_agent_run(&self, run_id: &str, exit_code: Option<i32>) {
        let finished = {
            let mut runs = self.inner.agent_runs.lock().unwrap();
            if let Some(run) = runs.iter_mut().find(|run| run.run_id == run_id) {
                run.exit_code = exit_code;
                run.state = if exit_code == Some(0) {
                    "exited".into()
                } else {
                    "failed".into()
                };
                Some(run.clone())
            } else {
                None
            }
        };
        if let Some(run) = finished {
            self.inner.bus.publish(json!({
                "type": "agent.run.finished",
                "runId": run.run_id,
                "ptySessionId": run.pty_session_id,
                "state": run.state,
                "exitCode": run.exit_code,
            }));
        }
    }

    fn take_agent_runs_for_pty(&self, pty_session_id: &str) -> Vec<agent_runs::AgentRun> {
        let mut runs = self.inner.agent_runs.lock().unwrap();
        let mut removed = Vec::new();
        runs.retain(|run| {
            if run.pty_session_id == pty_session_id {
                removed.push(run.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    /// `POST /api/<kind>/:id/disconnect` — stop, forget, revoke.
    pub fn disconnect(&self, session_id: &str) -> Result<(), ProbeXError> {
        let session = self.session_or_err(session_id)?;
        self.remove_session(&session, "session_closed");
        Ok(())
    }

    // ── Recordings ───────────────────────────────────────────────────────

    pub fn recordings(&self) -> Vec<Value> {
        let list = self.inner.recordings.lock().unwrap().clone();
        list.iter().map(|r| self.recording_snapshot(r)).collect()
    }

    /// A recording still bound to a session whose port has failed is waiting
    /// for the device, not recording.
    fn recording_snapshot(&self, recording: &Recording) -> Value {
        let mut snapshot = recording.snapshot();
        if snapshot["state"] == "recording" {
            let live = recording
                .session_id()
                .and_then(|sid| self.session(&sid))
                .is_some_and(|s| s.state() == "connected" || s.state() == "connecting");
            if !live {
                snapshot["state"] = json!("waiting");
            }
        }
        snapshot
    }

    /// Start a recording with the default file-size ceiling.
    pub fn start_recording(&self, session_id: &str) -> Result<Value, ProbeXError> {
        self.start_recording_with_limit(session_id, None)
    }

    /// Start recording everything the session receives from now on.
    /// Idempotent per session: a second call returns the running recording.
    /// The size ceiling is fixed when the recording starts.
    pub fn start_recording_with_limit(
        &self,
        session_id: &str,
        max_bytes: Option<u64>,
    ) -> Result<Value, ProbeXError> {
        let session = self.session_or_err(session_id)?;
        if let Some(existing) = session.recording().filter(|r| !r.is_stopped()) {
            return Ok(existing.snapshot());
        }
        let info = session.info();
        let port = info
            .port
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| session.id.clone());
        let dir = self
            .inner
            .config
            .output_dir
            .join("captures")
            .join("recordings");
        let stem = recording::default_file_stem(&port, &chrono::Local::now().naive_local());
        let mut bundle = dir.join(&stem);
        let mut n = 2;
        while bundle.exists() {
            bundle = dir.join(format!("{stem}-{n}"));
            n += 1;
        }
        let path = bundle.join(recording::RAW_NAME);
        let id = ids::new_id("rec");
        let bus = self.inner.bus.clone();
        let error_id = id.clone();
        let error_session_id = session.id.clone();
        let max_bytes = max_bytes
            .unwrap_or(DEFAULT_RECORDING_MAX_BYTES)
            .clamp(MIN_RECORDING_MAX_BYTES, MAX_RECORDING_MAX_BYTES);
        let on_limit = {
            let service = self.clone();
            let recording_id = id.clone();
            move || {
                let service = service.clone();
                let recording_id = recording_id.clone();
                // Ingest calls this while holding the session's recording lock.
                // Reap on another thread so it can clear that lock safely.
                std::thread::spawn(move || {
                    let _ = service.stop_recording(&recording_id);
                });
            }
        };
        let recording = Recording::start(
            recording::RecordingOptions {
                id,
                kind: info.kind.clone(),
                port,
                session_id: session.id.clone(),
                path,
                max_bytes,
            },
            move |message| {
                bus.publish(json!({
                    "type": "recording.error",
                    "recordingId": error_id,
                    "sessionId": error_session_id,
                    "message": message,
                }));
            },
            on_limit,
        )
        .map_err(|e| ProbeXError::app(format!("Cannot create recording file: {e}")))?;
        let recording = Arc::new(recording);
        session.set_recording(Some(recording.clone()));
        session.record_memory_event("app", "capture_start", "recording started");
        self.inner
            .recordings
            .lock()
            .unwrap()
            .push(recording.clone());
        let snapshot = recording.snapshot();
        self.audit(
            &Actor::Ui,
            "recording.start",
            Some(&session.id),
            json!({ "path": snapshot["path"] }),
            "ok",
        );
        self.publish_recording(&snapshot);
        Ok(snapshot)
    }

    /// Stop a recording and close its file. Blocks until the file is flushed.
    pub fn stop_recording(&self, recording_id: &str) -> Result<Value, ProbeXError> {
        let recording = {
            let mut list = self.inner.recordings.lock().unwrap();
            let index = list
                .iter()
                .position(|r| r.id == recording_id)
                .ok_or_else(|| {
                    ProbeXError::new(
                        ErrorCode::NotFound,
                        format!("Recording not found: {recording_id}"),
                    )
                })?;
            list.remove(index)
        };
        if let Some(session) = recording.session_id().and_then(|sid| self.session(&sid)) {
            if session
                .recording()
                .is_some_and(|r| Arc::ptr_eq(&r, &recording))
            {
                session.set_recording(None);
            }
        }
        let snapshot = recording.stop();
        if let Some(session) = snapshot["sessionId"]
            .as_str()
            .and_then(|session_id| self.session(session_id))
        {
            session.record_memory_event("app", "capture_stop", "recording stopped");
        }
        self.audit(
            &Actor::Ui,
            "recording.stop",
            snapshot["sessionId"].as_str(),
            json!({ "path": snapshot["path"], "bytes": snapshot["bytes"] }),
            "ok",
        );
        self.publish_recording(&snapshot);
        Ok(snapshot)
    }

    /// A serial port that comes back (device reset, auto-reconnect) resumes
    /// the recording that was following it, into the same file.
    fn adopt_recording(&self, session: &Arc<Session>) {
        let Some(port) = session.info().port else {
            return;
        };
        let candidate = self
            .inner
            .recordings
            .lock()
            .unwrap()
            .iter()
            .find(|r| {
                r.kind == "serial"
                    && r.port == port
                    && !r.is_stopped()
                    && r.session_id().is_none_or(|sid| {
                        sid != session.id
                            && self
                                .session(&sid)
                                .is_none_or(|old| old.state() != "connected")
                    })
            })
            .cloned();
        let Some(recording) = candidate else {
            return;
        };
        if let Some(old) = recording.session_id().and_then(|sid| self.session(&sid)) {
            old.set_recording(None);
            recording.detach("session_failed");
        }
        recording.attach(&session.id);
        session.set_recording(Some(recording.clone()));
        self.publish_recording(&self.recording_snapshot(&recording));
    }

    fn publish_recording(&self, snapshot: &Value) {
        let mut payload = snapshot.clone();
        payload["type"] = json!("recording.state");
        payload["sessionType"] = snapshot["type"].clone();
        self.inner.bus.publish(payload);
    }

    /// `DELETE /api/sessions/:id` — also removes the Recent entry.
    pub fn delete_session(&self, session_id: &str) -> Value {
        let Some(session) = self.session(session_id) else {
            return json!({ "ok": true, "alreadyGone": true });
        };
        self.remove_session(&session, "session_deleted");
        if let Some(hook) = &self.inner.hooks.recent_remove {
            let info = session.info();
            hook(&json!({
                "type": info.kind,
                "port": info.port,
                "baudrate": info.baudrate,
                "host": info.host,
                "sshPort": if info.kind == "ssh" { json!(info.remote_port) } else { Value::Null },
                "telnetPort": if info.kind == "telnet" { json!(info.remote_port) } else { Value::Null },
                "rdpPort": if info.kind == "rdp" { json!(info.remote_port) } else { Value::Null },
                "username": info.username,
            }));
        }
        json!({ "ok": true })
    }

    fn remove_session(&self, session: &Arc<Session>, reason: &str) {
        let stopping = session.clone();
        // Stopping joins the reader thread; keep that off async workers.
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(move || stopping.stop());
            }
            Err(_) => stopping.stop(),
        }
        self.inner
            .sessions
            .write()
            .unwrap()
            .retain(|s| s.id != session.id);
        self.detach_session_attachments(&session.id, reason);
        for run in self.take_agent_runs_for_pty(&session.id) {
            self.remove_attachment(&run.attach_id, "tab_closed");
            self.inner.bus.publish(json!({
                "type": "agent.run.stopped",
                "runId": run.run_id,
                "ptySessionId": run.pty_session_id,
                "reason": reason,
            }));
        }
        self.inner
            .agents
            .stop_for_session(&session.id, &self.inner.bus, &self.inner.approvals);
        self.audit(
            &Actor::Ui,
            "session.close",
            Some(&session.id),
            json!({ "reason": reason }),
            "ok",
        );
        self.inner.bus.publish(json!({
            "type": "session.state",
            "sessionId": session.id,
            "state": "disconnected",
        }));
    }

    /// Text/hex/raw writes from the UI or the master-token API.
    pub async fn write(
        &self,
        session_id: &str,
        actor: &Actor,
        bytes: Vec<u8>,
    ) -> Result<Value, ProbeXError> {
        let session = self.session_or_err(session_id)?;
        let n = session.write(actor, bytes).await?;
        Ok(json!({ "ok": true, "bytes": n }))
    }

    /// `POST /api/serial/:id/send-script`
    pub async fn send_script(
        &self,
        session_id: &str,
        actor: &Actor,
        body: &Value,
    ) -> Result<Value, ProbeXError> {
        let session = self.session_or_err(session_id)?;
        let line_ending = probex_device::serial::normalize_line_ending(
            body.get("lineEnding")
                .and_then(Value::as_str)
                .unwrap_or("crlf"),
        );
        let delay_ms = match body.get("delayMs").and_then(agent::value_f64) {
            Some(n) if n.is_finite() && n >= 0.0 => n,
            _ => 200.0,
        };
        let lines: Vec<String> = body
            .get("lines")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(agent::value_string)
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if lines.is_empty() {
            return Err(ProbeXError::bad_request(
                "send-script requires non-empty lines array",
            ));
        }
        // One lock for the whole script: another writer cannot slip a frame
        // between two lines of a sequence the user meant to run together.
        let _guard = session.lock_writes().await;
        let mut bytes = 0;
        for (i, line) in lines.iter().enumerate() {
            bytes += session
                .write_locked(
                    actor,
                    probex_device::serial::encode_text_payload(line, line_ending),
                )
                .await?;
            if i + 1 < lines.len() && delay_ms > 0.0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms as u64)).await;
            }
        }
        Ok(json!({
            "ok": true,
            "lines": lines.len(),
            "bytes": bytes,
            "delayMs": json_number(delay_ms),
            "lineEnding": line_ending,
        }))
    }

    // ── Contexts ─────────────────────────────────────────────────────────

    pub fn import_context(&self, kind: String, record: Value, path: Value) -> Value {
        let context_id = ids::new_id("ctx");
        let mut record = record;
        record["contextId"] = json!(context_id);
        self.inner
            .contexts
            .lock()
            .unwrap()
            .push((context_id.clone(), record));
        self.inner.bus.publish(json!({
            "type": "context.received",
            "contextId": context_id,
            "kind": kind,
            "path": if path.is_null() { json!("") } else { path },
        }));
        json!({ "contextId": context_id, "accepted": true })
    }

    pub fn contexts(&self) -> Vec<Value> {
        self.inner
            .contexts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, v)| v.clone())
            .collect()
    }

    pub fn context(&self, id: &str) -> Option<Value> {
        self.inner
            .contexts
            .lock()
            .unwrap()
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
    }

    // ── Attachments ──────────────────────────────────────────────────────

    pub fn attachments(&self) -> Vec<Attachment> {
        self.prune_expired_attachments();
        self.inner.attachments.lock().unwrap().clone()
    }

    pub fn set_attachment_setup(
        &self,
        attach_id: &str,
        state: &str,
        client: Option<&str>,
    ) -> Result<Value, ProbeXError> {
        let mut attachments = self.inner.attachments.lock().unwrap();
        let attachment = attachments
            .iter_mut()
            .find(|attachment| attachment.attach_id == attach_id)
            .ok_or_else(|| {
                ProbeXError::new(ErrorCode::AttachNotFound, "Unknown or expired attachment")
            })?;
        attachment.setup_state = state.to_string();
        attachment.setup_client = client.map(str::to_string);
        Ok(attachment.public())
    }

    pub fn attachment(&self, attach_id: &str) -> Option<Attachment> {
        self.attachments()
            .into_iter()
            .find(|a| a.attach_id == attach_id)
    }

    pub fn touch_attachment(&self, attach_id: &str) {
        let mut list = self.inner.attachments.lock().unwrap();
        if let Some(a) = list.iter_mut().find(|a| a.attach_id == attach_id) {
            a.last_used_at = Some(ids::now_iso());
            a.tool_calls += 1;
        }
    }

    pub fn prune_expired_attachments(&self) {
        let now = chrono::Utc::now();
        let expired: Vec<String> = self
            .inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.expires_at <= now)
            .map(|a| a.attach_id.clone())
            .collect();
        for id in expired {
            self.remove_attachment(&id, "expired");
        }
    }

    pub fn remove_attachment(&self, attach_id: &str, reason: &str) -> bool {
        let removed = {
            let mut list = self.inner.attachments.lock().unwrap();
            let index = list.iter().position(|a| a.attach_id == attach_id);
            index.map(|i| list.remove(i))
        };
        let Some(attachment) = removed else {
            return false;
        };
        self.inner.approvals.clear_grant(attach_id);
        let approval_reason = match reason {
            "expired" => "attachment_expired",
            "server_stopped" => "server_stopped",
            _ => "attachment_detached",
        };
        for sid in &attachment.session_ids {
            self.inner
                .approvals
                .release(&self.inner.bus, attach_id, Some(sid), approval_reason);
        }
        // An in-app Agent owns its attachment. Revoking the attachment stops
        // its PTY too, except when the PTY itself just exited and is cleaning up
        // the attachment.
        let stopped_runs: Vec<agent_runs::AgentRun> = if matches!(
            reason,
            "agent_exited" | "launch_failed" | "tab_closed" | "agent_stopped"
        ) {
            Vec::new()
        } else {
            let mut runs = self.inner.agent_runs.lock().unwrap();
            let mut affected = Vec::new();
            runs.retain(|run| {
                if run.attach_id == attach_id {
                    affected.push(run.clone());
                    false
                } else {
                    true
                }
            });
            affected
        };
        let _ = std::fs::remove_file(&attachment.config_path);
        self.audit(
            &Actor::Ui,
            "mcp.detach",
            Some(&attachment.session_id),
            json!({ "attachId": attach_id, "reason": reason }),
            "ok",
        );
        self.inner.bus.publish(json!({
            "type": "agent.detached",
            "attachId": attach_id,
            "sessionId": attachment.session_id,
            "sessionIds": attachment.session_ids,
            "reason": reason,
        }));
        for run in stopped_runs {
            if let Some(session) = self.session(&run.pty_session_id) {
                self.remove_session(&session, "agent_access_revoked");
            }
        }
        true
    }

    /// Revokes attachments whose automatic tunnel rode on `ssh_session_id`
    /// once that connection has ended.
    pub fn release_tunnels_of(&self, ssh_session_id: &str) {
        let ids: Vec<String> = self
            .inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .filter(|a| {
                a.tunnel
                    .as_ref()
                    .is_some_and(|t| t.ssh_session_id == ssh_session_id)
            })
            .map(|a| a.attach_id.clone())
            .collect();
        for id in ids {
            self.remove_attachment(&id, "tunnel_closed");
        }
    }

    /// Detaches attachments that cover `session_id`, and those whose
    /// automatic tunnel rode on it (their links can no longer be reached).
    fn detach_session_attachments(&self, session_id: &str, reason: &str) {
        let ids: Vec<(String, &str)> = self
            .inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .filter_map(|a| {
                if a.session_ids.iter().any(|s| s == session_id) {
                    Some((a.attach_id.clone(), reason))
                } else if a
                    .tunnel
                    .as_ref()
                    .is_some_and(|t| t.ssh_session_id == session_id)
                {
                    Some((a.attach_id.clone(), "tunnel_closed"))
                } else {
                    None
                }
            })
            .collect();
        for (id, why) in ids {
            self.remove_attachment(&id, why);
        }
    }

    /// Serialises granting exclusive write access with checking that no other
    /// writer already holds one of the target sessions.
    pub(crate) fn lock_writer_admission(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner.writer_admission.lock().unwrap()
    }

    pub fn write_attachment_holder(&self, session_ids: &[String]) -> Option<String> {
        self.inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .find(|a| a.mode == "write" && a.session_ids.iter().any(|id| session_ids.contains(id)))
            .map(|a| a.attach_id.clone())
    }

    /// Changes what a live attachment may do; the token and links stay valid
    /// and the next request is checked against the new mode. Granting write
    /// follows the same exclusivity rules as attaching with it; taking it away
    /// also closes the agent's pending confirmations.
    pub fn set_attachment_mode(&self, attach_id: &str, mode: &str) -> Result<Value, ProbeXError> {
        self.update_attachment(attach_id, &json!({ "mode": mode }))
    }

    /// Renews a live attachment for `minutes` from now. The token, links,
    /// tunnel and the agent's MCP registration all stay as they are, so the
    /// agent carries on without a new hand-over. An attachment that already
    /// expired is gone; it needs a new authorisation.
    pub fn extend_attachment(
        &self,
        attach_id: &str,
        minutes: &Value,
    ) -> Result<Value, ProbeXError> {
        self.update_attachment(attach_id, &json!({ "ttlMinutes": minutes }))
    }

    /// Updates a live attachment in place. `sessionIds` replaces the serial
    /// port scope, `portNotes` replaces notes for that scope, and `label`,
    /// `mode` and `ttlMinutes` are optional. Keeping the attachment id and
    /// token means an agent already using the link can gain another port
    /// without being detached or handed a second link.
    pub fn update_attachment(&self, attach_id: &str, body: &Value) -> Result<Value, ProbeXError> {
        let requested_mode = match body.get("mode") {
            None => None,
            Some(Value::String(mode)) if matches!(mode.as_str(), "read" | "write") => {
                Some(mode.as_str())
            }
            Some(_) => {
                return Err(ProbeXError::bad_request(
                    "mode must be \"read\" or \"write\"",
                ))
            }
        };
        let requested_ttl = body.get("ttlMinutes");
        let requested_ids = Self::requested_target_ids(body)?;
        let requested_label = body.get("label").is_some();
        let requested_approval = match body.get("approvalPolicy") {
            None => None,
            Some(Value::String(policy))
                if policy == agent::APPROVAL_DANGEROUS_ONLY
                    || policy == agent::APPROVAL_ALL_WRITES =>
            {
                Some(policy.clone())
            }
            Some(_) => {
                return Err(ProbeXError::bad_request(
                    "approvalPolicy must be \"dangerous_only\" or \"all_writes\"",
                ))
            }
        };
        if requested_mode.is_none()
            && requested_ttl.is_none()
            && requested_ids.is_none()
            && !requested_label
            && requested_approval.is_none()
        {
            return Err(ProbeXError::bad_request(
                "expected \"sessionIds\", \"portNotes\", \"label\", \"mode\", \"approvalPolicy\" or \"ttlMinutes\"",
            ));
        }
        if body.get("portNotes").is_some() && requested_ids.is_none() {
            return Err(ProbeXError::bad_request("portNotes requires sessionIds"));
        }

        let _writer_admission = self.lock_writer_admission();
        self.prune_expired_attachments();
        let current = self.attachment(attach_id).ok_or_else(|| {
            ProbeXError::new(ErrorCode::AttachNotFound, "Unknown or expired attachment")
        })?;
        let mut updated = current.clone();
        let mut targets = None;
        let mut scope_changed = false;
        let mut config_changed = false;
        let scope_was_requested = requested_ids.is_some();

        if let Some(ids) = requested_ids {
            targets = Some(self.serial_attach_targets(&ids)?);
            scope_changed = ids != updated.session_ids;
            updated.session_ids = ids;
            if !updated.session_ids.contains(&updated.session_id) || updated.session_id.is_empty() {
                updated.session_id = updated.session_ids[0].clone();
            }
            let notes = agent::parse_port_notes(body, &updated.session_ids);
            if body.get("portNotes").is_some() {
                scope_changed |= notes != updated.notes;
                updated.notes = notes;
            } else {
                let before = updated.notes.len();
                updated
                    .notes
                    .retain(|id, _| updated.session_ids.contains(id));
                scope_changed |= updated.notes.len() != before;
            }
            config_changed = true;
        }

        if let Some(memory_access) = body.get("memoryAccess").and_then(Value::as_bool) {
            updated.memory_access = memory_access;
        }
        if scope_was_requested {
            updated.memory_board_ids = updated
                .session_ids
                .iter()
                .filter_map(|id| self.session(id))
                .filter_map(|session| session.memory_board_id())
                .collect();
            updated.memory_board_ids.sort();
            updated.memory_board_ids.dedup();
        }

        if let Some(label) = body.get("label") {
            let text = agent::value_string(label);
            let trimmed: String = text.trim().chars().take(80).collect();
            updated.label = if trimmed.is_empty() {
                "external agent".to_string()
            } else {
                trimmed
            };
        }

        if let Some(ttl) = requested_ttl {
            let minutes = agent::clamp_int(
                ttl,
                agent::ATTACH_MIN_TTL_MIN,
                agent::ATTACH_MAX_TTL_MIN,
                agent::ATTACH_DEFAULT_TTL_MIN,
            );
            updated.expires_at = chrono::Utc::now() + chrono::Duration::minutes(minutes);
        }

        let mode_changed = requested_mode.is_some_and(|mode| mode != current.mode);
        if let Some(mode) = requested_mode {
            updated.mode = mode.to_string();
        }
        let approval_changed = requested_approval
            .as_deref()
            .is_some_and(|policy| policy != updated.approval_policy);
        if let Some(policy) = &requested_approval {
            updated.approval_policy = policy.clone();
        }
        if updated.mode == "write" {
            self.ensure_write_targets_available(attach_id, &updated.session_ids)?;
        }

        if config_changed {
            let targets = targets.as_ref().ok_or_else(|| {
                ProbeXError::app("Attachment scope changed without resolved session targets")
            })?;
            let (config_path, _) = self.write_routed_mcp_config_for(
                &format!("attach_{attach_id}"),
                attach_id,
                targets,
                &updated.session_id,
                &updated.token,
                updated.remote.as_ref(),
                &updated.notes,
            )?;
            updated.config_path = config_path;
        }

        let removed_ids: Vec<String> = current
            .session_ids
            .iter()
            .filter(|id| !updated.session_ids.contains(id))
            .cloned()
            .collect();
        let stored = {
            let mut list = self.inner.attachments.lock().unwrap();
            let entry = list
                .iter_mut()
                .find(|a| a.attach_id == attach_id)
                .ok_or_else(|| {
                    ProbeXError::new(ErrorCode::AttachNotFound, "Unknown or expired attachment")
                })?;
            *entry = updated.clone();
            updated
        };

        if stored.mode == "read" && mode_changed {
            self.inner
                .approvals
                .release(&self.inner.bus, attach_id, None, "mode_changed");
            self.inner.approvals.clear_grant(attach_id);
        }
        if approval_changed && stored.approval_policy == agent::APPROVAL_DANGEROUS_ONLY {
            self.inner.approvals.clear_grant(attach_id);
        }
        for session_id in &removed_ids {
            self.inner.approvals.release(
                &self.inner.bus,
                attach_id,
                Some(session_id),
                "scope_changed",
            );
        }

        if mode_changed {
            self.audit(
                &Actor::Ui,
                "mcp.mode",
                Some(&stored.session_id),
                json!({ "attachId": attach_id, "mode": stored.mode }),
                "ok",
            );
            self.inner.bus.publish(json!({
                "type": "agent.mode_changed",
                "attachId": attach_id,
                "sessionId": stored.session_id,
                "sessionIds": stored.session_ids,
                "mode": stored.mode,
            }));
        }
        if requested_ttl.is_some() {
            let expires_at = stored.public()["expiresAt"].clone();
            self.audit(
                &Actor::Ui,
                "mcp.extend",
                Some(&stored.session_id),
                json!({ "attachId": attach_id, "expiresAt": expires_at }),
                "ok",
            );
            self.inner.bus.publish(json!({
                "type": "agent.extended",
                "attachId": attach_id,
                "sessionId": stored.session_id,
                "sessionIds": stored.session_ids,
                "expiresAt": expires_at,
            }));
        }
        if scope_changed {
            let added_ids: Vec<String> = stored
                .session_ids
                .iter()
                .filter(|id| !current.session_ids.contains(id))
                .cloned()
                .collect();
            let ports: Vec<String> = stored
                .session_ids
                .iter()
                .filter_map(|id| self.session(id))
                .filter_map(|session| session.info().port)
                .collect();
            self.audit(
                &Actor::Ui,
                "mcp.scope",
                Some(&stored.session_id),
                json!({
                    "attachId": attach_id,
                    "sessions": stored.session_ids,
                    "added": added_ids,
                    "removed": removed_ids,
                }),
                "ok",
            );
            self.inner.bus.publish(json!({
                "type": "agent.scope_changed",
                "attachId": attach_id,
                "sessionId": stored.session_id,
                "sessionIds": stored.session_ids,
                "previousSessionIds": current.session_ids,
                "addedSessionIds": added_ids,
                "removedSessionIds": removed_ids,
                "ports": ports,
                "notes": stored.notes,
            }));
        }
        Ok(stored.public())
    }

    fn requested_target_ids(body: &Value) -> Result<Option<Vec<String>>, ProbeXError> {
        let Some(value) = body.get("sessionIds").or_else(|| body.get("sessionId")) else {
            return Ok(None);
        };
        let values = match value {
            Value::Array(items) => items.iter().map(agent::value_string).collect(),
            Value::String(_) => vec![agent::value_string(value)],
            _ => {
                return Err(ProbeXError::bad_request(
                    "sessionIds must be a non-empty array of session ids",
                ))
            }
        };
        let mut ids = Vec::new();
        for id in values {
            let id = id.trim().to_string();
            if !id.is_empty() && !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Err(ProbeXError::bad_request(
                "sessionIds must include at least one connected serial session",
            ));
        }
        Ok(Some(ids))
    }

    fn serial_attach_targets(
        &self,
        target_ids: &[String],
    ) -> Result<Vec<Arc<Session>>, ProbeXError> {
        if target_ids.is_empty() {
            return Err(ProbeXError::bad_request(
                "sessionIds must include at least one connected serial session",
            ));
        }
        let mut targets = Vec::with_capacity(target_ids.len());
        for id in target_ids {
            let session = self.session_or_err(id)?;
            if session.kind() != "serial" {
                return Err(ProbeXError::new(
                    ErrorCode::AttachUnsupportedSession,
                    format!(
                        "External MCP attach currently supports serial sessions only (session is \"{}\")",
                        session.kind()
                    ),
                ));
            }
            if session.state() != "connected" {
                return Err(ProbeXError::new(
                    ErrorCode::SessionNotConnected,
                    format!("Session {id} is not connected (state: {})", session.state()),
                ));
            }
            targets.push(session);
        }
        Ok(targets)
    }

    fn ensure_write_targets_available(
        &self,
        attach_id: &str,
        target_ids: &[String],
    ) -> Result<(), ProbeXError> {
        if let Some((agent_id, held)) = self.inner.agents.holder_of(target_ids) {
            return Err(ProbeXError::new(
                ErrorCode::SessionBusy,
                format!("An internal agent task ({agent_id}) already holds session {held}; stop it before granting write access"),
            ));
        }
        let other = self
            .inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .find(|a| {
                a.attach_id != attach_id
                    && a.mode == "write"
                    && a.session_ids.iter().any(|id| target_ids.contains(id))
            })
            .map(|a| a.attach_id.clone());
        if let Some(existing) = other {
            return Err(ProbeXError::new(
                ErrorCode::AttachExists,
                format!("Attachment {existing} already has write access to one or more of these serial sessions; make it read-only first"),
            ));
        }
        Ok(())
    }

    /// `POST /api/mcp/attach` (master token only).
    ///
    /// The agent is authorized for `sessionId` plus any extra `sessionIds`
    /// (all must be connected serial sessions). Nothing else is reachable.
    /// Sessions opened later can be added to the same scoped token with
    /// [`Self::update_attachment`].
    pub fn attach(&self, body: &Value) -> Result<Value, ProbeXError> {
        self.attach_with_tunnel(body, None)
    }

    /// As [`Self::attach`], for a remote agent reached through `tunnel`, a
    /// reverse forward already opened on one of our SSH sessions. The
    /// attachment owns it: its links use the tunnel's port, and detaching,
    /// expiry or a failed attach stop it.
    pub fn attach_with_tunnel(
        &self,
        body: &Value,
        tunnel: Option<agent::TunnelLease>,
    ) -> Result<Value, ProbeXError> {
        let language = agent::GuideLanguage::from_value(body.get("language"));
        let session_id = agent::value_string(body.get("sessionId").unwrap_or(&Value::Null));
        let mut target_ids = vec![session_id.clone()];
        if let Some(extra) = body.get("sessionIds").and_then(Value::as_array) {
            for id in extra.iter().map(agent::value_string) {
                if !id.is_empty() && !target_ids.contains(&id) {
                    target_ids.push(id);
                }
            }
        }
        let targets = self.serial_attach_targets(&target_ids)?;
        let mut remote = agent::RemoteSpec::from_body(
            body.get("remote"),
            agent::endpoint_port(&self.endpoint()).unwrap_or(0),
        )?;
        if let Some(lease) = &tunnel {
            let spec = remote.get_or_insert_with(|| agent::RemoteSpec {
                port: lease.port,
                ssh_host: agent::RemoteSpec::DEFAULT_SSH_HOST.into(),
            });
            spec.port = lease.port;
        }
        let tunnel = tunnel.map(Arc::new);
        let notes = agent::parse_port_notes(body, &target_ids);
        let mode = if body.get("mode").and_then(Value::as_str) == Some("write") {
            "write"
        } else {
            "read"
        };
        let label = {
            let text = agent::value_string(body.get("label").unwrap_or(&Value::Null));
            let trimmed: String = text.trim().chars().take(80).collect();
            if trimmed.is_empty() {
                "external agent".to_string()
            } else {
                trimmed
            }
        };
        let ttl = agent::clamp_int(
            body.get("ttlMinutes").unwrap_or(&Value::String("x".into())),
            agent::ATTACH_MIN_TTL_MIN,
            agent::ATTACH_MAX_TTL_MIN,
            agent::ATTACH_DEFAULT_TTL_MIN,
        );
        let _writer_admission = self.lock_writer_admission();
        self.prune_expired_attachments();
        if mode == "write" {
            if let Some((agent_id, held)) = self.inner.agents.holder_of(&target_ids) {
                return Err(ProbeXError::new(
                    ErrorCode::SessionBusy,
                    format!("An internal agent task ({agent_id}) already holds session {held}; stop it before attaching an external agent"),
                ));
            }
            if let Some(existing) = self.write_attachment_holder(&target_ids) {
                return Err(ProbeXError::new(
                    ErrorCode::AttachExists,
                    format!("Attachment {existing} already has write access to one or more connected serial sessions; detach it first"),
                ));
            }
        }
        let attach_id = ids::new_id("atc");
        let token = new_attachment_token();
        let memory_access = body.get("memoryAccess") != Some(&Value::Bool(false));
        let mut memory_board_ids: Vec<String> = targets
            .iter()
            .filter_map(|session| session.memory_board_id())
            .collect();
        memory_board_ids.sort();
        memory_board_ids.dedup();
        let (config_path, config) = self.write_routed_mcp_config_for(
            &format!("attach_{attach_id}"),
            &attach_id,
            &targets,
            &session_id,
            &token,
            remote.as_ref(),
            &notes,
        )?;
        let approval_policy =
            agent::parse_approval_policy(body.get("approvalPolicy").and_then(Value::as_str));
        let now = chrono::Utc::now();
        let attachment = Attachment {
            attach_id: attach_id.clone(),
            session_id: session_id.clone(),
            session_ids: target_ids.clone(),
            mode: mode.into(),
            label: label.clone(),
            token: token.clone(),
            created_at: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            expires_at: now + chrono::Duration::minutes(ttl),
            last_used_at: None,
            tool_calls: 0,
            config_path: config_path.clone(),
            remote: remote.clone(),
            tunnel: tunnel.clone(),
            notes: notes.clone(),
            memory_access,
            memory_board_ids,
            setup_state: "manual".into(),
            setup_client: None,
            approval_policy: approval_policy.to_string(),
        };
        self.inner
            .attachments
            .lock()
            .unwrap()
            .push(attachment.clone());
        self.audit(
            &Actor::Ui,
            "mcp.attach",
            Some(&session_id),
            json!({
                "attachId": attach_id,
                "mode": mode,
                "sessions": target_ids,
                "remote": remote.as_ref().map(agent::RemoteSpec::public),
            }),
            "ok",
        );
        self.inner.bus.publish(json!({
            "type": "agent.attached",
            "attachId": attach_id,
            "sessionId": session_id,
            "sessionIds": target_ids,
            "mode": mode,
            "label": label,
            "ports": targets.iter().map(|t| t.info().port).collect::<Vec<_>>(),
            "notes": notes,
            "memoryAccess": attachment.memory_access,
            "memoryBoardIds": attachment.memory_board_ids,
            "remote": remote.as_ref().map(agent::RemoteSpec::public),
            "expiresAt": attachment.public()["expiresAt"],
        }));
        Ok(json!({
            "ok": true,
            "attachment": attachment.public(),
            "config": config,
            "configPath": config_path.display().to_string(),
            "command": attachment.public()["command"],
            "links": self.links(&attachment, language),
            "remote": self.tunnel(&attachment),
            "token": token,
        }))
    }

    /// Port the links for `attachment` point at: the tunnel's far end for a
    /// remote agent, this app's own port otherwise.
    fn link_port(&self, attachment: &Attachment) -> u16 {
        attachment
            .remote
            .as_ref()
            .map(|spec| spec.port)
            .or_else(|| agent::endpoint_port(&self.endpoint()))
            .unwrap_or(0)
    }

    /// Links to hand an agent (`guideUrl`, `mcpUrl`, a ready sentence, the
    /// `claude mcp add` command).
    pub fn links(&self, attachment: &Attachment, language: agent::GuideLanguage) -> Value {
        let port = self.link_port(attachment);
        let mut links = agent::agent_links(&attachment.token, port, language);
        let manual_tunnel = attachment.remote.is_some() && attachment.tunnel.is_none();
        links["handover"] = json!(agent::agent_handover(
            attachment,
            port,
            &self.guide_sessions(attachment),
            manual_tunnel,
            language,
        ));
        links
    }

    /// The attachment's sessions that still exist, as the guide lists them.
    pub fn guide_sessions(&self, attachment: &Attachment) -> Vec<agent::GuideSession> {
        let local =
            attachment.memory_access && attachment.remote.is_none() && attachment.tunnel.is_none();
        attachment
            .session_ids
            .iter()
            .filter_map(|id| self.session(id))
            .map(|session| {
                let info = session.info();
                let memory_pointer = local
                    .then(|| {
                        self.memory_pointer_for(&session, true)["grepPointer"]
                            .as_str()
                            .map(str::to_string)
                    })
                    .flatten();
                agent::GuideSession {
                    session_id: session.id.clone(),
                    port: info.port.unwrap_or_default(),
                    baudrate: info.baudrate,
                    note: attachment.note_for(&session.id).to_string(),
                    memory_pointer,
                }
            })
            .collect()
    }

    /// The SSH reverse tunnel for a remote attachment; `null` for a local one.
    /// With an automatic tunnel there is nothing to set up: `automatic` says
    /// which SSH session carries it.
    pub fn tunnel(&self, attachment: &Attachment) -> Value {
        match &attachment.remote {
            Some(spec) => {
                let mut bundle =
                    agent::remote_bundle(spec, agent::endpoint_port(&self.endpoint()).unwrap_or(0));
                bundle["automatic"] = attachment
                    .tunnel
                    .as_ref()
                    .map(|t| t.public())
                    .unwrap_or(Value::Null);
                bundle
            }
            None => Value::Null,
        }
    }

    /// The routed MCP config: our own executable in `mcp` mode, pointed at the
    /// running app with a scoped token passed through the environment (argv
    /// is world-readable via `ps`).
    pub fn write_routed_mcp_config(
        &self,
        file_stem: &str,
        agent_id: &str,
        targets: &[Arc<Session>],
        current_session_id: &str,
        token: &str,
    ) -> Result<(PathBuf, Value), ProbeXError> {
        self.write_routed_mcp_config_for(
            file_stem,
            agent_id,
            targets,
            current_session_id,
            token,
            None,
            &HashMap::new(),
        )
    }

    /// As [`Self::write_routed_mcp_config`]; with `remote` the agent lives on
    /// another host and needs no executable from us: its config is just the
    /// MCP link over the tunnel.
    #[allow(clippy::too_many_arguments)]
    pub fn write_routed_mcp_config_for(
        &self,
        file_stem: &str,
        agent_id: &str,
        targets: &[Arc<Session>],
        current_session_id: &str,
        token: &str,
        remote: Option<&agent::RemoteSpec>,
        notes: &HashMap<String, String>,
    ) -> Result<(PathBuf, Value), ProbeXError> {
        let config = match remote {
            Some(spec) => {
                agent::agent_links(token, spec.port, agent::GuideLanguage::En)["mcpConfig"].clone()
            }
            None => self.stdio_mcp_config(agent_id, targets, current_session_id, token, notes)?,
        };
        let dir = self.inner.config.user_data_dir.join("mcp");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{file_stem}.json"));
        write_private(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&config).unwrap()).as_bytes(),
        )?;
        Ok((path, config))
    }

    fn stdio_mcp_config(
        &self,
        agent_id: &str,
        targets: &[Arc<Session>],
        current_session_id: &str,
        token: &str,
        notes: &HashMap<String, String>,
    ) -> Result<Value, ProbeXError> {
        let launcher = self
            .inner
            .hooks
            .mcp_launcher
            .clone()
            .unwrap_or_else(McpLauncher::current_exe);
        let current = targets
            .iter()
            .find(|s| s.id == current_session_id)
            .or_else(|| targets.first())
            .ok_or_else(|| ProbeXError::bad_request("No session to route to"))?;
        let info = current.info();
        let mut args = launcher.prefix_args.clone();
        args.extend([
            "mcp".to_string(),
            "--session-endpoint".into(),
            self.endpoint(),
            "--session-id".into(),
            current.id.clone(),
            "--agent-id".into(),
            agent_id.to_string(),
        ]);
        if let Some(port) = &info.port {
            args.extend(["--session-port".into(), port.clone()]);
        }
        if let Some(baud) = info.baudrate {
            args.extend(["--session-baud".into(), baud.to_string()]);
        }
        let session_targets: Vec<Value> = targets
            .iter()
            .map(|s| {
                let i = s.info();
                json!({
                    "session_id": s.id,
                    "port": i.port.unwrap_or_default(),
                    "baudrate": i.baudrate,
                    "note": notes.get(&s.id).cloned().unwrap_or_default(),
                })
            })
            .collect();
        let memory_board_ids: Vec<String> = targets
            .iter()
            .filter_map(|session| session.memory_board_id())
            .collect();
        if !memory_board_ids.is_empty() {
            args.extend([
                "--memory-boards".into(),
                serde_json::to_string(&memory_board_ids).unwrap(),
                "--memory-file-access".into(),
            ]);
        }
        let mut env = Map::new();
        env.insert("PROBEX_SESSION_TOKEN".into(), json!(token));
        env.insert(
            "PROBEX_SESSION_TARGETS".into(),
            json!(serde_json::to_string(&session_targets).unwrap()),
        );
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "COMSPEC",
            "TMPDIR",
            "TEMP",
            "TMP",
        ] {
            if let Ok(value) = std::env::var(key) {
                env.insert(key.into(), json!(value));
            }
        }
        Ok(json!({
            "mcpServers": {
                "probeterm": {
                    "type": "stdio",
                    "command": launcher.command,
                    "args": args,
                    "env": env,
                    "alwaysLoad": true,
                }
            }
        }))
    }

    /// Stop everything: agents, approvals, attachments, sessions.
    pub fn shutdown(&self) {
        self.inner
            .agents
            .stop_all(&self.inner.bus, &self.inner.approvals);
        self.inner
            .approvals
            .release_all(&self.inner.bus, "server_stopped");
        let ids: Vec<String> = self
            .inner
            .attachments
            .lock()
            .unwrap()
            .iter()
            .map(|a| a.attach_id.clone())
            .collect();
        for id in ids {
            self.remove_attachment(&id, "server_stopped");
        }
        let sessions: Vec<Arc<Session>> =
            std::mem::take(&mut *self.inner.sessions.write().unwrap());
        for session in sessions {
            session.stop();
        }
        if let Some(memory) = &self.inner.memory {
            memory.close();
        }
    }
}

pub fn new_attachment_token() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!(
        "atk_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Write a file readable only by the current user (0600 on Unix).
pub fn write_private(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents)
    }
}

pub fn required_string(value: Option<&Value>, name: &str) -> Result<String, ProbeXError> {
    let text = value.map(agent::value_string).unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ProbeXError::bad_request(format!(
            "Missing required field: {name}"
        )));
    }
    Ok(trimmed.to_string())
}

/// `Number(value || fallback)`.
pub fn number_or(value: Option<&Value>, fallback: f64) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| *v != 0.0).unwrap_or(fallback),
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse().unwrap_or(fallback),
        _ => fallback,
    }
}

/// Integers serialise without a fractional part, as in JSON.stringify.
pub fn json_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> (ProbeXService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let svc = ProbeXService::new(
            CoreConfig {
                user_data_dir: dir.path().join("data"),
                project_dir: dir.path().to_path_buf(),
                output_dir: dir.path().join("output"),
                api_token: "master".into(),
            },
            Hooks::default(),
        );
        (svc, dir)
    }

    #[test]
    fn authorize_distinguishes_callers() {
        let (svc, _dir) = service();
        assert!(matches!(svc.authorize(Some("master")), Caller::Master));
        assert!(matches!(svc.authorize(Some("nope")), Caller::Anonymous));
        assert!(matches!(svc.authorize(None), Caller::Anonymous));
    }

    #[test]
    fn delete_unknown_session_is_idempotent() {
        let (svc, _dir) = service();
        assert_eq!(svc.delete_session("missing")["alreadyGone"], true);
        assert_eq!(
            svc.disconnect("missing").unwrap_err().code,
            ErrorCode::SessionNotFound
        );
    }

    #[test]
    fn connect_missing_port_is_rejected() {
        let (svc, _dir) = service();
        let err = svc.connect_serial(&json!({})).unwrap_err();
        assert_eq!(err.message, "Missing required field: port");
    }

    #[test]
    fn the_twenty_first_live_session_is_refused() {
        let (svc, _dir) = service();
        for index in 0..MAX_LIVE_SESSIONS {
            let session = svc.new_session(SessionInfo {
                kind: "serial".into(),
                state: "connected".into(),
                port: Some(format!("COM{}", index + 1)),
                ..Default::default()
            });
            svc.register_session(session);
        }
        assert_eq!(svc.session_capacity()["active"], MAX_LIVE_SESSIONS);
        assert_eq!(
            svc.ensure_session_capacity().unwrap_err().code,
            ErrorCode::SessionBusy
        );
        let removed = svc.sessions()[0].id.clone();
        svc.disconnect(&removed).unwrap();
        assert!(svc.ensure_session_capacity().is_ok());
    }

    #[test]
    fn attach_requires_connected_serial() {
        let (svc, _dir) = service();
        let session = svc.new_session(SessionInfo {
            kind: "ssh".into(),
            state: "connected".into(),
            ..Default::default()
        });
        svc.register_session(session.clone());
        let err = svc.attach(&json!({ "sessionId": session.id })).unwrap_err();
        assert_eq!(err.code, ErrorCode::AttachUnsupportedSession);
    }

    #[test]
    fn attach_issues_scoped_token_and_detach_revokes_it() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:1".into());
        let session = svc.new_session(SessionInfo {
            kind: "serial".into(),
            state: "connected".into(),
            port: Some("/dev/ttyUSB0".into()),
            baudrate: Some(115200),
            ..Default::default()
        });
        svc.register_session(session.clone());
        let result = svc
            .attach(&json!({ "sessionId": session.id, "mode": "write" }))
            .unwrap();
        let token = result["token"].as_str().unwrap().to_string();
        let path = PathBuf::from(result["configPath"].as_str().unwrap());
        assert!(path.exists());
        let Caller::Attachment(attachment) = svc.authorize(Some(&token)) else {
            panic!("token not accepted")
        };
        assert!(attachment.allows_route("POST", &format!("/api/serial/{}/agent-exec", session.id)));
        let second = svc
            .attach(&json!({ "sessionId": session.id, "mode": "write" }))
            .unwrap_err();
        assert_eq!(second.code, ErrorCode::AttachExists);
        assert!(svc.remove_attachment(&attachment.attach_id, "detached"));
        assert!(matches!(svc.authorize(Some(&token)), Caller::Anonymous));
        assert!(!path.exists());
    }

    fn serial_session(svc: &ProbeXService, port: &str) -> Arc<Session> {
        let session = svc.new_session(SessionInfo {
            kind: "serial".into(),
            state: "connected".into(),
            port: Some(port.into()),
            baudrate: Some(115200),
            ..Default::default()
        });
        svc.register_session(session.clone());
        session
    }

    #[test]
    fn recording_size_limit_is_enforced_and_reaped_in_the_background() {
        let (svc, _dir) = service();
        let session = serial_session(&svc, "COM3");
        let started = svc
            .start_recording_with_limit(&session.id, Some(1))
            .unwrap();
        assert_eq!(started["maxBytes"], MIN_RECORDING_MAX_BYTES);
        let path = PathBuf::from(started["path"].as_str().unwrap());
        let bundle = PathBuf::from(started["directory"].as_str().unwrap());
        assert_eq!(path, bundle.join(recording::RAW_NAME));

        session.ingest(&vec![b'x'; MIN_RECORDING_MAX_BYTES as usize + 1]);
        for _ in 0..100 {
            if svc.recordings().is_empty() && session.recording().is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(svc.recordings().is_empty());
        assert!(session.recording().is_none());
        assert_eq!(
            session.log_snapshot().1.len(),
            session::LOG_TAIL_CAPACITY,
            "the terminal tail trims while the recording keeps every byte"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            MIN_RECORDING_MAX_BYTES
        );
        assert!(bundle.join(recording::LOG_NAME).is_file());
        assert!(bundle.join(recording::META_NAME).is_file());
    }

    #[test]
    fn attach_covers_only_the_selected_sessions() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:38471".into());
        let current = serial_session(&svc, "COM3");
        let other = serial_session(&svc, "COM5");
        let third = serial_session(&svc, "COM7");

        let only_current = svc.attach(&json!({ "sessionId": current.id })).unwrap();
        assert_eq!(
            only_current["attachment"]["sessionIds"],
            json!([current.id.clone()])
        );
        assert_eq!(only_current["remote"], Value::Null);

        let two = svc
            .attach(&json!({
                "sessionId": current.id,
                "sessionIds": [other.id, other.id, current.id],
            }))
            .unwrap();
        assert_eq!(
            two["attachment"]["sessionIds"],
            json!([current.id.clone(), other.id.clone()])
        );
        let Caller::Attachment(attachment) = svc.authorize(two["token"].as_str()) else {
            panic!("token not accepted")
        };
        let route = |id: &str| format!("/api/serial/{id}/agent-session");
        assert!(attachment.allows_route("POST", &route(&other.id)));
        assert!(!attachment.allows_route("POST", &route(&third.id)));

        let missing = svc
            .attach(&json!({ "sessionId": current.id, "sessionIds": ["nope"] }))
            .unwrap_err();
        assert_eq!(missing.code, ErrorCode::SessionNotFound);
    }

    #[test]
    fn attachment_gains_ports_without_replacing_its_token_or_link() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:38471".into());
        let first = serial_session(&svc, "COM3");
        let second = serial_session(&svc, "COM5");
        let created = svc
            .attach(&json!({ "sessionId": first.id, "mode": "write" }))
            .unwrap();
        let attach_id = created["attachment"]["attachId"]
            .as_str()
            .unwrap()
            .to_string();
        let token = created["token"].as_str().unwrap().to_string();
        let mcp_url = created["links"]["mcpUrl"].clone();
        let config_path = PathBuf::from(created["configPath"].as_str().unwrap());

        let updated = svc
            .update_attachment(
                &attach_id,
                &json!({
                    "sessionIds": [first.id, second.id],
                    "portNotes": {
                        first.id.clone(): "image A",
                        second.id.clone(): "image B",
                    },
                    "label": "Claude · bench",
                }),
            )
            .unwrap();
        assert_eq!(updated["label"], "Claude · bench");
        assert_eq!(
            updated["sessionIds"],
            json!([first.id.clone(), second.id.clone()])
        );
        assert_eq!(
            updated["notes"],
            json!({first.id.clone(): "image A", second.id.clone(): "image B"})
        );

        let Caller::Attachment(access) = svc.authorize(Some(&token)) else {
            panic!("the existing token stopped working")
        };
        assert_eq!(access.attach_id, attach_id);
        assert_eq!(access.session_ids.len(), 2);
        let attachment = svc.attachment(&attach_id).unwrap();
        let links = svc.links(&attachment, agent::GuideLanguage::En);
        assert_eq!(links["mcpUrl"], mcp_url);
        let handover = links["handover"].as_str().unwrap();
        assert!(handover.contains("COM3"));
        assert!(handover.contains("COM5"));
        assert!(handover.contains(&token));

        let config: Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let targets = config["mcpServers"]["probeterm"]["env"]["PROBEX_SESSION_TARGETS"]
            .as_str()
            .unwrap();
        let targets: Value = serde_json::from_str(targets).unwrap();
        assert_eq!(targets.as_array().unwrap().len(), 2);
        assert_eq!(
            config["mcpServers"]["probeterm"]["env"]["PROBEX_SESSION_TOKEN"],
            token
        );

        let removed = svc
            .update_attachment(
                &attach_id,
                &json!({
                    "sessionIds": [second.id],
                    "portNotes": {second.id.clone(): "image B"},
                }),
            )
            .unwrap();
        assert_eq!(removed["sessionId"], second.id);
        assert_eq!(removed["notes"], json!({second.id.clone(): "image B"}));
        assert!(
            config_path.exists(),
            "updating scope rewrites the same config path"
        );
    }

    #[test]
    fn remote_attachment_is_one_link_over_the_tunnel() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:38471".into());
        let session = serial_session(&svc, "COM3");
        let result = svc
            .attach(&json!({
                "sessionId": session.id,
                "mode": "write",
                "remote": { "port": 9000, "sshHost": "dev-box" },
            }))
            .unwrap();
        let token = result["token"].as_str().unwrap();

        // The agent host needs no executable: its config is the MCP link.
        let server = &result["config"]["mcpServers"]["probeterm"];
        assert_eq!(server["type"], "http");
        assert_eq!(server["url"], format!("http://127.0.0.1:9000/mcp/{token}"));
        assert!(server.get("command").is_none());

        let links = &result["links"];
        assert_eq!(
            links["guideUrl"],
            format!("http://127.0.0.1:9000/agent/{token}?lang=en")
        );
        assert!(links["prompt"]
            .as_str()
            .unwrap()
            .contains(&format!("/agent/{token}")));
        assert!(links["prompt"]
            .as_str()
            .unwrap()
            .starts_with("I have authorised you"));
        assert_eq!(
            result["command"],
            format!("claude mcp add --transport http probeterm http://127.0.0.1:9000/mcp/{token}")
        );

        let tunnel = &result["remote"];
        let ssh = tunnel["sshConfig"].as_str().unwrap();
        assert!(ssh.contains("RemoteForward 127.0.0.1:9000:127.0.0.1:38471"));
        assert!(ssh.contains("Host dev-box"));
        assert!(tunnel["verifyCommand"]
            .as_str()
            .unwrap()
            .contains("127.0.0.1:9000/api/health"));
        assert_eq!(result["attachment"]["remote"]["port"], 9000);

        for bad in [
            json!({ "sshHost": "evil; rm -rf /" }),
            json!({ "port": 70000 }),
        ] {
            let err = svc
                .attach(&json!({ "sessionId": session.id, "remote": bad }))
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::BadRequest, "{bad}");
        }

        // A local agent is the default; its links use this app's own port.
        let local = svc
            .attach(&json!({ "sessionId": session.id, "remote": { "enabled": false } }))
            .unwrap();
        assert_eq!(local["remote"], Value::Null);
        assert_eq!(
            local["links"]["mcpUrl"],
            format!(
                "http://127.0.0.1:38471/mcp/{}",
                local["token"].as_str().unwrap()
            )
        );
        assert_eq!(local["config"]["mcpServers"]["probeterm"]["type"], "stdio");
        let args = local["config"]["mcpServers"]["probeterm"]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|arg| arg == "--memory-boards"));
        assert!(args.iter().any(|arg| arg == "--memory-file-access"));
    }

    #[test]
    fn guide_lists_ports_and_matches_the_access_level() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:38471".into());
        let session = serial_session(&svc, "COM3");
        let write = svc
            .attach(&json!({ "sessionId": session.id, "mode": "write" }))
            .unwrap();
        let attachment = svc
            .attachment(write["attachment"]["attachId"].as_str().unwrap())
            .unwrap();
        let guide_sessions = [agent::GuideSession {
            session_id: session.id.clone(),
            port: "COM3".into(),
            baudrate: Some(115200),
            note: String::new(),
            memory_pointer: None,
        }];
        let text = agent::agent_guide(
            &attachment,
            "http://127.0.0.1:9000",
            &guide_sessions,
            agent::GuideLanguage::En,
        );
        assert!(text.contains("`COM3`, 115200 baud"));
        assert!(text.contains(&format!("/api/serial/{}/agent-exec", session.id)));
        assert!(text.contains(&format!("x-probex-token: {}", attachment.token)));
        assert!(text.contains("read + write"));
        assert!(text.contains("do not retry or reword"));

        let read = svc.attach(&json!({ "sessionId": session.id })).unwrap();
        let read = svc
            .attachment(read["attachment"]["attachId"].as_str().unwrap())
            .unwrap();
        let text = agent::agent_guide(
            &read,
            "http://127.0.0.1:9000",
            &guide_sessions,
            agent::GuideLanguage::En,
        );
        assert!(text.contains("read-only"));
        assert!(
            !text.contains("/agent-exec'"),
            "a read-only agent is not shown how to write"
        );
    }

    #[test]
    fn local_guide_carries_a_grep_pointer_and_remote_guide_keeps_tools() {
        let (svc, _dir) = service();
        svc.set_endpoint("http://127.0.0.1:38471".into());
        let session = serial_session(&svc, "COM7");

        let local = svc
            .attach(&json!({ "sessionId": session.id, "memoryAccess": true }))
            .unwrap();
        let local_attachment = svc
            .attachment(local["attachment"]["attachId"].as_str().unwrap())
            .unwrap();
        let local_sessions = svc.guide_sessions(&local_attachment);
        let pointer = local_sessions[0]
            .memory_pointer
            .as_deref()
            .expect("local guide should include the Work Memory pointer");
        assert!(pointer.chars().count() <= 400, "{pointer}");
        assert!(pointer.contains(".log"), "{pointer}");
        let guide = agent::agent_guide(
            &local_attachment,
            "http://127.0.0.1:38471",
            &local_sessions,
            agent::GuideLanguage::En,
        );
        assert!(guide.contains("never read a whole file"), "{guide}");
        assert!(guide.contains(pointer), "{guide}");
        assert!(guide.contains(".log.gz"), "{guide}");

        let remote = svc
            .attach(&json!({ "sessionId": session.id, "memoryAccess": true, "remote": { "port": 9000 } }))
            .unwrap();
        let remote_attachment = svc
            .attachment(remote["attachment"]["attachId"].as_str().unwrap())
            .unwrap();
        let remote_sessions = svc.guide_sessions(&remote_attachment);
        assert!(remote_sessions[0].memory_pointer.is_none());
        let guide = agent::agent_guide(
            &remote_attachment,
            "http://127.0.0.1:9000",
            &remote_sessions,
            agent::GuideLanguage::En,
        );
        assert!(guide.contains("Remote callers cannot read"), "{guide}");
        assert!(!guide.contains("todayFile"), "{guide}");
    }

    #[test]
    fn agent_activity_is_stamped_and_bounded() {
        let bus = EventBus::default();
        bus.publish(json!({ "type": "session.state", "state": "connected" }));
        bus.publish(json!({ "type": "agent.command", "command": "AT" }));
        bus.publish(json!({ "type": "agent.capture", "bytes": 4 }));
        let (entries, latest) = bus.activity_since(0, 10);
        assert_eq!(latest, 2, "only agent events consume a sequence number");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["seq"], 1);
        assert!(entries[0]["ts"].as_str().unwrap().ends_with('Z'));
        let (newer, _) = bus.activity_since(1, 10);
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0]["type"], "agent.capture");

        for n in 0..(bus::ACTIVITY_CAPACITY + 5) {
            bus.publish(json!({ "type": "agent.command", "command": n.to_string() }));
        }
        let (all, _) = bus.activity_since(0, usize::MAX);
        assert_eq!(all.len(), bus::ACTIVITY_CAPACITY);
        let (tail, _) = bus.activity_since(0, 3);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[2]["seq"], all[all.len() - 1]["seq"]);
    }
}
