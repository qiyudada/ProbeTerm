//! Local pseudo-terminal sessions.
//!
//! A local shell or an in-app coding agent runs in a real PTY so its
//! interactive TUI (Claude Code, Codex, a plain shell) renders exactly as it
//! would in a normal terminal. Output goes through [`Session::ingest`], which
//! means the desktop terminal renders it through the same xterm.js path as a
//! serial or SSH session. Local PTY sessions are deliberately not boards: they
//! never create Work Memory history or a hardware capture bundle.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use probex_domain::{ErrorCode, ProbeXError};
use serde_json::{json, Map};
use tokio::sync::oneshot;

use crate::session::{BoxFuture, RemoteTransport, Session};

pub type OnExit = Box<dyn FnOnce(Option<i32>, Option<String>) + Send + 'static>;

#[derive(Debug, Clone)]
pub struct ResolvedCommand {
    pub program: String,
    pub prefix_args: Vec<String>,
}

impl ResolvedCommand {
    pub fn args_with_prefix(&self, args: &[String]) -> Vec<String> {
        let mut all = self.prefix_args.clone();
        all.extend(args.iter().cloned());
        all
    }
}

#[derive(Debug, Clone)]
pub struct LocalPtyOptions {
    pub command: ResolvedCommand,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub env: Vec<(String, String)>,
}

/// A PTY-backed local process. It implements the same transport surface as a
/// remote shell so `Session` can write, resize and close it uniformly.
pub struct LocalPty {
    master: Mutex<Option<Box<dyn portable_pty::MasterPty + Send>>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    killer: Mutex<Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>>,
    pid: Option<u32>,
    exited: Arc<AtomicBool>,
    closed: AtomicBool,
    shell: String,
    cwd: Option<String>,
}

impl std::fmt::Debug for LocalPty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPty")
            .field("shell", &self.shell)
            .field("cwd", &self.cwd)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl LocalPty {
    pub fn spawn(
        session: Arc<Session>,
        options: LocalPtyOptions,
        on_exit: Option<OnExit>,
    ) -> Result<Arc<Self>, ProbeXError> {
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};

        let cols = options.cols.clamp(1, 1000);
        let rows = options.rows.clamp(1, 1000);
        let cwd = options.cwd.as_deref().and_then(|dir| {
            let trimmed = dir.trim();
            (!trimmed.is_empty()).then(|| expand_home(trimmed))
        });
        if let Some(dir) = &cwd {
            let meta = std::fs::metadata(dir).map_err(|error| {
                ProbeXError::bad_request(format!(
                    "Working directory {} is not readable: {error}",
                    dir.display()
                ))
            })?;
            if !meta.is_dir() {
                return Err(ProbeXError::bad_request(format!(
                    "Working directory {} is not a directory",
                    dir.display()
                )));
            }
        }

        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| ProbeXError::app(format!("Cannot open local PTY: {error}")))?;

        let mut builder = CommandBuilder::new(&options.command.program);
        builder.args(options.command.args_with_prefix(&options.args));
        if let Some(dir) = &cwd {
            builder.cwd(dir);
        }
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        for (key, value) in &options.env {
            builder.env(key, value);
        }

        let child = pair.slave.spawn_command(builder).map_err(|error| {
            ProbeXError::app(format!(
                "Cannot start local command {}: {error}",
                options.command.program
            ))
        })?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| ProbeXError::app(format!("Cannot read local PTY: {error}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|error| ProbeXError::app(format!("Cannot write local PTY: {error}")))?;
        let pid = child.process_id();
        let killer = child.clone_killer();

        let cwd_text = cwd.as_ref().map(|dir| dir.display().to_string());
        let exited = Arc::new(AtomicBool::new(false));
        let shell_label = cwd
            .as_ref()
            .map(|dir| format!("{} @ {}", options.command.program, dir.display()))
            .unwrap_or_else(|| options.command.program.clone());
        let pty = Arc::new(Self {
            master: Mutex::new(Some(pair.master)),
            writer: Mutex::new(Some(writer)),
            killer: Mutex::new(Some(killer)),
            pid,
            exited: exited.clone(),
            closed: AtomicBool::new(false),
            shell: shell_label,
            cwd: cwd_text,
        });

        let reader_session = session.clone();
        std::thread::Builder::new()
            .name("probeterm-loc-pty".into())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => reader_session.ingest(&buf[..n]),
                    }
                }
            })
            .map_err(|error| ProbeXError::app(format!("Cannot start local PTY reader: {error}")))?;

        let exit_rx = spawn_exit_waiter(child);
        let wait_session = session.clone();
        let exited_for_wait = exited;
        std::thread::Builder::new()
            .name("probeterm-loc-wait".into())
            .spawn(move || {
                let (code, signal) = exit_rx
                    .blocking_recv()
                    .ok()
                    .flatten()
                    .map(|(code, signal)| (Some(code as i32), signal))
                    .unwrap_or((None, None));
                exited_for_wait.store(true, Ordering::SeqCst);
                // If Session::stop already detached the transport, this is a
                // deliberate close: do not publish a stale state event.
                if wait_session.transport().is_some() {
                    if let Some(code) = code {
                        wait_session.update_info(|info| info.exit_code = Some(code));
                    }
                    let mut extra = Map::new();
                    if let Some(code) = code {
                        extra.insert("code".into(), json!(code));
                    }
                    if let Some(signal) = &signal {
                        extra.insert("signal".into(), json!(signal));
                    }
                    let state = if code == Some(0) && signal.is_none() {
                        "closed"
                    } else {
                        "failed"
                    };
                    wait_session.set_state(state, Some(extra));
                }
                if let Some(callback) = on_exit {
                    callback(code, signal);
                }
            })
            .map_err(|error| ProbeXError::app(format!("Cannot start local PTY waiter: {error}")))?;

        Ok(pty)
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn shell(&self) -> &str {
        &self.shell
    }

    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    fn terminate(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.exited.load(Ordering::SeqCst) {
            kill_tree(self.pid, false);
            if let Some(killer) = self.killer.lock().unwrap().as_mut() {
                let _ = killer.kill();
            }
        }
        // Dropping the master/writer unblocks the reader thread as well.
        self.writer.lock().unwrap().take();
        self.master.lock().unwrap().take();
    }
}

impl RemoteTransport for LocalPty {
    fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>> {
        Box::pin(async move {
            if self.closed.load(Ordering::SeqCst) {
                return Err(ProbeXError::new(
                    ErrorCode::SessionNotConnected,
                    "Local shell is closed",
                ));
            }
            let count = bytes.len();
            let mut guard = self.writer.lock().unwrap();
            let Some(writer) = guard.as_mut() else {
                return Err(ProbeXError::new(
                    ErrorCode::SessionNotConnected,
                    "Local shell is not writable",
                ));
            };
            writer
                .write_all(&bytes)
                .and_then(|_| writer.flush())
                .map_err(|error| {
                    ProbeXError::new(
                        ErrorCode::SessionNotConnected,
                        format!("Local shell write failed: {error}"),
                    )
                })?;
            Ok(count)
        })
    }

    fn resize(&self, cols: u16, rows: u16) {
        let size = portable_pty::PtySize {
            rows: rows.clamp(1, 1000),
            cols: cols.clamp(1, 1000),
            pixel_width: 0,
            pixel_height: 0,
        };
        if let Some(master) = self.master.lock().unwrap().as_ref() {
            let _ = master.resize(size);
        }
    }

    fn close(&self) {
        self.terminate();
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for LocalPty {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn spawn_exit_waiter(
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
) -> oneshot::Receiver<Option<(u32, Option<String>)>> {
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("probeterm-loc-child".into())
        .spawn(move || {
            let status = child
                .wait()
                .ok()
                .map(|status| (status.exit_code(), status.signal().map(str::to_string)));
            let _ = tx.send(status);
        })
        .ok();
    rx
}

fn expand_home(value: &str) -> PathBuf {
    if value == "~" || value.starts_with("~/") || value.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let mut path = PathBuf::from(home);
            let rest = value
                .trim_start_matches('~')
                .trim_start_matches(['/', '\\']);
            if !rest.is_empty() {
                path.push(rest);
            }
            return path;
        }
    }
    PathBuf::from(value)
}

pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        "cmd.exe".into()
    }
    #[cfg(not(windows))]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let trimmed = shell.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return trimmed.to_string();
            }
        }
        for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"] {
            if Path::new(candidate).is_file() {
                return candidate.to_string();
            }
        }
        "sh".into()
    }
}

/// Resolve a user-supplied shell name into a concrete program.
pub fn shell_command(shell: &str) -> Result<ResolvedCommand, ProbeXError> {
    let name = shell.trim();
    let lower = name.to_ascii_lowercase();
    if name.is_empty() || lower == "default" || lower == "auto" {
        return resolve_command(&default_shell());
    }
    #[cfg(windows)]
    {
        if matches!(lower.as_str(), "cmd" | "cmd.exe") {
            return resolve_command("cmd.exe");
        }
        if matches!(lower.as_str(), "powershell" | "powershell.exe") {
            return resolve_command("powershell.exe");
        }
        if matches!(lower.as_str(), "pwsh" | "pwsh.exe") {
            return resolve_command("pwsh.exe");
        }
        if matches!(lower.as_str(), "wsl" | "wsl.exe") {
            return resolve_command("wsl.exe");
        }
    }
    #[cfg(not(windows))]
    {
        if matches!(
            lower.as_str(),
            "cmd" | "cmd.exe" | "powershell" | "pwsh" | "wsl"
        ) {
            return Err(ProbeXError::new(
                ErrorCode::Unsupported,
                format!("Shell \"{name}\" is only available on Windows"),
            ));
        }
    }
    resolve_command(name)
}

/// Find an executable on PATH (scanning PATHEXT on Windows) and wrap `.cmd` /
/// `.bat` shims in `cmd.exe /c` so they can be spawned by a PTY.
pub fn resolve_command(name: &str) -> Result<ResolvedCommand, ProbeXError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ProbeXError::bad_request("command must not be empty"));
    }
    let path = Path::new(name);
    if name.contains('/') || name.contains('\\') || path.is_absolute() {
        if path.is_file() {
            return Ok(wrap_windows_script(name));
        }
        return Err(ProbeXError::new(
            ErrorCode::NotFound,
            format!("Executable not found: {name}"),
        ));
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return Err(ProbeXError::new(
            ErrorCode::NotFound,
            format!("Executable not found: {name} (PATH is empty)"),
        ));
    };
    #[cfg(windows)]
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    #[cfg(not(windows))]
    let extensions: Vec<String> = vec![String::new()];
    for dir in std::env::split_paths(&paths) {
        for ext in &extensions {
            let candidate = if ext.is_empty() {
                dir.join(name)
            } else {
                dir.join(format!("{name}{ext}"))
            };
            if candidate.is_file() {
                return Ok(wrap_windows_script(&candidate.display().to_string()));
            }
        }
    }
    Err(ProbeXError::new(
        ErrorCode::NotFound,
        format!("Executable not found: {name}. Install it or make sure it is on PATH."),
    ))
}

fn wrap_windows_script(program: &str) -> ResolvedCommand {
    #[cfg(windows)]
    {
        let lower = program.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
            return ResolvedCommand {
                program: comspec,
                prefix_args: vec!["/d".into(), "/s".into(), "/c".into(), program.to_string()],
            };
        }
    }
    ResolvedCommand {
        program: program.to_string(),
        prefix_args: Vec::new(),
    }
}

fn kill_tree(pid: Option<u32>, force: bool) {
    let Some(pid) = pid else { return };
    #[cfg(unix)]
    {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        // SAFETY: plain kill(2); the PTY child leads its own process group.
        unsafe {
            libc::kill(-(pid as libc::pid_t), signal);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let _ = force;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
}
