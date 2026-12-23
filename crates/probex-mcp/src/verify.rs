//! Runs an observe spec's `verify_script` the way `observe.py` did:
//! `python <script>` in the config directory, 60 s budget, stripped output.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Instant;

use probex_analysis::models::VerifyScriptResult;
use probex_analysis::observe::{VerifyRequest, VerifyRunner};

/// Executes verify scripts with the first Python interpreter found
/// (`PROBEX_PYTHON`, then `python3`, then `python`).
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonVerifyRunner;

fn interpreters() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(custom) = std::env::var("PROBEX_PYTHON") {
        if !custom.trim().is_empty() {
            out.push(custom);
        }
    }
    if cfg!(windows) {
        out.extend(["python".to_string(), "python3".to_string()]);
    } else {
        out.extend(["python3".to_string(), "python".to_string()]);
    }
    out
}

fn drain(mut source: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = source.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

impl VerifyRunner for PythonVerifyRunner {
    fn run(&self, request: &VerifyRequest) -> VerifyScriptResult {
        let failed = |stderr: String| VerifyScriptResult {
            script_path: request.script_path.display().to_string(),
            passed: false,
            exit_code: -1,
            stderr,
            ..VerifyScriptResult::default()
        };
        let mut last_error = String::from("no Python interpreter found");
        let mut child = None;
        for interpreter in interpreters() {
            let spawned = Command::new(&interpreter)
                .arg(&request.script_path)
                .current_dir(&request.cwd)
                .envs(request.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn();
            match spawned {
                Ok(spawned) => {
                    child = Some(spawned);
                    break;
                }
                Err(err) => last_error = format!("{interpreter}: {err}"),
            }
        }
        let Some(mut child) = child else {
            return failed(last_error);
        };
        let stdout = child.stdout.take().map(drain);
        let stderr = child.stderr.take().map(drain);
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if started.elapsed() >= request.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(err) => return failed(err.to_string()),
            }
        };
        let collect = |handle: Option<std::thread::JoinHandle<String>>| {
            handle
                .and_then(|h| h.join().ok())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let (stdout, stderr) = (collect(stdout), collect(stderr));
        match status {
            None => VerifyScriptResult {
                script_path: request.script_path.display().to_string(),
                passed: false,
                exit_code: -1,
                timeout: true,
                ..VerifyScriptResult::default()
            },
            Some(status) => {
                let exit_code = status.code().unwrap_or(-1);
                VerifyScriptResult {
                    script_path: request.script_path.display().to_string(),
                    passed: exit_code == 0,
                    exit_code,
                    stdout,
                    stderr,
                    ..VerifyScriptResult::default()
                }
            }
        }
    }
}
