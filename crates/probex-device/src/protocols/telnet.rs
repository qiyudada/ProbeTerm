//! Telnet over a tokio `TcpStream` with basic IAC option negotiation (the
//! `telnetlib` behaviour the Python engine relied on), exposed as a session
//! handle like SSH: events + `write` + `close`.
//!
//! Login automation follows `TelnetEngine.run`: wait for the login prompt and
//! send the username, wait for the password prompt and send the password, wait
//! for the shell prompt and send the command. Each wait gives up after the
//! timeout and proceeds anyway, as `read_until(..., timeout)` did.

use std::time::Duration;

use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::common::{body_number, optional_string, required_string, SessionEvent};

pub const IAC: u8 = 255;
pub const DONT: u8 = 254;
pub const DO: u8 = 253;
pub const WONT: u8 = 252;
pub const WILL: u8 = 251;
pub const SB: u8 = 250;
pub const SE: u8 = 240;
pub const OPT_ECHO: u8 = 1;
pub const OPT_SGA: u8 = 3;

/// Events emitted by a telnet session.
pub type TelnetEvent = SessionEvent;

/// Incremental telnet protocol decoder. Produces application data and the
/// negotiation replies to send back.
#[derive(Debug, Default)]
pub struct TelnetCodec {
    state: CodecState,
    /// Accept the server's WILL ECHO / WILL SGA (interactive terminals);
    /// otherwise every option is refused, like `telnetlib`.
    pub accept_server_echo: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CodecState {
    #[default]
    Data,
    Iac,
    Option(u8),
    Sub,
    SubIac,
}

impl TelnetCodec {
    pub fn new(accept_server_echo: bool) -> Self {
        Self {
            state: CodecState::Data,
            accept_server_echo,
        }
    }

    /// Decodes `input`, appending payload to `data` and replies to `replies`.
    pub fn feed(&mut self, input: &[u8], data: &mut Vec<u8>, replies: &mut Vec<u8>) {
        for &byte in input {
            self.state = match self.state {
                CodecState::Data => match byte {
                    IAC => CodecState::Iac,
                    // telnetlib drops NUL and XON from the data stream.
                    0x00 | 0x11 => CodecState::Data,
                    _ => {
                        data.push(byte);
                        CodecState::Data
                    }
                },
                CodecState::Iac => match byte {
                    IAC => {
                        data.push(IAC);
                        CodecState::Data
                    }
                    DO | DONT | WILL | WONT => CodecState::Option(byte),
                    SB => CodecState::Sub,
                    _ => CodecState::Data,
                },
                CodecState::Option(command) => {
                    self.reply(command, byte, replies);
                    CodecState::Data
                }
                CodecState::Sub => match byte {
                    IAC => CodecState::SubIac,
                    _ => CodecState::Sub,
                },
                CodecState::SubIac => match byte {
                    SE => CodecState::Data,
                    _ => CodecState::Sub,
                },
            };
        }
    }

    fn reply(&self, command: u8, option: u8, replies: &mut Vec<u8>) {
        match command {
            DO => replies.extend_from_slice(&[IAC, WONT, option]),
            WILL => {
                let accept = self.accept_server_echo && (option == OPT_ECHO || option == OPT_SGA);
                replies.extend_from_slice(&[IAC, if accept { DO } else { DONT }, option]);
            }
            // Already in the requested (disabled) state: no reply, which avoids
            // negotiation loops.
            _ => {}
        }
    }
}

/// Doubles IAC bytes in outgoing data.
pub fn escape_outgoing(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for &byte in data {
        out.push(byte);
        if byte == IAC {
            out.push(IAC);
        }
    }
    out
}

/// `_strip_telnet_output`: drop the echoed command and the trailing prompt.
pub fn strip_telnet_output(text: &str, command: &str, prompt: &str) -> String {
    let mut cleaned = text.replace('\r', "");
    if let Some(rest) = cleaned.strip_prefix(command) {
        cleaned = rest.trim_start_matches('\n').to_string();
    }
    let prompt_trimmed = prompt.trim();
    if !prompt_trimmed.is_empty() && cleaned.trim_end().ends_with(prompt_trimmed) {
        let trimmed = cleaned.trim_end();
        cleaned = trimmed[..trimmed.len() - prompt_trimmed.len()]
            .trim_end()
            .to_string();
        cleaned.push('\n');
    }
    cleaned
}

/// `/api/telnet/connect` options.
#[derive(Debug, Clone, PartialEq)]
pub struct TelnetConnectOptions {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub command: Option<String>,
    pub prompt: String,
    pub login_prompt: String,
    pub password_prompt: String,
    pub timeout: Duration,
}

impl Default for TelnetConnectOptions {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 23,
            username: None,
            password: None,
            command: None,
            prompt: "# ".into(),
            login_prompt: "login: ".into(),
            password_prompt: "Password: ".into(),
            timeout: Duration::from_secs(30),
        }
    }
}

impl TelnetConnectOptions {
    /// Reads the `/api/telnet/connect` body (`host`, `command` required as before).
    pub fn from_body(body: &Value) -> Result<Self> {
        let host = required_string(body, "host")?;
        let command = required_string(body, "command")?;
        let defaults = Self::default();
        Ok(Self {
            host,
            port: body_number(body, "port")
                .filter(|p| *p >= 1.0 && *p <= 65535.0)
                .map(|p| p as u16)
                .unwrap_or(23),
            username: optional_string(body, "username"),
            password: body
                .get("password")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            command: Some(command),
            prompt: optional_string(body, "prompt").unwrap_or(defaults.prompt),
            login_prompt: optional_string(body, "loginPrompt").unwrap_or(defaults.login_prompt),
            password_prompt: optional_string(body, "passwordPrompt")
                .unwrap_or(defaults.password_prompt),
            timeout: body_number(body, "timeout")
                .filter(|t| *t > 0.0)
                .map(Duration::from_secs_f64)
                .unwrap_or(defaults.timeout),
        })
    }
}

enum Input {
    Data(Vec<u8>),
    Close,
}

/// Handle to a running telnet session. Cheap to clone.
#[derive(Debug, Clone)]
pub struct TelnetSession {
    input: mpsc::UnboundedSender<Input>,
    pub host: String,
    pub port: u16,
}

impl TelnetSession {
    /// Sends user input (IAC is escaped).
    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.input.send(Input::Data(data.to_vec())).map_err(|_| {
            ProbeXError::new(
                ErrorCode::SessionNotConnected,
                format!("Telnet session {}:{} is not writable", self.host, self.port),
            )
        })
    }

    /// Closes the connection; a `Closed` event follows.
    pub fn close(&self) {
        let _ = self.input.send(Input::Close);
    }

    pub fn is_closed(&self) -> bool {
        self.input.is_closed()
    }
}

/// Connects and starts the session task.
pub async fn connect(
    options: TelnetConnectOptions,
) -> Result<(TelnetSession, mpsc::Receiver<TelnetEvent>)> {
    let address = (options.host.as_str(), options.port);
    let stream = match tokio::time::timeout(options.timeout, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            return Err(ProbeXError::new(
                ErrorCode::Io,
                format!(
                    "Unable to connect to telnet://{}:{}: {err}",
                    options.host, options.port
                ),
            ))
        }
        Err(_) => {
            return Err(ProbeXError::new(
                ErrorCode::Timeout,
                format!(
                    "Unable to connect to telnet://{}:{}: timed out",
                    options.host, options.port
                ),
            ))
        }
    };
    let _ = stream.set_nodelay(true);
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::channel(256);
    let session = TelnetSession {
        input: input_tx,
        host: options.host.clone(),
        port: options.port,
    };
    tokio::spawn(run_session(stream, options, input_rx, event_tx));
    Ok((session, event_rx))
}

struct LoginStep {
    wait_for: String,
    send: Vec<u8>,
}

fn login_steps(options: &TelnetConnectOptions) -> Vec<LoginStep> {
    let mut steps = Vec::new();
    if let Some(user) = &options.username {
        steps.push(LoginStep {
            wait_for: options.login_prompt.clone(),
            send: format!("{user}\n").into_bytes(),
        });
    }
    if let Some(password) = &options.password {
        steps.push(LoginStep {
            wait_for: options.password_prompt.clone(),
            send: format!("{password}\n").into_bytes(),
        });
    }
    if let Some(command) = &options.command {
        steps.push(LoginStep {
            wait_for: options.prompt.clone(),
            send: format!("{command}\n").into_bytes(),
        });
    }
    steps
}

async fn run_session(
    stream: TcpStream,
    options: TelnetConnectOptions,
    mut input: mpsc::UnboundedReceiver<Input>,
    events: mpsc::Sender<TelnetEvent>,
) {
    let (mut reader, mut writer) = stream.into_split();
    let mut codec = TelnetCodec::new(true);
    let mut steps = login_steps(&options).into_iter();
    let mut step = steps.next();
    let mut watch = String::new();
    let mut step_deadline = tokio::time::Instant::now() + options.timeout;
    let mut buf = vec![0u8; 8192];
    let _ = events.send(SessionEvent::Ready).await;

    let (code, message) = loop {
        let sleep = tokio::time::sleep_until(step_deadline);
        tokio::select! {
            read = reader.read(&mut buf) => {
                let n = match read {
                    Ok(0) => break (Some(0), "Connection closed by foreign host.".to_string()),
                    Ok(n) => n,
                    Err(err) => break (Some(1), format!("Telnet connection failed: {err}")),
                };
                let mut data = Vec::new();
                let mut replies = Vec::new();
                codec.feed(&buf[..n], &mut data, &mut replies);
                if !replies.is_empty() && writer.write_all(&replies).await.is_err() {
                    break (Some(1), "Telnet connection lost".to_string());
                }
                if data.is_empty() {
                    continue;
                }
                if step.is_some() {
                    watch.push_str(&String::from_utf8_lossy(&data));
                }
                if events.send(SessionEvent::Data(data)).await.is_err() {
                    break (None, "event receiver dropped".to_string());
                }
                while let Some(current) = &step {
                    if current.wait_for.is_empty() || watch.contains(&current.wait_for) {
                        if let Some(index) = watch.find(&current.wait_for) {
                            watch.drain(..index + current.wait_for.len());
                        }
                        if writer.write_all(&escape_outgoing(&current.send)).await.is_err() {
                            break;
                        }
                        step = steps.next();
                        step_deadline = tokio::time::Instant::now() + options.timeout;
                    } else {
                        break;
                    }
                }
                if step.is_none() {
                    watch.clear();
                }
            }
            _ = sleep, if step.is_some() => {
                if let Some(current) = step.take() {
                    let _ = writer.write_all(&escape_outgoing(&current.send)).await;
                }
                watch.clear();
                step = steps.next();
                step_deadline = tokio::time::Instant::now() + options.timeout;
            }
            message = input.recv() => match message {
                Some(Input::Data(data)) => {
                    if writer.write_all(&escape_outgoing(&data)).await.is_err() {
                        break (Some(1), "Telnet connection lost".to_string());
                    }
                }
                Some(Input::Close) | None => {
                    let _ = writer.shutdown().await;
                    break (Some(0), String::new());
                }
            }
        }
    };
    let _ = events.send(SessionEvent::Closed { code, message }).await;
}

/// One-shot `TelnetEngine.run(command)`: log in, run, return cleaned output.
pub async fn run_command(options: TelnetConnectOptions) -> Result<String> {
    let command = options.command.clone().unwrap_or_default();
    let prompt = options.prompt.clone();
    let timeout = options.timeout;
    let (session, mut events) = connect(options).await?;
    let mut text = String::new();
    let mut after_command: Option<usize> = None;
    let deadline = tokio::time::Instant::now() + timeout * 4;
    loop {
        let event = match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(_) => {
                session.close();
                break;
            }
        };
        match event {
            SessionEvent::Data(data) => {
                text.push_str(&String::from_utf8_lossy(&data));
                if after_command.is_none() {
                    if let Some(index) = text.rfind(&prompt) {
                        after_command = Some(index + prompt.len());
                        continue;
                    }
                }
                if let Some(start) = after_command {
                    if text.len() > start && text[start..].contains(&prompt) {
                        session.close();
                        let end = start + text[start..].find(&prompt).unwrap_or(0) + prompt.len();
                        return Ok(strip_telnet_output(&text[start..end], &command, &prompt));
                    }
                }
            }
            SessionEvent::Closed { .. } => break,
            _ => {}
        }
    }
    let start = after_command.unwrap_or(0).min(text.len());
    Ok(strip_telnet_output(&text[start..], &command, &prompt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_refuses_options_and_unescapes_iac() {
        let mut codec = TelnetCodec::new(false);
        let mut data = Vec::new();
        let mut replies = Vec::new();
        codec.feed(
            &[b'a', IAC, DO, 24, IAC, WILL, OPT_ECHO, IAC, IAC, 0, b'b'],
            &mut data,
            &mut replies,
        );
        assert_eq!(data, vec![b'a', IAC, b'b']);
        assert_eq!(replies, vec![IAC, WONT, 24, IAC, DONT, OPT_ECHO]);
    }

    #[test]
    fn codec_handles_split_sequences_and_subnegotiation() {
        let mut codec = TelnetCodec::new(true);
        let mut data = Vec::new();
        let mut replies = Vec::new();
        codec.feed(&[IAC], &mut data, &mut replies);
        codec.feed(&[WILL], &mut data, &mut replies);
        codec.feed(
            &[OPT_ECHO, IAC, SB, 24, 1, IAC, SE, b'x'],
            &mut data,
            &mut replies,
        );
        assert_eq!(data, b"x");
        assert_eq!(replies, vec![IAC, DO, OPT_ECHO]);
    }

    #[test]
    fn strip_telnet_output_removes_echo_and_prompt() {
        let text = "uname -a\r\nLinux box\r\nroot@box:~# ";
        assert_eq!(
            strip_telnet_output(text, "uname -a", "# "),
            "Linux box\nroot@box:~\n"
        );
        assert_eq!(strip_telnet_output("ls\nfile\n# ", "ls", "# "), "file\n");
        assert_eq!(
            strip_telnet_output("ifconfig\r\neth0 up\r\n# ", "ifconfig", "# "),
            "eth0 up\n"
        );
    }

    #[test]
    fn escape_doubles_iac() {
        assert_eq!(escape_outgoing(&[1, IAC, 2]), vec![1, IAC, IAC, 2]);
    }

    #[test]
    fn options_from_body_require_command() {
        assert!(TelnetConnectOptions::from_body(&serde_json::json!({"host": "h"})).is_err());
        let o = TelnetConnectOptions::from_body(
            &serde_json::json!({"host": "h", "command": "ls", "port": 2323, "loginPrompt": "user:"}),
        )
        .unwrap();
        assert_eq!(o.port, 2323);
        assert_eq!(o.login_prompt, "user:");
        assert_eq!(o.prompt, "# ");
    }
}
