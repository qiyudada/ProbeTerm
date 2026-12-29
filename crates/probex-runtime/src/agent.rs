//! Agent access to live sessions.
//!
//! An agent never owns a port. It reaches the device only through
//! [`agent_exec`], [`agent_capture`] and [`agent_session_info`], which sit on the
//! same serialized [`Session::write`] the human uses, so an AI-issued `top` and a
//! hand-typed `top` travel an identical path to the wire. Dangerous commands are
//! held for a human decision made by the core, never by the page.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use once_cell::sync::Lazy;
use probex_domain::{Actor, ErrorCode, ProbeXError};
use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::bus::EventBus;
use crate::ids::new_id;
use crate::session::{split_lines, Session};

pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
pub const ATTACH_DEFAULT_TTL_MIN: i64 = 120;
pub const ATTACH_MIN_TTL_MIN: i64 = 5;
pub const ATTACH_MAX_TTL_MIN: i64 = 24 * 60;
pub const TAIL_DEFAULT_BYTES: i64 = 16 * 1024;
pub const TAIL_MAX_BYTES: i64 = 1024 * 1024;
pub const TAIL_MAX_LINES: i64 = 5000;

pub struct DangerousCommand {
    pub pattern_id: &'static str,
    regex: Regex,
    pub hint: &'static str,
}

static DANGEROUS: Lazy<Vec<DangerousCommand>> = Lazy::new(|| {
    vec![
        DangerousCommand {
            pattern_id: "flash",
            regex: Regex::new(r"(?i)\bmtd\s+write\b|\bfw_setenv\b|\bflash_erase\b|\bsysupgrade\b|\bubiattach\b|\bmtdblock").unwrap(),
            hint: "写入 flash / 修改引导环境变量",
        },
        DangerousCommand {
            pattern_id: "reboot",
            regex: Regex::new(r"(?i)\breboot\b|\bpoweroff\b|\bhalt\b|\bshutdown\b|\breset\b").unwrap(),
            hint: "重启或断电",
        },
        DangerousCommand {
            pattern_id: "destructive",
            regex: Regex::new(r"(?i)\brm\s+-[a-z]*[rf]|\bmkfs\b|\bdd\s+if=|\bformat\b").unwrap(),
            hint: "不可逆的文件系统操作",
        },
    ]
});

pub const APPROVAL_DANGEROUS_ONLY: &str = "dangerous_only";
pub const APPROVAL_ALL_WRITES: &str = "all_writes";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalPolicy {
    #[default]
    DangerousOnly,
    AllWrites,
}

impl ApprovalPolicy {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            APPROVAL_ALL_WRITES | "all" | "writes" => Self::AllWrites,
            _ => Self::DangerousOnly,
        }
    }
}

/// Parse a stored/request approval policy into its canonical string.
pub fn parse_approval_policy(value: Option<&str>) -> &'static str {
    match ApprovalPolicy::parse(value.unwrap_or(APPROVAL_DANGEROUS_ONLY)) {
        ApprovalPolicy::AllWrites => APPROVAL_ALL_WRITES,
        ApprovalPolicy::DangerousOnly => APPROVAL_DANGEROUS_ONLY,
    }
}

pub fn classify_command(text: &str) -> Option<&'static DangerousCommand> {
    DANGEROUS.iter().find(|entry| entry.regex.is_match(text))
}

/// Synthetic risk entry used when an attachment asks for every Agent write to
/// be confirmed. It is never produced by command classification.
pub fn write_gate() -> &'static DangerousCommand {
    static GATE: Lazy<DangerousCommand> = Lazy::new(|| DangerousCommand {
        pattern_id: "write",
        regex: Regex::new(r"(?s).+").unwrap(),
        hint: "Agent 写入设备（当前审批策略要求确认）",
    });
    &GATE
}

pub fn denial_hint(reason: &str) -> &'static str {
    match reason {
        "timeout" => "等待确认超时，命令没有发送到设备。",
        "stopped_by_user" => "任务已被手动停止，这条命令没有发送到设备。",
        "agent_stopped" | "agent_ended" => "任务已经结束，这条命令没有发送到设备。",
        "budget" => "任务已到预算上限，这条命令没有发送到设备。",
        "wall_clock" => "任务已到时间预算，这条命令没有发送到设备。",
        "tool_calls" => "任务已到工具调用预算，这条命令没有发送到设备。",
        "attachment_detached" => "外部接入已断开，这条命令没有发送到设备。",
        "attachment_expired" => "外部接入已过期，这条命令没有发送到设备。",
        "server_stopped" => "ProbeTerm 服务已关闭，这条命令没有发送到设备。",
        "spawn_failed" => "AI 任务没能启动，这条命令没有发送到设备。",
        _ => "未获批准，命令没有发送到设备。",
    }
}

/// `Math.min(max, Math.max(min, Math.round(n)))` with a fallback for NaN.
pub fn clamp_int(value: &Value, min: i64, max: i64, fallback: i64) -> i64 {
    let number = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Some(0.0)
            } else {
                t.parse::<f64>().ok()
            }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    };
    match number {
        Some(n) if n.is_finite() => (n.round() as i64).clamp(min, max),
        _ => fallback,
    }
}

// ── Approvals ────────────────────────────────────────────────────────────

struct PendingApproval {
    agent_id: String,
    session_id: String,
    risk: String,
    tx: Option<oneshot::Sender<(bool, String)>>,
}

#[derive(Clone, Default)]
pub struct Approvals {
    inner: Arc<Mutex<HashMap<String, PendingApproval>>>,
    /// Attachments whose user chose "allow for this attachment" on a generic
    /// write gate. Dangerous commands still ask every time.
    write_grants: Arc<Mutex<HashSet<String>>>,
}

impl Approvals {
    /// Ask the human. Resolves to `(allowed, reason)`; a timeout denies.
    pub async fn request(
        &self,
        bus: &EventBus,
        agent_id: &str,
        session_id: &str,
        command: &str,
        risk: &DangerousCommand,
    ) -> (bool, String) {
        let request_id = new_id("cfm");
        let (tx, rx) = oneshot::channel();
        self.inner.lock().unwrap().insert(
            request_id.clone(),
            PendingApproval {
                agent_id: agent_id.to_string(),
                session_id: session_id.to_string(),
                risk: risk.pattern_id.to_string(),
                tx: Some(tx),
            },
        );
        bus.publish(json!({
            "type": "agent.confirm_request",
            "requestId": request_id,
            "agentId": agent_id,
            "sessionId": session_id,
            "command": command,
            "risk": risk.pattern_id,
            "hint": risk.hint,
            "expiresInMs": APPROVAL_TIMEOUT.as_millis() as u64,
        }));
        let verdict = tokio::time::timeout(APPROVAL_TIMEOUT, rx).await;
        self.inner.lock().unwrap().remove(&request_id);
        match verdict {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => (false, "agent_ended".into()),
            Err(_) => (false, "timeout".into()),
        }
    }

    /// Answer from the UI. Returns `None` when unknown/expired, and refuses an
    /// answer posted under a different owner.
    pub fn answer(&self, request_id: &str, path_agent_id: &str, allow: bool) -> Value {
        self.answer_with_scope(request_id, path_agent_id, allow, "once")
    }

    /// Answer a pending prompt. `scope == "attachment"` remembers a generic
    /// write gate for this owner so later non-dangerous writes do not ask
    /// again; dangerous command classes still confirm every time.
    pub fn answer_with_scope(
        &self,
        request_id: &str,
        path_agent_id: &str,
        allow: bool,
        scope: &str,
    ) -> Value {
        let grant_agent = {
            let mut map = self.inner.lock().unwrap();
            let Some(entry) = map.get_mut(request_id) else {
                return json!({ "ok": false, "reason": "unknown_or_expired_request" });
            };
            if entry.agent_id != path_agent_id {
                return json!({ "ok": false, "reason": "agent_mismatch" });
            }
            let Some(tx) = entry.tx.take() else {
                return json!({ "ok": false, "reason": "unknown_or_expired_request" });
            };
            let risk = entry.risk.clone();
            let owner = entry.agent_id.clone();
            map.remove(request_id);
            let reason = if allow { "allowed" } else { "user_denied" };
            if tx.send((allow, reason.to_string())).is_err() {
                return json!({ "ok": false, "reason": "unknown_or_expired_request" });
            }
            (allow && scope == "attachment" && risk == "write").then_some(owner)
        };
        let granted = grant_agent.is_some();
        if let Some(agent_id) = &grant_agent {
            self.grant_write(agent_id);
        }
        json!({
            "ok": true,
            "allowed": allow,
            "reason": if allow { "allowed" } else { "user_denied" },
            "scope": if granted { "attachment" } else { "once" },
        })
    }

    pub fn has_write_grant(&self, agent_id: &str) -> bool {
        self.write_grants.lock().unwrap().contains(agent_id)
    }

    pub fn grant_write(&self, agent_id: &str) {
        self.write_grants
            .lock()
            .unwrap()
            .insert(agent_id.to_string());
    }

    pub fn clear_grant(&self, agent_id: &str) {
        self.write_grants.lock().unwrap().remove(agent_id);
    }

    /// Deny everything an owner still has pending (task ended, detached...).
    pub fn release(&self, bus: &EventBus, agent_id: &str, session_id: Option<&str>, reason: &str) {
        let pending: Vec<(String, PendingApproval)> = {
            let mut map = self.inner.lock().unwrap();
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, e)| {
                    e.agent_id == agent_id && session_id.is_none_or(|s| e.session_id == s)
                })
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| map.remove(&id).map(|e| (id, e)))
                .collect()
        };
        for (request_id, mut entry) in pending {
            if let Some(tx) = entry.tx.take() {
                let _ = tx.send((false, reason.to_string()));
            }
            bus.publish(json!({
                "type": "agent.confirm_closed",
                "agentId": agent_id,
                "sessionId": entry.session_id,
                "requestId": request_id,
                "reason": reason,
            }));
        }
    }

    pub fn release_all(&self, bus: &EventBus, reason: &str) {
        let owners: Vec<String> = self
            .inner
            .lock()
            .unwrap()
            .values()
            .map(|e| e.agent_id.clone())
            .collect();
        for owner in owners {
            self.release(bus, &owner, None, reason);
        }
    }
}

// ── Collectors ───────────────────────────────────────────────────────────

pub struct CollectOptions {
    pub quiet_ms: u64,
    pub duration_ms: u64,
    pub max_bytes: usize,
    pub until: Option<Regex>,
}

pub struct Collected {
    pub buffer: Vec<u8>,
    pub stopped_by: &'static str,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub ended_at: chrono::DateTime<chrono::Utc>,
}

/// A registered tap. Created *before* a write so no reply byte is missed.
pub struct Collector {
    session: Arc<Session>,
    tap_id: u64,
    rx: tokio::sync::mpsc::UnboundedReceiver<bytes::Bytes>,
    options: CollectOptions,
    started_at: chrono::DateTime<chrono::Utc>,
}

impl Collector {
    pub fn open(session: &Arc<Session>, options: CollectOptions) -> Self {
        let (tap_id, rx) = session.tap();
        Self {
            session: session.clone(),
            tap_id,
            rx,
            options,
            started_at: chrono::Utc::now(),
        }
    }

    pub fn release(self, stopped_by: &'static str) -> Collected {
        self.session.untap(self.tap_id);
        Collected {
            buffer: Vec::new(),
            stopped_by,
            started_at: self.started_at,
            ended_at: chrono::Utc::now(),
        }
    }

    pub async fn collect(mut self) -> Collected {
        let deadline = Instant::now() + Duration::from_millis(self.options.duration_ms);
        let quiet_enabled = self.options.quiet_ms > 0 && self.options.until.is_none();
        let mut quiet_deadline =
            quiet_enabled.then(|| Instant::now() + Duration::from_millis(self.options.quiet_ms));
        let mut buffer = Vec::new();
        let mut text_tail = String::new();
        let stopped_by = loop {
            let next_deadline = match quiet_deadline {
                Some(q) if q < deadline => q,
                _ => deadline,
            };
            let wait = next_deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(wait, self.rx.recv()).await {
                Ok(Some(chunk)) => {
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() >= self.options.max_bytes {
                        break "max_bytes";
                    }
                    if let Some(re) = &self.options.until {
                        text_tail.push_str(&String::from_utf8_lossy(&chunk));
                        if text_tail.len() > 65536 {
                            let mut cut = text_tail.len() - 65536;
                            while !text_tail.is_char_boundary(cut) {
                                cut += 1;
                            }
                            text_tail.drain(..cut);
                        }
                        if re.is_match(&text_tail) {
                            break "until_pattern";
                        }
                    }
                    if quiet_enabled {
                        quiet_deadline =
                            Some(Instant::now() + Duration::from_millis(self.options.quiet_ms));
                    }
                }
                Ok(None) => break "timeout",
                Err(_) => {
                    if Instant::now() >= deadline {
                        break "timeout";
                    }
                    break "quiet";
                }
            }
        };
        self.session.untap(self.tap_id);
        Collected {
            buffer,
            stopped_by,
            started_at: self.started_at,
            ended_at: chrono::Utc::now(),
        }
    }
}

fn iso(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn session_port(session: &Session) -> (Value, Value) {
    let info = session.info();
    (json!(info.port), json!(info.baudrate))
}

/// Response text kept on an activity entry; the full bytes are in the capture.
const ACTIVITY_PREVIEW_CHARS: usize = 2000;

fn preview_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut preview: String = text.chars().take(ACTIVITY_PREVIEW_CHARS).collect();
    if text.chars().count() > ACTIVITY_PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

/// `POST /api/serial/:id/agent-exec`
pub async fn agent_exec(
    session: &Arc<Session>,
    body: &Value,
    bus: &EventBus,
    approvals: &Approvals,
    policy: ApprovalPolicy,
) -> Result<Value, ProbeXError> {
    let text = body.get("text").map(value_string).unwrap_or_default();
    let agent_id = body.get("agentId").map(value_string).unwrap_or_default();
    let hex_payload = match body.get("hex").map(value_string).filter(|s| !s.is_empty()) {
        Some(hex) => Some(probex_device::serial::parse_hex_payload(&hex)?),
        None => None,
    };
    if text.is_empty() && hex_payload.is_none() {
        return Err(ProbeXError::bad_request("text or hex is required"));
    }
    let display = match &hex_payload {
        Some(bytes) => format!("[hex] {}", probex_device::serial::format_hex(bytes)),
        None => text.clone(),
    };
    let gate_text = match &hex_payload {
        Some(bytes) => format!(
            "{text}\n{}",
            bytes.iter().map(|b| *b as char).collect::<String>()
        ),
        None => text.clone(),
    };
    let classified = classify_command(&gate_text);
    let risk = match classified {
        Some(risk) => Some(risk),
        None if policy == ApprovalPolicy::AllWrites && !approvals.has_write_grant(&agent_id) => {
            Some(write_gate())
        }
        None => None,
    };
    if let Some(risk) = risk {
        let (allowed, reason) = approvals
            .request(bus, &agent_id, &session.id, &display, risk)
            .await;
        session.audit(
            &Actor::Agent(if agent_id.is_empty() {
                "api".into()
            } else {
                agent_id.clone()
            }),
            "agent.approval",
            json!({ "command": display, "risk": risk.pattern_id }),
            if allowed { "allowed" } else { &reason },
        );
        if !allowed {
            bus.publish(json!({
                "type": "agent.command_denied",
                "agentId": agent_id,
                "sessionId": session.id,
                "port": session.info().port,
                "command": display,
                "risk": risk.pattern_id,
                "reason": reason,
            }));
            return Ok(json!({
                "ok": false,
                "denied": true,
                "denied_by": reason,
                "risk": risk.pattern_id,
                "text": display,
                "hint": format!("{}：{}", risk.hint, denial_hint(&reason)),
            }));
        }
    }
    let line_ending = body
        .get("lineEnding")
        .map(value_string)
        .unwrap_or_else(|| "crlf".into());
    let payload = hex_payload
        .unwrap_or_else(|| probex_device::serial::encode_text_payload(&text, &line_ending));
    let read_response = body.get("readResponse") != Some(&Value::Bool(false));
    let collector = read_response.then(|| {
        Collector::open(
            session,
            CollectOptions {
                quiet_ms: clamp_int(body.get("quietMs").unwrap_or(&Value::Null), 0, 10_000, 0)
                    as u64,
                duration_ms: clamp_int(
                    body.get("responseTimeoutMs").unwrap_or(&json!(2000)),
                    100,
                    60_000,
                    2000,
                ) as u64,
                max_bytes: clamp_int(
                    body.get("maxBytes").unwrap_or(&json!(262144)),
                    256,
                    4 * 1024 * 1024,
                    262_144,
                ) as usize,
                until: None,
            },
        )
    });
    let risk_id = risk.map(|r| r.pattern_id);
    bus.publish(json!({
        "type": "agent.command",
        "agentId": agent_id,
        "sessionId": session.id,
        "port": session.info().port,
        "command": display,
        "origin": "agent",
        "risk": risk_id,
    }));
    let (port, baudrate) = session_port(session);
    let actor = Actor::Agent(if agent_id.is_empty() {
        "api".into()
    } else {
        agent_id.clone()
    });
    let written = match session.write(&actor, payload).await {
        Ok(n) => n,
        Err(err) => {
            if let Some(c) = collector {
                let _ = c.release("write_failed");
            }
            bus.publish(json!({
                "type": "agent.command_failed",
                "agentId": agent_id,
                "sessionId": session.id,
                "port": session.info().port,
                "command": display,
                "message": err.message,
            }));
            return Ok(json!({
                "ok": false,
                "port": port,
                "baudrate": baudrate,
                "written_bytes": 0,
                "stopped_by": "write_failed",
                "error": err.message,
                "state": session.state(),
                "risk": risk_id,
            }));
        }
    };
    let Some(collector) = collector else {
        bus.publish(json!({
            "type": "agent.command_result",
            "agentId": agent_id,
            "sessionId": session.id,
            "port": port,
            "command": display,
            "writtenBytes": written,
            "responseBytes": 0,
            "elapsedMs": 0,
            "stoppedBy": "not_requested",
            "response": "",
        }));
        return Ok(json!({
            "ok": true,
            "port": port,
            "baudrate": baudrate,
            "written_bytes": written,
            "response": "",
            "response_bytes": 0,
            "elapsed_ms": 0,
            "stopped_by": "not_requested",
            "state": session.state(),
            "risk": risk_id,
        }));
    };
    let collected = collector.collect().await;
    bus.publish(json!({
        "type": "agent.command_result",
        "agentId": agent_id,
        "sessionId": session.id,
        "port": port,
        "command": display,
        "writtenBytes": written,
        "responseBytes": collected.buffer.len(),
        "elapsedMs": (collected.ended_at - collected.started_at).num_milliseconds(),
        "stoppedBy": collected.stopped_by,
        "response": preview_text(&collected.buffer),
    }));
    Ok(json!({
        "ok": true,
        "port": port,
        "baudrate": baudrate,
        "written_bytes": written,
        "response": String::from_utf8_lossy(&collected.buffer),
        "response_bytes": collected.buffer.len(),
        "elapsed_ms": (collected.ended_at - collected.started_at).num_milliseconds(),
        "stopped_by": collected.stopped_by,
        "started_at": iso(collected.started_at),
        "ended_at": iso(collected.ended_at),
        "state": session.state(),
        "risk": risk_id,
    }))
}

/// `POST /api/serial/:id/agent-capture` — observe only, never writes.
pub async fn agent_capture(session: &Arc<Session>, body: &Value) -> Result<Value, ProbeXError> {
    let until = match body
        .get("untilPattern")
        .map(value_string)
        .filter(|s| !s.is_empty())
    {
        Some(pattern) => Some(Regex::new(&pattern).map_err(|e| {
            ProbeXError::new(
                ErrorCode::BadRequest,
                format!("untilPattern is not a valid regular expression: {e}"),
            )
            .with_details(json!({ "code": "INVALID_UNTIL_PATTERN" }))
        })?),
        None => None,
    };
    let duration_s = body.get("durationS").and_then(value_f64);
    let duration_value = match duration_s {
        Some(s) => json!(s * 1000.0),
        None => Value::String("x".into()),
    };
    let collected = Collector::open(
        session,
        CollectOptions {
            quiet_ms: clamp_int(body.get("quietMs").unwrap_or(&Value::Null), 0, 10_000, 0) as u64,
            duration_ms: clamp_int(&duration_value, 100, 600_000, 5000) as u64,
            max_bytes: clamp_int(
                body.get("maxBytes").unwrap_or(&json!(1024 * 1024)),
                256,
                8 * 1024 * 1024,
                1024 * 1024,
            ) as usize,
            until,
        },
    )
    .collect()
    .await;
    Ok(json!({
        "ok": true,
        "raw_base64": base64::engine::general_purpose::STANDARD.encode(&collected.buffer),
        "response_bytes": collected.buffer.len(),
        "elapsed_ms": (collected.ended_at - collected.started_at).num_milliseconds(),
        "stopped_by": collected.stopped_by,
        "started_at": iso(collected.started_at),
        "ended_at": iso(collected.ended_at),
        "state": session.state(),
    }))
}

/// `POST /api/serial/:id/agent-session` — what the session is plus a tail.
pub fn agent_session_info(session: &Session, body: &Value) -> Value {
    let (total, tail_bytes) = session.log_snapshot();
    let wanted_bytes = clamp_int(
        body.get("tailBytes").unwrap_or(&Value::String("x".into())),
        256,
        TAIL_MAX_BYTES,
        TAIL_DEFAULT_BYTES,
    ) as usize;
    let wanted_lines = match body.get("tailLines").and_then(value_f64) {
        Some(n) if n > 0.0 => clamp_int(&json!(n), 1, TAIL_MAX_LINES, 0) as usize,
        _ => 0,
    };
    let truncated_by_bytes = total as usize > wanted_bytes;
    let slice: &[u8] = if tail_bytes.len() > wanted_bytes {
        &tail_bytes[tail_bytes.len() - wanted_bytes..]
    } else {
        &tail_bytes[..]
    };
    let mut tail = String::from_utf8_lossy(slice).into_owned();
    if truncated_by_bytes && tail.starts_with('\u{FFFD}') {
        tail = tail.chars().skip(1).collect();
    }
    let mut truncated_by_lines = false;
    if wanted_lines > 0 {
        let pieces: Vec<&str> = tail.split_inclusive('\n').collect();
        if pieces.len() > wanted_lines {
            tail = pieces[pieces.len() - wanted_lines..].concat();
            truncated_by_lines = true;
        }
    }
    let info = session.info();
    json!({
        "ok": true,
        "session_id": session.id,
        "type": info.kind,
        "state": info.state,
        "port": info.port,
        "baudrate": info.baudrate,
        "bytesize": info.bytesize,
        "parity": info.parity,
        "stopbits": info.stopbits,
        "flow_control": info.flow_control,
        "started_at": if info.started_at.is_empty() { Value::Null } else { json!(info.started_at) },
        "last_error": info.last_error,
        "module_hint": info.module_hint,
        "log_bytes": total,
        "tail_bytes": tail.len(),
        "tail_lines": if tail.is_empty() { 0 } else { split_lines(&tail).len() },
        "truncated": truncated_by_bytes || truncated_by_lines,
        "tail": tail,
    })
}

pub fn value_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn value_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

// ── External attachments ─────────────────────────────────────────────────

/// An attachment whose agent runs on another machine and reaches this app
/// through an SSH reverse tunnel, so its links point at a loopback port on
/// *its* host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// Loopback port the agent host connects to (the tunnel's listening end).
    pub port: u16,
    /// `Host` alias used in the generated SSH config snippet.
    pub ssh_host: String,
}

impl RemoteSpec {
    pub const DEFAULT_SSH_HOST: &'static str = "linux-agent";

    /// Read the optional `remote` request object. `null`, absent, `false` or
    /// `{"enabled": false}` mean a local agent.
    pub fn from_body(value: Option<&Value>, local_port: u16) -> Result<Option<Self>, ProbeXError> {
        let Some(value) = value else { return Ok(None) };
        let object = match value {
            Value::Bool(true) => serde_json::Map::new(),
            Value::Object(map) if map.get("enabled") != Some(&Value::Bool(false)) => map.clone(),
            _ => return Ok(None),
        };
        let port = match object.get("port") {
            None | Some(Value::Null) => local_port,
            Some(other) => value_f64(other)
                .filter(|p| p.fract() == 0.0 && (1.0..=65535.0).contains(p))
                .map(|p| p as u16)
                .ok_or_else(|| ProbeXError::bad_request("remote.port must be 1-65535"))?,
        };
        let ssh_host = {
            let raw = object.get("sshHost").map(value_string).unwrap_or_default();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Self::DEFAULT_SSH_HOST.to_string()
            } else {
                trimmed.to_string()
            }
        };
        if ssh_host.len() > 100
            || !ssh_host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
        {
            return Err(ProbeXError::bad_request(
                "remote.sshHost may only contain letters, digits and . _ - @",
            ));
        }
        Ok(Some(Self { port, ssh_host }))
    }

    pub fn public(&self) -> Value {
        json!({ "port": self.port, "sshHost": self.ssh_host })
    }
}

/// Port of an `http://host:port` endpoint.
pub fn endpoint_port(endpoint: &str) -> Option<u16> {
    endpoint
        .trim_end_matches('/')
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
}

/// The links an agent can be given instead of a config file. Both carry the
/// attachment's scoped token in the path, so they are as sensitive as the
/// token: loopback only, expiring, revocable, and never accepted for the
/// master token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideLanguage {
    En,
    Zh,
}

impl GuideLanguage {
    pub fn from_code(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        if value == "zh" || value.starts_with("zh-") {
            Self::Zh
        } else {
            Self::En
        }
    }

    pub fn from_value(value: Option<&Value>) -> Self {
        value
            .and_then(Value::as_str)
            .map(Self::from_code)
            .unwrap_or(Self::En)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Zh => "zh",
        }
    }
}

pub fn agent_links(token: &str, port: u16, language: GuideLanguage) -> Value {
    let base = format!("http://127.0.0.1:{port}");
    let guide = format!("{base}/agent/{token}?lang={}", language.code());
    let mcp = format!("{base}/mcp/{token}");
    let prompt = match language {
        GuideLanguage::En => format!(
            "I have authorised you to operate serial ports through ProbeTerm. Read {guide} first for instructions, then follow my requests."
        ),
        GuideLanguage::Zh => format!(
            "我已授权你通过 ProbeTerm 操作串口。请先读取 {guide} 获取说明，然后按我接下来的要求操作。"
        ),
    };
    json!({
        "guideUrl": guide,
        "mcpUrl": mcp,
        "prompt": prompt,
        "mcpAddCommand": format!("claude mcp add --transport http probeterm {mcp}"),
        "mcpConfig": { "mcpServers": { "probeterm": { "type": "http", "url": mcp } } },
    })
}

/// The SSH reverse tunnel that carries those links to another host. The
/// listening end is `127.0.0.1` only, so nothing is exposed to that host's
/// network.
pub fn remote_bundle(spec: &RemoteSpec, local_port: u16) -> Value {
    let forward = format!("127.0.0.1:{}:127.0.0.1:{local_port}", spec.port);
    json!({
        "sshConfig": format!(
            "Host {host}\n    HostName <agent-host>\n    User <user>\n    RemoteForward {forward}\n    ExitOnForwardFailure yes\n    ServerAliveInterval 30\n    ServerAliveCountMax 3\n",
            host = spec.ssh_host,
        ),
        "sshCommand": format!(
            "ssh -N -T -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o ServerAliveCountMax=3 -R {forward} <user>@<agent-host>"
        ),
        "verifyCommand": format!("curl -fsS http://127.0.0.1:{}/api/health", spec.port),
    })
}

/// A serial session an attachment covers, for the guide.
pub struct GuideSession {
    pub session_id: String,
    pub port: String,
    pub baudrate: Option<u32>,
    pub note: String,
    /// Compact Work Memory file pointer for a local attachment. Remote callers
    /// cannot read this machine's files, so they keep the structured tools.
    pub memory_pointer: Option<String>,
}

impl GuideSession {
    fn line(&self) -> String {
        let baud = self
            .baudrate
            .map(|b| format!(", {b} baud"))
            .unwrap_or_default();
        let note = if self.note.is_empty() {
            String::new()
        } else {
            format!(" — {}", self.note)
        };
        format!(
            "`{}`{baud}{note} — session `{}`",
            self.port, self.session_id
        )
    }
}

/// Longest note kept per port.
pub const PORT_NOTE_MAX_CHARS: usize = 60;

/// `portNotes` from an attach request: `{sessionId: "image A"}`, kept only for
/// the sessions being authorised, single-line and bounded, since the text ends
/// up in instructions an agent reads.
pub fn parse_port_notes(body: &Value, session_ids: &[String]) -> HashMap<String, String> {
    let Some(map) = body.get("portNotes").and_then(Value::as_object) else {
        return HashMap::new();
    };
    map.iter()
        .filter(|(id, _)| session_ids.contains(id))
        .filter_map(|(id, value)| {
            let text: String = value_string(value)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(PORT_NOTE_MAX_CHARS)
                .collect();
            (!text.is_empty()).then(|| (id.clone(), text))
        })
        .collect()
}

/// Plain-text instructions an agent with a shell can follow with `curl` alone
/// (`GET /agent/<token>`), so the whole hand-over can be one link.
pub fn agent_guide(
    attachment: &Attachment,
    base_url: &str,
    sessions: &[GuideSession],
    language: GuideLanguage,
) -> String {
    match language {
        GuideLanguage::En => agent_guide_english(attachment, base_url, sessions),
        GuideLanguage::Zh => agent_guide_chinese(attachment, base_url, sessions),
    }
}

fn agent_guide_english(
    attachment: &Attachment,
    base_url: &str,
    sessions: &[GuideSession],
) -> String {
    let writable = attachment.mode == "write";
    let token = &attachment.token;
    let mut out = String::new();
    out.push_str("# ProbeTerm serial access\n\n");
    out.push_str(&format!(
        "You have been authorised by the user to operate the serial ports below through ProbeTerm, which holds the hardware. Access: {}. Expires: {}.\n\n",
        if writable { "read + write" } else { "read-only (observe and read logs only)" },
        attachment.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    ));
    out.push_str("## Ports\n\n");
    for session in sessions {
        out.push_str(&format!("- {}\n", session.line()));
    }
    if sessions.len() > 1 {
        out.push_str("\nSeveral ports are authorised and may be the same kind of module. The session id in each URL picks the device: check it against the port and note above before every command, never assume a default, and ask the user when it is unclear which device is meant.\n");
    }
    let sid = sessions
        .first()
        .map(|s| s.session_id.as_str())
        .unwrap_or("<session>");
    let header = format!("-H 'x-probex-token: {token}' -H 'content-type: application/json'");
    out.push_str("\nEvery request needs the header `x-probex-token` (included in the commands below). Use these ports only; others are refused.\n\n");
    out.push_str("## Send a command and read the reply\n\n");
    if writable {
        out.push_str(&format!(
            "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-exec' {header} \\\n  -d '{{\"text\":\"AT\",\"quietMs\":300,\"responseTimeoutMs\":3000}}'\n```\n\n"
        ));
        out.push_str("`text` is sent followed by a line ending (`lineEnding`: `crlf` default, `cr`, `lf`, `none`); use `hex` instead of `text` for raw bytes. The JSON reply has `response` (the device's text), `stopped_by` (`quiet`, `timeout`, ...) and `written_bytes`. Raise `quietMs`/`responseTimeoutMs` for slow commands.\n\n");
    } else {
        out.push_str("Not available: this authorisation is read-only, `agent-exec` is refused (HTTP 403).\n\n");
    }
    out.push_str("## Observe the log without sending anything\n\n");
    out.push_str(&format!(
        "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-capture' {header} \\\n  -d '{{\"durationS\":5}}'\n```\n\n"
    ));
    out.push_str("Or stop early on a pattern: `{\"untilPattern\":\"login:\",\"durationS\":30}`. The reply's `raw_base64` is the captured bytes (base64) and `stopped_by` says why it ended.\n\n");
    out.push_str("## Session state and recent output\n\n");
    out.push_str(&format!(
        "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-session' {header} -d '{{\"tailLines\":50}}'\n```\n\n"
    ));
    if attachment.memory_access && !attachment.memory_board_ids.is_empty() {
        out.push_str("## Work Memory\n\n");
        let local = attachment.remote.is_none() && attachment.tunnel.is_none();
        if local {
            out.push_str("Board history is kept as plain-text day files. Grep the relevant file before diagnosing; never read a whole file. Older days are `.log.gz` beside today's file (`zgrep -n <pattern> <file.gz>`). Call `work_memory_info` only when you need the current path or counts. Raw evidence remains in captures.\n");
            let mut seen = HashSet::new();
            for session in sessions {
                if let Some(pointer) = &session.memory_pointer {
                    if seen.insert(pointer.as_str()) {
                        out.push_str(&format!("- {pointer}\n"));
                    }
                }
            }
            for board_id in &attachment.memory_board_ids {
                let listed = sessions.iter().any(|session| {
                    session.memory_pointer.as_deref().is_some_and(|pointer| {
                        pointer.starts_with(&format!("Work Memory {board_id}:"))
                    })
                });
                if !listed {
                    out.push_str(&format!(
                        "- `{board_id}` (call `work_memory_info` for today's file)\n"
                    ));
                }
            }
        } else {
            out.push_str("You may query normalised history only for the board(s) below through `work_memory_info`, `work_memory_search`, `work_memory_context`, and `work_memory_day` (or `/api/work-memory/*`). Remote callers cannot read the desktop's local Work Memory files; use these tools, fetch context only when needed, and treat captures as the raw evidence.\n");
            for board_id in &attachment.memory_board_ids {
                out.push_str(&format!("- `{board_id}`\n"));
            }
        }
        out.push('\n');
    }
    out.push_str("## Rules\n\n");
    out.push_str("- The user is watching the terminal; every command you send is shown there and recorded.\n");
    out.push_str("- Dangerous commands (reboot, flash writes, `rm -rf`, ...) are held until the user approves them in ProbeTerm, for up to 2 minutes. If a reply has `\"denied\": true`, tell the user and stop; do not retry or reword the command to get around it.\n");
    out.push_str("- Prefer short, specific commands, and check `response` before the next step. If the session is gone (HTTP 401/404) the user has revoked or closed it: stop and ask.\n\n");
    out.push_str("## Optional: as an MCP server\n\n");
    let mcp = format!("{base_url}/mcp/{token}");
    out.push_str(&format!(
        "Tools `serial_send`, `serial_capture`, `session_info`, `serial_read`, `log_grep`, ... are also served over MCP (Streamable HTTP) at `{mcp}`. Claude Code: `claude mcp add --transport http probeterm {mcp}`; Codex: `codex mcp add probeterm --url {mcp}`; Gemini CLI: `gemini mcp add --transport http probeterm {mcp}`; other clients: add a user-level HTTP MCP server named `probeterm` with that URL.\n"
    ));
    out
}

fn agent_guide_chinese(
    attachment: &Attachment,
    base_url: &str,
    sessions: &[GuideSession],
) -> String {
    let writable = attachment.mode == "write";
    let token = &attachment.token;
    let mut out = String::new();
    out.push_str("# ProbeTerm 串口访问\n\n");
    out.push_str(&format!(
        "你已获得用户授权，可通过 ProbeTerm 操作以下串口。ProbeTerm 持有硬件连接。权限：{}。到期时间：{}。\n\n",
        if writable {
            "读写（可发送命令）"
        } else {
            "只读（只能观察日志，不能发送命令）"
        },
        attachment
            .expires_at
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    ));
    out.push_str("## 串口\n\n");
    for session in sessions {
        out.push_str(&format!("- {}\n", session.line()));
    }
    if sessions.len() > 1 {
        out.push_str("\n本次授权包含多个串口，它们可能是同一类模组。每个 URL 中的会话 ID 决定操作哪个设备：每次发送命令前都要对照上面的端口和备注，不能假设默认端口；无法确定目标设备时先询问用户。\n");
    }
    let sid = sessions
        .first()
        .map(|s| s.session_id.as_str())
        .unwrap_or("<session>");
    let header = format!("-H 'x-probex-token: {token}' -H 'content-type: application/json'");
    out.push_str("\n每个请求都必须包含 `x-probex-token` 请求头（下面的命令已经包含）。只能使用这些串口，访问其他串口会被拒绝。\n\n");
    out.push_str("## 发送命令并读取回复\n\n");
    if writable {
        out.push_str(&format!(
            "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-exec' {header} \\\n  -d '{{\"text\":\"AT\",\"quietMs\":300,\"responseTimeoutMs\":3000}}'\n```\n\n"
        ));
        out.push_str("`text` 发送后会附加行结束符（`lineEnding` 默认是 `crlf`，也可用 `cr`、`lf`、`none`）；发送原始字节时改用 `hex`。JSON 回复包含 `response`（设备返回的文本）、`stopped_by`（`quiet`、`timeout` 等）和 `written_bytes`。命令较慢时请调大 `quietMs` / `responseTimeoutMs`。\n\n");
    } else {
        out.push_str("不可用：本次授权为只读，`agent-exec` 会被拒绝（HTTP 403）。\n\n");
    }
    out.push_str("## 只观察日志，不发送任何内容\n\n");
    out.push_str(&format!(
        "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-capture' {header} \\\n  -d '{{\"durationS\":5}}'\n```\n\n"
    ));
    out.push_str("也可以在匹配到内容时提前结束：`{\"untilPattern\":\"login:\",\"durationS\":30}`。回复中的 `raw_base64` 是捕获数据的 base64，`stopped_by` 说明结束原因。\n\n");
    out.push_str("## 会话状态和最近输出\n\n");
    out.push_str(&format!(
        "```bash\ncurl -s -X POST '{base_url}/api/serial/{sid}/agent-session' {header} -d '{{\"tailLines\":50}}'\n```\n\n"
    ));
    if attachment.memory_access && !attachment.memory_board_ids.is_empty() {
        out.push_str("## Work Memory\n\n");
        let local = attachment.remote.is_none() && attachment.tunnel.is_none();
        if local {
            out.push_str("板卡历史按天保存为纯文本文件。排查前先用 grep 查询相关日文件，不要整文件读取；更早的日期在当天文件旁以 `.log.gz` 保存（用 `zgrep -n <pattern> <file.gz>`）。只有需要当前路径或统计时才调用 `work_memory_info`。原始证据仍以 capture 为准。\n");
            let mut seen = HashSet::new();
            for session in sessions {
                if let Some(pointer) = &session.memory_pointer {
                    if seen.insert(pointer.as_str()) {
                        out.push_str(&format!("- {pointer}\n"));
                    }
                }
            }
            for board_id in &attachment.memory_board_ids {
                let listed = sessions.iter().any(|session| {
                    session.memory_pointer.as_deref().is_some_and(|pointer| {
                        pointer.starts_with(&format!("Work Memory {board_id}:"))
                    })
                });
                if !listed {
                    out.push_str(&format!(
                        "- `{board_id}`（需要当天文件路径时调用 `work_memory_info`）\n"
                    ));
                }
            }
        } else {
            out.push_str("你只能通过 `work_memory_info`、`work_memory_search`、`work_memory_context`、`work_memory_day`（或 `/api/work-memory/*`）查询下列板卡的历史。远程调用者不能读取桌面的本地 Work Memory 文件；请使用这些工具，按需读取上下文，原始证据仍以 capture 为准。\n");
            for board_id in &attachment.memory_board_ids {
                out.push_str(&format!("- `{board_id}`\n"));
            }
        }
        out.push('\n');
    }
    out.push_str("## 规则\n\n");
    out.push_str("- 用户正在查看终端；你发送的每条命令都会显示并记录在那里。\n");
    out.push_str("- 危险命令（重启、刷写、`rm -rf` 等）会暂存，等待用户在 ProbeTerm 中批准，最长等待 2 分钟。如果回复带有 `\"denied\": true`，告诉用户并停止；不要重试或改写命令来绕过拒绝。\n");
    out.push_str("- 优先发送简短、明确的命令，并在下一步前检查 `response`。如果会话不存在（HTTP 401/404），说明用户已撤销或关闭访问：停止操作并询问用户。\n\n");
    out.push_str("## 可选：作为 MCP 服务器\n\n");
    let mcp = format!("{base_url}/mcp/{token}");
    out.push_str(&format!(
        "也可以通过 MCP（Streamable HTTP）使用 `serial_send`、`serial_capture`、`session_info`、`serial_read`、`log_grep` 等工具，地址为 `{mcp}`。Claude Code：`claude mcp add --transport http probeterm {mcp}`；Codex：`codex mcp add probeterm --url {mcp}`；Gemini CLI：`gemini mcp add --transport http probeterm {mcp}`；其他客户端：在用户级 MCP 配置中添加名为 `probeterm` 的 HTTP 服务器，并填写该地址。\n"
    ));
    out
}

/// The one block of text the user pastes into the agent: it says what was
/// granted and has the agent connect itself (check the link, read the guide,
/// optionally register the MCP server), so nothing has to be configured by hand
/// on the agent's side. `manual_tunnel` is a remote attachment whose `ssh -R`
/// the user runs themselves, so a refused connection has a known cause.
pub fn agent_handover(
    attachment: &Attachment,
    port: u16,
    sessions: &[GuideSession],
    manual_tunnel: bool,
    language: GuideLanguage,
) -> String {
    match language {
        GuideLanguage::En => agent_handover_english(attachment, port, sessions, manual_tunnel),
        GuideLanguage::Zh => agent_handover_chinese(attachment, port, sessions, manual_tunnel),
    }
}

fn agent_handover_english(
    attachment: &Attachment,
    port: u16,
    sessions: &[GuideSession],
    manual_tunnel: bool,
) -> String {
    let links = agent_links(&attachment.token, port, GuideLanguage::En);
    let guide = links["guideUrl"].as_str().unwrap_or_default();
    let mcp = links["mcpUrl"].as_str().unwrap_or_default();
    let access = if attachment.mode == "write" {
        "read + write (commands may be sent)"
    } else {
        "read-only (log observation only; commands cannot be sent)"
    };
    let expires = attachment
        .expires_at
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M");
    let mut out = format!(
        "I have authorised you in ProbeTerm to operate the serial ports below. Access: {access}. Valid until {expires}.\n"
    );
    for session in sessions {
        out.push_str(&format!("- {}\n", session.line()));
    }
    out.push_str("\nConnect in this order, then tell me the result in one or two sentences and wait for my instructions:\n");
    out.push_str(&format!(
        "1. Run `curl -fsS '{guide}'` and read and follow the returned instructions (how to send commands, read logs, and how dangerous commands need my approval in ProbeTerm).\n"
    ));
    if manual_tunnel {
        out.push_str("   If the connection is refused, the `ssh -R` tunnel on Windows has not been established. Tell me; do not try other addresses or ports.\n");
    } else {
        out.push_str("   If the connection fails, tell me; do not try other addresses or ports.\n");
    }
    out.push_str(&format!(
        "2. Register ProbeTerm as a user-level MCP server (name `probeterm`, Streamable HTTP, URL `{mcp}`), so later sessions do not need this block pasted again. Run the command for your client:\n\
         \x20  - Claude Code: `claude mcp remove probeterm >/dev/null 2>&1; claude mcp add --transport http probeterm {mcp}`\n\
         \x20  - Codex: `codex mcp remove probeterm >/dev/null 2>&1; codex mcp add probeterm --url {mcp}`\n\
         \x20  - Gemini CLI: `gemini mcp remove probeterm >/dev/null 2>&1; gemini mcp add --transport http probeterm {mcp}`\n\
         \x20  - Other MCP agents: add or replace a user-level HTTP server named `probeterm` with that URL; do not add it to a project repository config. If MCP is unsupported, skip this step.\n\
         \x20  Registration takes effect in new sessions. In the current session, use the curl endpoints from step 1.\n"
    ));
    if sessions.len() > 1 {
        out.push_str("3. Multiple serial ports are authorised. Name the target port for every operation; ask me first if you are unsure which device is meant.\n");
    }
    out.push_str("The links contain an access token. Do not write it to files or logs, and do not commit it to a repository.\n");
    out
}

fn agent_handover_chinese(
    attachment: &Attachment,
    port: u16,
    sessions: &[GuideSession],
    manual_tunnel: bool,
) -> String {
    let links = agent_links(&attachment.token, port, GuideLanguage::Zh);
    let guide = links["guideUrl"].as_str().unwrap_or_default();
    let mcp = links["mcpUrl"].as_str().unwrap_or_default();
    let access = if attachment.mode == "write" {
        "读写（可发送命令）"
    } else {
        "只读（只能观察日志，不能发送命令）"
    };
    let expires = attachment
        .expires_at
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M");
    let mut out =
        format!("我已在 ProbeTerm 中授权你操作以下串口，权限：{access}，有效期至 {expires}。\n");
    for session in sessions {
        out.push_str(&format!("- {}\n", session.line()));
    }
    out.push_str("\n请按顺序完成接入，然后用一两句话告诉我结果，再等待我的指令：\n");
    out.push_str(&format!(
        "1. 运行 `curl -fsS '{guide}'`，阅读并严格遵守返回的说明（如何发命令、读日志、危险命令需我在 ProbeTerm 里确认）。\n"
    ));
    if manual_tunnel {
        out.push_str("   如果连接被拒绝，说明 Windows 上的 ssh -R 隧道还没建立，告诉我即可，不要自行尝试其他地址或端口。\n");
    } else {
        out.push_str("   如果连接失败，告诉我即可，不要自行尝试其他地址或端口。\n");
    }
    out.push_str(&format!(
        "2. 把 ProbeTerm 注册为用户级 MCP 服务器（名称 `probeterm`，Streamable HTTP，地址 `{mcp}`），以后新会话无需再粘贴本段。按你自己的类型选一条执行：\n\
         \x20  - Claude Code：`claude mcp remove probeterm >/dev/null 2>&1; claude mcp add --transport http probeterm {mcp}`\n\
         \x20  - Codex：`codex mcp remove probeterm >/dev/null 2>&1; codex mcp add probeterm --url {mcp}`\n\
         \x20  - Gemini CLI：`gemini mcp remove probeterm >/dev/null 2>&1; gemini mcp add --transport http probeterm {mcp}`\n\
         \x20  - 其他支持 MCP 的 agent：在用户级 MCP 配置里添加或覆盖同名 HTTP 服务器 `probeterm`，不要写进项目仓库里的配置；不支持 MCP 就跳过此步。\n\
         \x20  注册在新会话生效；当前会话直接用第 1 步说明里的 curl 接口即可。\n"
    ));
    if sessions.len() > 1 {
        out.push_str(
            "3. 这里有多个串口，每次操作都必须明确指定目标串口，不确定是哪一个时先问我。\n",
        );
    }
    out.push_str("链接里含有访问令牌，不要写入文件、日志或提交到仓库。\n");
    out
}

/// The automatic reverse tunnel an attachment owns: ProbeTerm's own SSH session
/// to the agent's host forwards a loopback port there back to this app.
/// Dropping the last handle stops the tunnel, so it lives exactly as long as
/// the attachment (detach, expiry, shutdown).
pub struct TunnelLease {
    pub ssh_session_id: String,
    pub host: String,
    pub port: u16,
    release: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl TunnelLease {
    pub fn new(
        ssh_session_id: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        release: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            ssh_session_id: ssh_session_id.into(),
            host: host.into(),
            port,
            release: Mutex::new(Some(Box::new(release))),
        }
    }

    pub fn public(&self) -> Value {
        json!({ "sshSessionId": self.ssh_session_id, "host": self.host, "port": self.port })
    }
}

impl Drop for TunnelLease {
    fn drop(&mut self) {
        let release = self.release.get_mut().ok().and_then(Option::take);
        if let Some(release) = release {
            release();
        }
    }
}

impl std::fmt::Debug for TunnelLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelLease")
            .field("ssh_session_id", &self.ssh_session_id)
            .field("host", &self.host)
            .field("port", &self.port)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub attach_id: String,
    pub session_id: String,
    pub session_ids: Vec<String>,
    pub mode: String,
    pub label: String,
    pub token: String,
    pub created_at: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<String>,
    pub tool_calls: u64,
    pub config_path: PathBuf,
    pub remote: Option<RemoteSpec>,
    pub tunnel: Option<Arc<TunnelLease>>,
    /// The user's note per session id, e.g. which image a port runs.
    pub notes: HashMap<String, String>,
    /// Whether this attachment may query Work Memory for its board scope.
    pub memory_access: bool,
    /// Board ids reachable through the attachment's authorised sessions.
    pub memory_board_ids: Vec<String>,
    /// `manual`, `requires_restart` or `failed`; updated by client setup.
    pub setup_state: String,
    pub setup_client: Option<String>,
    /// `dangerous_only` (default) or `all_writes`.
    pub approval_policy: String,
}

pub fn attach_command(config_path: &std::path::Path) -> String {
    format!(
        "claude --mcp-config \"{}\" --strict-mcp-config --allowedTools \"mcp__probeterm__*\"",
        config_path.display()
    )
}

impl Attachment {
    pub fn public(&self) -> Value {
        json!({
            "attachId": self.attach_id,
            "sessionId": self.session_id,
            "sessionIds": self.session_ids,
            "mode": self.mode,
            "label": self.label,
            "createdAt": self.created_at,
            "expiresAt": self.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "lastUsedAt": self.last_used_at,
            "toolCalls": self.tool_calls,
            "configPath": self.config_path.display().to_string(),
            "command": match &self.remote {
                Some(spec) => {
                    agent_links(&self.token, spec.port, GuideLanguage::En)["mcpAddCommand"].clone()
                }
                None => json!(attach_command(&self.config_path)),
            },
            "remote": self.remote.as_ref().map(RemoteSpec::public),
            "tunnel": self.tunnel.as_ref().map(|t| t.public()),
            "notes": self.notes,
            "memoryAccess": self.memory_access,
            "memoryBoardIds": self.memory_board_ids,
            "setupState": self.setup_state,
            "setupClient": self.setup_client,
            "approvalPolicy": self.approval_policy,
        })
    }

    pub fn note_for(&self, session_id: &str) -> &str {
        self.notes.get(session_id).map(String::as_str).unwrap_or("")
    }

    /// Only its own session routes and, when enabled, scoped Work Memory
    /// queries. The memory routes are POST-only too.
    pub fn allows_route(&self, method: &str, path: &str) -> bool {
        static ROUTE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"^/api/serial/([^/]+)/(agent-exec|agent-capture|agent-session|reset|terminal-act|agent-send-file|agent-screen)$").unwrap()
        });
        if method != "POST" {
            return false;
        }
        if path == "/api/work-memory/search"
            || path == "/api/work-memory/info"
            || path == "/api/work-memory/context"
            || path == "/api/work-memory/day-text"
        {
            return self.memory_access && !self.memory_board_ids.is_empty();
        }
        if path == "/api/agent/sessions" {
            return true;
        }
        let Some(caps) = ROUTE.captures(path) else {
            return false;
        };
        let session = percent_decode(&caps[1]);
        if !self.session_ids.contains(&session) {
            return false;
        }
        let write_route = matches!(
            &caps[2],
            "agent-exec" | "reset" | "terminal-act" | "agent-send-file"
        );
        !write_route || self.mode == "write"
    }
}

pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            if let Ok(b) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionInfo;

    #[test]
    fn classifier_matches_legacy_patterns() {
        assert_eq!(classify_command("reboot").unwrap().pattern_id, "reboot");
        assert_eq!(classify_command("mtd write x").unwrap().pattern_id, "flash");
        assert_eq!(
            classify_command("rm -rf /").unwrap().pattern_id,
            "destructive"
        );
        assert!(classify_command("ls -la").is_none());
        assert!(classify_command("AT+CFUN=1").is_none());
    }

    #[test]
    fn clamp_matches_js() {
        assert_eq!(clamp_int(&json!(5.6), 0, 10, 3), 6);
        assert_eq!(clamp_int(&json!("abc"), 0, 10, 3), 3);
        assert_eq!(clamp_int(&Value::Null, 1, 10, 3), 1);
        assert_eq!(clamp_int(&json!(99), 0, 10, 3), 10);
    }

    #[test]
    fn attachment_scope() {
        let a = Attachment {
            attach_id: "atc".into(),
            session_id: "s1".into(),
            session_ids: vec!["s1".into()],
            mode: "read".into(),
            label: String::new(),
            token: String::new(),
            created_at: String::new(),
            expires_at: chrono::Utc::now(),
            last_used_at: None,
            tool_calls: 0,
            config_path: PathBuf::from("/tmp/x.json"),
            remote: None,
            tunnel: None,
            notes: HashMap::new(),
            memory_access: false,
            memory_board_ids: Vec::new(),
            setup_state: "manual".into(),
            setup_client: None,
            approval_policy: APPROVAL_DANGEROUS_ONLY.into(),
        };
        assert!(a.allows_route("POST", "/api/serial/s1/agent-capture"));
        assert!(!a.allows_route("POST", "/api/serial/s1/agent-exec"));
        assert!(!a.allows_route("POST", "/api/serial/s2/agent-capture"));
        assert!(!a.allows_route("GET", "/api/sessions"));
    }

    #[tokio::test]
    async fn approvals_answer_and_release() {
        let bus = EventBus::default();
        let approvals = Approvals::default();
        let mut rx = bus.subscribe();
        let a2 = approvals.clone();
        let bus2 = bus.clone();
        let pending = tokio::spawn(async move {
            a2.request(
                &bus2,
                "agt",
                "s1",
                "reboot",
                classify_command("reboot").unwrap(),
            )
            .await
        });
        let request = loop {
            if let crate::bus::BusEvent::Json(v) = rx.recv().await.unwrap() {
                break v;
            }
        };
        let id = request["requestId"].as_str().unwrap().to_string();
        assert_eq!(
            approvals.answer(&id, "other", true)["reason"],
            "agent_mismatch"
        );
        assert_eq!(approvals.answer(&id, "agt", true)["allowed"], true);
        assert_eq!(pending.await.unwrap(), (true, "allowed".into()));
    }

    #[tokio::test]
    async fn capture_stops_on_pattern() {
        let session = Session::new(
            "s".into(),
            SessionInfo::default(),
            EventBus::default(),
            None,
            None,
        );
        let s2 = session.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            s2.ingest(b"booting...\r\n");
            s2.ingest(b"login: ");
        });
        let result = agent_capture(&session, &json!({"untilPattern": "login:", "durationS": 5}))
            .await
            .unwrap();
        assert_eq!(result["stopped_by"], "until_pattern");
    }

    #[test]
    fn session_info_tail_lines() {
        let session = Session::new(
            "s".into(),
            SessionInfo::default(),
            EventBus::default(),
            None,
            None,
        );
        session.ingest(b"a\nb\nc\n");
        let info = agent_session_info(&session, &json!({"tailLines": 2}));
        assert_eq!(info["tail"], "b\nc\n");
        assert_eq!(info["truncated"], true);
        assert_eq!(info["log_bytes"], 6);
    }
}

#[cfg(test)]
mod approval_audit_tests {
    use super::*;
    use crate::session::{BoxFuture, SessionInfo};
    use crate::Transport;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    struct CaptureTransport {
        bytes: StdArc<StdMutex<Vec<u8>>>,
    }

    impl crate::session::RemoteTransport for CaptureTransport {
        fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>> {
            Box::pin(async move {
                let count = bytes.len();
                self.bytes.lock().unwrap().extend_from_slice(&bytes);
                Ok(count)
            })
        }
        fn close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[tokio::test]
    async fn all_writes_policy_gates_harmless_commands_and_attachment_grant_skips_only_generic_writes(
    ) {
        let bytes = StdArc::new(StdMutex::new(Vec::new()));
        let session = Session::new(
            "s1".into(),
            SessionInfo {
                kind: "serial".into(),
                state: "connected".into(),
                port: Some("COM9".into()),
                ..Default::default()
            },
            EventBus::default(),
            None,
            None,
        );
        session.set_transport(Transport::Remote(StdArc::new(CaptureTransport {
            bytes: bytes.clone(),
        })));
        let bus = EventBus::default();
        let approvals = Approvals::default();
        let mut rx = bus.subscribe();
        let answering = approvals.clone();
        tokio::spawn(async move {
            while let Ok(crate::bus::BusEvent::Json(v)) = rx.recv().await {
                if v["type"] == "agent.confirm_request" {
                    assert_eq!(v["risk"], "write");
                    assert_eq!(
                        answering.answer_with_scope(
                            v["requestId"].as_str().unwrap(),
                            "agt",
                            true,
                            "attachment"
                        )["scope"],
                        "attachment"
                    );
                }
            }
        });
        let first = agent_exec(
            &session,
            &json!({ "text": "AT", "agentId": "agt" }),
            &bus,
            &approvals,
            ApprovalPolicy::AllWrites,
        )
        .await
        .unwrap();
        assert_eq!(first["ok"], true);
        assert!(approvals.has_write_grant("agt"));
        assert_eq!(&*bytes.lock().unwrap(), b"AT\r\n");

        // The grant skips another generic write without asking again.
        let second = agent_exec(
            &session,
            &json!({ "text": "AT+CSQ", "agentId": "agt" }),
            &bus,
            &approvals,
            ApprovalPolicy::AllWrites,
        )
        .await
        .unwrap();
        assert_eq!(second["ok"], true);
        assert!(bytes.lock().unwrap().ends_with(b"AT+CSQ\r\n"));

        // A dangerous command still asks every time.
        let mut deny_rx = bus.subscribe();
        let deny = approvals.clone();
        let denier = tokio::spawn(async move {
            while let Ok(crate::bus::BusEvent::Json(v)) = deny_rx.recv().await {
                if v["type"] == "agent.confirm_request" {
                    assert_eq!(v["risk"], "reboot");
                    return deny.answer(v["requestId"].as_str().unwrap(), "agt", false);
                }
            }
            json!({})
        });
        let denied = agent_exec(
            &session,
            &json!({ "text": "reboot", "agentId": "agt" }),
            &bus,
            &approvals,
            ApprovalPolicy::AllWrites,
        )
        .await
        .unwrap();
        assert_eq!(denied["denied"], true);
        assert_eq!(denied["denied_by"], "user_denied");
        let verdict = denier.await.unwrap();
        assert_eq!(verdict["allowed"], false);
    }

    #[tokio::test]
    async fn denied_dangerous_command_is_audited_and_not_written() {
        let events: StdArc<StdMutex<Vec<probex_domain::AuditEvent>>> = StdArc::default();
        let sink_events = events.clone();
        let audit = crate::audit::AuditSink::new(move |e| sink_events.lock().unwrap().push(e));
        let bus = EventBus::default();
        let session = Session::new(
            "s1".into(),
            SessionInfo::default(),
            bus.clone(),
            None,
            Some(audit),
        );
        let approvals = Approvals::default();
        let mut rx = bus.subscribe();
        let answering = approvals.clone();
        tokio::spawn(async move {
            while let Ok(crate::bus::BusEvent::Json(v)) = rx.recv().await {
                if v["type"] == "agent.confirm_request" {
                    answering.answer(v["requestId"].as_str().unwrap(), "agt", false);
                }
            }
        });
        let result = agent_exec(
            &session,
            &json!({ "text": "reboot", "agentId": "agt" }),
            &bus,
            &approvals,
            ApprovalPolicy::DangerousOnly,
        )
        .await
        .unwrap();
        assert_eq!(result["denied"], true);
        assert_eq!(result["denied_by"], "user_denied");
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 1, "only the decision, no write");
        assert_eq!(recorded[0].action, "agent.approval");
        assert_eq!(recorded[0].result, "user_denied");
        assert_eq!(recorded[0].actor, "agent:agt");
    }
}
