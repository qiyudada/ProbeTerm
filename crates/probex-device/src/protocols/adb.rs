//! Interactive ADB shells through Android platform-tools.
//!
//! ADB is an external tool in the same sense as iPerf: the app owns the
//! process, pipes the terminal bytes through a [`SessionEvent`] channel, and
//! leaves RSA authorisation and the ADB server to `adb` itself.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::common::{body_is_false, optional_string, SessionEvent};
use super::tools::find_executable;

const DEVICE_LIST_TIMEOUT: Duration = Duration::from_secs(10);
const READ_BUFFER_BYTES: usize = 8 * 1024;
const SINGLE_BYTE_ECHO_WINDOW: Duration = Duration::from_millis(1);
// Keep the terminal close to a native `adb shell`: one millisecond is enough to
// merge adjacent PTY bytes without becoming measurable in Enter-to-output time.
const OUTPUT_COALESCE_WINDOW: Duration = Duration::from_millis(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbConnectOptions {
    /// Device serial from `adb devices`. Empty lets adb choose its default.
    pub serial: String,
    /// Optional remote command. Empty starts an interactive shell.
    pub command: String,
    /// `adb shell -t` requests a remote pseudo-terminal.
    pub allocate_pty: bool,
}

impl AdbConnectOptions {
    pub fn from_body(body: &Value) -> Result<Self> {
        let serial = optional_string(body, "serial").unwrap_or_default();
        let command = optional_string(body, "command").unwrap_or_default();
        let allocate_pty = !body_is_false(body, "allocatePty");
        Ok(Self {
            serial,
            command,
            allocate_pty,
        })
    }

    fn adb_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if !self.serial.is_empty() {
            args.push("-s".into());
            args.push(self.serial.clone());
        }
        args.push("shell".into());
        if self.allocate_pty {
            // ADB treats stdin as non-interactive when it is a pipe. A single
            // `-t` is then downgraded to a raw shell, which has no prompt or
            // echo and does not translate the terminal's CR into a newline.
            // Repeated flags force the remote PTY even without a local TTY.
            args.push("-t".into());
            args.push("-t".into());
        }
        if !self.command.is_empty() {
            args.push(self.command.clone());
        }
        args
    }
}

struct AdbSessionInner {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
}

/// Live handle used by the session transport.
#[derive(Clone)]
pub struct AdbSession {
    inner: Arc<AdbSessionInner>,
}

impl AdbSession {
    pub async fn write(&self, bytes: &[u8]) -> Result<usize> {
        let mut stdin = self.inner.stdin.lock().await;
        let Some(stdin) = stdin.as_mut() else {
            return Err(ProbeXError::new(
                ErrorCode::SessionNotConnected,
                "ADB shell input is closed",
            ));
        };
        stdin
            .write_all(bytes)
            .await
            .map_err(|err| ProbeXError::from(err).with_source("write adb shell stdin"))?;
        stdin
            .flush()
            .await
            .map_err(|err| ProbeXError::from(err).with_source("flush adb shell stdin"))?;
        Ok(bytes.len())
    }

    pub fn close(&self) {
        let mut child = self.inner.child.lock().unwrap();
        if let Some(child) = child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

fn probe_error(message: impl Into<String>) -> ProbeXError {
    ProbeXError::new(ErrorCode::ToolMissing, message)
}

fn adb_executable() -> Result<PathBuf> {
    find_executable("adb", &[]).ok_or_else(|| {
        probe_error("adb was not found on PATH. Install Android platform-tools.")
            .with_source("find adb executable")
    })
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

/// `adb devices -l`, normalised to the shape the New Session picker uses.
pub fn parse_devices(text: &str) -> Vec<Value> {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("List of devices") && !line.starts_with('*')
        })
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?;
            let state = parts.next().unwrap_or("unknown");
            let model = parts
                .find_map(|part| part.strip_prefix("model:"))
                .unwrap_or("")
                .replace('_', " ");
            let product = line
                .split_whitespace()
                .find_map(|part| part.strip_prefix("product:"))
                .unwrap_or("")
                .replace('_', " ");
            Some(json!({
                "serial": serial,
                "state": state,
                "model": model,
                "product": product,
            }))
        })
        .collect()
}

pub async fn devices() -> Value {
    match adb_executable() {
        Ok(adb) => devices_with_executable(&adb).await,
        Err(err) => json!({ "available": false, "devices": [], "message": err.message }),
    }
}

async fn devices_with_executable(adb: &Path) -> Value {
    let mut command = Command::new(adb);
    command
        .args(["devices", "-l"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut command);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return json!({
                "available": true,
                "devices": [],
                "message": format!("Could not start {}: {err}", adb.display()),
            })
        }
    };
    match tokio::time::timeout(DEVICE_LIST_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) if output.status.success() => json!({
            "available": true,
            "devices": parse_devices(&String::from_utf8_lossy(&output.stdout)),
            "message": "",
        }),
        Ok(Ok(output)) => json!({
            "available": true,
            "devices": [],
            "message": first_nonempty(&String::from_utf8_lossy(&output.stderr))
                .unwrap_or_else(|| format!("adb devices exited with {}", output.status)),
        }),
        Ok(Err(err)) => json!({
            "available": true,
            "devices": [],
            "message": format!("adb devices failed: {err}"),
        }),
        Err(_) => json!({
            "available": true,
            "devices": [],
            "message": format!("adb devices timed out after {}s", DEVICE_LIST_TIMEOUT.as_secs()),
        }),
    }
}

fn first_nonempty(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// Starts `adb shell` and returns the live handle plus its output stream.
pub async fn connect(
    options: AdbConnectOptions,
) -> Result<(AdbSession, mpsc::Receiver<SessionEvent>)> {
    let adb = adb_executable()?;
    connect_with_executable(options, &adb).await
}

async fn connect_with_executable(
    options: AdbConnectOptions,
    adb: &Path,
) -> Result<(AdbSession, mpsc::Receiver<SessionEvent>)> {
    let mut command = Command::new(adb);
    command
        .args(options.adb_args())
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut command);
    let mut child = command.spawn().map_err(|err| {
        ProbeXError::from(err).with_source(format!("start {} shell", adb.display()))
    })?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let inner = Arc::new(AdbSessionInner {
        stdin: tokio::sync::Mutex::new(stdin),
        child: Mutex::new(Some(child)),
    });
    let session = AdbSession {
        inner: inner.clone(),
    };
    let (events, receiver) = mpsc::channel(128);

    let mut readers = Vec::new();
    if let Some(stdout) = stdout {
        readers.push(tokio::spawn(pump_reader(stdout, events.clone(), false)));
    }
    if let Some(stderr) = stderr {
        readers.push(tokio::spawn(pump_reader(stderr, events.clone(), true)));
    }
    tokio::spawn(monitor_child(inner, events, readers));
    Ok((session, receiver))
}

async fn pump_reader<R>(mut reader: R, events: mpsc::Sender<SessionEvent>, stderr: bool)
where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0_u8; READ_BUFFER_BYTES];
    loop {
        let first = match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) => {
                let _ = events
                    .send(SessionEvent::Stderr(format!(
                        "ADB shell read failed: {err}\n"
                    )))
                    .await;
                break;
            }
        };
        // A PTY often emits one byte per read, especially while echoing typed
        // characters. Gather adjacent bytes into one session/bus frame without
        // adding perceptible latency.
        let mut end = first;
        let mut eof = false;
        let coalesce_window = if first <= 1 {
            SINGLE_BYTE_ECHO_WINDOW
        } else {
            OUTPUT_COALESCE_WINDOW
        };
        while end < buffer.len() {
            match tokio::time::timeout(coalesce_window, reader.read(&mut buffer[end..])).await {
                Ok(Ok(0)) => {
                    eof = true;
                    break;
                }
                Ok(Ok(read)) => end += read,
                Ok(Err(err)) => {
                    let _ = events
                        .send(SessionEvent::Stderr(format!(
                            "ADB shell read failed: {err}\n"
                        )))
                        .await;
                    eof = true;
                    break;
                }
                Err(_) => break,
            }
        }
        let event = if stderr {
            SessionEvent::Stderr(String::from_utf8_lossy(&buffer[..end]).into_owned())
        } else {
            SessionEvent::Data(buffer[..end].to_vec())
        };
        if events.send(event).await.is_err() || eof {
            break;
        }
    }
}

async fn monitor_child(
    inner: Arc<AdbSessionInner>,
    events: mpsc::Sender<SessionEvent>,
    readers: Vec<JoinHandle<()>>,
) {
    let _ = events.send(SessionEvent::Ready).await;
    loop {
        let waited = {
            let mut child = inner.child.lock().unwrap();
            child.as_mut().map(Child::try_wait)
        };
        match waited {
            Some(Ok(Some(status))) => {
                // `try_wait` reports the process before the pipe readers have
                // drained its final bytes. Close only after both pipes reach EOF.
                for reader in readers {
                    let _ = reader.await;
                }
                let code = status.code().map(|code| code as u32);
                let message = if status.success() {
                    String::new()
                } else {
                    match code {
                        Some(code) => format!("adb shell exited with status {code}"),
                        None => "adb shell terminated".into(),
                    }
                };
                let _ = events.send(SessionEvent::Closed { code, message }).await;
                break;
            }
            Some(Ok(None)) => tokio::time::sleep(Duration::from_millis(100)).await,
            Some(Err(err)) => {
                let _ = events
                    .send(SessionEvent::Closed {
                        code: None,
                        message: format!("Could not wait for adb shell: {err}"),
                    })
                    .await;
                break;
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_adb(script: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("adb");
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (dir, path)
    }

    #[test]
    fn parses_only_real_device_rows() {
        let devices = parse_devices(
            "List of devices attached\nR58M123456 device product:beyond model:SM_G9730 transport_id:1\nUSB123 unauthorized usb:1-2\n* daemon started successfully\n",
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0]["serial"], "R58M123456");
        assert_eq!(devices[0]["model"], "SM G9730");
        assert_eq!(devices[1]["state"], "unauthorized");
    }

    #[test]
    fn builds_interactive_shell_args() {
        let options = AdbConnectOptions {
            serial: "device-1".into(),
            command: String::new(),
            allocate_pty: true,
        };
        assert_eq!(options.adb_args(), ["-s", "device-1", "shell", "-t", "-t"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_shell_streams_input_and_output() {
        let (_dir, adb) = fake_adb(
            "#!/bin/sh\nprintf 'args:%s\\n' \"$*\"\nIFS= read -r line\nprintf 'echo:%s\\n' \"$line\"\n",
        );
        let options = AdbConnectOptions {
            serial: "fake".into(),
            command: String::new(),
            allocate_pty: true,
        };
        let (session, mut events) = connect_with_executable(options, &adb).await.unwrap();
        session.write(b"whoami\r\n").await.unwrap();
        let mut output = String::new();
        let mut closed = false;
        while let Some(event) = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
        {
            match event {
                SessionEvent::Data(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                SessionEvent::Closed { .. } => {
                    closed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(output.contains("args:-s fake shell -t -t"));
        assert!(output.contains("echo:whoami"));
        assert!(closed);
    }
}
