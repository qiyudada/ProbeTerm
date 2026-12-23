//! The MCP server: JSON-RPC dispatch and the tool handlers.

use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use probex_analysis::observe::{
    parse_observe_config, parse_observe_value, report_to_dict, ObserveConfig, ObserveEngine,
    VerifyRunner,
};
use probex_analysis::patterns::FailureMatcher;
use probex_analysis::provenance::DEFAULT_GAP_THRESHOLD_S;
use probex_analysis::provenance::{
    CaptureData, Provenance as AnalysisProvenance, RawLine as AnalysisLine,
};
use probex_analysis::purity::{
    build_digest, grep_lines, slice_around, DigestOptions, SliceOptions, DEFAULT_CONTEXT_LINES,
    DEFAULT_LEVEL, DEFAULT_MAX_EVENTS,
};
use probex_analysis::skill_kb::SkillKnowledgeBase;
use probex_analysis::util::py_truthy;
use probex_analysis::LogRecord;
use probex_device::usb::UsbTree;
use probex_domain::{ErrorCode, ProbeXError};
use probex_storage::capture::{decode_raw, CreateOptions};
use probex_storage::provenance::parse_iso;
use probex_storage::{
    AppPaths, Capture, CaptureSource, CaptureStore, Provenance as StoredProvenance,
};
use serde_json::{json, Map, Value};

use crate::pyargs::{
    dumps_line, dumps_pretty, flag, float_or, get, int_or, opt_float, opt_int, py_int, py_str,
    require, truthy_str, Args, ToolError, ToolResult,
};
use crate::routing::{check_target, RoutedClient, SessionRouting, SessionTarget};
use crate::serial::{
    collect, compile_until, read_for, CollectOptions, CollectResult, SerialConfig, SerialConn,
    SerialConnector, SystemSerial, DEFAULT_UNTIL_TIMEOUT_S, STOP_DURATION, STOP_ERROR,
    STOP_MAX_BYTES, STOP_PORT_CLOSED, STOP_UNTIL_PATTERN, STOP_UNTIL_TIMEOUT,
};
use crate::tools::tool_definitions;
use crate::verify::PythonVerifyRunner;

pub const SERVER_NAME: &str = "probeterm";
pub const SERVER_VERSION: &str = probex_domain::APP_VERSION;
pub const JSONRPC_VERSION: &str = "2.0";
/// Protocol revisions this server speaks, newest first. A client asking for
/// one of these gets it echoed; anything else gets the newest.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
pub const LATEST_PROTOCOL_VERSION: &str = SUPPORTED_PROTOCOL_VERSIONS[0];

/// A one-shot command read defaults to this long when the caller says nothing.
pub const DEFAULT_RESPONSE_TIMEOUT_S: f64 = 2.0;

type UsbTreeFn = dyn Fn(bool) -> UsbTree + Send + Sync;
type PortListFn = dyn Fn() -> Result<Vec<Value>, String> + Send + Sync;

/// One MCP server instance: the mode (standalone or routed) plus everything
/// the tools reach out to. The defaults talk to real hardware and the real
/// user directories; the `with_*` builders substitute them (tests, embedders).
pub struct McpServer {
    routing: Option<SessionRouting>,
    runtime: tokio::runtime::Runtime,
    http: Option<RoutedClient>,
    store: CaptureStore,
    workspace_dir: PathBuf,
    serial: Arc<dyn SerialConnector>,
    usb_tree: Arc<UsbTreeFn>,
    list_ports: Arc<PortListFn>,
    verify_runner: Box<dyn VerifyRunner + Send + Sync>,
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("routing", &self.routing)
            .field("capture_dir", &self.store.root())
            .field("workspace_dir", &self.workspace_dir)
            .finish_non_exhaustive()
    }
}

fn system_ports() -> Result<Vec<Value>, String> {
    use probex_device::usb::serial_list::{list_available_ports, system_ports, NativePnp, PortEnv};
    let tree = probex_device::usb::collect_usb_tree(false, None);
    let ports = system_ports()?;
    let pnp = NativePnp::new();
    Ok(
        list_available_ports(&ports, true, Some(&tree), &PortEnv::system(&pnp))
            .into_iter()
            .map(Value::Object)
            .collect(),
    )
}

impl McpServer {
    /// A server for `routing` (`None` = standalone) using the process
    /// environment's capture and workspace directories.
    pub fn new(routing: Option<SessionRouting>) -> Result<Self, String> {
        let paths = AppPaths::resolve();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("cannot start async runtime: {err}"))?;
        let http = match &routing {
            Some(routing) => Some(RoutedClient::new(&runtime, routing.timeout_s)?),
            None => None,
        };
        Ok(Self {
            routing,
            runtime,
            http,
            store: CaptureStore::new(paths.capture_dir),
            workspace_dir: paths.workspace_dir,
            serial: Arc::new(SystemSerial),
            usb_tree: Arc::new(|descriptors| {
                probex_device::usb::collect_usb_tree(descriptors, None)
            }),
            list_ports: Arc::new(system_ports),
            verify_runner: Box::new(PythonVerifyRunner),
        })
    }

    /// Store captures under `dir` instead of `PROBEX_CAPTURE_DIR` / `<output>/captures`.
    pub fn with_capture_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.store = CaptureStore::new(dir.into());
        self
    }

    /// Search `dir`'s `knowledge/` and `commands/` by default in `skill_search`.
    pub fn with_workspace_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workspace_dir = dir.into();
        self
    }

    pub fn with_serial(mut self, serial: Arc<dyn SerialConnector>) -> Self {
        self.serial = serial;
        self
    }

    /// Replace the USB tree source; the flag is "include descriptors".
    pub fn with_usb_tree(
        mut self,
        build: impl Fn(bool) -> UsbTree + Send + Sync + 'static,
    ) -> Self {
        self.usb_tree = Arc::new(build);
        self
    }

    pub fn with_port_lister(
        mut self,
        list: impl Fn() -> Result<Vec<Value>, String> + Send + Sync + 'static,
    ) -> Self {
        self.list_ports = Arc::new(list);
        self
    }

    pub fn with_verify_runner(mut self, runner: Box<dyn VerifyRunner + Send + Sync>) -> Self {
        self.verify_runner = runner;
        self
    }

    pub fn routing(&self) -> Option<&SessionRouting> {
        self.routing.as_ref()
    }

    pub fn capture_store(&self) -> &CaptureStore {
        &self.store
    }

    /// `tools/list` for the active mode.
    pub fn tool_definitions(&self) -> Vec<Value> {
        tool_definitions(self.routing.as_ref())
    }

    // -----------------------------------------------------------------------
    // JSON-RPC
    // -----------------------------------------------------------------------

    /// Dispatch one JSON-RPC request; `None` for notifications.
    pub fn handle_request(&self, request: &Value) -> Option<Value> {
        let empty = Map::new();
        let request_map = request.as_object().unwrap_or(&empty);
        let method = match request_map.get("method") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => py_str(other),
        };
        let params = request_map
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let request_id = request_map.get("id").cloned().unwrap_or(Value::Null);
        let is_notification = !request_map.contains_key("id");

        match method.as_str() {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let version = requested
                    .filter(|version| SUPPORTED_PROTOCOL_VERSIONS.contains(version))
                    .unwrap_or(LATEST_PROTOCOL_VERSION);
                Some(jsonrpc_result(
                    request_id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
                    }),
                ))
            }
            "notifications/initialized" => None,
            "ping" => Some(jsonrpc_result(request_id, json!({}))),
            "tools/list" => Some(jsonrpc_result(
                request_id,
                json!({"tools": self.tool_definitions()}),
            )),
            "tools/call" => {
                let name = match params.get("name") {
                    None => String::new(),
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => py_str(other),
                };
                let arguments = params
                    .get("arguments")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let (text, is_error) = match self.call_tool(&name, &arguments) {
                    Ok(text) => (text, false),
                    Err(err) => (err.0, true),
                };
                Some(jsonrpc_result(
                    request_id,
                    json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
                ))
            }
            _ if is_notification => None,
            _ => Some(jsonrpc_error(
                request_id,
                -32601,
                &format!("Method not found: {method}"),
            )),
        }
    }

    /// Execute a tool by name and return its text result.
    pub fn call_tool(&self, name: &str, arguments: &Args) -> ToolResult<String> {
        match name {
            "serial_list_ports" => self.tool_serial_list_ports(),
            "usb_device_tree" => self.tool_usb_device_tree(arguments),
            "serial_send" => self.tool_serial_send(arguments),
            "serial_capture" => self.tool_serial_capture(arguments),
            "session_info" => self.tool_session_info(arguments),
            "serial_read" => self.tool_serial_read(arguments),
            "log_digest" => self.tool_log_digest(arguments),
            "log_slice" => self.tool_log_slice(arguments),
            "log_grep" => self.tool_log_grep(arguments),
            "observe_run" => self.tool_observe_run(arguments),
            "ssh_exec" => self.tool_ssh_exec(arguments),
            "scan_log" => self.tool_scan_log(arguments),
            "skill_search" => self.tool_skill_search(arguments),
            "serial_reset" => self.tool_serial_reset(arguments),
            "terminal_act" => self.tool_terminal_act(arguments),
            "serial_send_file" => self.tool_serial_send_file(arguments),
            "session_screen" => self.tool_session_screen(arguments),
            "session_list" => self.tool_session_list(),
            "work_memory_info" => self.tool_work_memory_info(arguments),
            "work_memory_search" => self.tool_work_memory_search(arguments),
            "work_memory_context" => self.tool_work_memory_context(arguments),
            "work_memory_day" => self.tool_work_memory_day(arguments),
            _ => Err(ToolError::new(format!("Unknown tool: {name}"))),
        }
    }

    // -----------------------------------------------------------------------
    // Routing helpers
    // -----------------------------------------------------------------------

    fn routed_post(
        &self,
        routing: &SessionRouting,
        path: &str,
        payload: &Value,
    ) -> ToolResult<Map<String, Value>> {
        let client = self
            .http
            .as_ref()
            .ok_or_else(|| ToolError::new("session routing is not configured"))?;
        client.post(&self.runtime, routing, path, payload)
    }

    fn routed_target(routing: &SessionRouting, args: &Args) -> ToolResult<SessionTarget> {
        routing.target_for(&truthy_str(args, "port"))
    }

    /// `_routed_port`: the requested open port, or the selected session's.
    fn routed_port(routing: &SessionRouting, args: &Args) -> ToolResult<String> {
        let target = Self::routed_target(routing, args)?;
        if target.port.is_empty() {
            return Err(ToolError::new(
                "会话路由模式下端口由桌面端决定，但路由配置里没有带上端口；请让用户重新发起这次 AI 调试。",
            ));
        }
        Ok(target.port)
    }

    /// `_routed_baudrate`: the asserted rate, else the session's (never the
    /// standalone 115200 default, which would refuse a 921600 session).
    fn routed_baudrate(routing: &SessionRouting, args: &Args) -> ToolResult<i64> {
        match args.get("baudrate") {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) if text.is_empty() => {}
            Some(raw) => return py_int(raw),
        }
        let target = Self::routed_target(routing, args)?;
        Ok(target.baudrate.filter(|baud| *baud != 0).unwrap_or(115_200))
    }

    // -----------------------------------------------------------------------
    // Serial tools
    // -----------------------------------------------------------------------

    fn tool_serial_list_ports(&self) -> ToolResult<String> {
        let ports = (self.list_ports)()
            .map_err(|message| ToolError::new(format!("DEVICE_ERROR: {message}")))?;
        Ok(dumps_pretty(&json!({"ports": ports})))
    }

    fn tool_usb_device_tree(&self, args: &Args) -> ToolResult<String> {
        let node_id = truthy_str(args, "node").trim().to_string();
        if !node_id.is_empty() {
            let tree = (self.usb_tree)(true);
            return match tree.find(&node_id) {
                Some(node) => Ok(dumps_pretty(&node.to_json(true))),
                None => {
                    let jump_offs: Vec<&str> = tree
                        .tty_nodes()
                        .into_iter()
                        .map(|n| n.id.as_str())
                        .collect();
                    let jump_offs = if jump_offs.is_empty() {
                        "（无）".to_string()
                    } else {
                        jump_offs.join(", ")
                    };
                    Err(ToolError::new(format!(
                        "未找到节点 {node_id}。可打开串口的节点有：{jump_offs}。不带 node 参数调用本工具可以拿到完整树和所有节点 id。"
                    )))
                }
            };
        }
        let include_descriptors = flag(args, "descriptors", false);
        let tree = (self.usb_tree)(include_descriptors);
        Ok(dumps_pretty(&tree.to_json(include_descriptors)))
    }

    fn serial_config(port: &str, baudrate: i64, args: &Args) -> ToolResult<SerialConfig> {
        let baudrate = u32::try_from(baudrate)
            .ok()
            .filter(|baud| *baud > 0)
            .ok_or_else(|| {
                ToolError::new(format!("ValueError: Not a valid baudrate: {baudrate}"))
            })?;
        Ok(SerialConfig {
            port: port.to_string(),
            baudrate,
            dtr: flag(args, "dtr", false),
            rts: flag(args, "rts", false),
        })
    }

    fn open_serial(&self, config: &SerialConfig) -> ToolResult<Box<dyn SerialConn>> {
        self.serial.open(config).map_err(ToolError::from)
    }

    fn tool_serial_send(&self, args: &Args) -> ToolResult<String> {
        let (port, baudrate) = match &self.routing {
            Some(routing) => (
                Self::routed_port(routing, args)?,
                Self::routed_baudrate(routing, args)?,
            ),
            None => (require(args, "port")?, int_or(args, "baudrate", 115_200)?),
        };
        let text = require(args, "text")?;
        let line_ending = get(args, "line_ending")
            .map(py_str)
            .unwrap_or_else(|| "crlf".into());
        let read_response = flag(args, "read_response", true);
        let response_timeout = float_or(args, "response_timeout", DEFAULT_RESPONSE_TIMEOUT_S)?;
        let hex_payload = flag(args, "hex", false);

        if let Some(routing) = &self.routing {
            return self.routed_serial_send(
                routing,
                &port,
                &text,
                baudrate,
                &line_ending,
                read_response,
                response_timeout,
                hex_payload,
            );
        }

        let payload_bytes = if hex_payload {
            parse_hex_bytes(&text)?
        } else {
            let mut bytes = text.as_bytes().to_vec();
            bytes.extend_from_slice(line_ending_bytes(&line_ending)?);
            bytes
        };
        let config = Self::serial_config(&port, baudrate, args)?;
        let mut conn = self.open_serial(&config)?;
        let outcome = conn.write(&payload_bytes).map(|written| {
            let read = read_response.then(|| read_for(conn.as_mut(), response_timeout));
            (written, read)
        });
        conn.close();
        let (written, read) = outcome?;

        let mut payload = json!({"port": port, "baudrate": baudrate, "written_bytes": written});
        if let Some(read) = read {
            payload["response"] = json!(read
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"));
            // Silence and breakage are different answers; say which one this was.
            payload["response_lines"] = json!(read.lines.len());
            payload["read_failed"] = json!(read.read_failed());
            if read.read_failed() {
                payload["error"] = json!(read.error);
                payload["hint"] = json!("The port failed while waiting for a response. The module may be gone (cable, power) -- the empty response is NOT evidence the module ignored the command.");
            }
        }
        Ok(dumps_pretty(&payload))
    }

    #[allow(clippy::too_many_arguments)]
    fn routed_serial_send(
        &self,
        routing: &SessionRouting,
        port: &str,
        text: &str,
        baudrate: i64,
        line_ending: &str,
        read_response: bool,
        response_timeout: f64,
        hex_payload: bool,
    ) -> ToolResult<String> {
        let target = routing.target_for(port)?;
        check_target(port, Some(baudrate), &target)?;

        let mut body = json!({
            "agentId": routing.agent_id,
            "port": port,
            "readResponse": read_response,
            "responseTimeoutMs": (response_timeout.max(0.1) * 1000.0) as i64,
        });
        if hex_payload {
            // Raw bytes go as hex and the app assembles them itself -- the same
            // route the human's `send-hex` takes; no line ending is appended.
            let bytes = parse_hex_bytes(text)?;
            body["hex"] = json!(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
            body["text"] = json!("");
        } else {
            body["text"] = json!(text);
            body["lineEnding"] = json!(line_ending);
        }

        let result =
            self.routed_post(routing, &routing.session_path("agent-exec", &target), &body)?;

        if result.get("denied").is_some_and(py_truthy) {
            return Err(ToolError::new(format!(
                "危险命令被人工拒绝，没有发送到设备：{text}\n{}\n换一条安全的路径继续排查，不要重复重试同一条命令。",
                truthy_or(&result, "hint", "")
            )));
        }

        // Port and baudrate come back from the app rather than from the
        // request, so the payload names the session the bytes went to.
        let port_value = truthy_value(&result, "port")
            .or_else(|| (!target.port.is_empty()).then(|| json!(target.port)))
            .unwrap_or_else(|| json!(port));
        let baud_value = truthy_value(&result, "baudrate")
            .or_else(|| target.baudrate.filter(|b| *b != 0).map(|b| json!(b)))
            .unwrap_or_else(|| json!(baudrate));
        let mut payload = json!({
            "port": port_value,
            "baudrate": baud_value,
            "written_bytes": result.get("written_bytes").cloned().unwrap_or(json!(0)),
        });
        if read_response {
            let response_text = truthy_or(&result, "response", "");
            let state = result.get("state").cloned().unwrap_or(Value::Null);
            let stopped_by = result.get("stopped_by").cloned().unwrap_or(Value::Null);
            payload["response"] = json!(response_text);
            payload["response_lines"] = json!(if response_text.is_empty() {
                0
            } else {
                response_text.split('\n').count()
            });
            payload["stopped_by"] = stopped_by.clone();
            // Most specific first: the write never landed, or it landed but
            // the link died while we waited. An empty reply from a dead link is
            // not evidence of a silent module.
            if stopped_by == json!("write_failed") {
                payload["read_failed"] = json!(true);
                payload["error"] = truthy_value(&result, "error")
                    .unwrap_or_else(|| json!("写入失败，命令没有到达设备。"));
                payload["hint"] = json!("这条命令没有发出去，设备状态未改变。");
            } else if response_text.is_empty() && !state_is_connected(&state) {
                payload["read_failed"] = json!(true);
                payload["error"] =
                    json!(format!("会话状态为 {}，链路可能已断开。", py_str(&state)));
                payload["hint"] = json!("空响应不是「模组没有回应」的证据——链路本身可能已断。请先确认会话状态，不要据此下结论。");
            } else {
                payload["read_failed"] = json!(false);
            }
        }
        Ok(dumps_pretty(&payload))
    }

    fn tool_serial_capture(&self, args: &Args) -> ToolResult<String> {
        let (port, baudrate) = match &self.routing {
            Some(routing) => (
                Self::routed_port(routing, args)?,
                Self::routed_baudrate(routing, args)?,
            ),
            None => (require(args, "port")?, int_or(args, "baudrate", 115_200)?),
        };
        let duration_s = opt_float(args, "duration_s")?;
        let until_pattern = Some(truthy_str(args, "until_pattern")).filter(|p| !p.is_empty());
        let until_timeout_s = opt_float(args, "until_timeout_s")?;
        let max_bytes = opt_int(args, "max_bytes")?;
        let level = Some(truthy_str(args, "level"))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| DEFAULT_LEVEL.to_string());
        let focus = focus_arg(args)?;

        if duration_s.is_none() && until_pattern.is_none() && max_bytes.is_none() {
            return Err(ToolError::new(
                "serial_capture needs a stop condition: pass duration_s, until_pattern or max_bytes.",
            ));
        }

        let mut options = DigestOptions::level(&level);
        options.focus = focus;

        if let Some(routing) = &self.routing {
            return self.routed_serial_capture(
                routing,
                &port,
                baudrate,
                duration_s,
                until_pattern,
                until_timeout_s,
                max_bytes,
                &options,
            );
        }

        // Validated before the port is opened, so a typo never touches the device.
        let until = until_pattern
            .as_deref()
            .map(|pattern| compile_until(pattern, flag(args, "until_is_regex", false)))
            .transpose()
            .map_err(ToolError::new)?;
        let config = Self::serial_config(&port, baudrate, args)?;
        let mut conn = self.open_serial(&config)?;
        let result = collect(
            conn.as_mut(),
            &CollectOptions {
                duration_s,
                until,
                until_timeout_s,
                max_bytes,
            },
        );
        conn.close();

        let mut capture =
            self.store_live_capture(&result, CaptureSource::live(port, Some(baudrate)))?;
        let mut payload = self.digest(&mut capture, &options)?;
        payload["read_errors"] = json!(result.read_errors);
        if result.read_failed() {
            payload["hint"] = json!("Collection aborted on a read error. The bytes captured before the failure are still valid, but the window is incomplete.");
        }
        Ok(dumps_pretty(&payload))
    }

    #[allow(clippy::too_many_arguments)]
    fn routed_serial_capture(
        &self,
        routing: &SessionRouting,
        port: &str,
        baudrate: i64,
        duration_s: Option<f64>,
        until_pattern: Option<String>,
        until_timeout_s: Option<f64>,
        max_bytes: Option<i64>,
        options: &DigestOptions,
    ) -> ToolResult<String> {
        let target = routing.target_for(port)?;
        check_target(port, Some(baudrate), &target)?;

        // The app's collector always runs against a deadline, so one is sent
        // even when the caller only named a pattern.
        let (window_s, deadline_stop) = match (duration_s, until_timeout_s) {
            (Some(duration), _) => (duration, STOP_DURATION),
            (None, Some(timeout)) => (timeout, STOP_UNTIL_TIMEOUT),
            (None, None) => (DEFAULT_UNTIL_TIMEOUT_S, STOP_UNTIL_TIMEOUT),
        };
        let body = json!({
            "port": port,
            "durationS": window_s,
            "untilPattern": until_pattern,
            "maxBytes": max_bytes,
        });
        let result = self.routed_post(
            routing,
            &routing.session_path("agent-capture", &target),
            &body,
        )?;

        let raw_text = truthy_or(&result, "raw_base64", "");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(raw_text.trim())
            .map_err(|err| ToolError::new(format!("binascii.Error: {err}")))?;
        let stopped_by = routed_stop_reason(&truthy_or(&result, "stopped_by", ""), deadline_stop);
        let state = result.get("state").cloned().unwrap_or(Value::Null);
        // The link dropped mid-window: the bytes are real, the window is not complete.
        let error = (!state_is_connected(&state))
            .then(|| format!("会话在采集期间结束（状态：{}）", py_str(&state)));

        let mut source = CaptureSource::live(
            if target.port.is_empty() {
                port.to_string()
            } else {
                target.port.clone()
            },
            Some(target.baudrate.filter(|b| *b != 0).unwrap_or(baudrate)),
        );
        // A distinct event rather than "something off ttyUSB0": this endpoint
        // is reached only by the agent's MCP client, so the agent held the port.
        source.session_id = Some(target.session_id.clone());
        source.holder = Some("agent".into());
        let lines = decode_raw(&raw);
        let mut capture = self
            .store
            .create_from_lines(
                &lines,
                Some(&raw),
                CreateOptions {
                    source,
                    started_at: routed_time(result.get("started_at")),
                    ended_at: routed_time(result.get("ended_at")),
                    stopped_by,
                    error: error.clone(),
                    ..CreateOptions::default()
                },
            )
            .map_err(ToolError::from)?;

        let mut payload = self.digest(&mut capture, options)?;
        payload["session_id"] = json!(target.session_id);
        if error.is_some() {
            payload["hint"] = json!("采集窗口没有跑完：串口会话在期间结束。故障前的字节仍然有效，但这段日志是不完整的，不要当作完整窗口来分析。");
        }
        Ok(dumps_pretty(&payload))
    }

    fn tool_session_info(&self, args: &Args) -> ToolResult<String> {
        let Some(routing) = &self.routing else {
            return Err(ToolError::new(
                "session_info 只在会话路由模式下可用。当前 MCP 服务没有连接 ProbeTerm 会话，请让用户在 ProbeTerm 中生成 attach 配置后重新启动。",
            ));
        };
        let available = || {
            routing
                .all_targets()
                .iter()
                .map(
                    |item| json!({"port": item.port, "baudrate": item.baudrate, "note": item.note}),
                )
                .collect::<Vec<_>>()
        };
        if routing.requires_port() && truthy_str(args, "port").trim().is_empty() {
            return Ok(dumps_pretty(&json!({
                "port_required": true,
                "message": "Several serial ports are authorised. Every tool call must name its target `port`; use `note` to tell them apart and ask the user when unsure.",
                "available_sessions": available(),
            })));
        }
        let target = Self::routed_target(routing, args)?;
        let result = self.routed_post(
            routing,
            &routing.session_path("agent-session", &target),
            &json!({}),
        )?;
        let field = |key: &str| result.get(key).cloned().unwrap_or(Value::Null);
        let payload = json!({
            "session_id": truthy_value(&result, "session_id").unwrap_or_else(|| json!(target.session_id)),
            "state": field("state"),
            "port": field("port"),
            "baudrate": field("baudrate"),
            "bytesize": field("bytesize"),
            "parity": field("parity"),
            "stopbits": field("stopbits"),
            "flow_control": field("flow_control"),
            "started_at": field("started_at"),
            "last_error": truthy_value(&result, "last_error").unwrap_or_else(|| json!("")),
            "module_hint": truthy_value(&result, "module_hint").unwrap_or_else(|| json!("")),
            "log_bytes": result.get("log_bytes").cloned().unwrap_or(json!(0)),
            "note": target.note,
            "memory": result.get("memory").cloned().unwrap_or(Value::Null),
            "available_sessions": available(),
        });
        Ok(dumps_pretty(&payload))
    }

    fn tool_serial_read(&self, args: &Args) -> ToolResult<String> {
        let Some(routing) = &self.routing else {
            return Err(ToolError::new(
                "serial_read 只在会话路由模式下可用：它读取的是 ProbeTerm 会话已经收集的日志。独立运行时请用 serial_capture 直接从串口采集。",
            ));
        };
        let target = Self::routed_target(routing, args)?;
        let mut body = Map::new();
        if let Some(tail_bytes) = opt_int(args, "tail_bytes")? {
            body.insert("tailBytes".into(), json!(tail_bytes));
        }
        if let Some(tail_lines) = opt_int(args, "tail_lines")? {
            body.insert("tailLines".into(), json!(tail_lines));
        }
        let result = self.routed_post(
            routing,
            &routing.session_path("agent-session", &target),
            &Value::Object(body),
        )?;
        let field = |key: &str| result.get(key).cloned().unwrap_or(Value::Null);
        let state = field("state");
        let mut payload = json!({
            "session_id": truthy_value(&result, "session_id").unwrap_or_else(|| json!(target.session_id)),
            "port": field("port"),
            "baudrate": field("baudrate"),
            "state": state,
            "log_bytes": result.get("log_bytes").cloned().unwrap_or(json!(0)),
            "tail_bytes": result.get("tail_bytes").cloned().unwrap_or(json!(0)),
            "tail_lines": result.get("tail_lines").cloned().unwrap_or(json!(0)),
            "truncated": result.get("truncated").is_some_and(py_truthy),
            "tail": truthy_value(&result, "tail").unwrap_or_else(|| json!("")),
        });
        if !state_is_connected(&payload["state"]) {
            payload["hint"] =
                json!("会话当前不在 connected 状态；这段日志可能不是设备的最新输出。");
        }
        Ok(dumps_pretty(&payload))
    }

    fn tool_serial_reset(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "serial_reset is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let target = Self::routed_target(routing, args)?;
        let method = truthy_str(args, "method").trim().to_string();
        let method = if method.is_empty() {
            "dtr".to_string()
        } else {
            method
        };
        if !matches!(method.as_str(), "dtr" | "rts" | "break") {
            return Err(ToolError::new("method must be dtr, rts or break"));
        }
        let release_ms = opt_int(args, "release_ms")?.unwrap_or(100).clamp(20, 5000);
        let result = self.routed_post(
            routing,
            &routing.session_path("reset", &target),
            &json!({ "method": method, "releaseMs": release_ms }),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_terminal_act(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "terminal_act is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let target = Self::routed_target(routing, args)?;
        let actions = args
            .get("actions")
            .cloned()
            .filter(py_truthy)
            .ok_or_else(|| ToolError::new("actions must be a non-empty array"))?;
        let result = self.routed_post(
            routing,
            &routing.session_path("terminal-act", &target),
            &json!({
                "actions": actions,
                "responseTimeoutMs": opt_int(args, "response_timeout_ms")?.unwrap_or(5000),
            }),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_serial_send_file(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "serial_send_file is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let target = Self::routed_target(routing, args)?;
        let path = require(args, "local_path")?;
        let protocol = truthy_str(args, "protocol").trim().to_ascii_lowercase();
        let protocol = if protocol.is_empty() {
            "xmodem".to_string()
        } else {
            protocol
        };
        if !matches!(protocol.as_str(), "raw" | "xmodem" | "ymodem" | "zmodem") {
            return Err(ToolError::new(
                "protocol must be raw, xmodem, ymodem or zmodem",
            ));
        }
        let max_bytes = opt_int(args, "max_bytes")?.unwrap_or(16 * 1024 * 1024);
        let result = self.routed_post(
            routing,
            &routing.session_path("agent-send-file", &target),
            &json!({
                "path": path,
                "protocol": protocol,
                "maxBytes": max_bytes,
                "timeoutS": opt_float(args, "timeout_s")?.unwrap_or(120.0),
            }),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_session_screen(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "session_screen is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let target = Self::routed_target(routing, args)?;
        let result = self.routed_post(
            routing,
            &routing.session_path("agent-screen", &target),
            &json!({}),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_session_list(&self) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "session_list is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let result = self.routed_post(routing, "/api/agent/sessions", &json!({}))?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_work_memory_info(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "work_memory_info is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let board_id = routing.memory_target(&truthy_str(args, "board_id"))?;
        let result = self.routed_post(
            routing,
            "/api/work-memory/info",
            &json!({ "boardId": board_id }),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_work_memory_search(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "work_memory_search is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let board_id = routing.memory_target(&truthy_str(args, "board_id"))?;
        let query = require(args, "query")?;
        let mut body = Map::new();
        body.insert("boardId".into(), json!(board_id));
        body.insert("query".into(), json!(query));
        body.insert("isRegex".into(), json!(flag(args, "is_regex", false)));
        body.insert(
            "caseSensitive".into(),
            json!(flag(args, "case_sensitive", false)),
        );
        for (from, to) in [
            ("source", "source"),
            ("kind", "kind"),
            ("from", "from"),
            ("to", "to"),
        ] {
            let value = truthy_str(args, from);
            if !value.trim().is_empty() {
                body.insert(to.into(), json!(value.trim()));
            }
        }
        body.insert(
            "limit".into(),
            json!(opt_int(args, "limit")?.unwrap_or(50).clamp(1, 200)),
        );
        body.insert(
            "context".into(),
            json!(opt_int(args, "context")?.unwrap_or(3).clamp(0, 20)),
        );
        let result = self.routed_post(routing, "/api/work-memory/search", &Value::Object(body))?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_work_memory_context(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "work_memory_context is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let event_id = require(args, "event_id")?;
        let result = self.routed_post(
            routing,
            "/api/work-memory/context",
            &json!({
                "eventId": event_id,
                "before": opt_int(args, "before")?.unwrap_or(5).clamp(0, 200),
                "after": opt_int(args, "after")?.unwrap_or(5).clamp(0, 200),
            }),
        )?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    fn tool_work_memory_day(&self, args: &Args) -> ToolResult<String> {
        let routing = self.routing.as_ref().ok_or_else(|| {
            ToolError::new(
                "work_memory_day is only available inside an authorised ProbeTerm attachment.",
            )
        })?;
        let board_id = routing.memory_target(&truthy_str(args, "board_id"))?;
        let mut body = Map::new();
        body.insert("boardId".into(), json!(board_id));
        let date = truthy_str(args, "date");
        if !date.trim().is_empty() {
            body.insert("date".into(), json!(date.trim()));
        }
        if let Some(limit) = opt_int(args, "limit")? {
            body.insert("limit".into(), json!(limit.clamp(0, 5000)));
        }
        let result =
            self.routed_post(routing, "/api/work-memory/day-text", &Value::Object(body))?;
        Ok(dumps_pretty(&Value::Object(result)))
    }

    // -----------------------------------------------------------------------
    // Captures and log tools
    // -----------------------------------------------------------------------

    fn store_live_capture(
        &self,
        result: &CollectResult,
        source: CaptureSource,
    ) -> ToolResult<Capture> {
        self.store
            .create_from_lines(
                &result.lines,
                Some(&result.raw),
                CreateOptions {
                    source,
                    started_at: Some(result.started_at),
                    ended_at: Some(result.ended_at),
                    stopped_by: result.stopped_by.clone(),
                    truncated: result.truncated,
                    error: result.error.clone(),
                    ..CreateOptions::default()
                },
            )
            .map_err(ToolError::from)
    }

    /// `purity.build_digest` over a stored capture, folding the measured
    /// decode/gap/timeline facts back into its `meta.json` like Python does.
    fn digest(&self, capture: &mut Capture, options: &DigestOptions) -> ToolResult<Value> {
        let lines = self.capture_lines(capture)?;
        let mut data = CaptureData {
            capture_id: capture.capture_id.clone(),
            provenance: AnalysisProvenance::from_dict(&capture.provenance.to_dict(false)),
            lines,
        };
        let digest = build_digest(&mut data, options).map_err(ToolError::from)?;
        capture.provenance = StoredProvenance::from_dict(&data.provenance.to_dict(false));
        capture.save().map_err(ToolError::from)?;
        Ok(digest.to_dict())
    }

    fn capture_lines(&self, capture: &Capture) -> ToolResult<Vec<AnalysisLine>> {
        let lines = self.store.read_lines(capture).map_err(ToolError::from)?;
        Ok(lines
            .iter()
            .map(|line| AnalysisLine {
                line_no: line.line_no as usize,
                text: line.text.clone(),
                timestamp: line.timestamp_parsed(),
                raw_bytes: line.raw_bytes as usize,
            })
            .collect())
    }

    /// `_resolve_capture`: a capture id or a log file path.
    fn resolve_capture(&self, args: &Args) -> ToolResult<Capture> {
        let reference = ["capture", "capture_id", "path"]
            .iter()
            .map(|key| truthy_str(args, key))
            .find(|value| !value.is_empty())
            .ok_or_else(|| {
                ToolError::new(
                    "Missing required argument: capture (a capture id or a log file path)",
                )
            })?;
        self.store
            .resolve(&reference)
            .map_err(|err| match err.code {
                ErrorCode::NotFound => ToolError::new(err.message),
                _ => ToolError::from(err),
            })
    }

    fn tool_log_digest(&self, args: &Args) -> ToolResult<String> {
        let mut capture = self.resolve_capture(args)?;
        let level = Some(truthy_str(args, "level"))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| DEFAULT_LEVEL.to_string());
        let options = DigestOptions {
            level,
            focus: focus_arg(args)?,
            since_line: opt_int(args, "since_line")?.map(|v| v.max(0) as usize),
            until_line: opt_int(args, "until_line")?.map(|v| v.max(0) as usize),
            context_lines: int_or(args, "context_lines", DEFAULT_CONTEXT_LINES as i64)?.max(0)
                as usize,
            max_events: int_or(args, "max_events", DEFAULT_MAX_EVENTS as i64)?.max(0) as usize,
            gap_threshold_s: DEFAULT_GAP_THRESHOLD_S,
        };
        let payload = self.digest(&mut capture, &options)?;
        Ok(dumps_pretty(&payload))
    }

    fn tool_log_slice(&self, args: &Args) -> ToolResult<String> {
        let capture = self.resolve_capture(args)?;
        let options = SliceOptions {
            pattern: Some(truthy_str(args, "pattern")).filter(|p| !p.is_empty()),
            is_regex: flag(args, "is_regex", false),
            line_no: opt_int(args, "line_no")?.map(|v| v.max(0) as usize),
            context: int_or(args, "context", 5)?.max(0) as usize,
            max_windows: int_or(args, "max_windows", 10)?.max(0) as usize,
            gap_threshold_s: DEFAULT_GAP_THRESHOLD_S,
        };
        let lines = self.capture_lines(&capture)?;
        let (body, stats) = slice_around(&lines, &options).map_err(ToolError::from)?;
        Ok(dumps_pretty(&json!({
            "capture_id": capture.capture_id,
            "body": body,
            "stats": stats,
            "provenance": capture.provenance.to_dict(true),
        })))
    }

    fn tool_log_grep(&self, args: &Args) -> ToolResult<String> {
        let capture = self.resolve_capture(args)?;
        let pattern = require(args, "pattern")?;
        let lines = self.capture_lines(&capture)?;
        let (hits, stats) = grep_lines(
            &lines,
            &pattern,
            flag(args, "is_regex", false),
            int_or(args, "max_hits", 100)?.max(0) as usize,
            DEFAULT_GAP_THRESHOLD_S,
        )
        .map_err(ToolError::from)?;
        Ok(dumps_pretty(&json!({
            "capture_id": capture.capture_id,
            "hits": hits,
            "stats": stats,
            "provenance": capture.provenance.to_dict(true),
        })))
    }

    fn tool_observe_run(&self, args: &Args) -> ToolResult<String> {
        let mut config = load_observe_config(args)?;
        if let Some(port) = args.get("port").filter(|v| py_truthy(v)) {
            config.port = py_str(port);
        }
        if let Some(baud) = args.get("baudrate").filter(|v| py_truthy(v)) {
            config.baudrate = py_int(baud)?;
        }
        if config.port.trim().to_lowercase() == "auto" {
            let ports = (self.list_ports)()
                .map_err(|message| ToolError::new(format!("DEVICE_ERROR: {message}")))?;
            let first = ports.first().ok_or_else(|| {
                ToolError::new("observe spec asked for port 'auto' but no serial ports were found")
            })?;
            config.port = first.get("device").map(py_str).unwrap_or_default();
        }

        let duration_s = opt_float(args, "duration_s")?
            .filter(|d| *d != 0.0)
            .or_else(|| (config.capture_duration != 0).then_some(config.capture_duration as f64))
            .unwrap_or(0.0);
        if duration_s <= 0.0 || duration_s.is_nan() {
            return Err(ToolError::new(
                "observe_run needs a bounded window: pass duration_s, or set capture_duration in the observe spec. An unbounded run would hang the caller.",
            ));
        }

        let serial_config = Self::serial_config(&config.port, config.baudrate, args)?;
        let mut conn = self.open_serial(&serial_config)?;
        let result = read_for(conn.as_mut(), duration_s);
        conn.close();

        let capture = self.store_live_capture(
            &result,
            CaptureSource::live(config.port.clone(), Some(config.baudrate)),
        )?;

        // Not raw.bin: the engine opens its full log for writing, which would
        // truncate the ground-truth bytes the provenance hash refers to.
        config.full_log = capture.directory.join("observe.log").display().to_string();
        let mut observer = ObserveEngine::new(config);
        observer.start();
        for line in &result.lines {
            let timestamp = line.timestamp_parsed().unwrap_or(result.ended_at);
            observer.on_line(LogRecord::new(timestamp, line.text.clone()));
        }
        observer.stop();
        let report = observer.generate_report(Some(self.verify_runner.as_ref()));

        let mut payload = report_to_dict(&report);
        payload["capture_id"] = json!(capture.capture_id);
        payload["stopped_by"] = json!(result.stopped_by);
        payload["read_failed"] = json!(result.read_failed());
        payload["trust_warnings"] = json!(capture.provenance.trust_warnings());
        Ok(dumps_pretty(&payload))
    }

    // -----------------------------------------------------------------------
    // Remote and knowledge tools
    // -----------------------------------------------------------------------

    fn tool_ssh_exec(&self, args: &Args) -> ToolResult<String> {
        use probex_device::protocols::ssh::{connect_client, HostKeyPolicy, SshConnectOptions};

        let host = require(args, "host")?;
        let command = require(args, "command")?;
        let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
        let user = Some(truthy_str(args, "user"))
            .filter(|v| !v.is_empty())
            .or_else(|| env("PROBEX_SSH_USER"));
        let password = Some(truthy_str(args, "password"))
            .filter(|v| !v.is_empty())
            .or_else(|| env("PROBEX_SSH_PASSWORD"));
        let port = match args.get("port").filter(|v| py_truthy(v)) {
            Some(port) => py_int(port)?,
            None => py_int(&json!(env("PROBEX_SSH_PORT").unwrap_or_else(|| "22".into())))?,
        };
        let port = u16::try_from(port)
            .map_err(|_| ToolError::new(format!("ValueError: port must be 0-65535, got {port}")))?;
        let timeout = float_or(args, "timeout", 10.0)?;
        let key_file = Some(truthy_str(args, "key_file"))
            .filter(|v| !v.is_empty())
            .or_else(|| env("PROBEX_SSH_KEY_FILE"));

        let options = SshConnectOptions {
            host,
            port,
            username: user.unwrap_or_default(),
            password,
            key_file: key_file.map(PathBuf::from),
            command: String::new(),
            // The Python engine ran with StrictHostKeyChecking=no and a null known_hosts.
            host_key_policy: HostKeyPolicy::Off,
            timeout: std::time::Duration::from_secs_f64(timeout.max(1.0)),
            interactive_password_prompt: false,
            ..SshConnectOptions::default()
        };
        let output = self
            .runtime
            .block_on(async {
                let session = connect_client(options).await?;
                let output = session.exec(&command).await;
                session.close().await;
                output
            })
            .map_err(ToolError::from)?;
        Ok(dumps_pretty(&json!({
            "command": command,
            "exit_code": output.exit_code.map(i64::from).unwrap_or(-1),
            "stdout": output.stdout_text(),
            "stderr": output.stderr_text(),
        })))
    }

    fn tool_scan_log(&self, args: &Args) -> ToolResult<String> {
        let log_file = PathBuf::from(require(args, "log_file")?);
        let events = FailureMatcher::default()
            .scan_file(&log_file)
            .map_err(|err| io_tool_error(&err, &log_file))?;
        if events.is_empty() {
            return Ok("No known failure pattern matched.".into());
        }
        Ok(dumps_pretty(&Value::Array(
            events
                .iter()
                .map(|event| {
                    json!({
                        "severity": event.severity,
                        "name": event.name,
                        "line": event.line_number,
                        "text": event.line,
                        "hint": event.hint,
                    })
                })
                .collect(),
        )))
    }

    fn tool_skill_search(&self, args: &Args) -> ToolResult<String> {
        let query = require(args, "query")?;
        let root = Some(truthy_str(args, "root"))
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("PROBEX_SKILL_ROOT").ok())
            .unwrap_or_default();
        let limit = int_or(args, "limit", 10)?.max(0) as usize;
        let kb = if root.is_empty() {
            SkillKnowledgeBase::for_workspace(&self.workspace_dir)
        } else {
            SkillKnowledgeBase::for_dir(root)
        };
        let results = kb.search(&query, limit);
        if results.is_empty() {
            return Ok("No local knowledge result found.".into());
        }
        Ok(dumps_pretty(&Value::Array(
            results
                .iter()
                .map(|result| {
                    json!({
                        "title": result.title,
                        "path": result.path.display().to_string(),
                        "score": result.score,
                        "snippet": result.snippet,
                    })
                })
                .collect(),
        )))
    }
}

// ---------------------------------------------------------------------------
// stdio transport
// ---------------------------------------------------------------------------

/// Serve line-delimited JSON-RPC from `reader` to `writer` until EOF.
///
/// Blank lines, unparsable lines and non-object messages are skipped (as the
/// Python server did); a panic inside a handler becomes a `-32603` error
/// instead of killing the server.
pub fn run_loop<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    server: &McpServer,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        if reader.read_until(b'\n', &mut buffer)? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buffer);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !request.is_object() {
            continue;
        }
        let response = match catch_unwind(AssertUnwindSafe(|| server.handle_request(&request))) {
            Ok(response) => response,
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown panic".into());
                Some(jsonrpc_error(
                    request.get("id").cloned().unwrap_or(Value::Null),
                    -32603,
                    &format!("Internal error: {message}"),
                ))
            }
        };
        if let Some(response) = response {
            writer.write_all(dumps_line(&response).as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }
}

pub fn jsonrpc_result(request_id: Value, result: Value) -> Value {
    json!({"jsonrpc": JSONRPC_VERSION, "id": request_id, "result": result})
}

pub fn jsonrpc_error(request_id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": JSONRPC_VERSION, "id": request_id, "error": {"code": code, "message": message}})
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `result.get(key)` when truthy.
fn truthy_value(result: &Map<String, Value>, key: &str) -> Option<Value> {
    result.get(key).filter(|value| py_truthy(value)).cloned()
}

/// `str(result.get(key) or default)`.
fn truthy_or(result: &Map<String, Value>, key: &str, default: &str) -> String {
    truthy_value(result, key)
        .map(|value| py_str(&value))
        .unwrap_or_else(|| default.to_string())
}

/// `state in (None, "connected")`.
fn state_is_connected(state: &Value) -> bool {
    state.is_null() || state == "connected"
}

/// `_routed_stop_reason`: the app's stop vocabulary in the collector's terms.
/// `quiet` has no local counterpart and is passed through, not flattened.
fn routed_stop_reason(reported: &str, deadline_stop: &str) -> String {
    match reported {
        "until_pattern" => STOP_UNTIL_PATTERN,
        "max_bytes" => STOP_MAX_BYTES,
        "timeout" => deadline_stop,
        "write_failed" => STOP_ERROR,
        "" => STOP_PORT_CLOSED,
        other => other,
    }
    .to_string()
}

/// `_parse_routed_time`: the app's ISO-8601 timestamp (as local time), or `None`.
fn routed_time(value: Option<&Value>) -> Option<chrono::NaiveDateTime> {
    value
        .filter(|v| py_truthy(v))
        .and_then(|v| parse_iso(&py_str(v)))
}

fn focus_arg(args: &Args) -> ToolResult<Vec<Value>> {
    match get(args, "focus") {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(ToolError::new(
            "ValueError: 'focus' must be a list of {name, pattern} objects",
        )),
    }
}

/// `_line_ending_bytes`.
fn line_ending_bytes(line_ending: &str) -> ToolResult<&'static [u8]> {
    match line_ending.to_lowercase().as_str() {
        "none" => Ok(b""),
        "cr" => Ok(b"\r"),
        "lf" => Ok(b"\n"),
        "crlf" => Ok(b"\r\n"),
        _ => Err(ToolError::new(format!(
            "ValueError: Unsupported line ending: {line_ending}"
        ))),
    }
}

/// `parse_hex_bytes`: `'41 54 0D 0A'`, `'0x41,0x54'` or `'41540d0a'`.
fn parse_hex_bytes(text: &str) -> ToolResult<Vec<u8>> {
    let cleaned: String = text
        .replace("0x", "")
        .replace("0X", "")
        .chars()
        .filter(char::is_ascii_hexdigit)
        .collect();
    if cleaned.len() % 2 == 1 {
        return Err(ToolError::new(
            "ValueError: Hex payload must contain an even number of hex digits",
        ));
    }
    Ok((0..cleaned.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).expect("hex digits"))
        .collect())
}

fn io_tool_error(err: &std::io::Error, path: &Path) -> ToolError {
    let name = match err.kind() {
        std::io::ErrorKind::NotFound => "FileNotFoundError",
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        _ => "OSError",
    };
    ToolError::new(format!(
        "{name}: {err}: {}",
        probex_analysis::util::py_repr_str(&path.display().to_string())
    ))
}

/// `_load_observe_config`: an inline `spec` or a `config_path`.
fn load_observe_config(args: &Args) -> ToolResult<ObserveConfig> {
    if let Some(spec) = get(args, "spec") {
        if !spec.is_object() {
            return Err(ToolError::new(
                "'spec' must be an object matching the observe.yaml schema",
            ));
        }
        return parse_observe_value(spec, None).map_err(|err: ProbeXError| {
            ToolError::new(format!("observe spec error: {}", err.message))
        });
    }
    let path = truthy_str(args, "config_path");
    if path.is_empty() {
        return Err(ToolError::new(
            "Provide either 'config_path' or an inline 'spec'",
        ));
    }
    parse_observe_config(Path::new(&path))
        .map_err(|err| ToolError::new(format!("observe config error: {}", err.message)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_payloads_parse_like_python() {
        assert_eq!(parse_hex_bytes("1b 5b 41").unwrap(), vec![0x1b, 0x5b, 0x41]);
        assert_eq!(parse_hex_bytes("0x41,0x54").unwrap(), b"AT".to_vec());
        assert!(parse_hex_bytes("abc")
            .unwrap_err()
            .0
            .contains("even number"));
    }

    #[test]
    fn stop_reasons_map_to_the_collector_vocabulary() {
        assert_eq!(routed_stop_reason("timeout", STOP_DURATION), "duration");
        assert_eq!(
            routed_stop_reason("timeout", STOP_UNTIL_TIMEOUT),
            "until_timeout"
        );
        assert_eq!(routed_stop_reason("write_failed", STOP_DURATION), "error");
        assert_eq!(routed_stop_reason("quiet", STOP_DURATION), "quiet");
        assert_eq!(routed_stop_reason("", STOP_DURATION), "port_closed");
    }

    #[test]
    fn line_endings_are_validated() {
        assert_eq!(line_ending_bytes("CRLF").unwrap(), b"\r\n");
        assert!(line_ending_bytes("crlf2").is_err());
    }
}
