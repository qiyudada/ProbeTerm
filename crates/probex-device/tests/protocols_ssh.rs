//! SSH session tests against an in-process russh server: password auth, the
//! terminal password prompt, `login as:`, known_hosts accept-new/mismatch,
//! PTY shell with the PID marker, follow-terminal-folder and exec.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use probex_device::protocols::ssh::{self, HostKeyPolicy, SshConnectOptions, SshEvent};
use probex_domain::ErrorCode;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const USER: &str = "probe";
const PASSWORD: &str = "secret";
const SHELL_PID: &str = "4321";

#[derive(Default)]
struct TestHandler {
    interactive: std::collections::HashSet<ChannelId>,
}

impl russh::server::Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == USER && password == PASSWORD {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        session.channel_success(channel)?;
        if let Some(rest) = command.split("probex-shell=").nth(1) {
            let marker = rest.split(':').next().unwrap_or_default();
            let sequence = format!("motd\r\n\x1b]777;probex-shell={marker}:{SHELL_PID}\x07$ ");
            let (first, second) = sequence.as_bytes().split_at(14);
            session.data(channel, first.to_vec())?;
            session.data(channel, second.to_vec())?;
            self.interactive.insert(channel);
            return Ok(());
        }
        let (stdout, stderr, code) = match command.as_str() {
            "echo-test" => ("hello\n".to_string(), "warn\n".to_string(), 0),
            c if c == format!("readlink /proc/{SHELL_PID}/cwd") => {
                ("/srv/work\n".into(), String::new(), 0)
            }
            c if c.starts_with("readlink /proc/") => (
                String::new(),
                "readlink: No such file or directory\n".into(),
                1,
            ),
            _ => (String::new(), "sh: not found\n".into(), 127),
        };
        if !stdout.is_empty() {
            session.data(channel, stdout.into_bytes())?;
        }
        if !stderr.is_empty() {
            session.extended_data(channel, 1, stderr.into_bytes())?;
        }
        session.exit_status_request(channel, code)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !self.interactive.contains(&channel) {
            return Ok(());
        }
        if data == b"exit\r" {
            session.exit_status_request(channel, 3)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        session.data(channel, data.to_vec())?;
        Ok(())
    }
}

fn server_key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

async fn start_server(seed: u8) -> u16 {
    let config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::from_millis(5),
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods: MethodSet::from(&[MethodKind::Password, MethodKind::PublicKey][..]),
        keys: vec![server_key(seed)],
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(session) =
                    russh::server::run_stream(config, stream, TestHandler::default()).await
                {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("probex-ssh-")
        .tempdir_in(root)
        .unwrap()
}

fn options(port: u16, known_hosts: &Path) -> SshConnectOptions {
    SshConnectOptions {
        host: "127.0.0.1".into(),
        port,
        username: USER.into(),
        timeout: Duration::from_secs(5),
        known_hosts_path: Some(known_hosts.to_path_buf()),
        identity_files: Some(Vec::new()),
        use_agent: false,
        ..Default::default()
    }
}

async fn next_event(events: &mut mpsc::Receiver<SshEvent>) -> SshEvent {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("event timeout")
        .expect("event stream ended")
}

/// Collects terminal output until `needle` shows up.
async fn read_until(events: &mut mpsc::Receiver<SshEvent>, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        match next_event(events).await {
            SshEvent::Data(data) => text.push_str(&String::from_utf8_lossy(&data)),
            SshEvent::Closed { code, message } => {
                panic!("closed early ({code:?}) {message}: {text}")
            }
            _ => {}
        }
    }
    text
}

async fn wait_ready(events: &mut mpsc::Receiver<SshEvent>) -> String {
    let mut text = String::new();
    loop {
        match next_event(events).await {
            SshEvent::Ready => return text,
            SshEvent::Data(data) => text.push_str(&String::from_utf8_lossy(&data)),
            SshEvent::Closed { code, message } => panic!("closed ({code:?}): {message}"),
            SshEvent::Stderr(_) => {}
        }
    }
}

#[tokio::test]
async fn password_session_shell_cwd_exec_and_close() {
    let port = start_server(1).await;
    let dir = scratch();
    let known_hosts = dir.path().join("known_hosts");
    let mut opts = options(port, &known_hosts);
    opts.password = Some(PASSWORD.into());

    let (session, mut events) = ssh::connect(opts).await.unwrap();
    wait_ready(&mut events).await;
    assert!(session.file_transfer_ready());
    let banner = read_until(&mut events, "$ ").await;
    assert_eq!(banner, "motd\r\n$ ", "marker must be stripped");
    assert!(std::fs::read_to_string(&known_hosts)
        .unwrap()
        .starts_with(&format!("[127.0.0.1]:{port} ssh-ed25519 ")));

    session.write(b"ls\r").unwrap();
    assert_eq!(read_until(&mut events, "ls\r").await, "ls\r");
    session.resize(100, 40).unwrap();

    assert_eq!(session.shell_pid(), Some(4321));
    assert_eq!(session.cwd().await.unwrap(), "/srv/work");

    let output = session.exec("echo-test").await.unwrap();
    assert_eq!(output.stdout_text(), "hello\n");
    assert_eq!(output.stderr_text(), "warn\n");
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(session.exec("nope").await.unwrap().exit_code, Some(127));

    session.write(b"exit\r").unwrap();
    loop {
        if let SshEvent::Closed { code, .. } = next_event(&mut events).await {
            assert_eq!(code, Some(3));
            break;
        }
    }
    assert!(!session.is_connected());
    assert_eq!(
        session.cwd().await.unwrap_err().code,
        ErrorCode::SessionNotConnected
    );
    assert_eq!(
        session.write(b"x").unwrap_err().code,
        ErrorCode::SessionNotConnected
    );
}

#[tokio::test]
async fn wrong_password_is_auth_failed() {
    let port = start_server(2).await;
    let dir = scratch();
    let mut opts = options(port, &dir.path().join("known_hosts"));
    opts.password = Some("wrong".into());
    let err = ssh::connect(opts).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::AuthFailed);
    assert!(
        err.message
            .starts_with("probe@127.0.0.1: Permission denied ("),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn terminal_password_prompt_retries_then_succeeds() {
    let port = start_server(3).await;
    let dir = scratch();
    let (session, mut events) = ssh::connect(options(port, &dir.path().join("known_hosts")))
        .await
        .unwrap();
    let prompt = read_until(&mut events, "'s password: ").await;
    assert_eq!(prompt, "probe@127.0.0.1's password: ");
    session.write(b"wro").unwrap();
    session.write(b"ngx\x7f\r").unwrap();
    let retry = read_until(&mut events, "'s password: ").await;
    assert!(
        retry.contains("Permission denied, please try again."),
        "{retry}"
    );
    assert!(!retry.contains("wrong"), "password must not be echoed");
    session.write(b"secret\n").unwrap();
    wait_ready(&mut events).await;
    assert_eq!(session.password().as_deref(), Some(PASSWORD));
    session.close().await;
    loop {
        if let SshEvent::Closed { code, .. } = next_event(&mut events).await {
            assert_eq!(code, None);
            break;
        }
    }
}

#[tokio::test]
async fn prompt_failures_close_with_255() {
    let port = start_server(4).await;
    let dir = scratch();
    let (session, mut events) = ssh::connect(options(port, &dir.path().join("known_hosts")))
        .await
        .unwrap();
    for _ in 0..3 {
        read_until(&mut events, "'s password: ").await;
        session.write(b"bad\r").unwrap();
    }
    loop {
        if let SshEvent::Closed { code, message } = next_event(&mut events).await {
            assert_eq!(code, Some(255));
            assert!(message.contains("Permission denied"), "{message}");
            break;
        }
    }
}

#[tokio::test]
async fn login_as_prompt_collects_username() {
    let port = start_server(5).await;
    let dir = scratch();
    let mut opts = options(port, &dir.path().join("known_hosts"));
    opts.username = String::new();
    opts.prompt_login = true;
    opts.password = Some(PASSWORD.into());
    let (session, mut events) = ssh::connect(opts).await.unwrap();
    assert_eq!(read_until(&mut events, "login as: ").await, "login as: ");
    session.write(b"\r").unwrap();
    read_until(&mut events, "login as: ").await;
    session.write(b"probe\r").unwrap();
    let echoed = read_until(&mut events, "$ ").await;
    assert!(echoed.starts_with("probe"), "{echoed}");
    assert_eq!(session.username(), USER);
    session.close().await;
}

#[tokio::test]
async fn changed_host_key_is_rejected_and_off_policy_ignores_it() {
    let port = start_server(6).await;
    let dir = scratch();
    let known_hosts = dir.path().join("known_hosts");
    let other = server_key(99).public_key().to_openssh().unwrap();
    std::fs::write(&known_hosts, format!("[127.0.0.1]:{port} {other}\n")).unwrap();
    let mut opts = options(port, &known_hosts);
    opts.password = Some(PASSWORD.into());

    let err = ssh::connect(opts.clone()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::HostKeyMismatch);
    assert_eq!(err.details.as_ref().unwrap()["reason"], "changed");

    opts.host_key_policy = HostKeyPolicy::Off;
    let (session, mut events) = ssh::connect(opts.clone()).await.unwrap();
    wait_ready(&mut events).await;
    session.close().await;

    opts.host_key_policy = HostKeyPolicy::Strict;
    opts.known_hosts_path = Some(dir.path().join("empty_known_hosts"));
    let err = ssh::connect(opts).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::HostKeyMismatch);
}

#[tokio::test]
async fn untracked_command_has_no_cwd_and_refused_connection_is_io() {
    let port = start_server(7).await;
    let dir = scratch();
    let mut opts = options(port, &dir.path().join("known_hosts"));
    opts.password = Some(PASSWORD.into());
    opts.command = "echo-test".into();
    let (session, mut events) = ssh::connect(opts).await.unwrap();
    wait_ready(&mut events).await;
    let err = session.cwd().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Unsupported);
    assert!(err
        .message
        .starts_with("Terminal folder tracking is unavailable"));
    let mut stderr = String::new();
    loop {
        match next_event(&mut events).await {
            SshEvent::Stderr(text) => stderr.push_str(&text),
            SshEvent::Closed { code, .. } => {
                assert_eq!(code, Some(0));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(stderr, "warn\n");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);
    let err = ssh::connect(options(closed_port, &dir.path().join("kh2")))
        .await
        .unwrap_err();
    assert!(
        matches!(err.code, ErrorCode::Io | ErrorCode::Timeout),
        "{err:?}"
    );
}
