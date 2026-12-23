//! Log analysis, observe and SMS PDU routes.

use std::process::{Command, Stdio};
use std::time::Instant;

use axum::extract::State;
use axum::response::Response;
use probex_analysis::models::VerifyScriptResult;
use probex_analysis::observe::{VerifyRequest, VerifyRunner};
use probex_domain::ProbeXError;

use crate::body::{ok, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ProbeXError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError(ProbeXError::app(e.to_string())))?
        .map_err(ApiError)
}

pub async fn scan_log(State(state): State<ApiState>, JsonBody(body): JsonBody) -> Response {
    let service = state.service.clone();
    ok(probex_analysis::api::scan_log(&body, |id| {
        service
            .context(id)
            .and_then(|ctx| ctx.get("content").map(probex_runtime::agent::value_string))
    }))
}

pub async fn observe_run(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let dir = state
        .ctx
        .output_dir
        .join("reports")
        .join(format!("observe-{}", chrono::Utc::now().timestamp_millis()));
    Ok(ok(blocking(move || {
        probex_analysis::api::observe_run(&body, &dir, Some(&ProcessVerifyRunner))
    })
    .await?))
}

pub async fn sms_encode(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_analysis::api::sms_encode(&body)?))
}

pub async fn sms_decode(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(probex_analysis::api::sms_decode(&body)?))
}

/// Runs a user's verify script. The interpreter is chosen by extension and
/// resolved on PATH; ProbeTerm itself bundles no interpreter.
pub struct ProcessVerifyRunner;

fn interpreter_for(script: &std::path::Path) -> Option<Vec<String>> {
    let ext = script
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let on_path = |name: &str| {
        crate::routes::ai::resolve_cli(name).map(|(p, mut prefix)| {
            prefix.insert(0, p);
            prefix
        })
    };
    match ext.as_str() {
        "py" => on_path("python3")
            .or_else(|| on_path("python"))
            .or_else(|| on_path("py")),
        "sh" => on_path("sh").or_else(|| on_path("bash")),
        "ps1" => on_path("pwsh")
            .or_else(|| on_path("powershell"))
            .map(|mut v| {
                v.extend([
                    "-NoProfile".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                ]);
                v
            }),
        "bat" | "cmd" => Some(vec![
            std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()),
            "/d".into(),
            "/c".into(),
        ]),
        _ => Some(Vec::new()),
    }
}

impl VerifyRunner for ProcessVerifyRunner {
    fn run(&self, request: &VerifyRequest) -> VerifyScriptResult {
        let script = request.script_path.display().to_string();
        let mut result = VerifyScriptResult {
            script_path: script.clone(),
            exit_code: -1,
            ..Default::default()
        };
        if !request.script_path.exists() {
            result.not_found = true;
            return result;
        }
        let Some(mut argv) = interpreter_for(&request.script_path) else {
            result.stderr = format!("No interpreter found on PATH for {script}");
            return result;
        };
        argv.push(script.clone());
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(&request.cwd)
            .envs(request.env.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                result.stderr = err.to_string();
                return result;
            }
        };
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() >= request.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    result.timeout = true;
                    return result;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(err) => {
                    result.stderr = err.to_string();
                    return result;
                }
            }
        }
        match child.wait_with_output() {
            Ok(output) => {
                result.exit_code = output.status.code().unwrap_or(-1);
                result.passed = output.status.success();
                result.stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                result.stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            }
            Err(err) => result.stderr = err.to_string(),
        }
        result
    }
}
