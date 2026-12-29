//! Shared fixtures: a fake desktop app (HTTP), a fake serial port, scratch dirs.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use probex_domain::ProbeXError;
use probex_mcp::serial::{ReadOutcome, SerialConfig, SerialConn, SerialConnector};
use probex_mcp::{McpServer, SessionRouting};
use serde_json::{json, Map, Value};

/// A scratch directory under the cargo target dir (never the system temp dir).
pub fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("mcp")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
}

/// What the fake app saw for one request.
#[derive(Debug, Clone)]
pub struct Posted {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
}

struct AppState {
    posted: Vec<Posted>,
    status: u16,
    reply: String,
    delay: Duration,
}

/// Stands in for the desktop app: records what was posted, replies with what it is told.
#[derive(Clone)]
pub struct FakeApp {
    pub addr: SocketAddr,
    state: Arc<Mutex<AppState>>,
}

impl FakeApp {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(AppState {
            posted: Vec::new(),
            status: 200,
            reply: "{}".into(),
            delay: Duration::ZERO,
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let shared = shared.clone();
                std::thread::spawn(move || serve(stream, shared));
            }
        });
        Self { addr, state }
    }

    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn reply(&self, payload: Value) {
        let mut state = self.state.lock().unwrap();
        state.status = 200;
        state.reply = payload.to_string();
    }

    pub fn reply_raw(&self, status: u16, body: &str) {
        let mut state = self.state.lock().unwrap();
        state.status = status;
        state.reply = body.to_string();
    }

    pub fn delay(&self, delay: Duration) {
        self.state.lock().unwrap().delay = delay;
    }

    pub fn posted(&self) -> Vec<Posted> {
        self.state.lock().unwrap().posted.clone()
    }
}

fn serve(stream: TcpStream, state: Arc<Mutex<AppState>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.insert(key.trim().to_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    let (status, reply, delay) = {
        let mut state = state.lock().unwrap();
        state.posted.push(Posted {
            method,
            path,
            headers,
            body,
        });
        (state.status, state.reply.clone(), state.delay)
    };
    std::thread::sleep(delay);
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = stream.flush();
}

/// The routing the Python tests used: one session on /dev/ttyUSB0 @ 921600.
pub fn routing(app: &FakeApp) -> SessionRouting {
    SessionRouting {
        endpoint: app.endpoint(),
        session_id: "sess_abc".into(),
        token: "tok_secret".into(),
        agent_id: "agt_1".into(),
        port: "/dev/ttyUSB0".into(),
        baudrate: Some(921600),
        timeout_s: 5.0,
        targets: Vec::new(),
        memory_access: false,
        memory_board_ids: Vec::new(),
        memory_file_access: false,
    }
}

/// A server whose captures and workspace live in `dir`.
pub fn server(routing: Option<SessionRouting>, dir: &std::path::Path) -> McpServer {
    McpServer::new(routing)
        .unwrap()
        .with_capture_dir(dir.join("captures"))
        .with_workspace_dir(dir.join("workspace"))
}

/// Feeds fixed chunks, then reports the port closed.
#[derive(Default, Clone)]
pub struct FakeSerial {
    pub chunks: Arc<Mutex<VecDeque<ReadOutcome>>>,
    pub opened: Arc<Mutex<Vec<SerialConfig>>>,
    pub written: Arc<Mutex<Vec<u8>>>,
}

impl FakeSerial {
    pub fn with(chunks: Vec<ReadOutcome>) -> Arc<Self> {
        let fake = Self::default();
        *fake.chunks.lock().unwrap() = chunks.into();
        Arc::new(fake)
    }

    pub fn bytes(data: &[u8]) -> Arc<Self> {
        Self::with(vec![ReadOutcome::Data(data.to_vec())])
    }
}

struct FakeConn(FakeSerial);

impl SerialConnector for FakeSerial {
    fn open(&self, config: &SerialConfig) -> Result<Box<dyn SerialConn>, ProbeXError> {
        self.opened.lock().unwrap().push(config.clone());
        Ok(Box::new(FakeConn(self.clone())))
    }
}

impl SerialConn for FakeConn {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ProbeXError> {
        self.0.written.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn read(&mut self, _timeout: Duration) -> ReadOutcome {
        self.0
            .chunks
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ReadOutcome::Closed)
    }

    fn close(&mut self) {}
}

pub fn request(method: &str, params: Option<Value>, id: i64) -> Value {
    let mut payload = json!({"jsonrpc": "2.0", "id": id, "method": method});
    if let Some(params) = params {
        payload["params"] = params;
    }
    payload
}

pub fn call(server: &McpServer, name: &str, arguments: Value) -> Value {
    let response = server
        .handle_request(&request(
            "tools/call",
            Some(json!({"name": name, "arguments": arguments})),
            1,
        ))
        .unwrap();
    response["result"].clone()
}

pub fn call_ok(server: &McpServer, name: &str, arguments: Value) -> Value {
    let result = call(server, name, arguments);
    let text = result["content"][0]["text"].as_str().unwrap().to_string();
    assert_eq!(result["isError"], json!(false), "{text}");
    serde_json::from_str(&text).unwrap()
}

pub fn call_text(server: &McpServer, name: &str, arguments: Value) -> String {
    let result = call(server, name, arguments);
    assert_eq!(result["isError"], json!(false));
    result["content"][0]["text"].as_str().unwrap().to_string()
}

pub fn call_err(server: &McpServer, name: &str, arguments: Value) -> String {
    let result = call(server, name, arguments);
    assert_eq!(result["isError"], json!(true), "{result}");
    result["content"][0]["text"].as_str().unwrap().to_string()
}

pub fn tools_by_name(server: &McpServer) -> Map<String, Value> {
    let response = server
        .handle_request(&request("tools/list", None, 1))
        .unwrap();
    response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| (tool["name"].as_str().unwrap().to_string(), tool.clone()))
        .collect()
}

/// `[10:00:00.000] modem boot`, 30 × retry, then a kernel panic.
pub fn module_log(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("module.log");
    let mut text = String::from("[10:00:00.000] modem boot\n");
    for _ in 0..30 {
        text.push_str("[10:00:01.000] retry\n");
    }
    text.push_str("[10:00:20.000] kernel panic - not syncing\n");
    std::fs::write(&path, text).unwrap();
    path
}
