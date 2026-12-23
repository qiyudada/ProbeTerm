use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::Extension;
use probex_domain::{Actor, ErrorCode, ProbeXError};
use probex_runtime::{agent as core_agent, tasks, Caller, Transport};
use regex::Regex;
use serde_json::{json, Value};

use crate::body::{created, ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

fn caller_policy(caller: &Caller) -> core_agent::ApprovalPolicy {
    match caller {
        Caller::Attachment(attachment) => {
            core_agent::ApprovalPolicy::parse(&attachment.approval_policy)
        }
        _ => core_agent::ApprovalPolicy::DangerousOnly,
    }
}

fn caller_can_read_local_memory(caller: &Caller) -> bool {
    match caller {
        Caller::Attachment(attachment) => {
            attachment.remote.is_none() && attachment.tunnel.is_none()
        }
        _ => true,
    }
}

/// Gate a write that does not go through `agent_exec` when the attachment's
/// approval policy asks for every write to be confirmed.
async fn gate_extra_write(
    state: &ApiState,
    caller: &Caller,
    session: &probex_runtime::Session,
    agent_id: &str,
    display: &str,
) -> Result<(), ApiError> {
    let policy = caller_policy(caller);
    if policy != core_agent::ApprovalPolicy::AllWrites
        || state.service.approvals().has_write_grant(agent_id)
    {
        return Ok(());
    }
    let risk = core_agent::write_gate();
    let (allowed, reason) = state
        .service
        .approvals()
        .request(state.service.bus(), agent_id, &session.id, display, risk)
        .await;
    session.audit(
        &Actor::Agent(agent_id.to_string()),
        "agent.approval",
        json!({ "command": display, "risk": risk.pattern_id }),
        if allowed { "allowed" } else { &reason },
    );
    if allowed {
        Ok(())
    } else {
        Err(ApiError(ProbeXError::new(
            ErrorCode::Cancelled,
            format!(
                "Write was not approved ({reason}). {}",
                core_agent::denial_hint(&reason)
            ),
        )))
    }
}

pub async fn exec(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(mut body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    if let Caller::Attachment(attachment) = &caller {
        // The attachment's own id is the only agent id it may write under.
        let claimed = s(&body, "agentId");
        if !claimed.is_empty() && claimed != attachment.attach_id {
            return Err(ApiError(ProbeXError::legacy(
                ErrorCode::Forbidden,
                "ATTACH_AGENT_MISMATCH",
                format!(
                    "Attachment {} may only act as itself, not as {claimed}",
                    attachment.attach_id
                ),
            )));
        }
        body["agentId"] = json!(attachment.attach_id);
        state.service.touch_attachment(&attachment.attach_id);
    }
    let policy = caller_policy(&caller);
    let result = core_agent::agent_exec(
        &session,
        &body,
        state.service.bus(),
        state.service.approvals(),
        policy,
    )
    .await?;
    Ok(ok(result))
}

/// The id an observation is recorded under: the attachment itself, or the id
/// a trusted caller states.
fn observer_id(caller: &Caller, body: &Value) -> String {
    match caller {
        Caller::Attachment(attachment) => attachment.attach_id.clone(),
        _ => s(body, "agentId"),
    }
}

pub async fn capture(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    if let Caller::Attachment(attachment) = &caller {
        state.service.touch_attachment(&attachment.attach_id);
    }
    let result = core_agent::agent_capture(&session, &body).await?;
    state.service.bus().publish(json!({
        "type": "agent.capture",
        "agentId": observer_id(&caller, &body),
        "sessionId": session.id,
        "port": session.info().port,
        "bytes": result["response_bytes"],
        "elapsedMs": result["elapsed_ms"],
        "stoppedBy": result["stopped_by"],
        "untilPattern": s(&body, "untilPattern"),
    }));
    Ok(ok(result))
}

pub async fn session_info(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    if let Caller::Attachment(attachment) = &caller {
        state.service.touch_attachment(&attachment.attach_id);
    }
    let mut result = core_agent::agent_session_info(&session, &body);
    result["memory"] = state
        .service
        .memory_pointer_for(&session, caller_can_read_local_memory(&caller));
    state.service.bus().publish(json!({
        "type": "agent.session_read",
        "agentId": observer_id(&caller, &body),
        "sessionId": session.id,
        "port": session.info().port,
        "logBytes": result["log_bytes"],
        "tailBytes": result["tail_bytes"],
        "tailLines": result["tail_lines"],
    }));
    Ok(ok(result))
}

fn acting_agent(caller: &Caller, body: &Value) -> String {
    match caller {
        Caller::Attachment(attachment) => attachment.attach_id.clone(),
        _ => {
            let claimed = s(body, "agentId");
            if claimed.is_empty() {
                "api".into()
            } else {
                claimed
            }
        }
    }
}

pub async fn reset(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let Some(Transport::Serial(link)) = session.transport() else {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::SessionNotConnected,
            "serial_reset requires a live serial session",
        )));
    };
    let method = s(&body, "method");
    let method = if method.is_empty() {
        "dtr".to_string()
    } else {
        method
    };
    if !matches!(method.as_str(), "dtr" | "rts" | "break") {
        return Err(ApiError(ProbeXError::bad_request(
            "method must be dtr, rts or break",
        )));
    }
    let release_ms = body
        .get("releaseMs")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(20, 5000);
    let agent_id = acting_agent(&caller, &body);
    let risk = core_agent::classify_command("reset").expect("reset is a built-in risk");
    let display = format!("serial_reset via {method} ({release_ms} ms)");
    let (allowed, reason) = state
        .service
        .approvals()
        .request(state.service.bus(), &agent_id, &session.id, &display, risk)
        .await;
    session.audit(
        &Actor::Agent(agent_id.clone()),
        "agent.reset",
        json!({ "method": method, "releaseMs": release_ms }),
        if allowed { "allowed" } else { &reason },
    );
    if !allowed {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::Cancelled,
            format!(
                "Reset was not approved ({reason}). {}",
                core_agent::denial_hint(&reason)
            ),
        )));
    }
    let pulse_link = link.clone();
    let pulse_method = method.clone();
    tokio::task::spawn_blocking(move || match pulse_method.as_str() {
        "dtr" => {
            pulse_link.set_modem_lines(Some(false), None)?;
            std::thread::sleep(Duration::from_millis(release_ms));
            pulse_link.set_modem_lines(Some(true), None)
        }
        "rts" => {
            pulse_link.set_modem_lines(None, Some(false))?;
            std::thread::sleep(Duration::from_millis(release_ms));
            pulse_link.set_modem_lines(None, Some(true))
        }
        "break" => pulse_link.send_break(Duration::from_millis(release_ms)),
        _ => unreachable!(),
    })
    .await
    .map_err(|error| ApiError(ProbeXError::app(error.to_string())))??;
    state.service.bus().publish(json!({
        "type": "agent.reset",
        "agentId": agent_id,
        "sessionId": session.id,
        "port": session.info().port,
        "method": method,
        "releaseMs": release_ms,
    }));
    Ok(ok(json!({
        "ok": true,
        "session_id": session.id,
        "port": session.info().port,
        "method": method,
        "release_ms": release_ms,
    })))
}

fn terminal_key_sequence(key: &str) -> Result<Vec<u8>, ProbeXError> {
    let bytes: Vec<u8> = match key {
        "Enter" | "Return" => b"\r".to_vec(),
        "Tab" => b"\t".to_vec(),
        "Esc" | "Escape" => b"\x1b".to_vec(),
        "Backspace" => b"\x7f".to_vec(),
        "Delete" => b"\x1b[3~".to_vec(),
        "Up" => b"\x1b[A".to_vec(),
        "Down" => b"\x1b[B".to_vec(),
        "Right" => b"\x1b[C".to_vec(),
        "Left" => b"\x1b[D".to_vec(),
        "Home" => b"\x1b[H".to_vec(),
        "End" => b"\x1b[F".to_vec(),
        "PageUp" => b"\x1b[5~".to_vec(),
        "PageDown" => b"\x1b[6~".to_vec(),
        "Insert" => b"\x1b[2~".to_vec(),
        "F1" => b"\x1bOP".to_vec(),
        "F2" => b"\x1bOQ".to_vec(),
        "F3" => b"\x1bOR".to_vec(),
        "F4" => b"\x1bOS".to_vec(),
        other if other.starts_with("Ctrl+") && other.len() == 6 => {
            let letter = other.as_bytes()[5].to_ascii_uppercase();
            if letter.is_ascii_uppercase() {
                vec![letter - b'@']
            } else {
                return Err(ProbeXError::bad_request(format!(
                    "Unsupported terminal key: {other}"
                )));
            }
        }
        other => {
            return Err(ProbeXError::bad_request(format!(
                "Unsupported terminal key: {other}"
            )))
        }
    };
    Ok(bytes)
}

pub async fn terminal_act(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let actions = body
        .get("actions")
        .and_then(Value::as_array)
        .cloned()
        .filter(|items| !items.is_empty() && items.len() <= 64)
        .ok_or_else(|| {
            ApiError(ProbeXError::bad_request(
                "actions must contain 1..64 terminal actions",
            ))
        })?;
    let agent_id = acting_agent(&caller, &body);
    let actor = Actor::Agent(agent_id.clone());
    let policy = caller_policy(&caller);
    let timeout_ms = body
        .get("responseTimeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(5000)
        .clamp(100, 60_000);
    let mut response = Vec::new();
    let mut executed = Vec::new();
    for action in actions {
        let kind = s(&action, "type");
        match kind.as_str() {
            "text" => {
                let text = s(&action, "text");
                if text.len() > 16 * 1024 {
                    return Err(ApiError(ProbeXError::bad_request(
                        "one text action may not exceed 16 KiB",
                    )));
                }
                let result = core_agent::agent_exec(
                    &session,
                    &json!({
                        "text": text,
                        "agentId": agent_id,
                        "lineEnding": "none",
                        "readResponse": false,
                    }),
                    state.service.bus(),
                    state.service.approvals(),
                    policy,
                )
                .await?;
                if result.get("denied").is_some_and(|value| value == true) {
                    return Err(ApiError(ProbeXError::new(
                        ErrorCode::Cancelled,
                        result["hint"]
                            .as_str()
                            .unwrap_or("The terminal action was denied")
                            .to_string(),
                    )));
                }
                executed.push(json!({ "type": "text", "bytes": text.len() }));
            }
            "key" => {
                let key = s(&action, "key");
                let bytes = terminal_key_sequence(&key)?;
                gate_extra_write(
                    &state,
                    &caller,
                    &session,
                    &agent_id,
                    &format!("terminal key {key}"),
                )
                .await?;
                session.write(&actor, bytes).await?;
                executed.push(json!({ "type": "key", "key": key }));
            }
            "wait_for" | "wait_idle" => {
                let pattern = s(&action, "pattern");
                let until = if kind == "wait_for" {
                    Some(Regex::new(&pattern).map_err(|error| {
                        ApiError(ProbeXError::bad_request(format!(
                            "invalid wait pattern: {error}"
                        )))
                    })?)
                } else {
                    None
                };
                let idle_ms = action
                    .get("idleMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(250)
                    .clamp(50, 10_000);
                let wait_timeout = action
                    .get("timeoutMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(timeout_ms)
                    .clamp(100, 60_000);
                let collected = core_agent::Collector::open(
                    &session,
                    core_agent::CollectOptions {
                        quiet_ms: if until.is_none() { idle_ms } else { 0 },
                        duration_ms: wait_timeout,
                        max_bytes: 1024 * 1024,
                        until,
                    },
                )
                .collect()
                .await;
                response.extend_from_slice(&collected.buffer);
                executed.push(json!({
                    "type": kind,
                    "stoppedBy": collected.stopped_by,
                    "bytes": collected.buffer.len(),
                }));
            }
            _ => {
                return Err(ApiError(ProbeXError::bad_request(format!(
                    "unsupported terminal action: {kind}"
                ))))
            }
        }
    }
    state.service.bus().publish(json!({
        "type": "agent.terminal_act",
        "agentId": agent_id,
        "sessionId": session.id,
        "port": session.info().port,
        "actions": executed,
    }));
    Ok(ok(json!({
        "ok": true,
        "session_id": session.id,
        "actions": executed,
        "response": String::from_utf8_lossy(&response),
        "response_bytes": response.len(),
    })))
}

pub async fn send_file(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let agent_id = acting_agent(&caller, &body);
    let actor = Actor::Agent(agent_id.clone());
    let path = s(&body, "path");
    gate_extra_write(
        &state,
        &caller,
        &session,
        &agent_id,
        &format!("send_file {path}"),
    )
    .await?;
    Ok(ok(
        super::remote::agent_send_file(session, actor, &body).await?
    ))
}

pub async fn screen(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    JsonBody(_body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    if let Caller::Attachment(attachment) = &caller {
        state.service.touch_attachment(&attachment.attach_id);
    }
    let mut screen = session.screen();
    if screen.get("supported") != Some(&Value::Bool(true)) {
        let (_, tail) = session.log_snapshot();
        let raw = &tail[tail.len().saturating_sub(32 * 1024)..];
        screen = json!({
            "supported": false,
            "source": "raw-tail",
            "text": String::from_utf8_lossy(raw),
            "rows": raw.iter().filter(|byte| **byte == b'\n').count() + 1,
            "cols": 0,
            "hint": "The renderer has not reported its screen yet; this is a raw log tail. Use serial_capture for evidence.",
        });
    }
    Ok(ok(json!({
        "session_id": session.id,
        "screen": screen,
        "memory": state
            .service
            .memory_pointer_for(&session, caller_can_read_local_memory(&caller)),
    })))
}

pub async fn sessions(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    JsonBody(_body): JsonBody,
) -> ApiResult {
    let ids = match &caller {
        Caller::Attachment(attachment) => attachment.session_ids.clone(),
        _ => state
            .service
            .sessions()
            .into_iter()
            .map(|session| session.id.clone())
            .collect(),
    };
    let sessions: Vec<Value> = ids
        .iter()
        .filter_map(|id| state.service.session(id))
        .map(|session| {
            let info = session.info();
            json!({
                "sessionId": session.id,
                "type": info.kind,
                "state": info.state,
                "port": info.port,
                "baudrate": info.baudrate,
                "note": match &caller {
                    Caller::Attachment(attachment) => attachment.note_for(&session.id),
                    _ => "",
                },
                "boardId": info.board_id,
            })
        })
        .collect();
    Ok(ok(json!({ "sessions": sessions })))
}

/// `POST /api/agent/launch` — open an in-app Agent tab bound to a board.
pub async fn launch(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let result = tokio::task::spawn_blocking(move || state.service.launch_agent(&body))
        .await
        .map_err(|error| ApiError(ProbeXError::app(error.to_string())))??;
    Ok(created(result))
}

/// `GET /api/agent/runs` — in-app Agent runs and their lifecycle state.
pub async fn runs(State(state): State<ApiState>) -> ApiResult {
    let runs: Vec<Value> = state
        .service
        .agent_runs()
        .into_iter()
        .map(|run| run.public())
        .collect();
    Ok(ok(json!({ "runs": runs })))
}

/// `POST /api/agent/runs/{id}/stop` — stop an in-app Agent tab and revoke its
/// scoped attachment.
pub async fn stop_run(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    let result = tokio::task::spawn_blocking(move || state.service.stop_agent_run(&id))
        .await
        .map_err(|error| ApiError(ProbeXError::app(error.to_string())))??;
    Ok(ok(result))
}

pub async fn run(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(tasks::start_agent_task(&state.service, &body)?))
}

pub async fn stop(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    if state.service.agents().stop(&id, "user") {
        ok(json!({ "ok": true }))
    } else {
        ok(json!({ "ok": false, "reason": "not_running" }))
    }
}

pub async fn confirm(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Response {
    let request_id = s(&body, "requestId");
    let agent_id = core_agent::percent_decode(&id);
    let allow = body.get("allow") == Some(&Value::Bool(true));
    let scope = s(&body, "scope");
    let scope = if scope.is_empty() {
        "once"
    } else {
        scope.as_str()
    };
    ok(state
        .service
        .approvals()
        .answer_with_scope(&request_id, &agent_id, allow, scope))
}

fn mcp_launch() -> (String, Vec<String>) {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "probeterm".into());
    (exe, vec!["mcp".into()])
}

pub const MCP_TOOLS: &[&str] = &[
    "serial_list_ports",
    "usb_device_tree",
    "serial_send",
    "serial_capture",
    "serial_read",
    "session_info",
    "session_screen",
    "session_list",
    "serial_reset",
    "terminal_act",
    "serial_send_file",
    "ssh_exec",
    "scan_log",
    "log_digest",
    "log_grep",
    "log_slice",
    "observe_run",
    "skill_search",
    "work_memory_info",
    "work_memory_search",
    "work_memory_context",
    "work_memory_day",
];

fn mcp_snippet() -> Value {
    let (command, args) = mcp_launch();
    json!({ "mcpServers": { "probeterm": { "command": command, "args": args } } })
}

/// How to launch the bundled MCP server (this executable in `mcp` mode).
pub async fn mcp_info() -> Response {
    let (command, args) = mcp_launch();
    ok(json!({
        "available": true,
        "command": command,
        "args": args,
        "module": "",
        "source": "",
        "pythonPath": "",
        "runtime": "rust",
        "tools": MCP_TOOLS,
        "snippet": serde_json::to_string_pretty(&mcp_snippet()).unwrap(),
    }))
}

/// Merge our server into the project's `.mcp.json`.
pub async fn mcp_config(State(state): State<ApiState>) -> ApiResult {
    let target = state.ctx.project_dir.join(".mcp.json");
    let mut existing: Value = std::fs::read_to_string(&target)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut servers = existing
        .get("mcpServers")
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    for (k, v) in mcp_snippet()["mcpServers"].as_object().unwrap() {
        servers[k] = v.clone();
    }
    existing["mcpServers"] = servers;
    let text = serde_json::to_string_pretty(&existing).unwrap();
    std::fs::write(&target, format!("{text}\n"))?;
    Ok(ok(
        json!({ "ok": true, "path": target.display().to_string(), "snippet": text }),
    ))
}

fn executable_in_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|item| item.to_ascii_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for directory in std::env::split_paths(&path) {
        for extension in &extensions {
            let candidate = directory.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate.display().to_string());
            }
        }
    }
    None
}

fn known_clients(state: &ApiState) -> Vec<Value> {
    let home = dirs_home();
    let mut clients = Vec::new();
    for (id, label, executable, config_path) in [
        (
            "claude",
            "Claude Code",
            "claude",
            home.as_ref().map(|home| home.join(".claude.json")),
        ),
        (
            "codex",
            "Codex",
            "codex",
            home.as_ref()
                .map(|home| home.join(".codex").join("config.toml")),
        ),
        (
            "gemini",
            "Gemini CLI",
            "gemini",
            home.as_ref()
                .map(|home| home.join(".gemini").join("settings.json")),
        ),
    ] {
        let command = executable_in_path(executable);
        clients.push(json!({
            "id": id,
            "name": label,
            "executable": executable,
            "command": command,
            "available": command.is_some(),
            "configPath": config_path.map(|path| path.display().to_string()),
        }));
    }
    clients.push(json!({
        "id": "other",
        "name": "Another MCP agent",
        "available": false,
        "command": Value::Null,
        "configPath": state.ctx.user_data_dir.join("mcp").display().to_string(),
    }));
    clients
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

pub async fn mcp_clients(State(state): State<ApiState>) -> Response {
    ok(json!({ "clients": known_clients(&state) }))
}

#[derive(serde::Deserialize)]
pub struct HandoverQuery {
    format: Option<String>,
    language: Option<String>,
}

pub async fn attach_handover(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<HandoverQuery>,
) -> ApiResult {
    let attachment = state.service.attachment(&id).ok_or_else(|| {
        ApiError(ProbeXError::new(
            ErrorCode::AttachNotFound,
            "Unknown or expired attachment",
        ))
    })?;
    let language = core_agent::GuideLanguage::from_code(query.language.as_deref().unwrap_or("en"));
    let links = state.service.links(&attachment, language);
    let format = query.format.as_deref().unwrap_or("prompt");
    let text = match format {
        "link" => format!(
            "Use ProbeTerm for this task. Read this setup URL first and follow it:
{}",
            links["guideUrl"].as_str().unwrap_or_default()
        ),
        "steps" => format!(
            "Guide: {}
MCP URL: {}
Claude Code: claude mcp add --transport http probeterm {}
Codex: codex mcp add probeterm --url {}
Gemini CLI: gemini mcp add --transport http probeterm {}",
            links["guideUrl"].as_str().unwrap_or_default(),
            links["mcpUrl"].as_str().unwrap_or_default(),
            links["mcpUrl"].as_str().unwrap_or_default(),
            links["mcpUrl"].as_str().unwrap_or_default(),
            links["mcpUrl"].as_str().unwrap_or_default(),
        ),
        "prompt" => links["handover"].as_str().unwrap_or_default().to_string(),
        _ => {
            return Err(ApiError(ProbeXError::bad_request(
                "format must be prompt, link or steps",
            )))
        }
    };
    Ok(ok(json!({
        "format": format,
        "text": text,
        "setupState": attachment.setup_state,
        "links": links,
    })))
}

pub async fn client_setup(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let attachment = state.service.attachment(&id).ok_or_else(|| {
        ApiError(ProbeXError::new(
            ErrorCode::AttachNotFound,
            "Unknown or expired attachment",
        ))
    })?;
    let client = s(&body, "client");
    if client.is_empty() {
        return Err(ApiError(ProbeXError::bad_request(
            "client is required (claude, codex, gemini or other)",
        )));
    }
    let links = state
        .service
        .links(&attachment, core_agent::GuideLanguage::En);
    let mcp_url = links["mcpUrl"]
        .as_str()
        .ok_or_else(|| ApiError(ProbeXError::app("Attachment has no MCP URL")))?
        .to_string();
    let specification = match client.as_str() {
        "claude" => Some((
            "claude",
            vec![
                "mcp",
                "add",
                "--transport",
                "http",
                "probeterm",
                mcp_url.as_str(),
            ],
        )),
        "codex" => Some((
            "codex",
            vec!["mcp", "add", "probeterm", "--url", mcp_url.as_str()],
        )),
        "gemini" => Some((
            "gemini",
            vec![
                "mcp",
                "add",
                "--transport",
                "http",
                "probeterm",
                mcp_url.as_str(),
            ],
        )),
        "other" => None,
        _ => {
            return Err(ApiError(ProbeXError::bad_request(
                "client must be claude, codex, gemini or other",
            )))
        }
    };
    let Some((executable, args)) = specification else {
        let updated = state
            .service
            .set_attachment_setup(&id, "manual", Some(&client))?;
        return Ok(ok(json!({
            "ok": true,
            "setupState": "manual",
            "attachment": updated,
            "command": Value::Null,
            "message": "Add the HTTP MCP URL to this client's user-level configuration.",
            "links": links,
        })));
    };
    let display_command = format!(
        "{} {}",
        executable,
        args.iter()
            .map(|arg| {
                if arg.contains(' ') {
                    format!("\"{arg}\"")
                } else {
                    (*arg).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    );
    if body.get("execute") != Some(&Value::Bool(true)) {
        return Ok(ok(json!({
            "ok": true,
            "setupState": "manual",
            "executed": false,
            "command": display_command,
            "message": "Nothing was executed. Confirm execute=true after reviewing the command.",
        })));
    }
    let mut command = std::process::Command::new(executable);
    command.args(&args);
    let outcome = tokio::task::spawn_blocking(move || command.output())
        .await
        .map_err(|error| ApiError(ProbeXError::app(error.to_string())))?;
    let (setup_state, output, error) = match outcome {
        Ok(output) if output.status.success() => (
            "requires_restart",
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
            String::new(),
        ),
        Ok(output) => (
            "failed",
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ),
        Err(error) => ("failed", String::new(), error.to_string()),
    };
    let updated = state
        .service
        .set_attachment_setup(&id, setup_state, Some(&client))?;
    Ok(ok(json!({
        "ok": setup_state != "failed",
        "setupState": setup_state,
        "executed": true,
        "command": display_command,
        "stdout": output,
        "error": error,
        "attachment": updated,
        "message": if setup_state == "requires_restart" {
            "Registration succeeded. Restart the Agent before expecting the ProbeTerm tools to appear."
        } else {
            "Registration failed; use the guide link in the current Agent session."
        },
    })))
}

pub async fn attachments(State(state): State<ApiState>) -> Response {
    let list: Vec<Value> = state
        .service
        .attachments()
        .iter()
        .map(|a| {
            let mut public = a.public();
            let session = state.service.session(&a.session_id);
            public["sessionState"] = json!(session
                .map(|s| s.state())
                .unwrap_or_else(|| "missing".into()));
            public["sessions"] = json!(a
                .session_ids
                .iter()
                .filter_map(|id| state.service.session(id))
                .map(|s| json!({ "sessionId": s.id, "port": s.info().port, "state": s.state(), "note": a.note_for(&s.id) }))
                .collect::<Vec<_>>());
            public
        })
        .collect();
    ok(json!({ "attachments": list }))
}

#[derive(serde::Deserialize)]
pub struct ActivityQuery {
    since: Option<u64>,
    limit: Option<usize>,
}

/// What agents did to ports, oldest first. `since` is the last `seq` the
/// caller already has; the reply's `latest` is the cursor for the next call.
pub async fn activity(
    State(state): State<ApiState>,
    Query(query): Query<ActivityQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(500).clamp(1, 2000);
    let (entries, latest) = state
        .service
        .bus()
        .activity_since(query.since.unwrap_or(0), limit);
    ok(json!({ "entries": entries, "latest": latest }))
}

pub async fn attach(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let ssh_id = body
        .get("remote")
        .and_then(|remote| remote.get("sshSessionId"))
        .map(core_agent::value_string)
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    let Some(ssh_id) = ssh_id else {
        return Ok(created(state.service.attach(&body)?));
    };
    // One-click remote access: the reverse tunnel rides on an SSH session the
    // user already has open to the agent's host, so nothing has to be set up
    // on either side.
    let session = state.service.session_or_err(&ssh_id)?;
    let ssh = (session.kind() == "ssh")
        .then(|| super::remote::ssh_of(&session))
        .flatten()
        .filter(|ssh| ssh.is_connected())
        .ok_or_else(|| {
            ApiError(ProbeXError::new(
                ErrorCode::SessionNotConnected,
                format!("Session {ssh_id} is not a logged-in SSH session; connect to the agent's server over SSH first"),
            ))
        })?;
    let local_port = core_agent::endpoint_port(&state.service.endpoint())
        .filter(|port| *port != 0)
        .ok_or_else(|| ApiError(ProbeXError::app("The local API is not listening")))?;
    let preferred = core_agent::RemoteSpec::from_body(body.get("remote"), local_port)?
        .map(|spec| spec.port)
        .unwrap_or(local_port);
    let port = ssh.forward_remote(preferred, local_port).await?;
    let stopper = ssh.clone();
    let lease =
        core_agent::TunnelLease::new(ssh_id, ssh.host(), port, move || stopper.stop_forward(port));
    let mut result = state.service.attach_with_tunnel(&body, Some(lease))?;
    result["tunnelCheck"] = check_tunnel(&ssh, port).await;
    Ok(created(result))
}

/// Asks the agent's host itself whether the tunnel answers, with whichever of
/// `curl`/`wget` it has. `unknown` when neither exists or the check cannot run;
/// the links work regardless.
async fn check_tunnel(ssh: &probex_device::protocols::ssh::SshSession, port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}/api/health");
    let command = format!(
        "if command -v curl >/dev/null 2>&1; then curl -fsS -m 5 -o /dev/null {url} && echo PROBEX_TUNNEL_OK || echo PROBEX_TUNNEL_FAIL; \
         elif command -v wget >/dev/null 2>&1; then wget -q -T 5 -O /dev/null {url} && echo PROBEX_TUNNEL_OK || echo PROBEX_TUNNEL_FAIL; \
         else echo PROBEX_TUNNEL_NOTOOL; fi"
    );
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), ssh.exec(&command)).await;
    let text = match output {
        Ok(Ok(output)) => output.stdout_text(),
        _ => String::new(),
    };
    let status = if text.contains("PROBEX_TUNNEL_OK") {
        "ok"
    } else if text.contains("PROBEX_TUNNEL_FAIL") {
        "failed"
    } else {
        "unknown"
    };
    json!({ "status": status, "url": url })
}

#[derive(serde::Deserialize)]
pub struct AttachmentConfigQuery {
    language: Option<String>,
}

pub async fn attach_config(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<AttachmentConfigQuery>,
) -> ApiResult {
    let attachment = state.service.attachment(&id).ok_or_else(|| {
        ApiError(ProbeXError::new(
            ErrorCode::AttachNotFound,
            "Unknown or expired attachment",
        ))
    })?;
    let config = match std::fs::read_to_string(&attachment.config_path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
    {
        Ok(config) => config,
        Err(err) => {
            state.service.remove_attachment(&id, "config_missing");
            return Err(ApiError(ProbeXError::new(
                ErrorCode::AttachConfigMissing,
                format!(
                    "Attachment config is no longer readable ({err}); the attachment was detached"
                ),
            )));
        }
    };
    let language = core_agent::GuideLanguage::from_code(query.language.as_deref().unwrap_or("en"));
    Ok(ok(json!({
        "ok": true,
        "attachment": attachment.public(),
        "config": config,
        "command": attachment.public()["command"],
        "links": state.service.links(&attachment, language),
        "remote": state.service.tunnel(&attachment),
    })))
}

/// `PATCH /api/mcp/attach/{id}` updates a live attachment without replacing
/// its token or links. Besides `mode` and `ttlMinutes`, `sessionIds` replaces
/// the serial-port scope and `portNotes` replaces notes for those ports.
pub async fn update_attachment(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let attachment = state.service.update_attachment(&id, &body)?;
    Ok(ok(json!({ "attachment": attachment })))
}

pub async fn detach(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    if !state.service.remove_attachment(&id, "detached") {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::AttachNotFound,
            format!("Unknown attachment: {id}"),
        )));
    }
    Ok(ok(json!({ "ok": true })))
}
