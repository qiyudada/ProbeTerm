//! Serial commands: `send`, `send-file`, `transfer-file`, `capture`, `bridge`,
//! `monitor`, `track`, `observe`.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use probex_analysis::observe::{
    dry_run_summary, format_report_markdown, parse_observe_config, ObserveEngine, VerifyRequest,
    VerifyRunner,
};
use probex_analysis::tracker::{save_report, LogTracker};
use probex_analysis::{LogRecord, SessionMetadata, VerifyScriptResult};
use probex_device::protocols::transfer::{self, TransferIo, TransferOptions, TransferProtocol};
use probex_device::serial::{
    encode_text_payload, normalize_line_ending, parse_hex_payload, SerialEvent, SerialLink,
    SerialOptions,
};
use probex_storage::logging_utils::SessionLogger;
use probex_storage::settings::{
    load_env_file, parse_env_value, AppSettings, SettingType, SettingValue,
};
use probex_storage::AppPaths;
use serde_json::Value;

use crate::args::{
    tri, BridgeArgs, CaptureArgs, MonitorArgs, ObserveArgs, SendArgs, SendFileArgs, SerialArgs,
    TrackArgs, TransferFileArgs,
};
use crate::output::{CliError, CmdResult, Io};
use crate::signals;

const IDLE_FLUSH: Duration = Duration::from_millis(200);

// ── .env defaults ────────────────────────────────────────────────────────────

/// Values set in the `.env` file. They fill in flags that were not given on
/// the command line (an explicit flag always wins).
#[derive(Debug, Default, Clone)]
pub(crate) struct EnvDefaults {
    raw: HashMap<String, String>,
}

impl EnvDefaults {
    pub fn load() -> Self {
        let Ok(settings) = AppSettings::load(None) else {
            return Self::default();
        };
        if !settings.env_path.exists() {
            return Self::default();
        }
        Self {
            raw: load_env_file(&settings.env_path).unwrap_or_default(),
        }
    }

    #[cfg(test)]
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self {
            raw: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn value(&self, key: &str, kind: SettingType) -> Option<SettingValue> {
        parse_env_value(self.raw.get(key)?, kind).ok()
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        match self.value(key, SettingType::Int)? {
            SettingValue::Int(value) => Some(value),
            _ => None,
        }
    }

    pub fn float(&self, key: &str) -> Option<f64> {
        match self.value(key, SettingType::Float)? {
            SettingValue::Float(value) => Some(value),
            SettingValue::Int(value) => Some(value as f64),
            _ => None,
        }
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.value(key, SettingType::Bool)? {
            SettingValue::Bool(value) => Some(value),
            _ => None,
        }
    }

    pub fn string(&self, key: &str) -> Option<String> {
        self.raw
            .get(key)
            .map(|v| v.trim().trim_matches(['"', '\'']).to_string())
            .filter(|v| !v.is_empty())
    }

    pub fn line_ending(&self, flag: Option<&str>) -> &'static str {
        let value = flag
            .map(str::to_string)
            .or_else(|| self.string("SERIAL_DEFAULT_LINE_ENDING"))
            .unwrap_or_else(|| "crlf".into());
        normalize_line_ending(&value.to_ascii_lowercase())
    }

    pub fn log_enabled(&self, on: bool, off: bool) -> bool {
        tri(on, off)
            .or_else(|| self.bool("LOG_ENABLED"))
            .unwrap_or(true)
    }

    pub fn log_dir(&self, flag: Option<&Path>) -> PathBuf {
        if let Some(dir) = flag {
            return dir.to_path_buf();
        }
        if let Some(dir) = self.string("LOG_DIR") {
            if let Some(rest) = dir.strip_prefix("~/") {
                if let Some(home) =
                    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
                {
                    return PathBuf::from(home).join(rest);
                }
            }
            return PathBuf::from(dir);
        }
        AppPaths::resolve().logs_dir()
    }
}

/// Resolve the serial options: flag, then `.env`, then 115200 8N1, DTR/RTS low.
pub(crate) fn serial_options(port: &str, args: &SerialArgs, env: &EnvDefaults) -> SerialOptions {
    let defaults = SerialOptions::default();
    SerialOptions {
        port: port.to_string(),
        baudrate: args
            .baudrate
            .or_else(|| {
                env.int("SERIAL_DEFAULT_BAUDRATE")
                    .and_then(|v| u32::try_from(v).ok())
            })
            .unwrap_or(defaults.baudrate),
        bytesize: args
            .bytesize
            .or_else(|| {
                env.int("SERIAL_DEFAULT_BYTESIZE")
                    .and_then(|v| u8::try_from(v).ok())
            })
            .unwrap_or(defaults.bytesize),
        parity: args
            .parity
            .clone()
            .or_else(|| env.string("SERIAL_DEFAULT_PARITY"))
            .unwrap_or(defaults.parity)
            .to_ascii_uppercase(),
        stopbits: args
            .stopbits
            .or_else(|| env.float("SERIAL_DEFAULT_STOPBITS").map(|v| v as f32))
            .unwrap_or(defaults.stopbits),
        xonxoff: tri(args.xonxoff, args.no_xonxoff)
            .or_else(|| env.bool("SERIAL_DEFAULT_XONXOFF"))
            .unwrap_or(false),
        rtscts: tri(args.rtscts, args.no_rtscts)
            .or_else(|| env.bool("SERIAL_DEFAULT_RTSCTS"))
            .unwrap_or(false),
        dsrdtr: tri(args.dsrdtr, args.no_dsrdtr)
            .or_else(|| env.bool("SERIAL_DEFAULT_DSRDTR"))
            .unwrap_or(false),
        dtr: tri(args.dtr, args.no_dtr).or_else(|| env.bool("SERIAL_DEFAULT_DTR")),
        rts: tri(args.rts, args.no_rts).or_else(|| env.bool("SERIAL_DEFAULT_RTS")),
    }
}

// ── link plumbing ────────────────────────────────────────────────────────────

/// Open the port; reader events arrive on the returned channel.
fn open_link(options: SerialOptions) -> Result<(Arc<SerialLink>, Receiver<SerialEvent>), CliError> {
    let (tx, rx) = mpsc::channel();
    let link = SerialLink::open(
        options,
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    )?;
    Ok((link, rx))
}

/// Notices go to stderr, as the Python bridge wrote them.
fn report_notice(io: &mut Io<'_>, message: &str) {
    let _ = writeln!(io.err, "{message}");
}

/// Splits a byte stream into log lines; a partial line is flushed after the
/// link has been idle (so prompts without a newline still show up).
#[derive(Debug, Default)]
pub(crate) struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<LogRecord> {
        self.pending.extend_from_slice(bytes);
        let mut records = Vec::new();
        while let Some(index) = self.pending.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=index).collect();
            records.push(Self::record(raw));
        }
        records
    }

    pub fn flush(&mut self) -> Option<LogRecord> {
        if self.pending.is_empty() {
            return None;
        }
        Some(Self::record(std::mem::take(&mut self.pending)))
    }

    fn record(raw: Vec<u8>) -> LogRecord {
        let text = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let mut record = LogRecord::new(chrono::Local::now().naive_local(), text);
        record.raw = raw;
        record
    }
}

/// What a line-oriented reader loop saw.
enum Step {
    Records(Vec<LogRecord>),
    Closed(i32, String),
}

/// Pull the next batch of lines (or the end of the link) within `wait`.
fn next_records(
    rx: &Receiver<SerialEvent>,
    splitter: &mut LineSplitter,
    wait: Duration,
    io: &mut Io<'_>,
) -> Step {
    match rx.recv_timeout(wait) {
        Ok(SerialEvent::Data(bytes)) => Step::Records(splitter.push(&bytes)),
        Ok(SerialEvent::Notice(message)) => {
            report_notice(io, &message);
            Step::Records(Vec::new())
        }
        Ok(SerialEvent::Closed { code, message }) => {
            let mut records = Vec::new();
            records.extend(splitter.flush());
            if records.is_empty() {
                Step::Closed(code, message)
            } else {
                // Deliver the tail first; the next call reports the close.
                Step::Records(records)
            }
        }
        Err(RecvTimeoutError::Timeout) => Step::Records(splitter.flush().into_iter().collect()),
        Err(RecvTimeoutError::Disconnected) => Step::Closed(2, "Serial reader stopped.".into()),
    }
}

fn hex_dump(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn display_record(record: &LogRecord, hex: bool) -> String {
    if hex {
        hex_dump(&record.raw)
    } else {
        record.format(true)
    }
}

// ── send ─────────────────────────────────────────────────────────────────────

pub fn send(args: SendArgs, io: &mut Io<'_>) -> CmdResult {
    let env = EnvDefaults::load();
    let payload = if args.hex {
        parse_hex_payload(&args.text)?
    } else {
        encode_text_payload(&args.text, env.line_ending(args.line_ending.as_deref()))
    };
    let (link, rx) = open_link(serial_options(&args.port, &args.serial, &env))?;
    drain_notices(&rx, io);
    let written = link.write_all(&payload);
    link.close();
    let written = written?;
    writeln!(io.out, "Sent {written} bytes to {}", args.port)?;
    Ok(0)
}

fn drain_notices(rx: &Receiver<SerialEvent>, io: &mut Io<'_>) {
    while let Ok(event) = rx.try_recv() {
        if let SerialEvent::Notice(message) = event {
            report_notice(io, &message);
        }
    }
}

pub(crate) fn load_command_lines(text: &str, skip_comments: bool) -> Vec<String> {
    probex_analysis::util::py_splitlines(text)
        .into_iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !(skip_comments && (line.is_empty() || line.starts_with('#'))))
        .collect()
}

pub fn send_file(args: SendFileArgs, io: &mut Io<'_>) -> CmdResult {
    let env = EnvDefaults::load();
    let text = std::fs::read_to_string(&args.command_file).map_err(|e| {
        CliError::failed(format!("Cannot read {}: {e}", args.command_file.display()))
    })?;
    let commands = load_command_lines(&text, !args.no_skip_comments || args.skip_comments);
    let line_ending = env.line_ending(args.line_ending.as_deref());
    let (link, rx) = open_link(serial_options(&args.port, &args.serial, &env))?;
    let delay = Duration::from_secs_f64(args.delay.max(0.0));
    let result = (|| -> Result<(), CliError> {
        for command in &commands {
            drain_notices(&rx, io);
            let written = link.write_all(&encode_text_payload(command, line_ending))?;
            writeln!(io.out, "TX {command} ({written} bytes)")?;
            io.out.flush()?;
            std::thread::sleep(delay);
        }
        Ok(())
    })();
    link.close();
    result?;
    writeln!(
        io.out,
        "Sent {} commands from {}",
        commands.len(),
        args.command_file.display()
    )?;
    Ok(0)
}

// ── transfer-file ────────────────────────────────────────────────────────────

/// [`TransferIo`] over an open [`SerialLink`]: reads come from the reader
/// thread's channel, writes go straight to the port.
struct LinkIo {
    link: Arc<SerialLink>,
    rx: Receiver<SerialEvent>,
    pending: VecDeque<u8>,
    notices: mpsc::Sender<String>,
}

impl LinkIo {
    fn reset_input(&mut self) {
        self.pending.clear();
        while let Ok(event) = self.rx.try_recv() {
            if let SerialEvent::Notice(message) = event {
                let _ = self.notices.send(message);
            }
        }
    }
}

impl TransferIo for LinkIo {
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        let deadline = Instant::now() + timeout;
        while self.pending.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(SerialEvent::Data(bytes)) => self.pending.extend(bytes),
                Ok(SerialEvent::Notice(message)) => {
                    let _ = self.notices.send(message);
                }
                Ok(SerialEvent::Closed { message, .. }) => {
                    return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, message));
                }
                Err(RecvTimeoutError::Timeout) => return Ok(0),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "serial reader stopped",
                    ));
                }
            }
        }
        let count = buf.len().min(self.pending.len());
        for (slot, byte) in buf.iter_mut().zip(self.pending.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }

    fn write_all_bytes(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.link
            .write_all(data)
            .map(|_| ())
            .map_err(|e| std::io::Error::other(e.message))
    }

    fn flush_bytes(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn percent_of(sent: u64, total: u64) -> u64 {
    (sent * 100).checked_div(total).unwrap_or(100)
}

/// `Sending N/M bytes (P%)`, parseable by `(\d+)\s*/\s*(\d+)\s+bytes\s*\(\s*(\d+)%\s*\)`.
pub(crate) fn progress_line(sent: u64, total: u64, stage: &str) -> String {
    let percent = percent_of(sent, total);
    format!("Sending {sent}/{total} bytes ({percent}%) [{stage}]")
}

enum TransferMsg {
    Progress(String),
    Done(Result<transfer::TransferResult, probex_domain::ProbeXError>),
}

pub fn transfer_file(args: TransferFileArgs, io: &mut Io<'_>) -> CmdResult {
    let protocol = match TransferProtocol::parse(&args.protocol) {
        Ok(protocol) => protocol,
        Err(_) => {
            return Err(CliError::usage(
                "Unsupported protocol. Use raw, xmodem, ymodem, or zmodem.",
            ))
        }
    };
    if !args.local_file.is_file() {
        return Err(CliError::failed(format!(
            "File not found: {}",
            args.local_file.display()
        )));
    }
    let env = EnvDefaults::load();
    let (link, rx) = open_link(serial_options(&args.port, &args.serial, &env))?;
    let (msg_tx, msg_rx) = mpsc::channel::<TransferMsg>();
    let (notice_tx, notice_rx) = mpsc::channel::<String>();

    let progress_tx = msg_tx.clone();
    let last_percent = Arc::new(std::sync::Mutex::new(-1i64));
    let options = TransferOptions {
        protocol,
        chunk_size: args.chunk_size.max(1),
        inter_chunk_delay: Duration::from_secs_f64(args.inter_chunk_delay.max(0.0)),
        packet_size: args.packet_size,
        handshake_timeout: Duration::from_secs_f64(args.handshake_timeout.max(0.0)),
        retry_limit: args.retry_limit,
        progress: Some(Arc::new(move |sent, total, stage: &str| {
            let percent = percent_of(sent, total) as i64;
            let mut last = last_percent.lock().unwrap();
            if percent == *last && sent < total {
                return;
            }
            *last = percent;
            let _ = progress_tx.send(TransferMsg::Progress(progress_line(sent, total, stage)));
        })),
        ..TransferOptions::default()
    };
    let mut link_io = LinkIo {
        link: link.clone(),
        rx,
        pending: VecDeque::new(),
        notices: notice_tx,
    };
    let reset = !args.keep_input || args.reset_input;
    let path = args.local_file.clone();
    let worker = std::thread::spawn(move || {
        if reset {
            link_io.reset_input();
        }
        let result = transfer::send_file(&mut link_io, &path, &options);
        let _ = msg_tx.send(TransferMsg::Done(result));
    });

    let forward_notices = |io: &mut Io<'_>| {
        while let Ok(message) = notice_rx.try_recv() {
            report_notice(io, &message);
        }
    };
    let outcome = loop {
        match msg_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(TransferMsg::Progress(line)) => {
                writeln!(io.out, "{line}")?;
                io.out.flush()?;
            }
            Ok(TransferMsg::Done(result)) => break result,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                break Err(probex_domain::ProbeXError::app(
                    "Transfer worker stopped unexpectedly",
                ))
            }
        }
        forward_notices(io);
    };
    let _ = worker.join();
    forward_notices(io);
    link.close();
    let result =
        outcome.map_err(|e| CliError::failed(format!("Transfer failed: {}", e.message)))?;
    let elapsed = result.elapsed.as_secs_f64();
    let rate = if elapsed > 0.0 {
        result.bytes_sent as f64 / elapsed
    } else {
        result.bytes_sent as f64
    };
    writeln!(
        io.out,
        "Transferred {} bytes via {} to {} in {elapsed:.1}s ({rate:.0} B/s)",
        result.bytes_sent,
        result.protocol.as_str(),
        args.port
    )?;
    Ok(0)
}

// ── capture ──────────────────────────────────────────────────────────────────

pub fn capture(args: CaptureArgs, io: &mut Io<'_>) -> CmdResult {
    let env = EnvDefaults::load();
    let options = serial_options(&args.port, &args.serial, &env);
    let baudrate = options.baudrate;
    let log_enabled = env.log_enabled(args.log, args.no_log);
    let output = match (&args.output, log_enabled) {
        (Some(path), _) => Some(path.clone()),
        (None, true) => {
            let name = Path::new(&args.port)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| args.port.clone());
            Some(env.log_dir(None).join(format!(
                "capture_{name}_{}.log",
                chrono::Local::now().timestamp()
            )))
        }
        (None, false) => None,
    };
    let stop = signals::install();
    let (link, rx) = open_link(options)?;
    let opened = match &output {
        Some(path) => open_append(path).map(Some),
        None => Ok(None),
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(error) => {
            link.close();
            return Err(error);
        }
    };
    match &output {
        Some(path) => writeln!(
            io.out,
            "Capturing {} @ {baudrate} -> {}",
            args.port,
            path.display()
        )?,
        None => writeln!(io.out, "Capturing {} @ {baudrate} (no log file)", args.port)?,
    }
    let started = Instant::now();
    let mut splitter = LineSplitter::default();
    let mut count = 0usize;
    let mut failure = None;
    'outer: loop {
        if stop.is_set() {
            writeln!(io.out, "\nCapture stopped.")?;
            break;
        }
        if args
            .duration
            .is_some_and(|d| started.elapsed().as_secs_f64() >= d)
        {
            break;
        }
        match next_records(&rx, &mut splitter, IDLE_FLUSH, io) {
            Step::Records(records) => {
                for record in records {
                    writeln!(io.out, "{}", display_record(&record, args.hex))?;
                    if let Some(file) = file.as_mut() {
                        writeln!(file, "{}", record.format(true))?;
                    }
                    count += 1;
                    if args.lines.is_some_and(|limit| count >= limit) {
                        break 'outer;
                    }
                }
                io.out.flush()?;
            }
            Step::Closed(code, message) => {
                if code != 0 {
                    failure = Some(message);
                }
                break;
            }
        }
    }
    link.close();
    match &output {
        Some(path) => writeln!(io.out, "Captured {count} lines to {}", path.display())?,
        None => writeln!(io.out, "Captured {count} lines (no log file)")?,
    }
    match failure {
        Some(message) => Err(CliError::failed(message)),
        None => Ok(0),
    }
}

fn open_append(path: &Path) -> Result<std::fs::File, CliError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| CliError::failed(format!("Cannot write {}: {e}", path.display())))
}

// ── bridge ───────────────────────────────────────────────────────────────────

/// What the bridge's stdin parser asks of the serial side.
pub(crate) trait BridgeSink {
    fn write(&mut self, bytes: &[u8]);
    fn control(&mut self, dtr: Option<bool>, rts: Option<bool>);
    fn notice(&mut self, message: String);
}

const CONTROL_PREFIX: &[u8] = b"PROBEX_CONTROL ";
const WRITE_PREFIX: &[u8] = b"PROBEX_WRITE ";

/// Consume buffered stdin: raw bytes pass through, and `\x1d` frames ending in
/// `\n` carry `PROBEX_CONTROL {json}` (DTR/RTS) or `PROBEX_WRITE <base64>`.
/// Returns what must wait for more input (an unterminated frame).
pub(crate) fn drain_bridge_stdin(mut pending: Vec<u8>, sink: &mut dyn BridgeSink) -> Vec<u8> {
    while !pending.is_empty() {
        if pending[0] != 0x1d {
            match pending.iter().position(|b| *b == 0x1d) {
                None => {
                    sink.write(&pending);
                    return Vec::new();
                }
                Some(index) => {
                    sink.write(&pending[..index]);
                    pending.drain(..index);
                    continue;
                }
            }
        }
        let Some(newline) = pending
            .iter()
            .skip(1)
            .position(|b| *b == b'\n')
            .map(|i| i + 1)
        else {
            if pending.len() > 4096 {
                sink.write(&pending);
                return Vec::new();
            }
            return pending;
        };
        let frame: Vec<u8> = pending.drain(..=newline).collect();
        let payload = &frame[1..];
        if let Some(rest) = payload.strip_prefix(CONTROL_PREFIX) {
            handle_control_frame(rest, sink);
        } else if let Some(rest) = payload.strip_prefix(WRITE_PREFIX) {
            let text: Vec<u8> = rest
                .iter()
                .copied()
                .filter(|b| !b.is_ascii_whitespace())
                .collect();
            match base64::engine::general_purpose::STANDARD.decode(&text) {
                Ok(raw) if !raw.is_empty() => sink.write(&raw),
                Ok(_) => {}
                Err(error) => sink.notice(format!("Serial bridge write ignored: {error}")),
            }
        } else {
            sink.write(&frame);
        }
    }
    pending
}

fn handle_control_frame(payload: &[u8], sink: &mut dyn BridgeSink) {
    let text = match std::str::from_utf8(payload) {
        Ok(text) => text.trim(),
        Err(error) => return sink.notice(format!("Serial bridge control ignored: {error}")),
    };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => {
            let dtr = map.get("dtr").and_then(Value::as_bool);
            let rts = map.get("rts").and_then(Value::as_bool);
            sink.control(dtr, rts);
        }
        Ok(_) => sink.notice("Serial bridge control ignored: expected object".into()),
        Err(error) => sink.notice(format!("Serial bridge control ignored: {error}")),
    }
}

enum BridgeMsg {
    Serial(SerialEvent),
    Notice(String),
    StdinClosed,
}

struct LinkSink {
    link: Arc<SerialLink>,
    events: mpsc::Sender<BridgeMsg>,
    failed: bool,
}

impl BridgeSink for LinkSink {
    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.failed {
            return;
        }
        if let Err(error) = self.link.write_all(bytes) {
            self.failed = true;
            let _ = self.events.send(BridgeMsg::Notice(format!(
                "Serial bridge writer stopped: {}",
                error.message
            )));
            let _ = self.events.send(BridgeMsg::StdinClosed);
        }
    }

    fn control(&mut self, dtr: Option<bool>, rts: Option<bool>) {
        if let Err(error) = self.link.set_modem_lines(dtr, rts) {
            let _ = self.events.send(BridgeMsg::Notice(format!(
                "Serial bridge control failed: {}",
                error.message
            )));
        }
    }

    fn notice(&mut self, message: String) {
        let _ = self.events.send(BridgeMsg::Notice(message));
    }
}

/// Raw serial bytes to stdout, stdin (with control frames) to the port. Exits
/// 0 when stdin closes or the device goes away, 1 when the port cannot be
/// opened, 2 when the reader fails.
pub fn bridge(args: BridgeArgs, io: &mut Io<'_>) -> CmdResult {
    let env = EnvDefaults::load();
    let (events_tx, events_rx) = mpsc::channel::<BridgeMsg>();
    let serial_tx = events_tx.clone();
    let link = SerialLink::open(
        serial_options(&args.port, &args.serial, &env),
        Box::new(move |event| {
            let _ = serial_tx.send(BridgeMsg::Serial(event));
        }),
    )?;

    let mut sink = LinkSink {
        link: link.clone(),
        events: events_tx.clone(),
        failed: false,
    };
    let stdin_tx = events_tx;
    std::thread::Builder::new()
        .name("probex-bridge-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = [0u8; 4096];
            let mut pending = Vec::new();
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&buffer[..n]);
                        pending = drain_bridge_stdin(std::mem::take(&mut pending), &mut sink);
                        if sink.failed {
                            return;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        let _ = stdin_tx.send(BridgeMsg::Notice(format!(
                            "Serial bridge writer stopped: {error}"
                        )));
                        break;
                    }
                }
            }
            let _ = stdin_tx.send(BridgeMsg::StdinClosed);
        })
        .map_err(|e| CliError::failed(format!("Cannot start the stdin reader: {e}")))?;

    let code = loop {
        match events_rx.recv() {
            Ok(BridgeMsg::Serial(SerialEvent::Data(bytes))) => {
                if io
                    .out
                    .write_all(&bytes)
                    .and_then(|_| io.out.flush())
                    .is_err()
                {
                    break 0;
                }
            }
            Ok(BridgeMsg::Serial(SerialEvent::Notice(message)))
            | Ok(BridgeMsg::Notice(message)) => {
                report_notice(io, &message);
                let _ = io.err.flush();
            }
            Ok(BridgeMsg::Serial(SerialEvent::Closed { code, message })) => {
                if !message.is_empty() {
                    report_notice(io, &message);
                }
                break if code == 2 { 2 } else { 0 };
            }
            Ok(BridgeMsg::StdinClosed) | Err(_) => break 0,
        }
    };
    link.close();
    Ok(code)
}

// ── monitor ──────────────────────────────────────────────────────────────────

pub fn monitor(args: MonitorArgs, io: &mut Io<'_>) -> CmdResult {
    let env = EnvDefaults::load();
    let options = serial_options(&args.port, &args.serial, &env);
    let line_ending = env.line_ending(args.line_ending.as_deref());
    let log_enabled = env.log_enabled(args.log, args.no_log);
    let with_timestamp = !args.no_timestamp;
    let rx_timestamp = tri(args.rx_timestamp, args.no_rx_timestamp)
        .or_else(|| env.bool("DISPLAY_TIMESTAMP"))
        .unwrap_or(false);
    let local_echo = tri(args.local_echo, args.no_local_echo)
        .or_else(|| env.bool("LOCAL_ECHO"))
        .unwrap_or(false);
    let stop = signals::install();
    let framing = format!(
        "{},{},{},{}",
        options.baudrate, options.bytesize, options.parity, options.stopbits
    );
    let (link, rx) = open_link(options)?;
    let mut logger = if log_enabled {
        let max_bytes = args
            .log_max_bytes
            .or_else(|| env.int("LOG_MAX_BYTES").and_then(|v| u64::try_from(v).ok()))
            .unwrap_or(0);
        let prefix = Path::new(&args.port)
            .file_name()
            .map(|n| n.to_string_lossy().replace('/', "_"))
            .unwrap_or_else(|| "serial".into());
        match SessionLogger::new(&env.log_dir(args.log_dir.as_deref()), &prefix, max_bytes) {
            Ok(logger) => Some(logger),
            Err(error) => {
                link.close();
                return Err(error.into());
            }
        }
    } else {
        None
    };
    let summary = format!(
        "Opening {} @ {framing}. {}",
        args.port,
        logger
            .as_ref()
            .map(|l| format!("Logs: {}", l.path().display()))
            .unwrap_or_else(|| "Logging: disabled".into())
    );
    writeln!(io.err, "{summary}")?;
    writeln!(
        io.err,
        "Type a line and press Enter to send it; Ctrl+C to quit."
    )?;

    let (line_tx, line_rx) = mpsc::channel::<Option<String>>();
    let interactive = std::io::stdin().is_terminal();
    std::thread::Builder::new()
        .name("probex-monitor-stdin".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                match line {
                    Ok(line) => {
                        if line_tx.send(Some(line)).is_err() {
                            return;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = line_tx.send(None);
        })
        .map_err(|e| CliError::failed(format!("Cannot start the stdin reader: {e}")))?;

    let mut splitter = LineSplitter::default();
    let mut failure = None;
    let mut stdin_open = true;
    loop {
        if stop.is_set() {
            break;
        }
        while stdin_open {
            match line_rx.try_recv() {
                Ok(Some(line)) => {
                    let payload = encode_text_payload(&line, line_ending);
                    match link.write_all(&payload) {
                        Ok(_) => {
                            if local_echo {
                                writeln!(io.out, "[TX] {line}")?;
                            }
                            if let Some(logger) = logger.as_mut() {
                                let record = LogRecord::new(
                                    chrono::Local::now().naive_local(),
                                    line.clone(),
                                );
                                let _ =
                                    logger.write(&to_storage_record(&record), with_timestamp, "TX");
                            }
                        }
                        Err(error) => report_notice(io, &error.message),
                    }
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    stdin_open = false;
                    if interactive {
                        stop.set();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(SerialEvent::Data(bytes)) => {
                if args.hex {
                    writeln!(io.out, "{}", hex_dump(&bytes))?;
                } else if rx_timestamp {
                    for record in splitter.push(&bytes) {
                        writeln!(io.out, "{}", record.format(true))?;
                        log_rx(&mut logger, &record, with_timestamp);
                    }
                } else {
                    io.out.write_all(&bytes)?;
                }
                if args.hex || !rx_timestamp {
                    for record in splitter.push(&bytes) {
                        log_rx(&mut logger, &record, with_timestamp);
                    }
                }
                io.out.flush()?;
            }
            Ok(SerialEvent::Notice(message)) => report_notice(io, &message),
            Ok(SerialEvent::Closed { code, message }) => {
                if code != 0 {
                    failure = Some(message);
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(record) = splitter.flush() {
        log_rx(&mut logger, &record, with_timestamp);
    }
    link.close();
    writeln!(io.err)?;
    match logger.as_mut() {
        Some(logger) => {
            let _ = logger.close();
            writeln!(io.err, "Session saved:")?;
            for path in logger.paths() {
                writeln!(io.err, "  {}", path.display())?;
            }
        }
        None => writeln!(
            io.err,
            "Logging was disabled (--no-log). No session file saved."
        )?,
    }
    match failure {
        Some(message) => Err(CliError::failed(message)),
        None => Ok(0),
    }
}

fn to_storage_record(record: &LogRecord) -> probex_storage::logging_utils::LogRecord {
    let mut out =
        probex_storage::logging_utils::LogRecord::new(record.timestamp, record.text.clone());
    out.raw = record.raw.clone();
    out
}

fn log_rx(logger: &mut Option<SessionLogger>, record: &LogRecord, with_timestamp: bool) {
    if let Some(logger) = logger.as_mut() {
        let _ = logger.write(&to_storage_record(record), with_timestamp, "RX");
    }
}

// ── track ────────────────────────────────────────────────────────────────────

pub fn track(args: TrackArgs, io: &mut Io<'_>) -> CmdResult {
    if args.keyword.is_empty() {
        return Err(CliError::failed("--keyword is required"));
    }
    let env = EnvDefaults::load();
    let options = serial_options(&args.port, &args.serial, &env);
    let metadata = SessionMetadata {
        module: args.module.clone(),
        port: Some(args.port.clone()),
        baudrate: Some(i64::from(options.baudrate)),
        ..SessionMetadata::default()
    };
    let mut tracker = LogTracker::new(
        &args.keyword,
        args.window,
        args.regex,
        args.max_events,
        Some(metadata),
    )?;
    let stop = signals::install();
    let baudrate = options.baudrate;
    let (link, rx) = open_link(options)?;
    writeln!(
        io.out,
        "Tracking '{}'{} on {} @ {baudrate} — window: +/-{} lines",
        args.keyword,
        if args.regex { " (regex)" } else { "" },
        args.port,
        args.window
    )?;
    writeln!(io.out, "Press Ctrl+C to stop and generate report.\n")?;
    let mut splitter = LineSplitter::default();
    let mut failure = None;
    let mut warned = false;
    while !stop.is_set() {
        match next_records(&rx, &mut splitter, IDLE_FLUSH, io) {
            Step::Records(records) => {
                for record in records {
                    if tracker.on_line(record) {
                        print_track_status(&tracker, io)?;
                        if tracker.limit_warned() && !warned {
                            warned = true;
                            writeln!(
                                io.err,
                                "\n[WARNING] Event limit ({}) reached; oldest events are being discarded.",
                                args.max_events
                            )?;
                        }
                    }
                }
            }
            Step::Closed(code, message) => {
                if code != 0 {
                    failure = Some(message);
                }
                break;
            }
        }
    }
    link.close();
    if let Some(message) = failure {
        return Err(CliError::failed(format!("Serial error: {message}")));
    }
    writeln!(io.out, "\n\nTracking stopped.")?;
    writeln!(
        io.out,
        "Hits: {} | Lines processed: {}",
        tracker.hit_count(),
        tracker.line_count()
    )?;
    if tracker.events_discarded() > 0 {
        writeln!(
            io.out,
            "Event limit ({}) exceeded; {} oldest events discarded.",
            args.max_events,
            tracker.events_discarded()
        )?;
    }
    let output = args.output.clone().unwrap_or_else(|| {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        AppPaths::resolve()
            .sessions_dir()
            .join(format!("track-{stamp}.md"))
    });
    let saved = save_report(&tracker.generate_report(), &output)
        .map_err(|e| CliError::failed(format!("Cannot write {}: {e}", output.display())))?;
    writeln!(io.out, "Report saved to: {}", saved.display())?;
    Ok(0)
}

fn print_track_status(tracker: &LogTracker, io: &mut Io<'_>) -> std::io::Result<()> {
    let last = tracker.events().last();
    let (line_number, preview) = match last {
        Some(event) => {
            let text = event.match_line.trim();
            let mut preview: String = text.chars().take(80).collect();
            if text.chars().count() > 80 {
                preview.push_str("...");
            }
            (format!("{}", event.match_line_number), preview)
        }
        None => ("-".into(), String::new()),
    };
    write!(
        io.out,
        "\rHits: {} | Last: L{line_number} '{preview}'{}",
        tracker.hit_count(),
        " ".repeat(20)
    )?;
    io.out.flush()
}

// ── observe ──────────────────────────────────────────────────────────────────

/// Runs `observe.yaml` verify scripts with the local Python interpreter
/// (`PROBEX_PYTHON`, else `python3`/`python`).
struct ProcessVerifyRunner;

impl ProcessVerifyRunner {
    fn interpreter() -> String {
        std::env::var("PROBEX_PYTHON")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    "python".into()
                } else {
                    "python3".into()
                }
            })
    }
}

impl VerifyRunner for ProcessVerifyRunner {
    fn run(&self, request: &VerifyRequest) -> VerifyScriptResult {
        let script_path = request.script_path.display().to_string();
        let spawned = std::process::Command::new(Self::interpreter())
            .arg(&request.script_path)
            .current_dir(&request.cwd)
            .envs(request.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                return VerifyScriptResult {
                    script_path,
                    passed: false,
                    exit_code: -1,
                    stderr: error.to_string(),
                    ..VerifyScriptResult::default()
                }
            }
        };
        let read_pipe = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                String::from_utf8_lossy(&bytes).trim().to_string()
            })
        };
        let stdout = read_pipe(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let stderr = read_pipe(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let deadline = Instant::now() + request.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break None,
            }
        };
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        match status {
            Some(status) => {
                let exit_code = status.code().unwrap_or(-1);
                VerifyScriptResult {
                    script_path,
                    passed: exit_code == 0,
                    exit_code,
                    stdout,
                    stderr,
                    ..VerifyScriptResult::default()
                }
            }
            None => VerifyScriptResult {
                script_path,
                passed: false,
                exit_code: -1,
                timeout: true,
                ..VerifyScriptResult::default()
            },
        }
    }
}

fn write_report(path: &Path, markdown: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, markdown)
        .map_err(|e| CliError::failed(format!("Cannot write {}: {e}", path.display())))
}

pub fn observe(args: ObserveArgs, io: &mut Io<'_>) -> CmdResult {
    if !args.config.exists() {
        return Err(CliError::failed(format!(
            "Config file not found: {}",
            args.config.display()
        )));
    }
    let mut config = parse_observe_config(&args.config)
        .map_err(|e| CliError::failed(format!("Config error: {}", e.message)))?;
    if let Some(port) = args.port.as_deref().filter(|p| !p.is_empty()) {
        config.port = port.to_string();
    }
    if let Some(baud) = args.baud.filter(|b| *b != 0) {
        config.baudrate = baud;
    }
    if args.dry_run {
        writeln!(io.out, "{}", dry_run_summary(&config))?;
        return Ok(0);
    }
    if let Some(log_path) = &args.verify_only {
        return observe_replay(config, log_path, args.output.as_deref(), io);
    }
    if config.port.trim().eq_ignore_ascii_case("auto") {
        let payload = probex_device::ports::cli_ports_payload(false)?;
        let first = payload
            .get("ports")
            .and_then(Value::as_array)
            .and_then(|ports| ports.first())
            .and_then(|port| port.get("device"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let Some(device) = first else {
            return Err(CliError::failed(
                "No serial ports found for observe port:auto",
            ));
        };
        writeln!(io.out, "Resolved observe port:auto -> {device}")?;
        config.port = device;
    }
    let baudrate = u32::try_from(config.baudrate)
        .map_err(|_| CliError::failed(format!("Invalid baudrate: {}", config.baudrate)))?;
    let options = SerialOptions {
        port: config.port.clone(),
        baudrate,
        ..SerialOptions::default()
    };
    let stop = signals::install();
    let (link, rx) = open_link(options)?;
    writeln!(
        io.out,
        "Observing on {} @ {} — {} watch item(s)",
        config.port,
        config.baudrate,
        config.watch.len()
    )?;
    if config.capture_duration > 0 {
        writeln!(io.out, "Auto-stop after {}s", config.capture_duration)?;
    } else {
        writeln!(io.out, "Press Ctrl+C to stop and generate report.")?;
    }
    writeln!(io.out)?;

    let watch_names: Vec<String> = config.watch.iter().map(|w| w.name.clone()).collect();
    let session = config.session.clone();
    let capture_duration = config.capture_duration;
    let mut engine = ObserveEngine::new(config);
    engine.start();
    let started = Instant::now();
    let mut splitter = LineSplitter::default();
    let mut failure = None;
    'outer: while !stop.is_set() {
        match next_records(&rx, &mut splitter, IDLE_FLUSH, io) {
            Step::Records(records) => {
                for record in records {
                    if capture_duration > 0
                        && started.elapsed().as_secs_f64() >= capture_duration as f64
                    {
                        writeln!(io.out, "\nCapture duration reached, stopping...")?;
                        break 'outer;
                    }
                    engine.on_line(record);
                    print_observe_status(&engine, &watch_names, io)?;
                }
                if capture_duration > 0
                    && started.elapsed().as_secs_f64() >= capture_duration as f64
                {
                    writeln!(io.out, "\nCapture duration reached, stopping...")?;
                    break;
                }
            }
            Step::Closed(code, message) => {
                if code != 0 {
                    failure = Some(message);
                }
                break;
            }
        }
    }
    engine.stop();
    link.close();
    if let Some(message) = failure {
        return Err(CliError::failed(format!("Serial error: {message}")));
    }
    writeln!(io.out, "\nObservation stopped.")?;
    writeln!(
        io.out,
        "Hits: {} | Lines: {}",
        engine.hit_count(),
        engine.line_count()
    )?;
    let report = engine.generate_report(Some(&ProcessVerifyRunner));
    let output = args.output.clone().unwrap_or_else(|| {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        AppPaths::resolve()
            .sessions_dir()
            .join(format!("{session}-{stamp}.md"))
    });
    write_report(&output, &format_report_markdown(&report))?;
    writeln!(io.out, "Report saved to: {}", output.display())?;
    writeln!(
        io.out,
        "Overall: {}",
        if report.passed() { "PASS" } else { "FAIL" }
    )?;
    Ok(0)
}

fn print_observe_status(
    engine: &ObserveEngine,
    names: &[String],
    io: &mut Io<'_>,
) -> std::io::Result<()> {
    let mut parts = vec![
        format!("Lines: {}", engine.line_count()),
        format!("Elapsed: {}s", engine.elapsed_seconds() as u64),
    ];
    for name in names {
        let short: String = name.chars().take(12).collect();
        parts.push(format!("[{short}]: {}", engine.hit_count_for(name)));
    }
    write!(io.out, "\r{}{}", parts.join(" | "), " ".repeat(30))?;
    io.out.flush()
}

/// `--verify-only LOG`: replay an existing log through the watch items and
/// assertions, run the verify script against it, and write the report.
fn observe_replay(
    mut config: probex_analysis::observe::ObserveConfig,
    log_path: &Path,
    output: Option<&Path>,
    io: &mut Io<'_>,
) -> CmdResult {
    if !log_path.exists() {
        return Err(CliError::failed(format!(
            "Log file not found: {}",
            log_path.display()
        )));
    }
    let resolved = std::fs::canonicalize(log_path).unwrap_or_else(|_| log_path.to_path_buf());
    config.full_log = resolved.display().to_string();
    let bytes = std::fs::read(&resolved)?;
    let text = probex_analysis::util::universal_newlines(&String::from_utf8_lossy(&bytes));
    let session = config.session.clone();
    let mut engine = ObserveEngine::new(config).without_full_log_writer();
    engine.start();
    for line in probex_analysis::util::py_splitlines(&text) {
        engine.on_line(LogRecord::new(chrono::Local::now().naive_local(), line));
    }
    engine.stop();
    let report = engine.generate_report(Some(&ProcessVerifyRunner));
    let output = output.map(Path::to_path_buf).unwrap_or_else(|| {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        AppPaths::resolve()
            .sessions_dir()
            .join(format!("{session}-verify-{stamp}.md"))
    });
    write_report(&output, &format_report_markdown(&report))?;
    writeln!(
        io.out,
        "Hits: {} | Lines: {}",
        engine.hit_count(),
        engine.line_count()
    )?;
    writeln!(io.out, "Verify report saved to: {}", output.display())?;
    writeln!(
        io.out,
        "Overall: {}",
        if report.passed() { "PASS" } else { "FAIL" }
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        writes: Vec<Vec<u8>>,
        controls: Vec<(Option<bool>, Option<bool>)>,
        notices: Vec<String>,
    }

    impl BridgeSink for Recorder {
        fn write(&mut self, bytes: &[u8]) {
            self.writes.push(bytes.to_vec());
        }
        fn control(&mut self, dtr: Option<bool>, rts: Option<bool>) {
            self.controls.push((dtr, rts));
        }
        fn notice(&mut self, message: String) {
            self.notices.push(message);
        }
    }

    #[test]
    fn bridge_stdin_passes_raw_bytes_and_decodes_frames() {
        let mut sink = Recorder::default();
        let input =
            b"AT\r\x1dPROBEX_CONTROL {\"dtr\":true,\"rts\":false}\n\x1dPROBEX_WRITE QVQNCg==\nok"
                .to_vec();
        let rest = drain_bridge_stdin(input, &mut sink);
        assert!(rest.is_empty());
        assert_eq!(
            sink.writes,
            vec![b"AT\r".to_vec(), b"AT\r\n".to_vec(), b"ok".to_vec()]
        );
        assert_eq!(sink.controls, vec![(Some(true), Some(false))]);
    }

    #[test]
    fn bridge_stdin_keeps_an_unterminated_frame_for_later() {
        let mut sink = Recorder::default();
        let rest = drain_bridge_stdin(b"x\x1dPROBEX_WRI".to_vec(), &mut sink);
        assert_eq!(rest, b"\x1dPROBEX_WRI");
        assert_eq!(sink.writes, vec![b"x".to_vec()]);
        let mut more = rest;
        more.extend_from_slice(b"TE QQ==\n");
        assert!(drain_bridge_stdin(more, &mut sink).is_empty());
        assert_eq!(sink.writes.last().unwrap(), b"A");
    }

    #[test]
    fn bridge_stdin_reports_bad_frames_and_forwards_unknown_ones() {
        let mut sink = Recorder::default();
        drain_bridge_stdin(
            b"\x1dPROBEX_CONTROL [1]\n\x1dPROBEX_WRITE !!\n\x1dOTHER\n".to_vec(),
            &mut sink,
        );
        assert_eq!(sink.notices.len(), 2, "{:?}", sink.notices);
        assert!(sink.notices[0].contains("expected object"));
        assert_eq!(sink.writes, vec![b"\x1dOTHER\n".to_vec()]);
    }

    #[test]
    fn progress_line_matches_the_desktop_regex() {
        let line = progress_line(512, 2048, "xmodem block 4");
        assert_eq!(line, "Sending 512/2048 bytes (25%) [xmodem block 4]");
        let pattern = regex_lite(&line);
        assert_eq!(pattern, Some((512, 2048, 25)));
        assert_eq!(progress_line(0, 0, "raw"), "Sending 0/0 bytes (100%) [raw]");
    }

    /// `(\d+)\s*/\s*(\d+)\s+bytes\s*\(\s*(\d+)%\s*\)` without a regex dependency.
    fn regex_lite(text: &str) -> Option<(u64, u64, u64)> {
        let (head, tail) = text.split_once(" bytes (")?;
        let (sent, total) = head.rsplit(' ').next()?.split_once('/')?;
        let percent = tail.split_once("%)")?.0;
        Some((
            sent.parse().ok()?,
            total.parse().ok()?,
            percent.parse().ok()?,
        ))
    }

    #[test]
    fn line_splitter_splits_and_flushes_partial_lines() {
        let mut splitter = LineSplitter::default();
        let records = splitter.push(b"one\r\ntw");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].text, "one");
        assert_eq!(records[0].raw, b"one\r\n");
        assert!(splitter
            .push(b"o\nthree")
            .iter()
            .map(|r| r.text.as_str())
            .eq(["two"]));
        assert_eq!(splitter.flush().unwrap().text, "three");
        assert!(splitter.flush().is_none());
    }

    #[test]
    fn command_lines_skip_blank_and_comment_lines() {
        assert_eq!(
            load_command_lines("AT\n\n# c\n  ATI \n", true),
            ["AT", "ATI"]
        );
        assert_eq!(load_command_lines("AT\n# c\n", false), ["AT", "# c"]);
    }

    #[test]
    fn serial_options_flags_win_over_env_and_env_over_defaults() {
        let env = EnvDefaults::from_pairs(&[
            ("SERIAL_DEFAULT_BAUDRATE", "921600"),
            ("SERIAL_DEFAULT_PARITY", "e"),
            ("SERIAL_DEFAULT_DTR", "true"),
            ("SERIAL_DEFAULT_LINE_ENDING", "lf"),
        ]);
        let from_env = serial_options("/dev/ttyUSB0", &SerialArgs::default(), &env);
        assert_eq!(from_env.baudrate, 921_600);
        assert_eq!(from_env.parity, "E");
        assert_eq!(from_env.dtr, Some(true));
        assert_eq!(from_env.rts, None);
        assert_eq!(env.line_ending(None), "lf");
        assert_eq!(env.line_ending(Some("cr")), "cr");

        let flags = SerialArgs {
            baudrate: Some(9600),
            no_dtr: true,
            rtscts: true,
            ..SerialArgs::default()
        };
        let explicit = serial_options("COM3", &flags, &env);
        assert_eq!(explicit.baudrate, 9600);
        assert_eq!(explicit.dtr, Some(false));
        assert!(explicit.rtscts);

        let none = serial_options("COM3", &SerialArgs::default(), &EnvDefaults::default());
        assert_eq!(
            none,
            SerialOptions {
                port: "COM3".into(),
                ..SerialOptions::default()
            }
        );
    }
}
