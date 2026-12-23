//! In-process SSH client (russh). One authenticated connection per session
//! carries the interactive PTY shell channel plus SFTP and exec channels — the
//! replacement for the old OpenSSH `ControlMaster` socket.
//!
//! Auth order mirrors the old `ssh` invocation: with a password and no key
//! file only `password`/`keyboard-interactive` are tried (it passed
//! `PubkeyAuthentication=no`, `IdentityAgent=none`); with a key file that key
//! first; otherwise ssh-agent, then the default `~/.ssh/id_*` keys, and — when
//! the server still wants a password — an OpenSSH-style prompt rendered in the
//! terminal stream, answered by the bytes the user types into [`SshSession::write`].

pub mod known_hosts;
mod sftp_ops;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use probex_domain::{ErrorCode, ProbeXError, Result};
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind, MethodSet};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

pub use known_hosts::HostKeyPolicy;

use super::common::{
    body_is_false, body_number, body_text, body_truthy, local_username, required_string,
    SessionEvent,
};

/// Events of an SSH session.
pub type SshEvent = SessionEvent;

/// The renderer's default startup command (`SSH_LOGIN_SHELL_COMMAND`).
pub const DEFAULT_LOGIN_COMMAND: &str = r#"exec "${SHELL:-/bin/sh}" -l"#;

const CWD_UNTRACKED: &str =
    "Terminal folder tracking is unavailable for this SSH command. Reconnect using the default login shell.";
const CWD_UNSUPPORTED: &str =
    "Cannot read the terminal shell directory. The SSH server must support /proc/<pid>/cwd.";
const CWD_NOT_ABSOLUTE: &str = "The SSH server did not return an absolute terminal directory.";
const PASSWORD_ATTEMPTS: usize = 3;

/// Everything needed to open an SSH session.
#[derive(Debug, Clone, PartialEq)]
pub struct SshConnectOptions {
    pub host: String,
    pub port: u16,
    /// Login name; empty means the local user (or `login as:` with `prompt_login`).
    pub username: String,
    pub password: Option<String>,
    pub key_file: Option<PathBuf>,
    /// Remote command; [`DEFAULT_LOGIN_COMMAND`] (tracked login shell) by default,
    /// empty for the plain `shell` request.
    pub command: String,
    pub get_pty: bool,
    pub host_key_policy: HostKeyPolicy,
    /// Connect/handshake timeout.
    pub timeout: Duration,
    /// Ask for the user name in the terminal (`login as: `).
    pub prompt_login: bool,
    /// Render a password prompt in the terminal when key auth is not enough.
    pub interactive_password_prompt: bool,
    pub cols: u32,
    pub rows: u32,
    pub term: String,
    /// Override of `~/.ssh/known_hosts`.
    pub known_hosts_path: Option<PathBuf>,
    /// Override of the default identity files (`~/.ssh/id_ed25519`, ...).
    pub identity_files: Option<Vec<PathBuf>>,
    pub use_agent: bool,
}

impl Default for SshConnectOptions {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 22,
            username: String::new(),
            password: None,
            key_file: None,
            command: DEFAULT_LOGIN_COMMAND.to_string(),
            get_pty: false,
            host_key_policy: HostKeyPolicy::AcceptNew,
            timeout: Duration::from_secs(30),
            prompt_login: false,
            interactive_password_prompt: true,
            cols: 120,
            rows: 34,
            term: "xterm-256color".into(),
            known_hosts_path: None,
            identity_files: None,
            use_agent: true,
        }
    }
}

fn legacy_bad_request(code: &str, message: &str) -> ProbeXError {
    ProbeXError::bad_request(message).with_details(json!({ "legacyCode": code }))
}

/// `startSshSession`'s host validation.
pub fn validate_host(host: &str) -> Result<()> {
    let is_ipv6 = host.parse::<std::net::Ipv6Addr>().is_ok();
    let bad_char = host
        .chars()
        .any(|c| c.is_whitespace() || c == '/' || c == '@' || c == '\\');
    if (host.contains(':') && !is_ipv6) || bad_char {
        return Err(legacy_bad_request(
            "INVALID_SSH_HOST",
            "Invalid SSH host. Use an IPv4 address such as 192.0.2.10, an IPv6 address, or a hostname; enter the SSH port separately.",
        ));
    }
    Ok(())
}

impl SshConnectOptions {
    /// Reads the `/api/ssh/connect` body with the same validation as before.
    pub fn from_body(body: &Value) -> Result<Self> {
        let host = required_string(body, "host")?;
        validate_host(&host)?;
        let port = match body.get("port") {
            None | Some(Value::Null) => 22,
            Some(Value::String(text)) if text.is_empty() => 22,
            Some(_) => {
                let value = body_number(body, "port").unwrap_or(f64::NAN);
                if value.fract() != 0.0 || !(1.0..=65535.0).contains(&value) {
                    return Err(legacy_bad_request(
                        "INVALID_SSH_PORT",
                        "SSH port must be an integer between 1 and 65535.",
                    ));
                }
                value as u16
            }
        };
        let username = body_text(body, "username").trim().to_string();
        let command = body_text(body, "command");
        let timeout = body_number(body, "timeout")
            .filter(|t| t.is_finite() && *t != 0.0)
            .unwrap_or(30.0)
            .max(1.0);
        Ok(Self {
            prompt_login: matches!(body.get("promptLogin"), Some(Value::Bool(true)))
                && username.is_empty(),
            host,
            port,
            username,
            password: Some(body_text(body, "password")).filter(|p| !p.is_empty()),
            key_file: Some(body_text(body, "keyFile"))
                .filter(|k| !k.trim().is_empty())
                .map(PathBuf::from),
            command: if command.is_empty() {
                DEFAULT_LOGIN_COMMAND.to_string()
            } else {
                command
            },
            get_pty: body_truthy(body, "getPty"),
            host_key_policy: if body_is_false(body, "strictHostKeyChecking") {
                HostKeyPolicy::Off
            } else {
                HostKeyPolicy::AcceptNew
            },
            timeout: Duration::from_secs_f64(timeout),
            ..Self::default()
        })
    }

    fn effective_username(&self) -> String {
        if self.username.is_empty() {
            local_username()
        } else {
            self.username.clone()
        }
    }

    fn known_hosts(&self) -> Option<PathBuf> {
        self.known_hosts_path
            .clone()
            .or_else(known_hosts::default_known_hosts_path)
    }

    fn uses_pty(&self) -> bool {
        self.get_pty || self.command.trim().is_empty() || self.command == DEFAULT_LOGIN_COMMAND
    }
}

/// Output of a command run over an exec channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<u32>,
}

impl ExecOutput {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// Lifecycle of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshState {
    Connecting,
    Connected,
    Closed,
}

/// Remote (`-R`) forwards of one connection: port bound on the server →
/// loopback port on this machine. Shared between the session handle, which
/// adds and removes entries, and the russh handler, which serves them.
type Forwards = Arc<StdMutex<HashMap<u32, u16>>>;

struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    known_hosts: Option<PathBuf>,
    rejection: Arc<StdMutex<Option<ProbeXError>>>,
    forwards: Forwards,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    /// A connection arrived at one of our remote forwards. Only ports we
    /// registered (and have not stopped) are served, and only ever to a
    /// loopback port here.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        let target = self
            .forwards
            .lock()
            .ok()
            .and_then(|map| map.get(&connected_port).copied());
        let Some(local_port) = target else {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        };
        let connect = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, local_port));
        match tokio::time::timeout(Duration::from_secs(3), connect).await {
            Ok(Ok(mut local)) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut remote = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut remote, &mut local).await;
                });
            }
            _ => reply.reject(russh::ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => {
                PublicKey::new(cert.public_key().clone(), "")
            }
        };
        match known_hosts::verify(
            self.policy,
            self.known_hosts.as_deref(),
            &self.host,
            self.port,
            &key,
        ) {
            Ok(()) => Ok(true),
            Err(err) => {
                *self.rejection.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
                Ok(false)
            }
        }
    }
}

type ClientHandle = Handle<ClientHandler>;

enum ShellInput {
    Data(Vec<u8>),
    Resize(u32, u32),
    Close,
}

struct Inner {
    host: String,
    port: u16,
    username: StdMutex<String>,
    command: String,
    key_file: Option<PathBuf>,
    timeout: Duration,
    handle: AsyncMutex<Option<Arc<ClientHandle>>>,
    sftp: AsyncMutex<Option<Arc<russh_sftp::client::SftpSession>>>,
    shell_pid: StdMutex<Option<u32>>,
    password: StdMutex<Option<String>>,
    state: StdMutex<SshState>,
    file_transfer_ready: AtomicBool,
    input: mpsc::UnboundedSender<ShellInput>,
    forwards: Forwards,
}

/// Handle to one SSH connection. Cheap to clone; all clones share it.
#[derive(Clone)]
pub struct SshSession {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SshSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshSession")
            .field("host", &self.inner.host)
            .field("port", &self.inner.port)
            .field("state", &self.state())
            .finish()
    }
}

fn not_connected(host: &str) -> ProbeXError {
    ProbeXError::new(
        ErrorCode::SessionNotConnected,
        format!("SSH session to {host} is not connected"),
    )
}

impl SshSession {
    fn new(options: &SshConnectOptions, input: mpsc::UnboundedSender<ShellInput>) -> Self {
        Self {
            inner: Arc::new(Inner {
                host: options.host.clone(),
                port: options.port,
                username: StdMutex::new(options.username.clone()),
                command: options.command.clone(),
                key_file: options.key_file.clone(),
                timeout: options.timeout,
                handle: AsyncMutex::new(None),
                sftp: AsyncMutex::new(None),
                shell_pid: StdMutex::new(None),
                password: StdMutex::new(options.password.clone()),
                state: StdMutex::new(SshState::Connecting),
                file_transfer_ready: AtomicBool::new(false),
                input,
                forwards: Arc::default(),
            }),
        }
    }

    pub fn host(&self) -> &str {
        &self.inner.host
    }
    pub fn port(&self) -> u16 {
        self.inner.port
    }
    pub fn username(&self) -> String {
        self.inner
            .username
            .lock()
            .map(|u| u.clone())
            .unwrap_or_default()
    }
    pub fn command(&self) -> &str {
        &self.inner.command
    }
    pub fn key_file(&self) -> Option<&Path> {
        self.inner.key_file.as_deref()
    }
    /// The password used to log in (given or typed at the prompt), for
    /// stateless SFTP calls that fall back to this session's credentials.
    pub fn password(&self) -> Option<String> {
        self.inner.password.lock().ok().and_then(|p| p.clone())
    }
    pub fn state(&self) -> SshState {
        self.inner
            .state
            .lock()
            .map(|s| *s)
            .unwrap_or(SshState::Closed)
    }
    /// Whether SFTP/exec can run (`fileTransferReady`).
    pub fn file_transfer_ready(&self) -> bool {
        self.inner.file_transfer_ready.load(Ordering::SeqCst)
    }
    pub fn is_connected(&self) -> bool {
        self.file_transfer_ready() && self.state() != SshState::Closed
    }
    /// PID of the tracked login shell, once its marker has been seen.
    pub fn shell_pid(&self) -> Option<u32> {
        self.inner.shell_pid.lock().ok().and_then(|p| *p)
    }

    fn set_state(&self, state: SshState) {
        if let Ok(mut current) = self.inner.state.lock() {
            *current = state;
        }
    }

    /// `writeSshStdin`: forwards terminal input (or feeds an active prompt).
    pub fn write(&self, data: &[u8]) -> Result<()> {
        if self.state() == SshState::Closed {
            return Err(ProbeXError::new(
                ErrorCode::SessionNotConnected,
                format!("SSH session to {} is not writable", self.inner.host),
            ));
        }
        self.inner
            .input
            .send(ShellInput::Data(data.to_vec()))
            .map_err(|_| {
                ProbeXError::new(
                    ErrorCode::SessionNotConnected,
                    format!("SSH session to {} is not writable", self.inner.host),
                )
            })
    }

    /// Sends a PTY window-change.
    pub fn resize(&self, cols: u32, rows: u32) -> Result<()> {
        self.inner
            .input
            .send(ShellInput::Resize(cols, rows))
            .map_err(|_| not_connected(&self.inner.host))
    }

    /// Ends the shell and the connection; a `Closed` event follows when the
    /// session has a shell.
    pub async fn close(&self) {
        if self.inner.input.send(ShellInput::Close).is_err() {
            self.shutdown().await;
        }
    }

    async fn shutdown(&self) {
        self.set_state(SshState::Closed);
        if let Ok(mut forwards) = self.inner.forwards.lock() {
            forwards.clear();
        }
        self.inner
            .file_transfer_ready
            .store(false, Ordering::SeqCst);
        if let Some(sftp) = self.inner.sftp.lock().await.take() {
            let _ = sftp.close().await;
        }
        if let Some(handle) = self.inner.handle.lock().await.take() {
            let _ = handle
                .disconnect(Disconnect::ByApplication, "", "English")
                .await;
        }
    }

    /// Reverse tunnel (`ssh -R 127.0.0.1:<remote>:127.0.0.1:<local>`) over this
    /// connection: the server listens on its own loopback only. Tries
    /// `preferred` first and lets the server pick a free port if that one is
    /// taken. Returns the port bound on the server.
    pub async fn forward_remote(&self, preferred: u16, local_port: u16) -> Result<u16> {
        let handle = self.client().await?;
        let mut last_error = None;
        for request in [u32::from(preferred), 0] {
            match handle.tcpip_forward("127.0.0.1", request).await {
                Ok(bound) => {
                    let bound = if bound == 0 { request } else { bound };
                    let port = u16::try_from(bound)
                        .ok()
                        .filter(|p| *p != 0)
                        .ok_or_else(|| {
                            ProbeXError::app("ssh: the server reported no forwarded port")
                        })?;
                    if let Ok(mut forwards) = self.inner.forwards.lock() {
                        forwards.insert(u32::from(port), local_port);
                    }
                    return Ok(port);
                }
                Err(err) => last_error = Some(err),
            }
        }
        Err(ProbeXError::new(
            ErrorCode::Io,
            format!(
                "{} refused the reverse tunnel (AllowTcpForwarding may be disabled): {}",
                self.inner.host,
                last_error.map(|e| e.to_string()).unwrap_or_default()
            ),
        ))
    }

    /// Stops a reverse tunnel. New connections are refused at once; the
    /// server-side listener is cancelled in the background.
    pub fn stop_forward(&self, remote_port: u16) {
        let removed = self
            .inner
            .forwards
            .lock()
            .map(|mut f| f.remove(&u32::from(remote_port)).is_some())
            .unwrap_or(false);
        if !removed {
            return;
        }
        let session = self.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Ok(handle) = session.client().await {
                    let _ = handle
                        .cancel_tcpip_forward("127.0.0.1", u32::from(remote_port))
                        .await;
                }
            });
        }
    }

    /// Ports currently forwarded from the server back to this machine.
    pub fn forwarded_ports(&self) -> Vec<u16> {
        self.inner
            .forwards
            .lock()
            .map(|f| f.keys().filter_map(|p| u16::try_from(*p).ok()).collect())
            .unwrap_or_default()
    }

    async fn client(&self) -> Result<Arc<ClientHandle>> {
        let guard = self.inner.handle.lock().await;
        match guard.as_ref() {
            Some(handle) if !handle.is_closed() => Ok(handle.clone()),
            _ => Err(not_connected(&self.inner.host)),
        }
    }

    /// Runs `command` on a fresh exec channel (no PTY).
    pub async fn exec(&self, command: &str) -> Result<ExecOutput> {
        let handle = self.client().await?;
        let mut channel = handle
            .channel_open_session()
            .await
            .map_err(|err| exec_rejected(format!("cannot open SSH channel: {err}")))?;
        channel
            .exec(true, command)
            .await
            .map_err(|err| exec_rejected(format!("exec request failed: {err}")))?;
        let mut output = ExecOutput {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: None,
        };
        let collect = async {
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => output.stdout.extend_from_slice(&data),
                    ChannelMsg::ExtendedData { data, .. } => output.stderr.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => output.exit_code = Some(exit_status),
                    ChannelMsg::ExitSignal { .. } => {
                        output.exit_code.get_or_insert(255);
                    }
                    ChannelMsg::Failure => {
                        return Err(exec_rejected("the server refused the exec request".into()))
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            Ok(())
        };
        collect.await?;
        Ok(output)
    }

    /// Follow-terminal-folder: `readlink /proc/<shell pid>/cwd` over an exec
    /// channel, with the same errors `sshRemotePwd` returned.
    pub async fn cwd(&self) -> Result<String> {
        let Some(pid) = self.shell_pid() else {
            return Err(ProbeXError::new(ErrorCode::Unsupported, CWD_UNTRACKED));
        };
        let output = match tokio::time::timeout(
            Duration::from_secs(10),
            self.exec(&format!("readlink /proc/{pid}/cwd")),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                return Err(ProbeXError::new(
                    ErrorCode::Timeout,
                    "Timed out reading the terminal shell directory.",
                ))
            }
        };
        if !output.success() {
            let stderr = output.stderr_text().trim().to_string();
            return Err(ProbeXError::new(
                ErrorCode::Unsupported,
                if stderr.is_empty() {
                    CWD_UNSUPPORTED.to_string()
                } else {
                    stderr
                },
            ));
        }
        let text = output.stdout_text();
        let text = text
            .strip_suffix('\n')
            .map(|t| t.strip_suffix('\r').unwrap_or(t))
            .unwrap_or(&text)
            .to_string();
        if !text.starts_with('/') {
            return Err(ProbeXError::app(CWD_NOT_ABSOLUTE));
        }
        Ok(text)
    }
}

pub(crate) fn exec_rejected(message: String) -> ProbeXError {
    ProbeXError::new(ErrorCode::Unsupported, message).with_details(json!({ "execRejected": true }))
}

pub(crate) fn is_exec_rejected(err: &ProbeXError) -> bool {
    err.details
        .as_ref()
        .and_then(|d| d.get("execRejected"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Strips the private `OSC 777;probex-shell=<marker>:<pid> BEL` sequence the
/// tracked login shell prints, remembering the PID (`consumeSshShellMetadata`).
#[derive(Debug, Clone)]
pub struct ShellMetadata {
    prefix: Vec<u8>,
    tail: Vec<u8>,
    pub pid: Option<u32>,
}

impl ShellMetadata {
    pub fn new(marker: &str) -> Self {
        Self {
            prefix: format!("\x1b]777;probex-shell={marker}:").into_bytes(),
            tail: Vec::new(),
            pid: None,
        }
    }

    /// Returns the bytes to show; a partial sequence is held back.
    pub fn consume(&mut self, data: &[u8]) -> Vec<u8> {
        let mut value = std::mem::take(&mut self.tail);
        value.extend_from_slice(data);
        if let Some(start) = find(&value, &self.prefix) {
            let body = start + self.prefix.len();
            match value[body..].iter().position(|b| *b == 0x07) {
                None if value.len() - start < 256 => {
                    self.tail = value[start..].to_vec();
                    value.truncate(start);
                    return value;
                }
                None => {}
                Some(offset) => {
                    let end = body + offset;
                    let pid_text = String::from_utf8_lossy(&value[body..end]).into_owned();
                    let valid = !pid_text.is_empty()
                        && pid_text.len() <= 10
                        && !pid_text.starts_with('0')
                        && pid_text.bytes().all(|b| b.is_ascii_digit());
                    if valid {
                        self.pid = pid_text.parse().ok();
                    }
                    value.drain(start..=end);
                }
            }
        }
        let max = value.len().min(self.prefix.len() - 1);
        for length in (1..=max).rev() {
            if self.prefix.starts_with(&value[value.len() - length..]) {
                self.tail = value.split_off(value.len() - length);
                return value;
            }
        }
        value
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The remote command actually executed (marker-prefixed for the login shell).
pub fn remote_command(command: &str, marker: &str) -> String {
    if command == DEFAULT_LOGIN_COMMAND {
        format!("printf '\\033]777;probex-shell={marker}:%s\\007' \"$$\"; {command}")
    } else {
        command.to_string()
    }
}

fn random_marker() -> String {
    let bytes: [u8; 12] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn connect_error(err: russh::Error, host: &str, port: u16) -> ProbeXError {
    match err {
        russh::Error::IO(io) => {
            let code = if io.kind() == std::io::ErrorKind::TimedOut {
                ErrorCode::Timeout
            } else {
                ErrorCode::Io
            };
            ProbeXError::new(
                code,
                format!("ssh: connect to host {host} port {port}: {io}"),
            )
            .retryable()
        }
        other => ProbeXError::app(format!("ssh: {host}:{port}: {other}")),
    }
}

async fn establish(options: &SshConnectOptions, forwards: Forwards) -> Result<ClientHandle> {
    let config = Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });
    let rejection = Arc::new(StdMutex::new(None));
    let handler = ClientHandler {
        host: options.host.clone(),
        port: options.port,
        policy: options.host_key_policy,
        known_hosts: options.known_hosts(),
        rejection: rejection.clone(),
        forwards,
    };
    let address = (options.host.clone(), options.port);
    let result =
        tokio::time::timeout(options.timeout, client::connect(config, address, handler)).await;
    let take_rejection = || rejection.lock().ok().and_then(|mut slot| slot.take());
    match result {
        Err(_) => Err(ProbeXError::new(
            ErrorCode::Timeout,
            format!(
                "ssh: connect to host {} port {}: Connection timed out",
                options.host, options.port
            ),
        )
        .retryable()),
        Ok(Err(err)) => {
            Err(take_rejection().unwrap_or_else(|| connect_error(err, &options.host, options.port)))
        }
        Ok(Ok(handle)) => Ok(handle),
    }
}

fn auth_failed(user: &str, host: &str, methods: &MethodSet) -> ProbeXError {
    let names: Vec<&str> = methods.iter().map(<&str>::from).collect();
    let list = if names.is_empty() {
        "publickey".to_string()
    } else {
        names.join(",")
    };
    ProbeXError::new(
        ErrorCode::AuthFailed,
        format!("{user}@{host}: Permission denied ({list})."),
    )
}

fn default_identity_files() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .map(|name| home.join(".ssh").join(name))
        .collect()
}

async fn try_private_key(
    handle: &mut ClientHandle,
    user: &str,
    key: russh::keys::PrivateKey,
) -> bool {
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();
    matches!(
        handle
            .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
            .await,
        Ok(AuthResult::Success)
    )
}

type DynAgent = russh::keys::agent::client::AgentClient<
    Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin + 'static>,
>;

#[cfg(unix)]
async fn agent_client() -> Option<DynAgent> {
    russh::keys::agent::client::AgentClient::connect_env()
        .await
        .ok()
        .map(|agent| agent.dynamic())
}

#[cfg(windows)]
async fn agent_client() -> Option<DynAgent> {
    russh::keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
        .await
        .ok()
        .map(|agent| agent.dynamic())
}

#[cfg(not(any(unix, windows)))]
async fn agent_client() -> Option<DynAgent> {
    None
}

async fn try_agent(handle: &mut ClientHandle, user: &str) -> bool {
    let Some(mut agent) = agent_client().await else {
        return false;
    };
    let Ok(identities) = agent.request_identities().await else {
        return false;
    };
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();
    for identity in identities {
        let key = identity.public_key().into_owned();
        if let Ok(AuthResult::Success) = handle
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await
        {
            return true;
        }
    }
    false
}

/// `password` then `keyboard-interactive` (answering every prompt with it).
async fn try_password(
    handle: &mut ClientHandle,
    user: &str,
    password: &str,
    methods: &MethodSet,
) -> Result<bool> {
    let map = |err: russh::Error| ProbeXError::app(format!("ssh auth failed: {err}"));
    if (methods.contains(&MethodKind::Password) || methods.is_empty())
        && handle
            .authenticate_password(user, password)
            .await
            .map_err(map)?
            .success()
    {
        return Ok(true);
    }
    if methods.contains(&MethodKind::KeyboardInteractive) {
        let mut response = handle
            .authenticate_keyboard_interactive_start(user, None)
            .await
            .map_err(map)?;
        for _ in 0..8 {
            match response {
                KeyboardInteractiveAuthResponse::Success => return Ok(true),
                KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    let answers = prompts.iter().map(|_| password.to_string()).collect();
                    response = handle
                        .authenticate_keyboard_interactive_respond(answers)
                        .await
                        .map_err(map)?;
                }
            }
        }
    }
    Ok(false)
}

enum AuthOutcome {
    Success,
    NeedsPassword(MethodSet),
}

async fn authenticate_automatic(
    handle: &mut ClientHandle,
    options: &SshConnectOptions,
    user: &str,
) -> Result<AuthOutcome> {
    let methods = match handle.authenticate_none(user).await {
        Ok(AuthResult::Success) => return Ok(AuthOutcome::Success),
        Ok(AuthResult::Failure {
            remaining_methods, ..
        }) => remaining_methods,
        Err(err) => return Err(ProbeXError::app(format!("ssh auth failed: {err}"))),
    };

    if let Some(key_file) = &options.key_file {
        let key =
            russh::keys::load_secret_key(key_file, options.password.as_deref()).map_err(|err| {
                ProbeXError::new(
                    ErrorCode::AuthFailed,
                    format!("Cannot load key file {}: {err}", key_file.display()),
                )
            })?;
        if try_private_key(handle, user, key).await {
            return Ok(AuthOutcome::Success);
        }
    }

    if let Some(password) = &options.password {
        if try_password(handle, user, password, &methods).await? {
            return Ok(AuthOutcome::Success);
        }
        return Err(auth_failed(user, &options.host, &methods));
    }

    if options.key_file.is_none() {
        if options.use_agent && try_agent(handle, user).await {
            return Ok(AuthOutcome::Success);
        }
        let files = options
            .identity_files
            .clone()
            .unwrap_or_else(default_identity_files);
        for file in files.iter().filter(|f| f.is_file()) {
            if let Ok(key) = russh::keys::load_secret_key(file, None) {
                if try_private_key(handle, user, key).await {
                    return Ok(AuthOutcome::Success);
                }
            }
        }
    }

    let wants_password = methods.contains(&MethodKind::Password)
        || methods.contains(&MethodKind::KeyboardInteractive);
    if wants_password && options.interactive_password_prompt {
        return Ok(AuthOutcome::NeedsPassword(methods));
    }
    Err(auth_failed(user, &options.host, &methods))
}

/// Opens an SSH session: TCP, key exchange, host-key check and automatic auth
/// happen before this returns (their failures are `Err`). If a password still
/// has to be typed, or `prompt_login` is set, the prompt is rendered through
/// `Data` events and later failures arrive as `Closed { code: Some(255) }`.
pub async fn connect(options: SshConnectOptions) -> Result<(SshSession, mpsc::Receiver<SshEvent>)> {
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::channel(1024);
    let session = SshSession::new(&options, input_tx);
    let driver = Driver {
        session: session.clone(),
        options,
        input: input_rx,
        events: event_tx,
    };

    if driver.options.prompt_login && driver.options.username.is_empty() {
        session.set_state(SshState::Connected);
        tokio::spawn(async move { driver.run_with_login_prompt().await });
        return Ok((session, event_rx));
    }

    let user = driver.options.effective_username();
    if let Ok(mut name) = session.inner.username.lock() {
        *name = user.clone();
    }
    let mut handle = establish(&driver.options, session.inner.forwards.clone()).await?;
    let outcome = authenticate_automatic(&mut handle, &driver.options, &user).await?;
    tokio::spawn(async move {
        let methods = match outcome {
            AuthOutcome::Success => None,
            AuthOutcome::NeedsPassword(methods) => Some(methods),
        };
        driver.run_authenticated(handle, &user, methods).await;
    });
    Ok((session, event_rx))
}

/// Connects without a shell (SFTP/exec only) and without terminal prompts.
pub async fn connect_client(mut options: SshConnectOptions) -> Result<SshSession> {
    options.interactive_password_prompt = false;
    let (input_tx, _input_rx) = mpsc::unbounded_channel();
    let session = SshSession::new(&options, input_tx);
    let user = options.effective_username();
    if let Ok(mut name) = session.inner.username.lock() {
        *name = user.clone();
    }
    let mut handle = establish(&options, session.inner.forwards.clone()).await?;
    authenticate_automatic(&mut handle, &options, &user).await?;
    *session.inner.handle.lock().await = Some(Arc::new(handle));
    session.set_state(SshState::Connected);
    session
        .inner
        .file_transfer_ready
        .store(true, Ordering::SeqCst);
    Ok(session)
}

struct Driver {
    session: SshSession,
    options: SshConnectOptions,
    input: mpsc::UnboundedReceiver<ShellInput>,
    events: mpsc::Sender<SshEvent>,
}

impl Driver {
    async fn emit(&self, event: SshEvent) {
        let _ = self.events.send(event).await;
    }

    async fn emit_text(&self, text: &str) {
        self.emit(SshEvent::Data(text.as_bytes().to_vec())).await;
    }

    async fn fail(&self, message: String) {
        self.emit_text(&format!("{message}\r\n")).await;
        self.session.shutdown().await;
        self.emit(SshEvent::Closed {
            code: Some(255),
            message,
        })
        .await;
    }

    /// Reads one line typed into the terminal. `None` on Ctrl-C / close.
    async fn read_line(&mut self, echo: bool) -> Option<String> {
        let mut line: Vec<u8> = Vec::new();
        while let Some(input) = self.input.recv().await {
            match input {
                ShellInput::Data(bytes) => {
                    let mut shown = Vec::new();
                    for byte in bytes {
                        match byte {
                            b'\r' | b'\n' => {
                                if echo && !shown.is_empty() {
                                    self.emit(SshEvent::Data(shown)).await;
                                }
                                return Some(String::from_utf8_lossy(&line).into_owned());
                            }
                            0x03 | 0x04 => return None,
                            0x08 | 0x7f => {
                                if line.pop().is_some() && echo {
                                    shown.extend_from_slice(b"\x08 \x08");
                                }
                            }
                            b if b >= 0x20 => {
                                line.push(b);
                                if echo {
                                    shown.push(b);
                                }
                            }
                            _ => {}
                        }
                    }
                    if echo && !shown.is_empty() {
                        self.emit(SshEvent::Data(shown)).await;
                    }
                }
                ShellInput::Resize(cols, rows) => {
                    self.options.cols = cols;
                    self.options.rows = rows;
                }
                ShellInput::Close => return None,
            }
        }
        None
    }

    async fn run_with_login_prompt(mut self) {
        let username = loop {
            self.emit_text("login as: ").await;
            match self.read_line(true).await {
                None => {
                    self.session.shutdown().await;
                    self.emit(SshEvent::Closed {
                        code: None,
                        message: String::new(),
                    })
                    .await;
                    return;
                }
                Some(name) if name.trim().is_empty() => self.emit_text("\r\n").await,
                Some(name) => break name.trim().to_string(),
            }
        };
        self.emit_text("\r\n").await;
        self.options.username = username.clone();
        if let Ok(mut name) = self.session.inner.username.lock() {
            *name = username.clone();
        }
        let mut handle = match establish(&self.options, self.session.inner.forwards.clone()).await {
            Ok(handle) => handle,
            Err(err) => return self.fail(err.message).await,
        };
        let outcome = match authenticate_automatic(&mut handle, &self.options, &username).await {
            Ok(outcome) => outcome,
            Err(err) => return self.fail(err.message).await,
        };
        let methods = match outcome {
            AuthOutcome::Success => None,
            AuthOutcome::NeedsPassword(methods) => Some(methods),
        };
        self.run_authenticated(handle, &username, methods).await;
    }

    async fn prompt_password(
        &mut self,
        handle: &mut ClientHandle,
        user: &str,
        methods: &MethodSet,
    ) -> Result<bool> {
        let map = |err: russh::Error| ProbeXError::app(format!("ssh auth failed: {err}"));
        for attempt in 0..PASSWORD_ATTEMPTS {
            if attempt > 0 {
                self.emit_text("Permission denied, please try again.\r\n")
                    .await;
            }
            if methods.contains(&MethodKind::Password) {
                self.emit_text(&format!("{user}@{}'s password: ", self.options.host))
                    .await;
                let Some(password) = self.read_line(false).await else {
                    return Err(ProbeXError::new(ErrorCode::Cancelled, "Login cancelled"));
                };
                self.emit_text("\r\n").await;
                if handle
                    .authenticate_password(user, password.clone())
                    .await
                    .map_err(map)?
                    .success()
                {
                    if let Ok(mut slot) = self.session.inner.password.lock() {
                        *slot = Some(password);
                    }
                    return Ok(true);
                }
                continue;
            }
            let mut response = handle
                .authenticate_keyboard_interactive_start(user, None)
                .await
                .map_err(map)?;
            let mut typed = None;
            loop {
                match response {
                    KeyboardInteractiveAuthResponse::Success => {
                        if let (Some(password), Ok(mut slot)) =
                            (typed, self.session.inner.password.lock())
                        {
                            *slot = Some(password);
                        }
                        return Ok(true);
                    }
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest {
                        instructions,
                        prompts,
                        ..
                    } => {
                        if !instructions.trim().is_empty() {
                            self.emit_text(&format!("{}\r\n", instructions.trim_end()))
                                .await;
                        }
                        let mut answers = Vec::new();
                        for prompt in prompts {
                            self.emit_text(&prompt.prompt).await;
                            let Some(answer) = self.read_line(prompt.echo).await else {
                                return Err(ProbeXError::new(
                                    ErrorCode::Cancelled,
                                    "Login cancelled",
                                ));
                            };
                            self.emit_text("\r\n").await;
                            if !prompt.echo {
                                typed = Some(answer.clone());
                            }
                            answers.push(answer);
                        }
                        response = handle
                            .authenticate_keyboard_interactive_respond(answers)
                            .await
                            .map_err(map)?;
                    }
                }
            }
        }
        Ok(false)
    }

    async fn run_authenticated(
        mut self,
        mut handle: ClientHandle,
        user: &str,
        prompt: Option<MethodSet>,
    ) {
        if let Some(methods) = prompt {
            match self.prompt_password(&mut handle, user, &methods).await {
                Ok(true) => {}
                Ok(false) => {
                    let err = auth_failed(user, &self.options.host, &methods);
                    return self.fail(err.message).await;
                }
                Err(err) if err.code == ErrorCode::Cancelled => {
                    self.session.shutdown().await;
                    return self
                        .emit(SshEvent::Closed {
                            code: None,
                            message: String::new(),
                        })
                        .await;
                }
                Err(err) => return self.fail(err.message).await,
            }
        }
        let handle = Arc::new(handle);
        *self.session.inner.handle.lock().await = Some(handle.clone());
        if let Err(err) = self.run_shell(handle).await {
            self.fail(err.message).await;
        }
    }

    async fn run_shell(&mut self, handle: Arc<ClientHandle>) -> Result<()> {
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|err| ProbeXError::app(format!("ssh: cannot open session channel: {err}")))?;
        let (mut reader, writer) = channel.split();
        let map = |err: russh::Error| ProbeXError::app(format!("ssh: {err}"));
        if self.options.uses_pty() {
            writer
                .request_pty(
                    false,
                    &self.options.term,
                    self.options.cols,
                    self.options.rows,
                    0,
                    0,
                    &[],
                )
                .await
                .map_err(map)?;
        }
        let marker = random_marker();
        let mut metadata = ShellMetadata::new(&marker);
        if self.options.command.trim().is_empty() {
            writer.request_shell(true).await.map_err(map)?;
        } else {
            writer
                .exec(true, remote_command(&self.options.command, &marker))
                .await
                .map_err(map)?;
        }
        self.session.set_state(SshState::Connected);
        self.session
            .inner
            .file_transfer_ready
            .store(true, Ordering::SeqCst);
        self.emit(SshEvent::Ready).await;

        let mut exit_code: Option<u32> = None;
        let mut message = String::new();
        let mut user_closed = false;
        loop {
            tokio::select! {
                msg = reader.wait() => match msg {
                    Some(ChannelMsg::Data { data }) => {
                        let shown = metadata.consume(&data);
                        if let Some(pid) = metadata.pid {
                            if let Ok(mut slot) = self.session.inner.shell_pid.lock() {
                                *slot = Some(pid);
                            }
                        }
                        if !shown.is_empty() {
                            self.emit(SshEvent::Data(shown)).await;
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        self.emit(SshEvent::Stderr(String::from_utf8_lossy(&data).into_owned())).await;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
                    Some(ChannelMsg::ExitSignal { signal_name, error_message, .. }) => {
                        exit_code.get_or_insert(255);
                        message = format!("Remote shell terminated by signal {signal_name:?} {error_message}").trim().to_string();
                    }
                    Some(ChannelMsg::Failure) => {
                        exit_code.get_or_insert(255);
                        message = "The server refused to start the shell.".into();
                        break;
                    }
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => {}
                },
                input = self.input.recv() => match input {
                    Some(ShellInput::Data(bytes)) => {
                        if writer.data_bytes(bytes).await.is_err() {
                            break;
                        }
                    }
                    Some(ShellInput::Resize(cols, rows)) => {
                        let _ = writer.window_change(cols, rows, 0, 0).await;
                    }
                    Some(ShellInput::Close) | None => {
                        user_closed = true;
                        let _ = writer.close().await;
                        break;
                    }
                }
            }
        }
        let tail = metadata.consume(&[]);
        if !tail.is_empty() {
            self.emit(SshEvent::Data(tail)).await;
        }
        if exit_code.is_none() && !user_closed {
            exit_code = Some(255);
            if message.is_empty() {
                message = format!("Connection to {} closed.", self.options.host);
            }
        }
        self.session.shutdown().await;
        self.emit(SshEvent::Closed {
            code: exit_code,
            message,
        })
        .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_port_validation_matches_js() {
        let err = SshConnectOptions::from_body(&json!({"host": "10.0.0.1:22"})).unwrap_err();
        assert_eq!(err.details.unwrap()["legacyCode"], "INVALID_SSH_HOST");
        assert!(SshConnectOptions::from_body(&json!({"host": "user@h"})).is_err());
        assert!(SshConnectOptions::from_body(&json!({"host": "fe80::1"})).is_ok());
        let err = SshConnectOptions::from_body(&json!({"host": "h", "port": 0})).unwrap_err();
        assert_eq!(
            err.message,
            "SSH port must be an integer between 1 and 65535."
        );
        assert!(SshConnectOptions::from_body(&json!({"host": "h", "port": "22.5"})).is_err());
        let o = SshConnectOptions::from_body(&json!({"host": "h", "port": ""})).unwrap();
        assert_eq!(o.port, 22);
        assert_eq!(o.command, DEFAULT_LOGIN_COMMAND);
        assert_eq!(o.host_key_policy, HostKeyPolicy::AcceptNew);
        assert_eq!(o.timeout, Duration::from_secs(30));
        assert!(o.uses_pty());
        let o = SshConnectOptions::from_body(&json!({
            "host": "h", "port": 2222, "strictHostKeyChecking": "false", "promptLogin": true,
            "password": "pw", "keyFile": "/k", "command": "uptime"
        }))
        .unwrap();
        assert_eq!(o.host_key_policy, HostKeyPolicy::Off);
        assert!(o.prompt_login);
        assert_eq!(o.password.as_deref(), Some("pw"));
        assert_eq!(o.key_file, Some(PathBuf::from("/k")));
        assert!(!o.uses_pty());
    }

    #[test]
    fn metadata_is_stripped_across_chunks() {
        let mut meta = ShellMetadata::new("abc");
        let seq = b"\x1b]777;probex-shell=abc:4242\x07";
        let mut shown = meta.consume(b"hello ");
        shown.extend(meta.consume(&seq[..10]));
        assert!(meta.pid.is_none());
        shown.extend(meta.consume(&seq[10..]));
        shown.extend(meta.consume(b"$ "));
        assert_eq!(shown, b"hello $ ");
        assert_eq!(meta.pid, Some(4242));
    }

    #[test]
    fn metadata_passes_unrelated_escape_sequences() {
        let mut meta = ShellMetadata::new("abc");
        assert_eq!(
            meta.consume(b"\x1b[0m\x1b]0;title\x07x"),
            b"\x1b[0m\x1b]0;title\x07x"
        );
        let mut shown = meta.consume(b"a\x1b]7");
        shown.extend(meta.consume(b"77;other\x07"));
        assert_eq!(shown, b"a\x1b]777;other\x07");
        let mut meta = ShellMetadata::new("abc");
        assert_eq!(meta.consume(b"\x1b]777;probex-shell=abc:0\x07z"), b"z");
        assert_eq!(meta.pid, None);
    }

    #[test]
    fn remote_command_prefixes_marker_only_for_login_shell() {
        let cmd = remote_command(DEFAULT_LOGIN_COMMAND, "m1");
        assert_eq!(
            cmd,
            "printf '\\033]777;probex-shell=m1:%s\\007' \"$$\"; exec \"${SHELL:-/bin/sh}\" -l"
        );
        assert_eq!(remote_command("top", "m1"), "top");
    }
}
