//! AI assistant: external CLIs (Claude Code, Codex, Copilot) and a loopback
//! Ollama. ProbeTerm hosts no model itself; it assembles context and relays.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::response::Response;
use futures_util::StreamExt;
use once_cell::sync::Lazy;
use probex_domain::{ErrorCode, ProbeXError};
use probex_runtime::tasks::login_required_message;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
const TOOL_CACHE_TTL: Duration = Duration::from_secs(30);
/// Local models can think for a while before the answer starts; the UI Stop
/// button cancels the request earlier when needed.
const LOCAL_AI_TIMEOUT: Duration = Duration::from_secs(300);
const CLI_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_GGUF_BYTES: u64 = 100 * 1024 * 1024 * 1024;
const KNOWLEDGE_HITS: usize = 5;

static TOOL_CACHE: Lazy<Mutex<Option<(Instant, Value)>>> = Lazy::new(|| Mutex::new(None));

pub fn invalidate_tool_cache() {
    *TOOL_CACHE.lock().unwrap() = None;
}

/// Resolve a CLI name the way a shell would, including Windows `.cmd` shims
/// (which must run through `cmd.exe`). Returns argv[0] plus prefix args.
pub fn resolve_cli(name: &str) -> Option<(String, Vec<String>)> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                let text = candidate.display().to_string();
                if cfg!(windows) && (ext == &".cmd" || ext == &".bat") {
                    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
                    return Some((comspec, vec!["/d".into(), "/s".into(), "/c".into(), text]));
                }
                return Some((text, Vec::new()));
            }
        }
    }
    None
}

fn command_for(name: &str) -> Result<Command, String> {
    let (program, prefix) =
        resolve_cli(name).ok_or_else(|| format!("Command failed: {name} (not found on PATH)"))?;
    let mut command = Command::new(program);
    command.args(prefix);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    Ok(command)
}

async fn run_text(name: &str, args: &[&str]) -> Result<String, String> {
    let mut command = command_for(name)?;
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .map_err(|_| format!("Command timed out: {name} {}", args.join(" ")))?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(
            format!("Command failed: {name} {}\n{stderr}", args.join(" "))
                .trim()
                .to_string(),
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub async fn tool_status(force: bool) -> Value {
    if !force {
        if let Some((at, cached)) = TOOL_CACHE.lock().unwrap().clone() {
            if at.elapsed() < TOOL_CACHE_TTL {
                return cached;
            }
        }
    }
    let mut tools = Vec::new();
    match run_text("claude", &["--version"]).await {
        Ok(version) => {
            let auth = match run_text("claude", &["auth", "status"]).await {
                Ok(text) => serde_json::from_str::<Value>(&text)
                    .unwrap_or_else(|e| json!({ "loggedIn": false, "error": e.to_string() })),
                Err(err) => json!({ "loggedIn": false, "error": err }),
            };
            let logged_in = auth.get("loggedIn") == Some(&json!(true));
            tools.push(json!({
                "name": "claude",
                "version": version,
                "ready": logged_in,
                "error": if logged_in { Value::Null } else {
                    auth.get("error").cloned().filter(|e| !e.is_null())
                        .unwrap_or(json!("Claude Code is installed but not logged in. Run /login in Claude Code."))
                },
                "auth": auth,
            }));
        }
        Err(err) => {
            tools.push(json!({ "name": "claude", "version": "", "ready": false, "error": err }))
        }
    }
    match run_text("codex", &["--version"]).await {
        Ok(version) => {
            tools.push(json!({ "name": "codex", "version": version, "ready": true, "error": null }))
        }
        Err(err) => {
            tools.push(json!({ "name": "codex", "version": "", "ready": false, "error": err }))
        }
    }
    match run_text("copilot", &["--version"]).await {
        Ok(_) => tools.push(
            json!({ "name": "copilot", "version": "installed", "ready": true, "error": null }),
        ),
        Err(err) => {
            tools.push(json!({ "name": "copilot", "version": "", "ready": false, "error": err }))
        }
    }
    let available: Vec<Value> = tools
        .iter()
        .filter(|t| t["ready"] == true)
        .map(|t| t["name"].clone())
        .collect();
    let status = json!({
        "available": available,
        "default": available.first().cloned().unwrap_or(json!("claude")),
        "tools": tools,
    });
    *TOOL_CACHE.lock().unwrap() = Some((Instant::now(), status.clone()));
    status
}

/// Only loopback `http://` origins are accepted: the endpoint receives the
/// whole session log, so it must not point off the machine.
pub fn normalize_ollama_base_url(value: &str, fallback: &str) -> String {
    let text = if value.trim().is_empty() {
        fallback.trim()
    } else {
        value.trim()
    };
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)^http://(localhost|127(?:\.\d{1,3}){3}|\[::1\])(:\d{1,5})?/?$").unwrap()
    });
    match RE.captures(text) {
        Some(caps) => format!(
            "http://{}{}",
            caps[1].to_lowercase(),
            caps.get(2).map_or("", |m| m.as_str())
        ),
        None => fallback.to_string(),
    }
}

fn local_provider(settings: &Value) -> &'static str {
    match settings
        .get("localModelProvider")
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "openai" => "openai",
        _ => "ollama",
    }
}

fn local_base_url(settings: &Value) -> Result<String, ApiError> {
    let provider = local_provider(settings);
    let fallback = if provider == "openai" {
        probex_storage::profile::DEFAULT_OPENAI_BASE_URL
    } else {
        DEFAULT_OLLAMA_BASE_URL
    };
    let configured = settings
        .get("localModelBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or("");
    let url = if provider == "openai" {
        probex_storage::profile::normalize_local_base_url(Some(&json!(configured)), fallback)
    } else {
        normalize_ollama_base_url(configured, "")
    };
    if url.is_empty() {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "LOCAL_ENDPOINT_INVALID",
            "The local AI endpoint must be a loopback HTTP URL.",
        ));
    }
    Ok(url)
}

fn ollama_base_url(settings: &Value) -> Result<String, ApiError> {
    if local_provider(settings) != "ollama" {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "OLLAMA_NOT_ACTIVE",
            "Ollama is not the selected local model provider.",
        ));
    }
    local_base_url(settings)
}

pub fn sanitize_model_name(value: &str) -> String {
    static RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,199}$").unwrap());
    let name = value.trim();
    if RE.is_match(name) {
        name.to_string()
    } else {
        String::new()
    }
}

fn validate_model_name(value: &str) -> Result<String, ApiError> {
    let name = sanitize_model_name(value);
    if name.is_empty() {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "INVALID_MODEL_NAME",
            "Provide a valid Ollama model name, such as qwen2.5:7b.",
        ));
    }
    Ok(name)
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap_or_default()
}

fn download_http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("ProbeTerm/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default()
}

pub async fn ollama_status(settings: &Value) -> Value {
    let endpoint = normalize_ollama_base_url(
        settings
            .get("localModelBaseUrl")
            .and_then(Value::as_str)
            .unwrap_or(""),
        DEFAULT_OLLAMA_BASE_URL,
    );
    let client = http();
    let tags = client
        .get(format!("{endpoint}/api/tags"))
        .timeout(Duration::from_millis(1200))
        .send()
        .await;
    match tags {
        Ok(response) if response.status().is_success() => {
            let payload: Value = response.json().await.unwrap_or(json!({}));
            let version = match client
                .get(format!("{endpoint}/api/version"))
                .timeout(Duration::from_millis(800))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("version").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let models: Vec<Value> = payload
                .get("models")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|m| json!({
                    "name": m.get("name").or_else(|| m.get("model")).and_then(Value::as_str).unwrap_or(""),
                    "size": m.get("size").and_then(Value::as_f64).unwrap_or(0.0),
                    "modifiedAt": m.get("modified_at").and_then(Value::as_str).unwrap_or(""),
                }))
                .filter(|m| m["name"] != "")
                .collect();
            json!({ "endpoint": endpoint, "connected": true, "models": models, "version": version, "availabilityError": null })
        }
        Ok(response) => {
            json!({ "endpoint": endpoint, "connected": false, "models": [], "version": "", "availabilityError": format!("Ollama returned {}.", response.status().as_u16()) })
        }
        Err(err) => {
            json!({ "endpoint": endpoint, "connected": false, "models": [], "version": "", "availabilityError": format!("Cannot reach Ollama at {endpoint}: {err}") })
        }
    }
}

fn openai_api_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/{}", path.trim_start_matches('/'))
    } else {
        format!("{base}/v1/{}", path.trim_start_matches('/'))
    }
}

pub async fn openai_status(settings: &Value) -> Value {
    let endpoint = probex_storage::profile::normalize_local_base_url(
        settings.get("localModelBaseUrl"),
        probex_storage::profile::DEFAULT_OPENAI_BASE_URL,
    );
    let url = openai_api_url(&endpoint, "models");
    let response = http()
        .get(url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await;
    match response {
        Ok(response) if response.status().is_success() => {
            let payload: Value = response.json().await.unwrap_or(json!({}));
            let models: Vec<Value> = payload
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|model| {
                    let name = model.get("id").and_then(Value::as_str)?.to_string();
                    Some(json!({ "name": name, "size": 0.0, "modifiedAt": "" }))
                })
                .collect();
            json!({
                "provider": "openai",
                "endpoint": endpoint,
                "connected": true,
                "models": models,
                "version": "OpenAI-compatible",
                "availabilityError": null,
            })
        }
        Ok(response) => json!({
            "provider": "openai",
            "endpoint": endpoint,
            "connected": false,
            "models": [],
            "version": "",
            "availabilityError": format!("Local server returned {}.", response.status().as_u16()),
        }),
        Err(err) => json!({
            "provider": "openai",
            "endpoint": endpoint,
            "connected": false,
            "models": [],
            "version": "",
            "availabilityError": format!("Cannot reach the local OpenAI-compatible server at {endpoint}: {err}"),
        }),
    }
}

pub async fn local_model_status(settings: &Value) -> Value {
    let mut status = if local_provider(settings) == "openai" {
        openai_status(settings).await
    } else {
        ollama_status(settings).await
    };
    status["provider"] = json!(local_provider(settings));
    status
}

fn models_dir(state: &ApiState) -> PathBuf {
    state.ctx.user_data_dir.join("models").join("gguf")
}

fn knowledge_store(state: &ApiState) -> probex_analysis::doc_kb::KnowledgeStore {
    probex_analysis::doc_kb::KnowledgeStore::new(
        state
            .ctx
            .user_data_dir
            .join(probex_analysis::doc_kb::DEFAULT_KNOWLEDGE_DIR),
    )
}

fn settings(state: &ApiState) -> Value {
    probex_storage::profile::read_profile(&state.ctx.user_data_dir)
        .get("settings")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

#[derive(Deserialize)]
pub struct ForceQuery {
    force: Option<String>,
}

pub async fn status(State(state): State<ApiState>, Query(query): Query<ForceQuery>) -> Response {
    let cli = tool_status(query.force.as_deref() == Some("1")).await;
    let settings = settings(&state);
    let local = local_model_status(&settings).await;
    let model_name = settings
        .get("localModelName")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ready = local["connected"] == true
        && local["models"]
            .as_array()
            .is_some_and(|m| m.iter().any(|x| x["name"] == model_name));
    let local_error = if ready {
        Value::Null
    } else if !local["availabilityError"].is_null() {
        local["availabilityError"].clone()
    } else if local["connected"] == true {
        json!("Select or pull a local model in Settings.")
    } else {
        json!("Ollama is not available. Configure it in Settings.")
    };
    let mut tools = cli["tools"].as_array().cloned().unwrap_or_default();
    tools.push(json!({
        "name": "local",
        "provider": local["provider"],
        "version": local["version"],
        "ready": ready,
        "error": local_error,
    }));
    let available: Vec<Value> = tools
        .iter()
        .filter(|t| t["ready"] == true)
        .map(|t| t["name"].clone())
        .collect();
    let use_default = settings.get("useOllamaByDefault") == Some(&json!(true));
    let mut out = cli.clone();
    out["tools"] = json!(tools);
    out["available"] = json!(available);
    out["default"] = if use_default && ready {
        json!("local")
    } else {
        cli["default"].clone()
    };
    ok(out)
}

pub async fn local_status(State(state): State<ApiState>) -> Response {
    ok(local_model_status(&settings(&state)).await)
}

pub async fn local_delete(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let name = validate_model_name(&s(&body, "name"))?;
    let base = ollama_base_url(&settings(&state))?;
    let response = http()
        .post(format!("{base}/api/delete"))
        .json(&json!({ "name": name }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| {
            crate::error::legacy(ErrorCode::AppError, "OLLAMA_DELETE_FAILED", e.to_string())
        })?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let text: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(1000)
            .collect();
        return Err(crate::error::legacy(
            ErrorCode::AppError,
            "OLLAMA_DELETE_FAILED",
            format!("Ollama returned {status}: {text}"),
        ));
    }
    Ok(ok(json!({ "ok": true, "name": name })))
}

pub async fn local_pull(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let name = validate_model_name(&s(&body, "name"))?;
    let base = ollama_base_url(&settings(&state))?;
    let (emit, response) = crate::sse::channel();
    tokio::spawn(async move {
        let result: Result<(), String> = async {
            let response = http()
                .post(format!("{base}/api/pull"))
                .json(&json!({ "name": name, "stream": true }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                let status = response.status().as_u16();
                let text: String = response
                    .text()
                    .await
                    .unwrap_or_default()
                    .chars()
                    .take(2000)
                    .collect();
                return Err(format!("Ollama returned {status}: {text}"));
            }
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(chunk) = stream.next().await {
                if emit.is_closed() {
                    return Err("aborted".into());
                }
                buffer.push_str(&String::from_utf8_lossy(&chunk.map_err(|e| e.to_string())?));
                while let Some(pos) = buffer.find('\n') {
                    let line: String = buffer.drain(..=pos).collect();
                    if line.trim().is_empty() {
                        continue;
                    }
                    let progress: Value =
                        serde_json::from_str(line.trim()).map_err(|e| e.to_string())?;
                    if let Some(err) = progress.get("error") {
                        return Err(probex_runtime::agent::value_string(err));
                    }
                    emit.emit("progress", progress).await;
                }
            }
            if !buffer.trim().is_empty() {
                let progress: Value =
                    serde_json::from_str(buffer.trim()).map_err(|e| e.to_string())?;
                if let Some(err) = progress.get("error") {
                    return Err(probex_runtime::agent::value_string(err));
                }
                emit.emit("progress", progress).await;
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                emit.emit("done", json!({ "ok": true, "name": name })).await;
            }
            Err(message) => {
                if message != "aborted" {
                    emit.emit("error", json!({ "message": message })).await;
                }
                emit.emit("done", json!({ "ok": false, "name": name }))
                    .await;
            }
        }
    });
    Ok(response)
}

pub fn normalize_ai_response(parsed: &Value) -> Value {
    let commands: Vec<Value> = parsed
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let risk = c.get("risk").and_then(Value::as_str).unwrap_or("");
            json!({
                "cmd": crate::body::s(c, "cmd"),
                "desc": crate::body::s(c, "desc"),
                "risk": if ["safe", "caution", "dangerous"].contains(&risk) { risk } else { "caution" },
            })
        })
        .collect();
    let refs: Vec<Value> = parsed
        .get("codeRefs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|r| json!({
            "file": crate::body::s(r, "file"),
            "line": r.get("line").and_then(probex_runtime::agent::value_f64).filter(|n| n.is_finite()).map(|n| n as i64).unwrap_or(0),
            "snippet": crate::body::s(r, "snippet"),
        }))
        .collect();
    json!({
        "answer": crate::body::s(parsed, "answer"),
        "commands": commands,
        "codeRefs": refs,
        "notes": crate::body::s(parsed, "notes"),
    })
}

pub fn parse_ai_response(raw: &str) -> Value {
    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
        if let (Some(result), None) = (
            parsed.get("result").and_then(Value::as_str),
            parsed.get("answer"),
        ) {
            return parse_ai_response(result);
        }
        if parsed.is_object() {
            return normalize_ai_response(&parsed);
        }
    }
    if let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) {
        if end > start {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw[start..=end]) {
                return normalize_ai_response(&parsed);
            }
        }
    }
    json!({ "answer": raw, "commands": [], "codeRefs": [], "notes": "" })
}

fn login_response(tool_label: &str, raw: &str) -> Value {
    let answer = [
        format!("{tool_label} 还没有完成登录，所以这次无法调用本地 AI。"),
        String::new(),
        "请在一个普通终端里启动对应的 AI CLI，并按提示执行 `/login` 完成认证；登录成功后回到 ProbeTerm Assistant 重新提问即可。".to_string(),
        String::new(),
        format!("原始提示：{raw}"),
    ]
    .join("\n");
    json!({
        "answer": answer,
        "commands": [],
        "codeRefs": [],
        "notes": "这不是 ProbeTerm 串口会话问题，而是本机 AI CLI 的账号状态。",
    })
}

pub struct PromptInput<'a> {
    pub question: &'a str,
    pub hwinfo_markdown: &'a str,
    pub session_meta: &'a Value,
    pub session_log_text: &'a str,
    pub log_lines: usize,
    pub workspace_paths: &'a [Value],
    pub extra_context: &'a str,
    pub previous_history: &'a [Value],
    pub token_budget: usize,
}

/// Ollama defaults to a 4096-token context. Keeping local prompts well below
/// that leaves room for thinking models to reason before the JSON answer.
pub const LOCAL_PROMPT_TOKEN_BUDGET: usize = 2200;

/// Scale the local prompt budget with the configured Ollama context window,
/// leaving roughly half of it for thinking and the JSON answer.
pub fn local_prompt_budget(context_length: u64) -> usize {
    if context_length >= 1024 {
        (context_length as usize * 55 / 100).clamp(800, 24_000)
    } else {
        LOCAL_PROMPT_TOKEN_BUDGET
    }
}

/// Conservative token estimate: CJK characters count as one token each and
/// other text as one token per three bytes.
pub fn estimate_tokens(text: &str) -> usize {
    let mut cjk = 0usize;
    let mut bytes = 0usize;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk += 1;
        } else {
            bytes += ch.len_utf8();
        }
    }
    cjk + bytes.div_ceil(3)
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

fn char_token_cost(ch: char) -> (usize, usize) {
    if is_cjk(ch) {
        (1, 0)
    } else {
        (0, ch.len_utf8())
    }
}

/// Trim a prompt section to fit `max_tokens`. `keep_tail` keeps the newest
/// terminal lines; otherwise the leading lines (the best knowledge hits) are
/// kept. Trimming is done on characters, so UTF-8 text is never split.
fn truncate_prompt_section(text: &str, max_tokens: usize, keep_tail: bool) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    const MARKER: &str = "… (trimmed)";
    let marker_cost = estimate_tokens(MARKER) + 1;
    if max_tokens <= marker_cost + 3 {
        return String::new();
    }
    let budget = max_tokens - marker_cost;
    let chars: Vec<char> = text.chars().collect();
    let mut cjk = 0usize;
    let mut bytes = 0usize;
    let mut taken = 0usize;
    if keep_tail {
        let mut index = chars.len();
        while index > 0 {
            let ch = chars[index - 1];
            let (c, b) = char_token_cost(ch);
            if (cjk + c) + (bytes + b).div_ceil(3) > budget {
                break;
            }
            cjk += c;
            bytes += b;
            index -= 1;
            taken += 1;
        }
        let mut out = String::from(MARKER);
        out.push('\n');
        out.extend(&chars[chars.len() - taken..]);
        out
    } else {
        while taken < chars.len() {
            let ch = chars[taken];
            let (c, b) = char_token_cost(ch);
            if (cjk + c) + (bytes + b).div_ceil(3) > budget {
                break;
            }
            cjk += c;
            bytes += b;
            taken += 1;
        }
        let mut out: String = chars[..taken].iter().collect();
        out.push('\n');
        out.push_str(MARKER);
        out
    }
}

fn compact_decimal(value: &str) -> String {
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.fract() == 0.0)
        .map(|number| format!("{number:.0}"))
        .unwrap_or_else(|| value.to_string())
}

fn flow_control_label(meta: &Value) -> String {
    let Some(control) = meta.get("flowControl") else {
        return String::new();
    };
    if let Some(text) = control.as_str() {
        return text.trim().to_string();
    }
    let Some(object) = control.as_object() else {
        return control.to_string();
    };
    let mut active = Vec::new();
    for (key, label) in [
        ("xonxoff", "XON/XOFF"),
        ("rtscts", "RTS/CTS"),
        ("dsrdtr", "DSR/DTR"),
    ] {
        if object.get(key).and_then(Value::as_bool) == Some(true) {
            active.push(label);
        }
    }
    if active.is_empty() {
        "none".into()
    } else {
        active.join(", ")
    }
}

pub fn build_ai_prompt(opts: &PromptInput) -> String {
    let budget = opts.token_budget.max(600);
    let mut head: Vec<String> = vec![
        "## Role".into(),
        "You are an embedded Linux debugging assistant. The user is debugging a module through a selected ProbeTerm session (serial, SSH, Telnet or ADB). Use the session details, recent output and local knowledge as evidence. Reply in the same language as the user's question.".into(),
        String::new(),
    ];
    let m = opts.session_meta;
    let port = s(m, "port");
    let host = s(m, "host");
    let kind = s(m, "type");
    let st = s(m, "state");
    let has_session = m.as_object().is_some_and(|object| !object.is_empty());
    let serial_kind = kind.eq_ignore_ascii_case("serial");
    let remote_kind = matches!(
        kind.to_ascii_lowercase().as_str(),
        "ssh" | "telnet" | "adb" | "rdp"
    );
    if !has_session {
        head.push("### Target Session".into());
        head.push("- No live session is selected. Use only the question and local knowledge; do not claim to have read a port or sent commands.".into());
        head.push(String::new());
    } else if !port.is_empty() && (serial_kind || host.is_empty()) {
        let baud = s(m, "baudrate");
        let bytesize = s(m, "bytesize");
        let parity = s(m, "parity");
        let stopbits = compact_decimal(&s(m, "stopbits"));
        head.push("### Target Serial Session".into());
        head.push(format!(
            "- Port: {port} @ {} {}{}{}",
            if baud.is_empty() { "?" } else { &baud },
            if bytesize.is_empty() { "8" } else { &bytesize },
            if parity.is_empty() { "N" } else { &parity },
            if stopbits.is_empty() { "1" } else { &stopbits },
        ));
        head.push(format!(
            "- Type: {}  State: {}",
            if kind.is_empty() { "serial" } else { &kind },
            if st.is_empty() { "unknown" } else { &st }
        ));
        let line_ending = s(m, "lineEnding");
        if !line_ending.is_empty() {
            head.push(format!("- Line ending: {line_ending}"));
        }
        let flow_control = flow_control_label(m);
        if !flow_control.is_empty() {
            head.push(format!("- Flow control: {flow_control}"));
        }
        let module = s(m, "moduleHint");
        let module = if module.is_empty() {
            s(m, "module")
        } else {
            module
        };
        if !module.is_empty() {
            head.push(format!("- Module: {module}"));
        }
        let firmware = s(m, "firmware");
        if !firmware.is_empty() {
            head.push(format!("- Firmware: {firmware}"));
        }
        let board = s(m, "boardId");
        if !board.is_empty() {
            head.push(format!("- Board: {board}"));
        }
        let log_bytes = s(m, "logBytes");
        if !log_bytes.is_empty() {
            head.push(format!("- Received bytes in this session: {log_bytes}"));
        }
        let last_error = s(m, "lastError");
        if !last_error.is_empty() {
            head.push(format!("- Last session error: {last_error}"));
        }
        head.push(String::new());
    } else if remote_kind || !host.is_empty() {
        let remote_port = s(m, "sshPort");
        head.push("### Target Remote Session".into());
        head.push(format!(
            "- Host: {}",
            if remote_port.is_empty() {
                host.clone()
            } else {
                format!("{host}:{remote_port}")
            }
        ));
        head.push(format!(
            "- Type: {}  State: {}",
            if kind.is_empty() { "ssh" } else { &kind },
            if st.is_empty() { "unknown" } else { &st }
        ));
        let username = s(m, "username");
        if !username.is_empty() {
            head.push(format!("- User: {username}"));
        }
        let command = s(m, "command");
        if !command.is_empty() {
            head.push(format!("- Startup command: {command}"));
        }
        let log_bytes = s(m, "logBytes");
        if !log_bytes.is_empty() {
            head.push(format!("- Received bytes in this session: {log_bytes}"));
        }
        let last_error = s(m, "lastError");
        if !last_error.is_empty() {
            head.push(format!("- Last session error: {last_error}"));
        }
        head.push(String::new());
    } else {
        head.push("### Target Session".into());
        head.push(format!(
            "- Type: {}  State: {}",
            if kind.is_empty() { "unknown" } else { &kind },
            if st.is_empty() { "unknown" } else { &st }
        ));
        let shell = s(m, "shell");
        if !shell.is_empty() {
            head.push(format!("- Shell: {shell}"));
        }
        let cwd = s(m, "cwd");
        if !cwd.is_empty() {
            head.push(format!("- Working directory: {cwd}"));
        }
        let last_error = s(m, "lastError");
        if !last_error.is_empty() {
            head.push(format!("- Last session error: {last_error}"));
        }
        head.push(String::new());
    }
    if !opts.workspace_paths.is_empty() {
        head.push("### Workspace / SDK Paths".into());
        for p in opts.workspace_paths {
            head.push(format!("- {}", probex_runtime::agent::value_string(p)));
        }
        head.push(String::new());
    }

    let mut tail: Vec<String> = vec![
        "## User Question".into(),
        opts.question.to_string(),
        String::new(),
        "## Response Format".into(),
        "Return a single JSON object with these fields (no markdown fences, no extra commentary):".into(),
        "```json".into(),
        "{".into(),
        "  \"answer\": \"Your analysis and answer in Markdown\",".into(),
        "  \"commands\": [".into(),
        "    {\"cmd\": \"one command appropriate for the selected session\", \"desc\": \"what it does\", \"risk\": \"safe|caution|dangerous\"}".into(),
        "  ],".into(),
        "  \"codeRefs\": [".into(),
        "    {\"file\": \"relative/path\", \"line\": 42, \"snippet\": \"relevant code\"}".into(),
        "  ],".into(),
        "  \"notes\": \"Additional caveats or follow-up suggestions\"".into(),
        "}".into(),
        "```".into(),
        String::new(),
        "Provide at most 8 commands. If no command is needed, return an empty commands array.".into(),
        "Match commands to the selected session: use AT commands for an AT serial port and shell commands for a shell session.".into(),
        "Commands are suggestions only. ProbeTerm sends a command to the selected session only after the user confirms it. Never claim a command has already run or that a live reply was observed unless it appears in the provided context.".into(),
        "Risk levels: \"safe\" = read-only, \"caution\" = may write config, \"dangerous\" = destructive (rm, reboot, flash, fw_setenv).".into(),
    ];

    let fixed = estimate_tokens(&head.join("\n")) + estimate_tokens(&tail.join("\n"));
    // Reserve a little for the section headings and fences added below.
    let remaining = budget.saturating_sub(fixed + 120);
    let history_allowance = remaining / 8;
    let hwinfo_allowance = remaining / 6;
    let context_allowance = remaining * 2 / 5;
    let log_allowance =
        remaining.saturating_sub(history_allowance + hwinfo_allowance + context_allowance);

    let mut middle: Vec<String> = Vec::new();
    if !opts.hwinfo_markdown.is_empty() && hwinfo_allowance > 0 {
        let section = truncate_prompt_section(opts.hwinfo_markdown, hwinfo_allowance, false);
        if !section.is_empty() {
            middle.push(section);
            middle.push(String::new());
        }
    }
    if !opts.session_log_text.is_empty() && log_allowance > 0 {
        let all: Vec<&str> = opts
            .session_log_text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let tail_lines = &all[all.len().saturating_sub(opts.log_lines.max(1))..];
        let joined = tail_lines.join("\n");
        let trimmed = truncate_prompt_section(&joined, log_allowance, true);
        if !trimmed.is_empty() {
            middle.push(format!(
                "### Recent Terminal Output (last {} lines)",
                tail_lines.len()
            ));
            middle.push("```text".into());
            middle.push(trimmed);
            middle.push("```".into());
            middle.push(String::new());
        }
    }
    if !opts.previous_history.is_empty() && history_allowance > 0 {
        let start = opts.previous_history.len().saturating_sub(10);
        let mut history: Vec<String> = Vec::new();
        for (i, h) in opts.previous_history[start..].iter().enumerate() {
            history.push(format!(
                "**Q{}:** {}",
                i + 1,
                probex_runtime::agent::value_string(h.get("question").unwrap_or(&Value::Null))
            ));
            let answer = String::from_utf16_lossy(
                &s(h, "answer")
                    .encode_utf16()
                    .take(200)
                    .collect::<Vec<u16>>(),
            );
            history.push(format!("**A{}:** {answer}", i + 1));
            history.push(String::new());
        }
        let trimmed = truncate_prompt_section(&history.join("\n"), history_allowance, true);
        if !trimmed.is_empty() {
            middle.push("### Conversation History".into());
            middle.push(trimmed);
            middle.push(String::new());
        }
    }
    if !opts.extra_context.is_empty() && context_allowance > 0 {
        let trimmed = truncate_prompt_section(opts.extra_context, context_allowance, false);
        if !trimmed.is_empty() {
            middle.push("### Additional Context".into());
            middle.push(trimmed);
            middle.push(String::new());
        }
    }

    let mut lines = head;
    lines.extend(middle);
    lines.append(&mut tail);
    lines.join("\n")
}

/// Run an AI CLI with the prompt, streaming stdout chunks to `on_chunk`.
async fn invoke_cli(
    tool: &str,
    prompt: String,
    cwd: &std::path::Path,
    emit: &crate::sse::Emitter,
) -> Value {
    let label = if tool == "claude" {
        "Claude Code".to_string()
    } else {
        tool.to_string()
    };
    let mut command = match command_for(tool) {
        Ok(c) => c,
        Err(err) => {
            return json!({ "answer": if tool == "claude" { format!("Claude Code error: {err}") } else { format!("{tool} failed to start: {err}") }, "commands": [], "codeRefs": [], "notes": "" })
        }
    };
    let prompt_file = cwd.join(format!(
        "ai_prompt_{}.md",
        chrono::Utc::now().timestamp_millis()
    ));
    if tool == "claude" {
        command.args(["-p", "--input-format", "text", "--output-format", "json"]);
    } else {
        let _ = std::fs::write(&prompt_file, &prompt);
        command
            .args(["-p", "Analyze the context and respond.", "--input-file"])
            .arg(&prompt_file);
    }
    command
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = std::fs::remove_file(&prompt_file);
            return json!({ "answer": if tool == "claude" { format!("Claude Code error: {err}") } else { format!("{tool} failed to start: {err}") }, "commands": [], "codeRefs": [], "notes": "" });
        }
    };
    let mut stdin = child.stdin.take().unwrap();
    let feed = if tool == "claude" {
        prompt.clone()
    } else {
        String::new()
    };
    tokio::spawn(async move {
        let _ = stdin.write_all(feed.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr_pipe = child.stderr.take().unwrap();
    let err_task = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr_pipe.read_to_string(&mut text).await;
        text
    });
    let mut out = Vec::new();
    let mut buf = vec![0u8; 8192];
    let deadline = tokio::time::Instant::now() + CLI_TIMEOUT;
    loop {
        match tokio::time::timeout_at(deadline, stdout.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                out.extend_from_slice(&buf[..n]);
                emit.emit(
                    "answer_chunk",
                    json!({ "text": String::from_utf8_lossy(&buf[..n]) }),
                )
                .await;
            }
            Err(_) => {
                let _ = child.kill().await;
                break;
            }
        }
    }
    let status = child.wait().await.ok();
    let stderr = err_task.await.unwrap_or_default();
    let _ = std::fs::remove_file(&prompt_file);
    let stdout = String::from_utf8_lossy(&out).into_owned();
    let login = login_required_message(
        &[stdout.clone(), stderr.clone()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    if !login.is_empty() {
        invalidate_tool_cache();
        return login_response(&label, &login);
    }
    let code = status.and_then(|s| s.code());
    if tool == "claude" && code != Some(0) && stdout.trim().is_empty() {
        return json!({
            "answer": format!("Claude Code exited with code {}. {}\n\nTry: which claude && claude --version", code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()), if stderr.is_empty() { "No output." } else { &stderr }),
            "commands": [], "codeRefs": [], "notes": "",
        });
    }
    parse_ai_response(&stdout)
}

/// Splits streamed model text into reasoning and visible output when a model
/// writes inline `<think>…</think>` tags (some OpenAI-compatible servers do
/// not expose a separate reasoning field). Tags split across chunks are held
/// back until they are complete.
#[derive(Default)]
struct ThinkTagSplitter {
    in_think: bool,
    /// Reasoning tags only open at the start of the stream; a literal
    /// `<think>` inside an answer or JSON string is ordinary text.
    started: bool,
    carry: String,
}

impl ThinkTagSplitter {
    fn push(&mut self, chunk: &str) -> (String, String) {
        let mut thinking = String::new();
        let mut visible = String::new();
        let mut text = std::mem::take(&mut self.carry);
        text.push_str(chunk);
        loop {
            if self.in_think {
                if let Some(index) = text.find("</think>") {
                    thinking.push_str(&text[..index]);
                    self.in_think = false;
                    self.started = true;
                    text.drain(..index + "</think>".len());
                    continue;
                }
                let keep = partial_tag_prefix(&text, "</think>");
                let split = text.len() - keep;
                thinking.push_str(&text[..split]);
                self.carry = text[split..].to_string();
                break;
            }
            if !self.started {
                if let Some(index) = text.find("<think>") {
                    let before = &text[..index];
                    if before.trim().is_empty() {
                        visible.push_str(before);
                        self.in_think = true;
                        text.drain(..index + "<think>".len());
                        continue;
                    }
                    // Visible text came first, so a later `<think>` is literal.
                    self.started = true;
                    visible.push_str(&text);
                    break;
                }
                let keep = partial_tag_prefix(&text, "<think>");
                let split = text.len() - keep;
                let emit = &text[..split];
                if !emit.trim().is_empty() {
                    self.started = true;
                }
                visible.push_str(emit);
                self.carry = text[split..].to_string();
                break;
            }
            visible.push_str(&text);
            break;
        }
        (thinking, visible)
    }

    fn finish(&mut self) -> (String, String) {
        let text = std::mem::take(&mut self.carry);
        if self.in_think {
            (text, String::new())
        } else {
            (String::new(), text)
        }
    }
}

/// Length of the longest suffix of `text` that could start `tag`.
fn partial_tag_prefix(text: &str, tag: &str) -> usize {
    let max = tag.len().min(text.len());
    for len in (1..=max).rev() {
        let start = text.len() - len;
        if text.is_char_boundary(start) && tag.starts_with(&text[start..]) {
            return len;
        }
    }
    0
}

#[derive(Default, PartialEq, Eq)]
enum AnswerMode {
    #[default]
    Pending,
    Plain,
    Json,
}

/// Turns streamed model content into visible answer deltas. Plain responses
/// pass through; JSON responses yield the decoded `"answer"` string as soon as
/// that property appears, so the UI shows prose instead of partial JSON.
#[derive(Default)]
struct AnswerStream {
    raw: String,
    mode: AnswerMode,
    emitted: usize,
}

impl AnswerStream {
    fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        self.raw.push_str(chunk);
        if self.mode == AnswerMode::Pending {
            match self.raw.chars().find(|ch| !ch.is_whitespace()) {
                None => return String::new(),
                Some('{') => self.mode = AnswerMode::Json,
                Some(_) => self.mode = AnswerMode::Plain,
            }
        }
        let text = match self.mode {
            AnswerMode::Pending => return String::new(),
            AnswerMode::Plain => self.raw.clone(),
            AnswerMode::Json => match answer_json_body(&self.raw) {
                Some(body) => decode_json_string_prefix(body),
                None => return String::new(),
            },
        };
        let total = text.chars().count();
        if total <= self.emitted {
            return String::new();
        }
        let delta: String = text.chars().skip(self.emitted).collect();
        self.emitted = total;
        delta
    }
}

/// Slice of a partial JSON object after the opening quote of a top-level
/// `"answer"` property.
fn answer_json_body(raw: &str) -> Option<&str> {
    let mut search = 0;
    while let Some(relative) = raw[search..].find("\"answer\"") {
        let start = search + relative;
        let key_end = start + "\"answer\"".len();
        let previous = raw[..start].chars().rev().find(|ch| !ch.is_whitespace());
        let rest = raw[key_end..].trim_start();
        if matches!(previous, Some('{') | Some(',')) {
            if let Some(after_colon) = rest.strip_prefix(':') {
                return after_colon.trim_start().strip_prefix('"');
            }
        }
        search = key_end;
    }
    None
}

/// Decode a JSON string body (the text after its opening quote) up to the
/// closing quote. An escape still being received is left for the next chunk.
fn decode_json_string_prefix(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => {
                let Some(escaped) = chars.next() else { break };
                match escaped {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let mut hex = String::new();
                        while hex.len() < 4 {
                            match chars.peek().copied() {
                                Some(c) if c.is_ascii_hexdigit() => {
                                    hex.push(c);
                                    chars.next();
                                }
                                _ => break,
                            }
                        }
                        if hex.len() < 4 {
                            if chars.peek().is_none() {
                                return out;
                            }
                            out.push('\u{FFFD}');
                            continue;
                        }
                        let unit = u16::from_str_radix(&hex, 16).unwrap_or(0);
                        if (0xD800..=0xDBFF).contains(&unit) {
                            let rest: String = chars.clone().collect();
                            if looks_like_partial_u_escape(&rest) {
                                return out;
                            }
                            let mut lookahead = chars.clone();
                            if lookahead.next() == Some('\\') && lookahead.next() == Some('u') {
                                let mut low_hex = String::new();
                                while low_hex.len() < 4 {
                                    match lookahead.peek().copied() {
                                        Some(c) if c.is_ascii_hexdigit() => {
                                            low_hex.push(c);
                                            lookahead.next();
                                        }
                                        _ => break,
                                    }
                                }
                                if low_hex.len() == 4 {
                                    let low = u16::from_str_radix(&low_hex, 16).unwrap_or(0);
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let combined = 0x10000
                                            + (((unit as u32 - 0xD800) << 10)
                                                | (low as u32 - 0xDC00));
                                        out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                        chars = lookahead;
                                        continue;
                                    }
                                }
                            }
                            out.push('\u{FFFD}');
                        } else if let Some(ch) = char::from_u32(unit as u32) {
                            out.push(ch);
                        } else {
                            out.push('\u{FFFD}');
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn looks_like_partial_u_escape(rest: &str) -> bool {
    if rest.len() >= 6 {
        return false;
    }
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('\\') => match chars.next() {
            None => true,
            Some('u') => chars.all(|ch| ch.is_ascii_hexdigit()),
            Some(_) => false,
        },
        Some(_) => false,
    }
}

/// Feeds streamed model content into the SSE events the UI renders live.
#[derive(Default)]
struct LocalStreamSink {
    tags: ThinkTagSplitter,
    answers: AnswerStream,
    content: String,
    thinking: String,
}

impl LocalStreamSink {
    async fn emit_thinking(&mut self, text: &str, emit: &crate::sse::Emitter) {
        if !text.is_empty() {
            self.thinking.push_str(text);
            emit.emit("thinking_chunk", json!({ "text": text })).await;
        }
    }

    async fn push(&mut self, text: &str, emit: &crate::sse::Emitter) {
        if text.is_empty() {
            return;
        }
        let (thinking, visible) = self.tags.push(text);
        self.consume(thinking, visible, emit).await;
    }

    async fn finish(&mut self, emit: &crate::sse::Emitter) {
        let (thinking, visible) = self.tags.finish();
        self.consume(thinking, visible, emit).await;
    }

    async fn consume(&mut self, thinking: String, visible: String, emit: &crate::sse::Emitter) {
        if !thinking.is_empty() {
            self.thinking.push_str(&thinking);
            emit.emit("thinking_chunk", json!({ "text": thinking }))
                .await;
        }
        if visible.is_empty() {
            return;
        }
        self.content.push_str(&visible);
        let delta = self.answers.push(&visible);
        if !delta.is_empty() {
            emit.emit("answer_chunk", json!({ "text": delta })).await;
        }
    }
}

fn error_message(value: &Value) -> String {
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| probex_runtime::agent::value_string(value))
}

async fn invoke_ollama(
    prompt: &str,
    settings: &Value,
    model: &str,
    emit: &crate::sse::Emitter,
) -> Result<Value, String> {
    let base = ollama_base_url(settings).map_err(|e| e.0.message)?;
    let mut options = json!({ "temperature": 0.2 });
    if let Some(context_length) = settings
        .get("localContextLength")
        .and_then(Value::as_u64)
        .filter(|value| *value >= 1024)
    {
        options["num_ctx"] = json!(context_length);
    }
    let response = http()
        .post(format!("{base}/api/chat"))
        .json(&json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "format": "json",
            "stream": true,
            "options": options,
        }))
        .timeout(LOCAL_AI_TIMEOUT)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let text: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(2000)
            .collect();
        return Err(format!("Ollama returned {status}: {text}"));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut sink = LocalStreamSink::default();
    loop {
        let next = tokio::select! {
            _ = emit.closed() => return Err("aborted".into()),
            next = stream.next() => next,
        };
        let Some(chunk) = next else {
            break;
        };
        buffer.push_str(&String::from_utf8_lossy(&chunk.map_err(|e| e.to_string())?));
        while let Some(position) = buffer.find('\n') {
            let line: String = buffer.drain(..=position).collect();
            consume_ollama_line(line.trim(), &mut sink, emit).await?;
        }
    }
    let tail = buffer.trim().to_string();
    if !tail.is_empty() {
        consume_ollama_line(&tail, &mut sink, emit).await?;
    }
    sink.finish(emit).await;
    if sink.content.is_empty() && sink.thinking.is_empty() {
        return Err("Ollama returned an empty response.".into());
    }
    if sink.content.is_empty() {
        let mut answer = parse_ai_response("");
        answer["answer"] = json!(sink.thinking);
        answer["notes"] = json!(
            "The model stopped before producing a final answer; showing its reasoning instead."
        );
        return Ok(answer);
    }
    let mut answer = parse_ai_response(&sink.content);
    if !sink.thinking.is_empty() {
        answer["thinking"] = json!(sink.thinking);
    }
    Ok(answer)
}

async fn consume_ollama_line(
    line: &str,
    sink: &mut LocalStreamSink,
    emit: &crate::sse::Emitter,
) -> Result<(), String> {
    if line.is_empty() {
        return Ok(());
    }
    let payload: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if let Some(error) = payload.get("error") {
        return Err(error_message(error));
    }
    if let Some(thinking) = payload.pointer("/message/thinking").and_then(Value::as_str) {
        sink.emit_thinking(thinking, emit).await;
    }
    if let Some(content) = payload.pointer("/message/content").and_then(Value::as_str) {
        sink.push(content, emit).await;
    }
    Ok(())
}

async fn invoke_openai(
    prompt: &str,
    settings: &Value,
    model: &str,
    emit: &crate::sse::Emitter,
) -> Result<Value, String> {
    let base = local_base_url(settings).map_err(|e| e.0.message)?;
    let client = http();
    let url = openai_api_url(&base, "chat/completions");
    let body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "temperature": 0.2,
        "response_format": { "type": "json_object" },
        "stream": true,
    });
    let mut response = client
        .post(&url)
        .json(&body)
        .timeout(LOCAL_AI_TIMEOUT)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    // Some llama.cpp builds and older OpenAI-compatible servers do not yet
    // accept response_format. Retry once without it so JSON prompting still
    // works instead of making the whole backend unavailable.
    if response.status() == reqwest::StatusCode::BAD_REQUEST {
        let mut retry = body.clone();
        if let Some(object) = retry.as_object_mut() {
            object.remove("response_format");
        }
        response = client
            .post(&url)
            .json(&retry)
            .timeout(LOCAL_AI_TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
    }
    // Older runtimes may also reject streaming; fall back to one response.
    if response.status() == reqwest::StatusCode::BAD_REQUEST {
        let mut retry = body.clone();
        if let Some(object) = retry.as_object_mut() {
            object.insert("stream".into(), json!(false));
        }
        response = client
            .post(&url)
            .json(&retry)
            .timeout(LOCAL_AI_TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
    }
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let text: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(2000)
            .collect();
        return Err(format!("Local server returned {status}: {text}"));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") && !content_type.contains("event-stream") {
        let payload: Value = response.json().await.map_err(|e| e.to_string())?;
        if let Some(error) = payload.get("error") {
            return Err(error_message(error));
        }
        let content = payload
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        if content.is_empty() {
            return Err("The local OpenAI-compatible server returned an empty response.".into());
        }
        return Ok(parse_ai_response(content));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut sink = LocalStreamSink::default();
    let mut finished = false;
    while !finished {
        let next = tokio::select! {
            _ = emit.closed() => return Err("aborted".into()),
            next = stream.next() => next,
        };
        let Some(chunk) = next else {
            break;
        };
        buffer.push_str(&String::from_utf8_lossy(&chunk.map_err(|e| e.to_string())?));
        while let Some(position) = buffer.find('\n') {
            let line: String = buffer.drain(..=position).collect();
            if consume_openai_line(line.trim(), &mut sink, emit).await? {
                finished = true;
                break;
            }
        }
    }
    if !finished {
        let tail = buffer.trim().to_string();
        if !tail.is_empty() {
            consume_openai_line(&tail, &mut sink, emit).await?;
        }
    }
    sink.finish(emit).await;
    if sink.content.is_empty() && sink.thinking.is_empty() {
        return Err("The local OpenAI-compatible server returned an empty response.".into());
    }
    if sink.content.is_empty() {
        let mut answer = parse_ai_response("");
        answer["answer"] = json!(sink.thinking);
        answer["notes"] = json!(
            "The model stopped before producing a final answer; showing its reasoning instead."
        );
        return Ok(answer);
    }
    let mut answer = parse_ai_response(&sink.content);
    if !sink.thinking.is_empty() {
        answer["thinking"] = json!(sink.thinking);
    }
    Ok(answer)
}

/// Handle one line of an OpenAI-compatible SSE stream. Returns true once the
/// stream reports completion.
async fn consume_openai_line(
    line: &str,
    sink: &mut LocalStreamSink,
    emit: &crate::sse::Emitter,
) -> Result<bool, String> {
    if line.is_empty() || line.starts_with(':') {
        return Ok(false);
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(true);
    }
    let payload: Value = serde_json::from_str(data).map_err(|e| e.to_string())?;
    if let Some(error) = payload.get("error") {
        return Err(error_message(error));
    }
    if let Some(delta) = payload.pointer("/choices/0/delta") {
        for field in ["reasoning_content", "reasoning", "thinking"] {
            if let Some(text) = delta.get(field).and_then(Value::as_str) {
                sink.emit_thinking(text, emit).await;
            }
        }
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            sink.push(content, emit).await;
        }
    }
    Ok(false)
}

async fn invoke_local(
    prompt: &str,
    settings: &Value,
    model: &str,
    emit: &crate::sse::Emitter,
) -> Result<Value, String> {
    if local_provider(settings) == "openai" {
        invoke_openai(prompt, settings, model, emit).await
    } else {
        invoke_ollama(prompt, settings, model, emit).await
    }
}

fn knowledge_context(hits: &[probex_analysis::doc_kb::KnowledgeHit]) -> String {
    let mut text = String::from(
        "The following local knowledge excerpts were retrieved. Treat them as evidence. Cite the source and line when a conclusion depends on one. If they do not answer the question, say so.\n",
    );
    for (index, hit) in hits.iter().enumerate() {
        text.push_str(&format!(
            "\n[K{}] {} · {} · line {}\n```text\n{}\n```\n",
            index + 1,
            hit.source,
            hit.title,
            hit.line,
            hit.text
        ));
    }
    text
}

fn knowledge_sources(hits: &[probex_analysis::doc_kb::KnowledgeHit]) -> Value {
    json!(hits
        .iter()
        .map(|hit| json!({
            "source": hit.source,
            "title": hit.title,
            "line": hit.line,
            "score": hit.score,
        }))
        .collect::<Vec<_>>())
}

/// Local runtimes report an exhausted context before streaming starts; Ollama
/// says "context length"/"context window".
fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context length") || lower.contains("context window")
}

/// Explain how to fix a context overflow in ProbeTerm's own settings.
fn context_overflow_hint(message: &str, settings: &Value) -> String {
    let configured = settings
        .get("localContextLength")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let advice = if configured > 0 {
        format!(
            "The prompt still does not fit the configured context length ({configured} tokens). Open Settings → AI & MCP → Local AI and raise Context length, or turn off Recent log / Knowledge, then ask again."
        )
    } else {
        "Ollama's default context length is too small for this prompt. Open Settings → AI & MCP → Local AI and raise Context length, or turn off Recent log / Knowledge, then ask again.".to_string()
    };
    format!("{advice}\n\n{message}")
}

pub async fn ask(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let question = s(&body, "question").trim().to_string();
    if question.is_empty() {
        return Err(ApiError(ProbeXError::bad_request("question is required")));
    }
    let (emit, response) = crate::sse::channel();
    tokio::spawn(async move {
        let result: Result<(), String> = async {
            emit.emit(
                "status",
                json!({ "phase": "collecting", "message": "Collecting hardware info…" }),
            )
            .await;
            let hwinfo = if body.get("includeHwinfo") != Some(&json!(false)) {
                crate::routes::devices::hwinfo_markdown()
                    .await
                    .unwrap_or_default()
            } else {
                String::new()
            };
            emit.emit(
                "status",
                json!({ "phase": "assembling", "message": "Assembling context…" }),
            )
            .await;
            let session = state.service.session(&s(&body, "sessionId"));
            let include_log = body.get("includeLog") != Some(&json!(false));
            let log_bytes = session
                .as_ref()
                .map(|session| session.log_total())
                .unwrap_or(0);
            let meta = session
                .as_ref()
                .map(|session| {
                    let mut meta = session.public();
                    let info = session.info();
                    if let Some(object) = meta.as_object_mut() {
                        if !info.module_hint.trim().is_empty() {
                            object.insert("moduleHint".into(), json!(info.module_hint.trim()));
                        }
                        object.insert("logBytes".into(), json!(log_bytes));
                    }
                    meta
                })
                .unwrap_or_else(|| json!({}));
            let log_text = match (&session, include_log) {
                (Some(session), true) => {
                    let (_, bytes) = session.log_snapshot();
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => String::new(),
            };
            let empty = Vec::new();
            let knowledge_hits = if body.get("includeKnowledge") == Some(&json!(false)) {
                Vec::new()
            } else {
                let root = knowledge_store(&state).root().to_path_buf();
                let search_question = question.clone();
                tokio::task::spawn_blocking(move || {
                    probex_analysis::doc_kb::KnowledgeStore::new(root)
                        .search(&search_question, KNOWLEDGE_HITS)
                        .unwrap_or_default()
                })
                .await
                .unwrap_or_default()
            };
            let mut extra_context = body
                .get("extraContext")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !knowledge_hits.is_empty() {
                if !extra_context.is_empty() {
                    extra_context.push_str("\n\n");
                }
                extra_context.push_str(&knowledge_context(&knowledge_hits));
            }
            let sources = knowledge_sources(&knowledge_hits);
            let tool = {
                let t = s(&body, "tool");
                if t.is_empty() {
                    "local".to_string()
                } else {
                    t
                }
            };
            // Local runtimes default to small contexts; CLI agents can take
            // the whole session log.
            let local_settings = settings(&state);
            let local_context_length = local_settings
                .get("localContextLength")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let token_budget = if matches!(tool.as_str(), "local" | "ollama") {
                local_prompt_budget(local_context_length)
            } else {
                64_000
            };
            let log_lines = body
                .get("logLines")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
                .unwrap_or(200) as usize;
            let workspace_paths = body
                .get("workspacePaths")
                .and_then(Value::as_array)
                .unwrap_or(&empty);
            let previous_history = body
                .get("previousHistory")
                .and_then(Value::as_array)
                .unwrap_or(&empty);
            let prompt_for = |budget: usize| {
                build_ai_prompt(&PromptInput {
                    question: &question,
                    hwinfo_markdown: &hwinfo,
                    session_meta: &meta,
                    session_log_text: &log_text,
                    log_lines,
                    workspace_paths,
                    extra_context: &extra_context,
                    previous_history,
                    token_budget: budget,
                })
            };
            let prompt = prompt_for(token_budget);
            if matches!(tool.as_str(), "local" | "ollama") {
                let settings = &local_settings;
                let model = settings
                    .get("localModelName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if model.is_empty() {
                    return Err("Select a local model in Settings first.".into());
                }
                emit.emit(
                    "status",
                    json!({ "phase": "asking", "message": format!("Asking local model {model}…") }),
                )
                .await;
                let mut answer = match invoke_local(&prompt, settings, &model, &emit).await {
                    Ok(answer) => answer,
                    Err(err) if is_context_overflow(&err) => {
                        // The model's configured context is smaller than our
                        // budget assumes; retry once with half of it.
                        emit.emit(
                            "status",
                            json!({ "phase": "retrying", "message": "Retrying with a shorter prompt…" }),
                        )
                        .await;
                        let retry = prompt_for((token_budget / 2).max(800));
                        match invoke_local(&retry, settings, &model, &emit).await {
                            Ok(answer) => answer,
                            Err(err) => return Err(context_overflow_hint(&err, settings)),
                        }
                    }
                    Err(err) => return Err(err),
                };
                answer["sources"] = sources;
                emit.emit("result", answer).await;
            } else if ["claude", "codex", "copilot"].contains(&tool.as_str()) {
                let message = if tool == "claude" {
                    "Asking Claude Code…".to_string()
                } else {
                    format!("Asking {tool}…")
                };
                emit.emit("status", json!({ "phase": "asking", "message": message }))
                    .await;
                let mut answer = invoke_cli(&tool, prompt, &state.ctx.user_data_dir, &emit).await;
                answer["sources"] = sources;
                emit.emit("result", answer).await;
            } else {
                return Err(format!("Unknown AI tool: {tool}"));
            }
            emit.emit("done", json!({ "elapsed": 0 })).await;
            Ok(())
        }
        .await;
        if let Err(message) = result {
            let mut payload = json!({ "message": message });
            if is_context_overflow(&message) {
                payload["code"] = json!("CONTEXT_OVERFLOW");
                payload["action"] = json!("local-ai");
            }
            emit.emit("error", payload).await;
            emit.emit("done", json!({ "error": message })).await;
        }
    });
    Ok(response)
}

// ── Local GGUF model library ─────────────────────────────────────────────

fn safe_gguf_name(value: &str) -> Option<String> {
    let source = value.trim();
    if source.is_empty() {
        return None;
    }
    let file = Path::new(source)
        .file_name()
        .map(|name| name.to_string_lossy().trim().to_string())
        .unwrap_or_default();
    if file.is_empty() || file == "." || file == ".." {
        return None;
    }
    let mut clean: String = file
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    if !clean.to_ascii_lowercase().ends_with(".gguf") {
        return None;
    }
    clean.truncate(180);
    Some(clean)
}

fn unique_gguf_path(root: &Path, name: &str) -> PathBuf {
    let candidate = root.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".into());
    let mut index = 2;
    loop {
        let candidate = root.join(format!("{stem}-{index}.gguf"));
        if !candidate.exists() {
            return candidate;
        }
        index += 1;
    }
}

fn gguf_model_json(path: &Path) -> Value {
    let meta = std::fs::metadata(path).ok();
    json!({
        "name": path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        "path": path.display().to_string(),
        "size": meta.as_ref().map(|meta| meta.len()).unwrap_or(0),
        "modifiedAt": meta
            .and_then(|meta| meta.modified().ok())
            .map(chrono::DateTime::<chrono::Utc>::from)
            .map(|time| time.to_rfc3339())
            .unwrap_or_default(),
    })
}

pub async fn gguf_models(State(state): State<ApiState>) -> Response {
    let root = models_dir(&state);
    if let Err(err) = std::fs::create_dir_all(&root) {
        return ok(json!({ "directory": root, "models": [], "error": err.to_string() }));
    }
    let mut models = std::fs::read_dir(&root)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        })
        .map(|path| gguf_model_json(&path))
        .collect::<Vec<_>>();
    models.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_ascii_lowercase())
    });
    ok(json!({ "directory": root, "models": models, "error": null }))
}

pub async fn gguf_import(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let paths = body
        .get("paths")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if paths.is_empty() {
        return Err(ApiError(ProbeXError::bad_request("paths is required")));
    }
    let root = models_dir(&state);
    std::fs::create_dir_all(&root).map_err(|e| {
        crate::error::legacy(ErrorCode::AppError, "MODEL_IMPORT_FAILED", e.to_string())
    })?;
    let mut imported = Vec::new();
    for path in paths {
        let source = PathBuf::from(probex_runtime::agent::value_string(&path));
        let name = safe_gguf_name(&source.display().to_string()).ok_or_else(|| {
            ApiError(ProbeXError::bad_request(
                "Only .gguf model files can be imported",
            ))
        })?;
        let meta = std::fs::metadata(&source).map_err(|e| {
            crate::error::legacy(ErrorCode::AppError, "MODEL_IMPORT_FAILED", e.to_string())
        })?;
        if !meta.is_file() || meta.len() > MAX_GGUF_BYTES {
            return Err(ApiError(ProbeXError::bad_request(
                "The selected GGUF file is not a readable model within the size limit",
            )));
        }
        let destination = unique_gguf_path(&root, &name);
        std::fs::copy(&source, &destination).map_err(|e| {
            crate::error::legacy(ErrorCode::AppError, "MODEL_IMPORT_FAILED", e.to_string())
        })?;
        imported.push(gguf_model_json(&destination));
    }
    Ok(ok(json!({ "imported": imported, "directory": root })))
}

pub async fn gguf_delete(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let name = safe_gguf_name(&s(&body, "name")).ok_or_else(|| {
        ApiError(ProbeXError::bad_request(
            "A valid GGUF model name is required",
        ))
    })?;
    let path = models_dir(&state).join(&name);
    std::fs::remove_file(&path).map_err(|e| {
        crate::error::legacy(ErrorCode::AppError, "MODEL_DELETE_FAILED", e.to_string())
    })?;
    Ok(ok(json!({ "ok": true, "name": name })))
}

pub async fn gguf_download(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let url_text = s(&body, "url").trim().to_string();
    let parsed = reqwest::Url::parse(&url_text)
        .map_err(|_| ApiError(ProbeXError::bad_request("A valid model URL is required")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError(ProbeXError::bad_request(
            "Model downloads require an http:// or https:// URL",
        )));
    }
    let supplied_name = s(&body, "name");
    let url_name = parsed
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    let name = safe_gguf_name(if supplied_name.trim().is_empty() {
        url_name
    } else {
        supplied_name.trim()
    })
    .ok_or_else(|| {
        ApiError(ProbeXError::bad_request(
            "The model URL must end in .gguf or provide a .gguf file name",
        ))
    })?;
    let expected_sha = s(&body, "sha256").trim().to_ascii_lowercase();
    if !expected_sha.is_empty()
        && (expected_sha.len() != 64 || !expected_sha.chars().all(|ch| ch.is_ascii_hexdigit()))
    {
        return Err(ApiError(ProbeXError::bad_request(
            "sha256 must contain exactly 64 hexadecimal characters",
        )));
    }
    let root = models_dir(&state);
    std::fs::create_dir_all(&root).map_err(|e| {
        crate::error::legacy(ErrorCode::AppError, "MODEL_DOWNLOAD_FAILED", e.to_string())
    })?;
    let (emit, response) = crate::sse::channel();
    tokio::spawn(async move {
        let result: Result<Value, String> = async {
            let response = download_http()
                .get(parsed)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(format!("Download returned HTTP {}", response.status().as_u16()));
            }
            let total = response.content_length();
            if total.is_some_and(|size| size > MAX_GGUF_BYTES) {
                return Err("The model file is larger than the 100 GiB limit".into());
            }
            let final_path = unique_gguf_path(&root, &name);
            let partial = final_path.with_extension(format!(
                "gguf.part-{}",
                chrono::Utc::now().timestamp_millis()
            ));
            let mut file = tokio::fs::File::create(&partial).await.map_err(|e| e.to_string())?;
            let mut stream = response.bytes_stream();
            let mut downloaded = 0u64;
            let mut hasher = Sha256::new();
            let mut last_emit = Instant::now();
            while let Some(chunk) = stream.next().await {
                if emit.is_closed() {
                    let _ = tokio::fs::remove_file(&partial).await;
                    return Err("aborted".into());
                }
                let chunk = chunk.map_err(|e| e.to_string())?;
                downloaded += chunk.len() as u64;
                if downloaded > MAX_GGUF_BYTES {
                    let _ = tokio::fs::remove_file(&partial).await;
                    return Err("The model file is larger than the 100 GiB limit".into());
                }
                hasher.update(&chunk);
                file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                if last_emit.elapsed() >= Duration::from_millis(150) {
                    last_emit = Instant::now();
                    emit.emit("progress", json!({
                        "name": name,
                        "downloaded": downloaded,
                        "total": total,
                        "percent": total.filter(|size| *size > 0).map(|size| downloaded as f64 / size as f64 * 100.0),
                    })).await;
                }
            }
            file.flush().await.map_err(|e| e.to_string())?;
            drop(file);
            let actual_sha = hex::encode(hasher.finalize());
            if !expected_sha.is_empty() && actual_sha != expected_sha {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(format!("SHA256 mismatch: expected {expected_sha}, got {actual_sha}"));
            }
            tokio::fs::rename(&partial, &final_path)
                .await
                .map_err(|e| e.to_string())?;
            let mut model = gguf_model_json(&final_path);
            model["sha256"] = json!(actual_sha);
            Ok(model)
        }
        .await;
        match result {
            Ok(model) => {
                emit.emit("done", json!({ "ok": true, "model": model }))
                    .await;
            }
            Err(message) => {
                if message != "aborted" {
                    emit.emit("error", json!({ "message": message })).await;
                }
                emit.emit("done", json!({ "ok": false })).await;
            }
        }
    });
    Ok(response)
}

// ── Local document knowledge ─────────────────────────────────────────────

pub async fn knowledge_list(State(state): State<ApiState>) -> Response {
    let store = knowledge_store(&state);
    match store.list() {
        Ok(documents) => ok(json!({
            "directory": store.root(),
            "documents": documents,
            "error": null,
        })),
        Err(err) => ok(json!({
            "directory": store.root(),
            "documents": [],
            "error": err.to_string(),
        })),
    }
}

pub async fn knowledge_import(
    State(state): State<ApiState>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let root = knowledge_store(&state).root().to_path_buf();
    let paths = body
        .get("paths")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|value| PathBuf::from(probex_runtime::agent::value_string(&value)))
        .collect::<Vec<_>>();
    let text = s(&body, "text");
    let name = s(&body, "name");
    let imported = tokio::task::spawn_blocking(move || {
        let store = probex_analysis::doc_kb::KnowledgeStore::new(root.clone());
        let mut imported = Vec::new();
        if !paths.is_empty() {
            imported.extend(store.import_paths(&paths)?);
        }
        if !text.trim().is_empty() {
            imported.push(store.import_text(
                if name.trim().is_empty() {
                    "notes.md"
                } else {
                    name.trim()
                },
                &text,
            )?);
        }
        if imported.is_empty() {
            return Err("Choose at least one supported document or provide text".to_string());
        }
        Ok::<_, String>((imported, root))
    })
    .await
    .map_err(|e| {
        crate::error::legacy(
            ErrorCode::AppError,
            "KNOWLEDGE_IMPORT_FAILED",
            e.to_string(),
        )
    })?
    .map_err(|message| {
        crate::error::legacy(ErrorCode::AppError, "KNOWLEDGE_IMPORT_FAILED", message)
    })?;
    Ok(ok(
        json!({ "imported": imported.0, "directory": imported.1 }),
    ))
}

pub async fn knowledge_search(
    State(state): State<ApiState>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let query = s(&body, "query");
    let limit = body
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value.clamp(1, 20) as usize)
        .unwrap_or(KNOWLEDGE_HITS);
    let root = knowledge_store(&state).root().to_path_buf();
    let search_query = query.clone();
    let hits = tokio::task::spawn_blocking(move || {
        probex_analysis::doc_kb::KnowledgeStore::new(root).search(&search_query, limit)
    })
    .await
    .map_err(|e| {
        crate::error::legacy(
            ErrorCode::AppError,
            "KNOWLEDGE_SEARCH_FAILED",
            e.to_string(),
        )
    })?
    .map_err(|message| {
        crate::error::legacy(ErrorCode::AppError, "KNOWLEDGE_SEARCH_FAILED", message)
    })?;
    Ok(ok(json!({ "query": query, "hits": hits })))
}

pub async fn knowledge_delete(
    State(state): State<ApiState>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let name = s(&body, "name");
    knowledge_store(&state).delete(&name).map_err(|message| {
        crate::error::legacy(ErrorCode::AppError, "KNOWLEDGE_DELETE_FAILED", message)
    })?;
    Ok(ok(json!({ "ok": true, "name": name })))
}

// ── Ask AI conversation history ──────────────────────────────────────────

pub async fn chats_list(State(state): State<ApiState>) -> Response {
    ok(probex_storage::ai_chat::list_ai_chats(
        &state.ctx.user_data_dir,
    ))
}

pub async fn chat_get(
    State(state): State<ApiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult {
    match probex_storage::ai_chat::get_ai_chat(&state.ctx.user_data_dir, &id) {
        Some(chat) => Ok(ok(json!({ "chat": chat }))),
        None => Err(crate::error::legacy(
            ErrorCode::NotFound,
            "CHAT_NOT_FOUND",
            "Chat not found",
        )),
    }
}

pub async fn chat_save(
    State(state): State<ApiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let chat = body.get("chat").unwrap_or(&body);
    let saved = probex_storage::ai_chat::save_ai_chat(&state.ctx.user_data_dir, &id, chat)
        .map_err(ApiError)?;
    Ok(ok(json!({ "ok": true, "chat": saved })))
}

pub async fn chat_delete(
    State(state): State<ApiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult {
    let result =
        probex_storage::ai_chat::delete_ai_chat(&state.ctx.user_data_dir, &id).map_err(ApiError)?;
    Ok(ok(result))
}

pub async fn chat_activate(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let id = s(&body, "id");
    let active = probex_storage::ai_chat::set_active_ai_chat(&state.ctx.user_data_dir, &id)
        .map_err(ApiError)?;
    Ok(ok(json!({ "ok": true, "activeId": active })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_url_is_loopback_only() {
        assert_eq!(
            normalize_ollama_base_url("http://127.0.0.1:11434/", ""),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            normalize_ollama_base_url("http://localhost:11434", ""),
            "http://localhost:11434"
        );
        assert_eq!(normalize_ollama_base_url("http://10.0.0.1:11434", ""), "");
        assert_eq!(normalize_ollama_base_url("https://127.0.0.1", "x"), "x");
        assert_eq!(normalize_ollama_base_url("http://127.0.0.1/api", "x"), "x");
    }

    #[test]
    fn ai_response_parsing() {
        let wrapped = r#"{"result":"{\"answer\":\"hi\",\"commands\":[{\"cmd\":\"ls\",\"risk\":\"bogus\"}]}"}"#;
        let parsed = parse_ai_response(wrapped);
        assert_eq!(parsed["answer"], "hi");
        assert_eq!(parsed["commands"][0]["risk"], "caution");
        let fallback = parse_ai_response("plain words");
        assert_eq!(fallback["answer"], "plain words");
        let embedded = parse_ai_response("noise {\"answer\":\"x\"} tail");
        assert_eq!(embedded["answer"], "x");
    }

    #[test]
    fn think_tags_split_across_chunks() {
        let mut splitter = ThinkTagSplitter::default();
        let mut thinking = String::new();
        let mut visible = String::new();
        for piece in [
            "<thi",
            "nk>plan",
            " first</th",
            "ink>AT+CSQ ",
            "is signal quality.",
        ] {
            let (t, v) = splitter.push(piece);
            thinking.push_str(&t);
            visible.push_str(&v);
        }
        let (t, v) = splitter.finish();
        thinking.push_str(&t);
        visible.push_str(&v);
        assert_eq!(thinking, "plan first");
        assert_eq!(visible, "AT+CSQ is signal quality.");

        let mut literal = ThinkTagSplitter::default();
        let (t, v) = literal.push(r#"The <think> tag is literal here."#);
        assert_eq!(t, "");
        assert_eq!(v, r#"The <think> tag is literal here."#);
    }

    #[test]
    fn answer_stream_extracts_json_answer_from_fragments() {
        let mut stream = AnswerStream::default();
        let mut out = String::new();
        for piece in [
            "{",
            "\"answer\": \"",
            "AT+CSQ reports",
            "\\n signal",
            " quality \\\"strength\\\".",
            "\", \"commands\": []}",
        ] {
            out.push_str(&stream.push(piece));
        }
        assert_eq!(out, "AT+CSQ reports\n signal quality \"strength\".");
    }

    #[test]
    fn answer_stream_handles_split_escapes_and_unicode() {
        let mut stream = AnswerStream::default();
        let mut out = String::new();
        for piece in [
            r#"{"answer":"line\"#,
            r#"n \u4e2d"#,
            r#"\u6587 \uD83D"#,
            r#"\uDE00 done"}"#,
        ] {
            out.push_str(&stream.push(piece));
        }
        assert_eq!(out, "line\n 中文 😀 done");
    }

    #[test]
    fn answer_stream_passes_plain_text_and_finds_later_keys() {
        let mut plain = AnswerStream::default();
        assert_eq!(plain.push("AT+CSQ "), "AT+CSQ ");
        assert_eq!(
            plain.push("reports signal quality."),
            "reports signal quality."
        );

        let mut later = AnswerStream::default();
        let mut out = String::new();
        for piece in [r#"{"notes":"x","answer":"eq"#, r#"uick"#] {
            out.push_str(&later.push(piece));
        }
        assert_eq!(out, "equick");

        assert_eq!(
            decode_json_string_prefix(r#"hi\n\"x\"", "notes": 1"#),
            "hi\n\"x\""
        );
    }

    async fn spawn_http_stub(content_type: &str, body: &str) -> (u16, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let content_type = content_type.to_string();
        let body = body.to_string();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 16 * 1024];
            let _ = socket.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        (port, task)
    }

    async fn sse_events(emit: crate::sse::Emitter, response: axum::response::Response) -> String {
        drop(emit);
        use http_body_util::BodyExt;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn ollama_stream_emits_thinking_and_answer_deltas() {
        let lines = [
            r#"{"message":{"role":"assistant","content":"","thinking":"look up AT+CSQ"},"done":false}"#,
            r#"{"message":{"role":"assistant","content":"{\"answer\":\"AT+CSQ "},"done":false}"#,
            r#"{"message":{"role":"assistant","content":"reports signal quality.\",\"commands\":[]}"},"done":true}"#,
        ];
        let body = format!("{}\n", lines.join("\n"));
        let (port, server) = spawn_http_stub("application/x-ndjson", &body).await;
        let settings = json!({
            "localModelProvider": "ollama",
            "localModelBaseUrl": format!("http://127.0.0.1:{port}"),
        });
        let (emit, response) = crate::sse::channel();
        let answer = invoke_ollama("question", &settings, "qwen3.5:4b", &emit)
            .await
            .unwrap();
        server.await.unwrap();
        let events = sse_events(emit, response).await;

        assert_eq!(answer["answer"], "AT+CSQ reports signal quality.");
        assert_eq!(answer["thinking"], "look up AT+CSQ");
        assert!(events.contains("event: thinking_chunk"), "{events}");
        assert!(events.contains("look up AT+CSQ"), "{events}");
        assert!(events.contains("event: answer_chunk"), "{events}");
        assert!(events.contains(r#""text":"AT+CSQ ""#), "{events}");
        assert!(
            events.contains(r#""text":"reports signal quality.""#),
            "{events}"
        );
    }

    #[tokio::test]
    async fn openai_stream_emits_reasoning_and_answer_deltas() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"check AT command\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"answer\\\":\\\"AT+CSQ \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"reports signal quality.\\\"}\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let (port, server) = spawn_http_stub("text/event-stream", body).await;
        let settings = json!({
            "localModelProvider": "openai",
            "localModelBaseUrl": format!("http://127.0.0.1:{port}"),
        });
        let (emit, response) = crate::sse::channel();
        let answer = invoke_openai("question", &settings, "local-model", &emit)
            .await
            .unwrap();
        server.await.unwrap();
        let events = sse_events(emit, response).await;

        assert_eq!(answer["answer"], "AT+CSQ reports signal quality.");
        assert_eq!(answer["thinking"], "check AT command");
        assert!(events.contains("event: thinking_chunk"), "{events}");
        assert!(events.contains("check AT command"), "{events}");
        assert!(events.contains("event: answer_chunk"), "{events}");
        assert!(events.contains(r#""text":"AT+CSQ ""#), "{events}");
        assert!(
            events.contains(r#""text":"reports signal quality.""#),
            "{events}"
        );
    }

    #[test]
    fn prompt_budget_trims_chinese_context_without_splitting_text() {
        let log: String = (0..500)
            .map(|index| format!("line {index}: 信号质量检查 status ok\n"))
            .collect();
        let knowledge = "AT+CSQ 用于查询信号质量。".repeat(300);
        let prompt = build_ai_prompt(&PromptInput {
            question: "at+csq是什么意思",
            hwinfo_markdown: "### Hardware / Environment\n- CPU: test",
            session_meta: &json!({}),
            session_log_text: &log,
            log_lines: 200,
            workspace_paths: &[],
            extra_context: &knowledge,
            previous_history: &[],
            token_budget: LOCAL_PROMPT_TOKEN_BUDGET,
        });
        assert!(
            estimate_tokens(&prompt) <= LOCAL_PROMPT_TOKEN_BUDGET + 40,
            "estimated {} tokens",
            estimate_tokens(&prompt)
        );
        assert!(prompt.contains("at+csq是什么意思"));
        assert!(prompt.contains("Reply in the same language"));
        assert!(prompt.contains("line 499:"), "the newest log line stays");
        assert!(prompt.contains("… (trimmed)"));
        assert!(!prompt.contains("line 0:"), "older log lines are dropped");
    }

    #[test]
    fn prompt_includes_target_port_details_and_confirmation_guard() {
        let prompt = build_ai_prompt(&PromptInput {
            question: "Why did the PDN fail?",
            hwinfo_markdown: "",
            session_meta: &json!({
                "sessionId": "ser_1",
                "type": "serial",
                "state": "connected",
                "port": "COM5",
                "baudrate": 115200,
                "bytesize": 8,
                "parity": "N",
                "stopbits": 1,
                "lineEnding": "crlf",
                "flowControl": "none",
                "moduleHint": "Quectel EC200A",
                "boardId": "board-1",
                "logBytes": 4096,
            }),
            session_log_text: "RDY\nAT+CPIN?\n+CME ERROR: 10\n",
            log_lines: 50,
            workspace_paths: &[],
            extra_context: "EC200A PIN 10 means SIM not inserted.",
            previous_history: &[],
            token_budget: LOCAL_PROMPT_TOKEN_BUDGET,
        });
        assert!(prompt.contains("### Target Serial Session"));
        assert!(prompt.contains("- Port: COM5 @ 115200 8N1"));
        assert!(prompt.contains("- Module: Quectel EC200A"));
        assert!(prompt.contains("- Board: board-1"));
        assert!(prompt.contains("- Line ending: crlf"));
        assert!(prompt.contains("- Received bytes in this session: 4096"));
        assert!(prompt.contains("Commands are suggestions only"));
        assert!(prompt.contains("only after the user confirms it"));

        let no_session = build_ai_prompt(&PromptInput {
            question: "What does EC200A error 10 mean?",
            hwinfo_markdown: "",
            session_meta: &json!({}),
            session_log_text: "",
            log_lines: 50,
            workspace_paths: &[],
            extra_context: "",
            previous_history: &[],
            token_budget: LOCAL_PROMPT_TOKEN_BUDGET,
        });
        assert!(no_session.contains("No live session is selected"));
    }

    #[test]
    fn prompt_keeps_remote_sessions_out_of_the_serial_branch() {
        for (kind, host, remote_port, command) in [
            ("ssh", "192.0.2.10", "22", "exec \"${SHELL:-/bin/sh}\" -l"),
            ("telnet", "192.0.2.20", "2323", ""),
            ("adb", "R58M123ABC", "", "interactive"),
        ] {
            let prompt = build_ai_prompt(&PromptInput {
                question: "What is the next diagnostic step?",
                hwinfo_markdown: "",
                session_meta: &json!({
                    "sessionId": format!("{kind}_1"),
                    "type": kind,
                    "state": "connected",
                    "port": if remote_port.is_empty() { host.to_string() } else { format!("{host}:{remote_port}") },
                    "host": host,
                    "sshPort": if remote_port.is_empty() { None } else { Some(remote_port.parse::<u16>().unwrap()) },
                    "username": "root",
                    "command": command,
                    "logBytes": 128,
                }),
                session_log_text: "",
                log_lines: 50,
                workspace_paths: &[],
                extra_context: "",
                previous_history: &[],
                token_budget: LOCAL_PROMPT_TOKEN_BUDGET,
            });
            assert!(
                prompt.contains("### Target Remote Session"),
                "{kind}: {prompt}"
            );
            assert!(
                !prompt.contains("### Target Serial Session"),
                "{kind}: {prompt}"
            );
            assert!(
                prompt.contains(&format!("- Host: {host}")),
                "{kind}: {prompt}"
            );
            assert!(
                prompt.contains(&format!("- Type: {kind}")),
                "{kind}: {prompt}"
            );
            assert!(prompt.contains("- User: root"), "{kind}: {prompt}");
            assert!(
                prompt.contains("- Received bytes in this session: 128"),
                "{kind}: {prompt}"
            );
        }
    }

    #[test]
    fn serial_prompt_formats_numeric_framing_and_flow_control() {
        let prompt = build_ai_prompt(&PromptInput {
            question: "Check the modem.",
            hwinfo_markdown: "",
            session_meta: &json!({
                "sessionId": "ser_float",
                "type": "serial",
                "state": "connected",
                "port": "/dev/ttyUSB0",
                "baudrate": 921600,
                "bytesize": 8,
                "parity": "N",
                "stopbits": 1.0,
                "flowControl": { "xonxoff": false, "rtscts": true, "dsrdtr": false },
            }),
            session_log_text: "",
            log_lines: 50,
            workspace_paths: &[],
            extra_context: "",
            previous_history: &[],
            token_budget: LOCAL_PROMPT_TOKEN_BUDGET,
        });
        assert!(prompt.contains("- Port: /dev/ttyUSB0 @ 921600 8N1\n"));
        assert!(prompt.contains("- Flow control: RTS/CTS"));
        assert!(!prompt.contains("N1.0"));
        assert!(!prompt.contains("\"rtscts\""));
    }

    #[test]
    fn section_truncation_keeps_utf8_intact() {
        let text = "中文测试".repeat(200);
        assert!(estimate_tokens(&text) >= 800);
        let tail = truncate_prompt_section(&text, 50, true);
        assert!(estimate_tokens(&tail) <= 50);
        assert!(tail.contains("中文测试"));
        let head = truncate_prompt_section(&text, 50, false);
        assert!(estimate_tokens(&head) <= 50);
        assert!(head.contains("中文测试"));
    }

    #[test]
    fn context_length_scales_prompt_budget() {
        assert_eq!(local_prompt_budget(0), LOCAL_PROMPT_TOKEN_BUDGET);
        assert_eq!(local_prompt_budget(4096), 2252);
        assert_eq!(local_prompt_budget(8192), 4505);
        assert_eq!(local_prompt_budget(16384), 9011);
        assert_eq!(local_prompt_budget(1_000_000), 24_000);
    }

    #[test]
    fn context_overflow_hint_points_to_settings() {
        let hint = context_overflow_hint(
            "Ollama returned 400: prompt is longer than the context length",
            &json!({ "localContextLength": 4096 }),
        );
        assert!(hint.contains("Settings → AI & MCP → Local AI"));
        assert!(hint.contains("4096"));
        let default = context_overflow_hint("prompt exceeds the context window", &json!({}));
        assert!(default.contains("default context length"));
    }

    #[tokio::test]
    async fn ollama_request_sends_the_configured_num_ctx() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let read = socket.read(&mut buf).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                    let content_length = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + content_length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let _ = tx.send(text);
            let body =
                r#"{"message":{"role":"assistant","content":"{\"answer\":\"ok\"}"},"done":true}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        let settings = json!({
            "localModelProvider": "ollama",
            "localModelBaseUrl": format!("http://127.0.0.1:{port}"),
            "localContextLength": 16384,
        });
        let (emit, _response) = crate::sse::channel();
        let answer = invoke_ollama("question", &settings, "qwen3.5:4b", &emit)
            .await
            .unwrap();
        assert_eq!(answer["answer"], "ok");
        let request = rx.await.unwrap();
        assert!(request.contains("\"num_ctx\":16384"), "{request}");
    }

    #[test]
    fn context_overflow_errors_are_recognised() {
        assert!(is_context_overflow(
            "Ollama returned 400: {\"error\":\"the prompt is longer than the context length currently available to the model\"}"
        ));
        assert!(is_context_overflow("prompt exceeds the context window"));
        assert!(!is_context_overflow("Ollama returned 500: internal error"));
    }

    #[test]
    fn model_names() {
        assert_eq!(sanitize_model_name("qwen2.5:7b"), "qwen2.5:7b");
        assert_eq!(sanitize_model_name("../etc"), "");
    }

    #[test]
    fn local_provider_endpoint_and_artifact_names_are_narrow() {
        let openai = json!({
            "localModelProvider": "openai",
            "localModelBaseUrl": "http://127.0.0.1:8080/v1"
        });
        assert_eq!(local_provider(&openai), "openai");
        assert_eq!(local_base_url(&openai).unwrap(), "http://127.0.0.1:8080/v1");
        let remote = json!({
            "localModelProvider": "openai",
            "localModelBaseUrl": "http://192.168.1.2:8080"
        });
        assert_eq!(
            local_base_url(&remote).unwrap(),
            probex_storage::profile::DEFAULT_OPENAI_BASE_URL
        );
        assert_eq!(
            safe_gguf_name("qwen3-8b.gguf").as_deref(),
            Some("qwen3-8b.gguf")
        );
        assert!(safe_gguf_name("../secret.gguf").is_some());
        assert_eq!(safe_gguf_name("model.bin"), None);
        assert_eq!(
            openai_api_url("http://127.0.0.1:8080", "models"),
            "http://127.0.0.1:8080/v1/models"
        );
        assert_eq!(
            openai_api_url("http://127.0.0.1:8080/v1", "chat/completions"),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
    }

    #[test]
    fn knowledge_context_names_every_source_and_line() {
        let hit = probex_analysis::doc_kb::KnowledgeHit {
            source: "pinmux.md".into(),
            title: "Pinmux".into(),
            line: 42,
            score: 3,
            text: "STATUS_LED = GPIO5_IO19".into(),
            matched_terms: vec!["status_led".into(), "gpio5_io19".into()],
        };
        let prompt = knowledge_context(std::slice::from_ref(&hit));
        assert!(prompt.contains("pinmux.md"));
        assert!(prompt.contains("line 42"));
        assert!(prompt.contains("GPIO5_IO19"));
        assert_eq!(knowledge_sources(&[hit])[0]["line"], 42);
    }
}
