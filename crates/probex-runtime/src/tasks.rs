//! In-app AI agent tasks.
//!
//! The agent is an external CLI (`claude`) given an MCP config that routes back
//! into this app with a token. It never receives built-in shell tools
//! (`--restricted`), so the audited MCP tools are its only route to the device.
//! Budget (turns, wall clock, tool calls) is enforced here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError};
use regex::Regex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::agent::{clamp_int, Approvals};
use crate::bus::EventBus;
use crate::ids::new_id;
use crate::ProbeXService;

pub const DEFAULT_MAX_TURNS: i64 = 24;
pub const DEFAULT_WALL_MS: i64 = 300_000;

/// How to launch our own MCP server (the `probeterm mcp` mode of this binary).
#[derive(Debug, Clone)]
pub struct McpLauncher {
    pub command: String,
    pub prefix_args: Vec<String>,
}

impl McpLauncher {
    pub fn current_exe() -> Self {
        Self {
            command: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "probeterm".into()),
            prefix_args: Vec::new(),
        }
    }
}

struct TaskState {
    session_id: String,
    stop: Option<tokio::sync::oneshot::Sender<&'static str>>,
}

#[derive(Clone, Default)]
pub struct AgentTasks {
    inner: Arc<Mutex<HashMap<String, TaskState>>>,
}

impl AgentTasks {
    /// The agent (if any) holding one of these sessions.
    pub fn holder_of(&self, session_ids: &[String]) -> Option<(String, String)> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .find(|(_, t)| session_ids.contains(&t.session_id))
            .map(|(id, t)| (id.clone(), t.session_id.clone()))
    }

    pub fn stop(&self, agent_id: &str, reason: &'static str) -> bool {
        let mut map = self.inner.lock().unwrap();
        match map.get_mut(agent_id).and_then(|t| t.stop.take()) {
            Some(tx) => {
                let _ = tx.send(reason);
                true
            }
            None => map.contains_key(agent_id),
        }
    }

    pub fn stop_for_session(&self, session_id: &str, bus: &EventBus, approvals: &Approvals) {
        let ids: Vec<String> = self
            .inner
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, t)| t.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            approvals.release(bus, &id, Some(session_id), "agent_stopped");
            self.stop(&id, "budget");
        }
    }

    /// Wait until every task has finished (its CLI child killed), up to
    /// `timeout`. Used at shutdown: the process is about to exit and nothing
    /// else will reap a child that was only asked to stop.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.inner.lock().unwrap().is_empty() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    pub fn stop_all(&self, bus: &EventBus, approvals: &Approvals) {
        let ids: Vec<(String, String)> = self
            .inner
            .lock()
            .unwrap()
            .iter()
            .map(|(id, t)| (id.clone(), t.session_id.clone()))
            .collect();
        for (id, sid) in ids {
            approvals.release(bus, &id, Some(&sid), "server_stopped");
            self.stop(&id, "budget");
        }
    }
}

pub fn build_agent_prompt(
    question: &str,
    info: &crate::SessionInfo,
    max_turns: i64,
    wall_ms: i64,
    memory_pointer: Option<&str>,
) -> String {
    let mut lines: Vec<String> = vec![
        "你是 ProbeTerm 的模块调试助手，正在通过 MCP 工具驱动一个**已经打开**的串口会话。".into(),
        String::new(),
        "## 工作方式".into(),
        String::new(),
        "- 串口已由 ProbeTerm 打开并持有。**不要尝试自己打开串口**，也不要用 MCP 的 `serial_list_ports` 去找端口。".into(),
        "- 直接调用 MCP 工具（`serial_send` / `serial_capture` / `log_grep` / `log_slice` / `skill_search` 等）来操作设备。".into(),
        "- `serial_send` 会等设备回显并把结果返回给你，所以你可以根据上一条命令的输出决定下一条 —— 这正是排查问题的方式。".into(),
        "- 人正在实时看着你发出的每一条命令。直接发命令即可，不需要用文字复述一遍你要发什么。".into(),
        "- 需要重启、刷写固件这类破坏性命令时，系统会弹出人工确认；人可能拒绝。被拒绝时换一条安全的路径，**不要反复重试同一条命令**。".into(),
        String::new(),
        "## 当前会话".into(),
        String::new(),
        format!("- 端口：{}", info.port.clone().unwrap_or_else(|| "unknown".into())),
        format!("- 波特率：{}", info.baudrate.map(|b| b.to_string()).unwrap_or_else(|| "unknown".into())),
        format!(
            "- 帧格式：{}{}{}",
            info.bytesize.unwrap_or(8),
            info.parity.clone().unwrap_or_else(|| "N".into()),
            info.stopbits.map(|s| crate::json_number(s).to_string()).unwrap_or_else(|| "1".into())
        ),
        format!("- 状态：{}", if info.state.is_empty() { "unknown" } else { &info.state }),
    ];
    if !info.module_hint.is_empty() {
        lines.push(format!("- 模组：{}", info.module_hint));
    }
    if let Some(pointer) = memory_pointer.filter(|pointer| !pointer.trim().is_empty()) {
        lines.extend([
            String::new(),
            "## Work Memory".into(),
            String::new(),
            format!("- {pointer}"),
            "- 需要查这块板卡以前发生过什么时，直接 grep 对应日文件；不要整文件读取或把历史摘要塞进对话。".into(),
        ]);
    }
    lines.extend([
        String::new(),
        "## 本次任务预算".into(),
        String::new(),
        format!(
            "- 最多 {max_turns} 轮对话，最多 {} 秒。到点会被强制结束并把会话交还给用户。",
            (wall_ms as f64 / 1000.0).round() as i64
        ),
        "- 因此请把排查收敛在预算内：优先用最少的关键命令拿到结论，而不是穷举。".into(),
        String::new(),
        "## 用户请求".into(),
        String::new(),
        question.to_string(),
        String::new(),
        "完成后用中文简要说明你做了什么、看到了什么、结论是什么。".into(),
    ]);
    lines.join("\n")
}

pub fn strip_ansi(text: &str) -> String {
    static CSI: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    static OSC: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\][^\x07]*\x07").unwrap());
    OSC.replace_all(&CSI.replace_all(text, ""), "").into_owned()
}

pub fn login_required_message(text: &str) -> String {
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)not logged in|please run\s+/login|authentication\s+(?:required|failed)|login required").unwrap()
    });
    let message = strip_ansi(text).trim().to_string();
    if !message.is_empty() && RE.is_match(&message) {
        message
    } else {
        String::new()
    }
}

pub fn truncate_for_ui(content: &Value, limit: usize) -> String {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| match b {
                Value::String(s) => s.clone(),
                other => other
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > limit {
        format!(
            "{}\n… (共 {} 字符，已截断)",
            String::from_utf16_lossy(&units[..limit]),
            units.len()
        )
    } else {
        text
    }
}

/// `--restricted` drops the settings files' `env` block, which on routed
/// installations carries the credentials; hand over only client config keys.
pub fn read_claude_settings_env() -> Vec<(String, String)> {
    let dir = std::env::var("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs_home().join(".claude"));
    let mut merged: Vec<(String, String)> = Vec::new();
    for name in ["settings.json", "settings.local.json"] {
        let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(env) = parsed.get("env").and_then(Value::as_object) else {
            continue;
        };
        for (key, value) in env {
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if key == "API_TIMEOUT_MS"
                || key.starts_with("ANTHROPIC_")
                || key.starts_with("CLAUDE_CODE_")
            {
                merged.retain(|(k, _)| k != key);
                merged.push((key.clone(), value));
            }
        }
    }
    merged
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Default)]
struct StreamState {
    text_block_open: bool,
    text_block_index: Value,
    tool_calls: Vec<Value>,
    result: Option<Value>,
    stderr: String,
}

/// `POST /api/agent/run`
pub fn start_agent_task(service: &ProbeXService, body: &Value) -> Result<Value, ProbeXError> {
    let session_id = crate::agent::value_string(body.get("sessionId").unwrap_or(&Value::Null));
    let session = service.session_or_err(&session_id)?;
    if session.kind() != "serial" {
        return Err(ProbeXError::new(
            ErrorCode::BadRequest,
            format!(
                "Agent mode currently drives serial sessions only (session is \"{}\")",
                session.kind()
            ),
        )
        .with_details(json!({ "code": "AGENT_UNSUPPORTED_SESSION" })));
    }
    if session.state() != "connected" {
        return Err(ProbeXError::new(
            ErrorCode::SessionNotConnected,
            format!(
                "Session {session_id} is not connected (state: {})",
                session.state()
            ),
        ));
    }
    let writer_admission = service.lock_writer_admission();
    let tasks = service.agents().clone();
    if let Some((other, _)) = tasks.holder_of(std::slice::from_ref(&session_id)) {
        return Err(ProbeXError::new(
            ErrorCode::SessionBusy,
            format!("Another agent task ({other}) already holds this session"),
        ));
    }
    if let Some(attach) = service.write_attachment_holder(std::slice::from_ref(&session_id)) {
        return Err(ProbeXError::new(
            ErrorCode::SessionBusy,
            format!(
                "External attachment {attach} has write access to this session; detach it first"
            ),
        ));
    }
    let question = crate::agent::value_string(body.get("question").unwrap_or(&Value::Null))
        .trim()
        .to_string();
    if question.is_empty() {
        return Err(ProbeXError::bad_request("question is required"));
    }
    let max_turns = clamp_int(
        body.get("maxTurns").unwrap_or(&Value::String("x".into())),
        1,
        100,
        DEFAULT_MAX_TURNS,
    );
    let wall_ms = clamp_int(
        body.get("wallMs").unwrap_or(&Value::String("x".into())),
        10_000,
        3_600_000,
        DEFAULT_WALL_MS,
    );
    let agent_id = new_id("agt");
    let token = service.config().api_token.clone();
    let (config_path, _) = service.write_routed_mcp_config(
        &format!("agent_mcp_{agent_id}"),
        &agent_id,
        std::slice::from_ref(&session),
        &session_id,
        &token,
    )?;
    let memory_pointer = service.memory_pointer(&session)["grepPointer"]
        .as_str()
        .map(str::to_string);
    let prompt = build_agent_prompt(
        &question,
        &session.info(),
        max_turns,
        wall_ms,
        memory_pointer.as_deref(),
    );
    let program = std::env::var("PROBEX_AGENT_CLI_PATH").unwrap_or_else(|_| "claude".into());
    let mut command = Command::new(&program);
    command
        .args(["-p", &prompt, "--mcp-config"])
        .arg(&config_path)
        .args([
            "--strict-mcp-config",
            "--restricted",
            "--allowedTools",
            "mcp__probeterm__*",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--max-turns",
            &max_turns.to_string(),
        ])
        .current_dir(&service.config().project_dir)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in read_claude_settings_env() {
        command.env(k, v);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);

    let bus = service.bus().clone();
    let approvals = service.approvals().clone();
    let max_tool_calls = (max_turns * 4) as usize;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<&'static str>();
    tasks.inner.lock().unwrap().insert(
        agent_id.clone(),
        TaskState {
            session_id: session_id.clone(),
            stop: Some(stop_tx),
        },
    );
    drop(writer_admission);
    bus.publish(json!({
        "type": "agent.started",
        "agentId": agent_id,
        "sessionId": session_id,
        "question": question,
        "maxTurns": max_turns,
        "wallMs": wall_ms,
    }));
    service.audit(
        &probex_domain::Actor::Ui,
        "agent.start",
        Some(&session_id),
        json!({ "agentId": agent_id, "maxTurns": max_turns, "wallMs": wall_ms }),
        "ok",
    );

    let spawned = command.spawn();
    let started = Instant::now();
    let task_agent_id = agent_id.clone();
    let task_session_id = session_id.clone();
    let tasks_for_task = tasks.clone();
    tokio::spawn(async move {
        let agent_id = task_agent_id;
        let session_id = task_session_id;
        let finish = |tasks: &AgentTasks| {
            tasks.inner.lock().unwrap().remove(&agent_id);
            let _ = std::fs::remove_file(&config_path);
        };
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                finish(&tasks_for_task);
                approvals.release(&bus, &agent_id, Some(&session_id), "spawn_failed");
                bus.publish(json!({
                    "type": "agent.ended",
                    "agentId": agent_id,
                    "sessionId": session_id,
                    "reason": "spawn_failed",
                    "message": format!("无法启动 claude CLI：{error}。请确认 `claude --version` 可用。"),
                    "toolCalls": [],
                }));
                return;
            }
        };
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let state = Arc::new(Mutex::new(StreamState::default()));
        let (budget_tx, mut budget_rx) = tokio::sync::mpsc::unbounded_channel::<&'static str>();

        let reader_state = state.clone();
        let reader_bus = bus.clone();
        let reader_agent = agent_id.clone();
        let reader_session = session_id.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let event = serde_json::from_str::<Value>(trimmed)
                    .unwrap_or_else(|_| json!({ "type": "unparsed", "text": trimmed }));
                let over = map_stream_event(
                    &reader_state,
                    &event,
                    &reader_bus,
                    &reader_agent,
                    &reader_session,
                    max_tool_calls,
                );
                if over {
                    let _ = budget_tx.send("tool_calls");
                }
            }
        });
        let err_state = state.clone();
        let err_bus = bus.clone();
        let err_agent = agent_id.clone();
        let err_session = session_id.clone();
        let err_reader = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                {
                    let mut st = err_state.lock().unwrap();
                    let combined = format!("{}{}", st.stderr, text);
                    st.stderr = truncate_for_ui(&json!(combined), 8000);
                }
                err_bus.publish(json!({
                    "type": "agent.stderr",
                    "agentId": err_agent,
                    "sessionId": err_session,
                    "message": truncate_for_ui(&json!(text), 2000),
                }));
            }
        });

        let wall = tokio::time::sleep(std::time::Duration::from_millis(wall_ms as u64));
        tokio::pin!(wall);
        let mut stop_rx = stop_rx;
        let mut stopped_by_user = false;
        let mut budget_exceeded: Option<&'static str> = None;
        let status = tokio::select! {
            status = child.wait() => status.ok(),
            _ = &mut wall => { budget_exceeded = Some("wall_clock"); None }
            reason = &mut stop_rx => {
                match reason { Ok("user") => stopped_by_user = true, Ok(other) => budget_exceeded = Some(other), Err(_) => {} }
                None
            }
            Some(reason) = budget_rx.recv() => { budget_exceeded = Some(reason); None }
        };
        let status = match status {
            Some(status) => Some(status),
            None => {
                let reason = if stopped_by_user {
                    "stopped_by_user"
                } else {
                    budget_exceeded.unwrap_or("budget")
                };
                approvals.release(&bus, &agent_id, Some(&session_id), reason);
                let _ = child.kill().await;
                child.wait().await.ok()
            }
        };
        let _ = reader.await;
        let _ = err_reader.await;
        finish(&tasks_for_task);
        approvals.release(&bus, &agent_id, Some(&session_id), "agent_ended");

        let st = state.lock().unwrap();
        let code = status.and_then(|s| s.code());
        let reported_failure = st
            .result
            .as_ref()
            .and_then(|r| r.get("is_error"))
            .and_then(Value::as_bool)
            == Some(true);
        let result_text = st
            .result
            .as_ref()
            .and_then(|r| r.get("result"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let login = login_required_message(
            &[st.stderr.clone(), result_text.clone()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let reason = if stopped_by_user {
            "stopped_by_user"
        } else if budget_exceeded.is_some() {
            "budget"
        } else if code == Some(0) && !reported_failure {
            "completed"
        } else {
            "failed"
        };
        let message = if stopped_by_user {
            "已手动停止，会话交还给你。".to_string()
        } else if let Some(kind) = budget_exceeded {
            if kind == "tool_calls" {
                "工具调用次数超出预算，已强制停止。".into()
            } else {
                "超出时间预算，已强制停止。".into()
            }
        } else if !login.is_empty() {
            format!("Claude Code 未登录，本地 AI agent 无法启动。请在普通终端运行 claude 并按提示执行 /login，登录成功后回到 ProbeTerm 重新执行。原始提示：{login}")
        } else if reported_failure {
            "AI 任务以失败结束，会话已交还。请查看上方输出。".into()
        } else {
            String::new()
        };
        let turns = st
            .result
            .as_ref()
            .and_then(|r| r.get("num_turns"))
            .and_then(Value::as_f64)
            .filter(|n| *n != 0.0);
        let cost = st
            .result
            .as_ref()
            .and_then(|r| r.get("total_cost_usd"))
            .filter(|v| v.is_number())
            .cloned();
        bus.publish(json!({
            "type": "agent.ended",
            "agentId": agent_id,
            "sessionId": session_id,
            "reason": reason,
            "code": code,
            "message": message,
            "elapsedMs": started.elapsed().as_millis() as u64,
            "toolCalls": st.tool_calls,
            "summary": result_text,
            "turns": turns.map(|t| json!(t as i64)).unwrap_or(Value::Null),
            "costUsd": cost.unwrap_or(Value::Null),
        }));
    });

    Ok(json!({
        "ok": true,
        "agentId": agent_id,
        "sessionId": session_id,
        "wallMs": wall_ms,
        "maxToolCalls": max_tool_calls,
    }))
}

/// Translate one `stream-json` event into the legacy `agent.*` vocabulary.
/// Returns true when the tool-call budget is exceeded.
fn map_stream_event(
    state: &Arc<Mutex<StreamState>>,
    event: &Value,
    bus: &EventBus,
    agent_id: &str,
    session_id: &str,
    max_tool_calls: usize,
) -> bool {
    let base = |mut v: Value| {
        v["agentId"] = json!(agent_id);
        v["sessionId"] = json!(session_id);
        v
    };
    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
    let mut st = state.lock().unwrap();
    match kind {
        "system" if event.get("subtype").and_then(Value::as_str) == Some("init") => {
            bus.publish(base(json!({
                "type": "agent.ready",
                "model": event.get("model"),
                "toolCount": event.get("tools").and_then(Value::as_array).map_or(0, Vec::len),
                "mcpServers": event.get("mcp_servers").cloned().unwrap_or(json!([])),
                "mcpServerErrors": event.get("mcp_server_errors").cloned().unwrap_or(Value::Null),
            })));
        }
        "stream_event" => {
            let inner = event.get("event").cloned().unwrap_or(json!({}));
            let inner_type = inner.get("type").and_then(Value::as_str).unwrap_or("");
            match inner_type {
                "content_block_start" => {
                    if st.text_block_open {
                        st.text_block_open = false;
                        bus.publish(base(
                            json!({ "type": "agent.delta_end", "index": st.text_block_index }),
                        ));
                    }
                    if inner.pointer("/content_block/type").and_then(Value::as_str) == Some("text")
                    {
                        st.text_block_open = true;
                        st.text_block_index = inner.get("index").cloned().unwrap_or(Value::Null);
                        bus.publish(base(
                            json!({ "type": "agent.delta_start", "index": inner.get("index") }),
                        ));
                    }
                }
                "content_block_stop" | "message_stop" | "message_delta" => {
                    if st.text_block_open {
                        st.text_block_open = false;
                        bus.publish(base(
                            json!({ "type": "agent.delta_end", "index": st.text_block_index }),
                        ));
                    }
                }
                "content_block_delta"
                    if inner.pointer("/delta/type").and_then(Value::as_str)
                        == Some("text_delta") =>
                {
                    if let Some(text) = inner
                        .pointer("/delta/text")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        bus.publish(base(json!({ "type": "agent.delta", "text": text, "index": inner.get("index") })));
                    }
                }
                _ => {}
            }
        }
        "assistant" => {
            let blocks = event
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|t| !t.trim().is_empty())
                        {
                            bus.publish(base(json!({ "type": "agent.message", "text": text })));
                        }
                    }
                    Some("tool_use") => {
                        st.tool_calls.push(json!({ "id": block.get("id"), "tool": block.get("name"), "input": block.get("input") }));
                        bus.publish(base(json!({
                            "type": "agent.tool_call",
                            "toolUseId": block.get("id"),
                            "tool": block.get("name"),
                            "input": block.get("input"),
                        })));
                        if st.tool_calls.len() > max_tool_calls {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        "user" => {
            let blocks = event
                .pointer("/message/content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let id = block.get("tool_use_id").cloned().unwrap_or(Value::Null);
                let tool = st
                    .tool_calls
                    .iter()
                    .find(|c| c["id"] == id)
                    .map(|c| c["tool"].clone())
                    .unwrap_or(Value::Null);
                let is_error = block.get("is_error") == Some(&json!(true))
                    || block.get("isError") == Some(&json!(true));
                bus.publish(base(json!({
                    "type": "agent.tool_result",
                    "toolUseId": id,
                    "tool": tool,
                    "isError": is_error,
                    "content": truncate_for_ui(block.get("content").unwrap_or(&Value::Null), 4000),
                })));
            }
        }
        "result" => {
            st.result = Some(event.clone());
            bus.publish(base(json!({
                "type": "agent.result",
                "subtype": event.get("subtype"),
                "isError": event.get("is_error") == Some(&json!(true)),
                "numTurns": event.get("num_turns"),
                "text": event.get("result").and_then(Value::as_str).unwrap_or(""),
                "durationMs": event.get("duration_ms"),
                "costUsd": event.get("total_cost_usd"),
            })));
        }
        "unparsed" => {
            bus.publish(base(
                json!({ "type": "agent.stderr", "message": event.get("text") }),
            ));
        }
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_idle_returns_when_the_last_task_leaves() {
        let tasks = AgentTasks::default();
        assert!(
            tasks.wait_idle(Duration::from_millis(10)),
            "nothing to wait for"
        );
        let (stop, _rx) = tokio::sync::oneshot::channel();
        tasks.inner.lock().unwrap().insert(
            "agt_1".into(),
            TaskState {
                session_id: "s".into(),
                stop: Some(stop),
            },
        );
        assert!(
            !tasks.wait_idle(Duration::from_millis(60)),
            "a running task is waited for, boundedly"
        );
        let leaving = tasks.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            leaving.inner.lock().unwrap().remove("agt_1");
        });
        assert!(tasks.wait_idle(Duration::from_secs(2)));
        handle.join().unwrap();
    }

    #[test]
    fn login_detection() {
        assert!(!login_required_message("Error: Not logged in. Please run /login").is_empty());
        assert!(login_required_message("all good").is_empty());
    }

    #[test]
    fn truncation_counts_utf16_units() {
        let out = truncate_for_ui(&json!("abcdef"), 3);
        assert!(out.starts_with("abc\n… (共 6 字符"));
    }

    #[test]
    fn agent_prompt_injects_the_short_work_memory_pointer() {
        let pointer = "Work Memory bench_a: 2d, last 2026-12-28 10:00. Today: /tmp/work-memory/bench_a/2026-12-28.log — grep it; never read whole.";
        let prompt = build_agent_prompt(
            "查一下上次为什么重启",
            &crate::SessionInfo::default(),
            4,
            10_000,
            Some(pointer),
        );
        assert!(prompt.contains("## Work Memory"), "{prompt}");
        assert!(prompt.contains(pointer), "{prompt}");
        assert!(prompt.contains("不要整文件读取"), "{prompt}");
    }

    #[tokio::test]
    async fn stream_events_map_to_legacy_vocabulary() {
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let state = Arc::new(Mutex::new(StreamState::default()));
        let event = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__probeterm__serial_send","input":{"text":"AT"}}]}});
        assert!(!map_stream_event(&state, &event, &bus, "agt", "s1", 4));
        let crate::bus::BusEvent::Json(v) = rx.recv().await.unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], "agent.tool_call");
        assert_eq!(v["agentId"], "agt");
        let result = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"OK"}]}});
        map_stream_event(&state, &result, &bus, "agt", "s1", 4);
        let crate::bus::BusEvent::Json(v) = rx.recv().await.unwrap() else {
            panic!()
        };
        assert_eq!(v["tool"], "mcp__probeterm__serial_send");
        assert_eq!(v["isError"], false);
    }
}
