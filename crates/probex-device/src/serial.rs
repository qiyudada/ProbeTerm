//! Serial engine.
//!
//! Behaviour mirrors the Python `SerialEngine` + `probex bridge` pair it
//! replaces:
//!
//! * DTR/RTS are driven to the configured level (default **low**) immediately
//!   after the port opens, so a module whose debug UART wires DTR to reset is not
//!   kicked into AT mode on connect.
//! * A dedicated reader thread pulls bytes as soon as they arrive and hands
//!   every chunk to a sink. The sink must not block for long; the runtime fans
//!   chunks out to the capture writer and the (lossy) UI channel.
//! * When DSR/CD were asserted at open time and both drop for 1.5 s, the link is
//!   treated as powered off and closed with the same message the bridge printed.
//! * On POSIX the configured baud rate is re-applied when another process
//!   changes the tty's termios behind our back.
//! * Ports are opened exclusively (TIOCEXCL on Unix, exclusive by default on
//!   Windows), so an external agent cannot open a port the app already holds.
//! * Windows serial handles are never inheritable. Child processes started by
//!   the app (WebView2 helpers, agent CLIs, MCP servers) must not keep a COM
//!   port open after the owning session or app exits.

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use probex_domain::{ErrorCode, ProbeXError};
use serde::{Deserialize, Serialize};
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};

const READ_TIMEOUT: Duration = Duration::from_millis(20);
const READ_BUFFER: usize = 64 * 1024;
const MODEM_POLL: Duration = Duration::from_millis(250);
const MODEM_INACTIVE_LIMIT: Duration = Duration::from_millis(1500);
const BAUD_GUARD_INTERVAL: Duration = Duration::from_secs(1);
/// Idle poll period of the Windows reader; bounds the extra echo latency.
#[cfg(windows)]
const WINDOWS_IDLE_POLL: Duration = Duration::from_millis(2);

/// Serial options in the shape the desktop API receives them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerialOptions {
    pub port: String,
    pub baudrate: u32,
    pub bytesize: u8,
    pub parity: String,
    pub stopbits: f32,
    pub xonxoff: bool,
    pub rtscts: bool,
    pub dsrdtr: bool,
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
}

impl Default for SerialOptions {
    fn default() -> Self {
        Self {
            port: String::new(),
            baudrate: 115_200,
            bytesize: 8,
            parity: "N".into(),
            stopbits: 1.0,
            xonxoff: false,
            rtscts: false,
            dsrdtr: false,
            dtr: None,
            rts: None,
        }
    }
}

/// What the reader thread reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialEvent {
    Data(Vec<u8>),
    /// Diagnostic text; the legacy bridge wrote these to stderr.
    Notice(String),
    /// The link ended. `code` follows the bridge's exit codes: 0 = closed by
    /// us, 2 = reader failure, 3 = modem lines dropped.
    Closed {
        code: i32,
        message: String,
    },
}

pub type SerialSink = Box<dyn FnMut(SerialEvent) + Send + 'static>;

/// An open serial port with a running reader.
pub struct SerialLink {
    options: SerialOptions,
    writer: Mutex<Option<Box<dyn SerialPort>>>,
    stop: Arc<AtomicBool>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for SerialLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SerialLink")
            .field("port", &self.options.port)
            .finish()
    }
}

pub fn normalize_port_name(port: &str) -> String {
    let text = port.trim();
    if cfg!(windows) {
        let upper = text.to_ascii_uppercase();
        if let Some(rest) = upper.strip_prefix(r"\\.\") {
            return rest.to_string();
        }
        return upper;
    }
    text.to_string()
}

fn data_bits(value: u8) -> Result<DataBits, ProbeXError> {
    Ok(match value {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        8 => DataBits::Eight,
        other => {
            return Err(ProbeXError::bad_request(format!(
                "Unsupported data bits: {other}"
            )))
        }
    })
}

fn parity(value: &str) -> Result<Parity, ProbeXError> {
    Ok(match value.trim().to_ascii_uppercase().as_str() {
        "" | "N" | "NONE" => Parity::None,
        "E" | "EVEN" => Parity::Even,
        "O" | "ODD" => Parity::Odd,
        // The serialport crate has no mark/space; they are rarely used on
        // debug UARTs and the honest answer is to refuse rather than guess.
        "M" | "MARK" | "S" | "SPACE" => {
            return Err(ProbeXError::new(
                ErrorCode::Unsupported,
                format!("Parity {value} (mark/space) is not supported by the serial backend"),
            ))
        }
        other => {
            return Err(ProbeXError::bad_request(format!(
                "Unsupported parity: {other}"
            )))
        }
    })
}

fn stop_bits(value: f32) -> (StopBits, Option<String>) {
    if (value - 2.0).abs() < f32::EPSILON {
        (StopBits::Two, None)
    } else if (value - 1.5).abs() < f32::EPSILON {
        (
            StopBits::Two,
            Some("1.5 stop bits are not supported by the serial backend; using 2.".into()),
        )
    } else {
        (StopBits::One, None)
    }
}

/// Turn an open failure into the bridge's one-line explanation.
pub fn describe_open_error(port: &str, err: &serialport::Error) -> ProbeXError {
    let message = err.to_string();
    let lower = message.to_ascii_lowercase();
    let label = format!("Failed to open serial port {port}:");
    let (code, text) = if matches!(err.kind, serialport::ErrorKind::NoDevice)
        || lower.contains("no such file")
        || lower.contains("cannot find the file")
        || lower.contains("not found")
    {
        (
            ErrorCode::PortNotFound,
            format!("{label} port not found. Check the connection and the port name."),
        )
    } else if lower.contains("busy")
        || lower.contains("in use")
        || lower.contains("resource temporarily")
    {
        (
            ErrorCode::PortBusy,
            format!("{label} port is in use by another program. Close it and retry."),
        )
    } else if matches!(
        err.kind,
        serialport::ErrorKind::Io(ErrorKind::PermissionDenied)
    ) || lower.contains("permission denied")
        || lower.contains("access is denied")
    {
        let hint = if cfg!(unix) {
            " On Linux add your user to the device group (usually `dialout`: `sudo usermod -aG dialout $USER`), then log in again."
        } else {
            ""
        };
        (
            ErrorCode::PermissionDenied,
            format!(
                "{label} access denied — the port is in use by another program or you lack permission. Close other apps using the port and retry.{hint}"
            ),
        )
    } else {
        (ErrorCode::DeviceError, format!("{label} {message}"))
    };
    ProbeXError::new(code, text).with_source("serial.open")
}

fn describe_read_error(port: &str, err: &std::io::Error) -> String {
    let lower = err.to_string().to_ascii_lowercase();
    if lower.contains("multiple access")
        || lower.contains("returned no data")
        || lower.contains("device disconnected")
    {
        format!(
            "Serial port {port} is in use by another program (or the device was disconnected). Close the other program and retry."
        )
    } else {
        format!("Serial bridge reader stopped: {err}")
    }
}

fn write_bytes<W: Write + ?Sized>(port: &mut W, bytes: &[u8]) -> Result<usize, ProbeXError> {
    // COMPort::flush calls FlushFileBuffers: an unbounded drain under flow
    // control, not a prerequisite for sending bytes. Never drain per keystroke.
    port.write_all(bytes).map_err(|e| {
        ProbeXError::new(ErrorCode::DeviceError, format!("Serial write failed: {e}"))
    })?;
    Ok(bytes.len())
}

#[cfg(windows)]
fn make_handle_non_inheritable(handle: RawHandle) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};

    if unsafe { SetHandleInformation(handle as _, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Duplicate the port for the reader thread without marking the new handle
/// inheritable. `serialport`'s own `try_clone()` passes `bInheritHandle=TRUE`
/// to `DuplicateHandle`, which lets WebView2 or an agent/MCP child inherit the
/// COM handle and keep the port occupied after ProbeTerm exits.
#[cfg(windows)]
fn duplicate_port_non_inheritable(
    port: &serialport::COMPort,
) -> std::io::Result<serialport::COMPort> {
    use windows_sys::Win32::Foundation::{
        DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let process = unsafe { GetCurrentProcess() };
    let mut duplicate: HANDLE = INVALID_HANDLE_VALUE;
    let duplicated = unsafe {
        DuplicateHandle(
            process,
            port.as_raw_handle() as HANDLE,
            process,
            &mut duplicate,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated == 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut cloned = unsafe { serialport::COMPort::from_raw_handle(duplicate as RawHandle) };
    make_handle_non_inheritable(duplicate as RawHandle)?;
    cloned
        .set_timeout(READ_TIMEOUT)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(cloned)
}

impl SerialLink {
    /// Open the port and start reading. Events go to `sink` from a background
    /// thread until [`SerialLink::close`] or a link failure.
    pub fn open(options: SerialOptions, mut sink: SerialSink) -> Result<Arc<Self>, ProbeXError> {
        let port_name = normalize_port_name(&options.port);
        if port_name.is_empty() {
            return Err(ProbeXError::bad_request("Missing required field: port"));
        }
        let parity = parity(&options.parity)?;
        let (stop, stop_note) = stop_bits(options.stopbits);
        let flow = if options.rtscts {
            FlowControl::Hardware
        } else if options.xonxoff {
            FlowControl::Software
        } else {
            FlowControl::None
        };

        let builder = serialport::new(port_name.clone(), options.baudrate)
            .data_bits(data_bits(options.bytesize)?)
            .parity(parity)
            .stop_bits(stop)
            .flow_control(flow)
            .timeout(READ_TIMEOUT);

        #[cfg(unix)]
        let (mut port, reader_port): (Box<dyn SerialPort>, Box<dyn SerialPort>) = {
            let mut tty = builder
                .open_native()
                .map_err(|e| describe_open_error(&port_name, &e))?;
            // Explicit even though it's the default: another program (or an
            // external agent) must not be able to open a port we hold.
            let _ = tty.set_exclusive(true);
            let reader = tty.try_clone().map_err(|e| {
                ProbeXError::new(
                    ErrorCode::DeviceError,
                    format!("Cannot clone serial handle: {e}"),
                )
            })?;
            (Box::new(tty), reader)
        };
        #[cfg(windows)]
        let (mut port, reader_port): (Box<dyn SerialPort>, Box<dyn SerialPort>) = {
            let tty = builder
                .open_native()
                .map_err(|e| describe_open_error(&port_name, &e))?;
            make_handle_non_inheritable(tty.as_raw_handle()).map_err(|e| {
                ProbeXError::new(
                    ErrorCode::DeviceError,
                    format!("Cannot protect serial handle: {e}"),
                )
            })?;
            let reader = duplicate_port_non_inheritable(&tty).map_err(|e| {
                ProbeXError::new(
                    ErrorCode::DeviceError,
                    format!("Cannot duplicate serial handle: {e}"),
                )
            })?;
            (Box::new(tty), Box::new(reader))
        };
        #[cfg(not(any(unix, windows)))]
        let (mut port, reader_port): (Box<dyn SerialPort>, Box<dyn SerialPort>) = {
            let port = builder
                .open()
                .map_err(|e| describe_open_error(&port_name, &e))?;
            let reader = port.try_clone().map_err(|e| {
                ProbeXError::new(
                    ErrorCode::DeviceError,
                    format!("Cannot clone serial handle: {e}"),
                )
            })?;
            (port, reader)
        };

        // Same order and default as the Python engine: drive the lines to the
        // configured level (low unless asked otherwise) right after open.
        // Some USB modem interfaces reject the ioctl (EPIPE/ETIMEDOUT); pyserial
        // fell back to skipping it, which is what tolerating the error does here.
        let mut notices = Vec::new();
        if let Some(note) = stop_note {
            notices.push(note);
        }
        if options.dsrdtr {
            notices.push(
                "DSR/DTR flow control is not supported by the serial backend; continuing without it."
                    .into(),
            );
        } else if let Err(err) = port.write_data_terminal_ready(options.dtr.unwrap_or(false)) {
            // Expected on interfaces without modem control (PTYs, some CDC
            // ports); the Python engine skipped the lines silently too.
            tracing::debug!("{port_name}: DTR not set: {err}");
        }
        if !options.rtscts {
            if let Err(err) = port.write_request_to_send(options.rts.unwrap_or(false)) {
                tracing::debug!("{port_name}: RTS not set: {err}");
            }
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        for note in notices {
            sink(SerialEvent::Notice(note));
        }

        let link = Arc::new(Self {
            options: options.clone(),
            writer: Mutex::new(Some(port)),
            stop: stop_flag.clone(),
            reader: Mutex::new(None),
        });

        let thread_port_name = port_name.clone();
        let baudrate = options.baudrate;
        let handle = std::thread::Builder::new()
            .name(format!("serial-reader-{thread_port_name}"))
            .spawn(move || reader_loop(reader_port, thread_port_name, baudrate, stop_flag, sink))
            .map_err(|e| ProbeXError::app(format!("Cannot start serial reader: {e}")))?;
        *link.reader.lock().unwrap() = Some(handle);
        Ok(link)
    }

    pub fn options(&self) -> &SerialOptions {
        &self.options
    }

    pub fn is_open(&self) -> bool {
        !self.stop.load(Ordering::SeqCst)
    }

    fn closed_error(&self) -> ProbeXError {
        ProbeXError::new(
            ErrorCode::SessionNotConnected,
            format!("Serial port {} is not open", self.options.port),
        )
    }

    /// Submit all bytes without waiting for the transmit queue to drain.
    /// Callers serialise frames with the session write lock; this only guards
    /// the OS handle.
    pub fn write_all(&self, bytes: &[u8]) -> Result<usize, ProbeXError> {
        if !self.is_open() {
            return Err(self.closed_error());
        }
        let mut writer = self.writer.lock().unwrap();
        let port = writer.as_mut().ok_or_else(|| self.closed_error())?;
        write_bytes(port.as_mut(), bytes)
    }

    /// Explicit transmit drain for file-transfer protocol boundaries only.
    /// On Windows this can wait indefinitely when flow control blocks output.
    pub fn flush(&self) -> Result<(), ProbeXError> {
        let mut writer = self.writer.lock().unwrap();
        let port = writer.as_mut().ok_or_else(|| self.closed_error())?;
        port.flush().map_err(|e| {
            ProbeXError::new(ErrorCode::DeviceError, format!("Serial flush failed: {e}"))
        })
    }

    /// Hold the serial BREAK condition for `duration`, then release it.
    pub fn send_break(&self, duration: std::time::Duration) -> Result<(), ProbeXError> {
        if !self.is_open() {
            return Err(self.closed_error());
        }
        {
            let mut writer = self.writer.lock().unwrap();
            let port = writer.as_mut().ok_or_else(|| self.closed_error())?;
            port.set_break().map_err(|error| {
                ProbeXError::new(
                    ErrorCode::DeviceError,
                    format!("Cannot start serial BREAK: {error}"),
                )
            })?;
        }
        std::thread::sleep(duration.min(std::time::Duration::from_secs(5)));
        let mut writer = self.writer.lock().unwrap();
        let port = writer.as_mut().ok_or_else(|| self.closed_error())?;
        port.clear_break().map_err(|error| {
            ProbeXError::new(
                ErrorCode::DeviceError,
                format!("Cannot release serial BREAK: {error}"),
            )
        })
    }

    pub fn set_modem_lines(&self, dtr: Option<bool>, rts: Option<bool>) -> Result<(), ProbeXError> {
        let mut writer = self.writer.lock().unwrap();
        let port = writer.as_mut().ok_or_else(|| self.closed_error())?;
        if let Some(level) = dtr {
            port.write_data_terminal_ready(level).map_err(|e| {
                ProbeXError::new(ErrorCode::DeviceError, format!("Cannot set DTR: {e}"))
            })?;
        }
        if let Some(level) = rts {
            port.write_request_to_send(level).map_err(|e| {
                ProbeXError::new(ErrorCode::DeviceError, format!("Cannot set RTS: {e}"))
            })?;
        }
        Ok(())
    }

    /// Stop the reader and release the OS handle. Returns once the reader has
    /// exited (bounded by the read timeout), so the port can be reopened by any
    /// program immediately afterwards.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let handle = self.reader.lock().unwrap().take();
        if let Some(handle) = handle {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
        // Close the primary OS handle now rather than waiting for every
        // Arc<SerialLink> (in-flight transfer, API call, etc.) to drop. A
        // short bound covers an active write while still letting close finish
        // if a Windows flush is blocked by hardware flow control.
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match self.writer.try_lock() {
                Ok(mut writer) => {
                    let _ = writer.take();
                    break;
                }
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    let _ = poisoned.into_inner().take();
                    break;
                }
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    tracing::warn!(
                        port = %self.options.port,
                        "serial writer is still busy during close; the handle will release when active I/O returns"
                    );
                    break;
                }
            }
        }
    }
}

impl Drop for SerialLink {
    fn drop(&mut self) {
        self.close();
    }
}

fn modem_snapshot(port: &mut Box<dyn SerialPort>) -> (Option<bool>, Option<bool>) {
    (
        port.read_data_set_ready().ok(),
        port.read_carrier_detect().ok(),
    )
}

/// One read for the reader thread.
///
/// Windows: serialport opens COM ports for synchronous I/O and the reader's
/// handle is a DuplicateHandle of the writer's, so both share one file object --
/// and Windows serialises synchronous I/O on a file object. A blocking ReadFile
/// therefore held up every keystroke's WriteFile until the read timed out, and
/// the reader could win the race again straight after, so typed characters
/// stalled at random. Only read what is already queued (ReadFile then returns at
/// once) and nap between polls, so the file object is never held while idle.
#[cfg(windows)]
fn read_ready(port: &mut Box<dyn SerialPort>, buffer: &mut [u8]) -> std::io::Result<usize> {
    let queued = port.bytes_to_read().map_err(std::io::Error::from)? as usize;
    if queued == 0 {
        std::thread::sleep(WINDOWS_IDLE_POLL);
        return Ok(0);
    }
    let len = queued.min(buffer.len());
    port.read(&mut buffer[..len])
}

/// POSIX reads and writes use separate descriptors and never block each other.
#[cfg(not(windows))]
fn read_ready(port: &mut Box<dyn SerialPort>, buffer: &mut [u8]) -> std::io::Result<usize> {
    port.read(buffer)
}

fn reader_loop(
    mut port: Box<dyn SerialPort>,
    port_name: String,
    baudrate: u32,
    stop: Arc<AtomicBool>,
    mut sink: SerialSink,
) {
    let mut buffer = vec![0u8; READ_BUFFER];
    let (dsr0, cd0) = modem_snapshot(&mut port);
    let watch_dsr = dsr0 == Some(true);
    let watch_cd = cd0 == Some(true);
    let mut inactive_since: Option<Instant> = None;
    let mut last_modem_poll = Instant::now();
    let mut last_baud_check = Instant::now();
    let mut guard_baud = cfg!(unix);

    let exit = loop {
        if stop.load(Ordering::SeqCst) {
            break (0, String::new());
        }
        match read_ready(&mut port, &mut buffer) {
            Ok(0) => {}
            Ok(n) => sink(SerialEvent::Data(buffer[..n].to_vec())),
            Err(err)
                if err.kind() == ErrorKind::TimedOut || err.kind() == ErrorKind::Interrupted => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => std::thread::sleep(READ_TIMEOUT),
            Err(err) => break (2, describe_read_error(&port_name, &err)),
        }

        if (watch_dsr || watch_cd) && last_modem_poll.elapsed() >= MODEM_POLL {
            last_modem_poll = Instant::now();
            let (dsr, cd) = modem_snapshot(&mut port);
            let mut watched = Vec::new();
            if watch_dsr {
                watched.push(("DSR", dsr));
            }
            if watch_cd {
                watched.push(("CD", cd));
            }
            if watched.iter().all(|(_, v)| *v == Some(false)) {
                let since = *inactive_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= MODEM_INACTIVE_LIMIT {
                    let lines = watched
                        .iter()
                        .map(|(n, v)| {
                            format!("{n}={}", if v.unwrap_or(false) { "True" } else { "False" })
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    break (
                        3,
                        format!(
                            "Serial bridge stopped: modem control lines inactive ({lines}). Device may be powered off."
                        ),
                    );
                }
            } else {
                inactive_since = None;
            }
        }

        if guard_baud && last_baud_check.elapsed() >= BAUD_GUARD_INTERVAL {
            last_baud_check = Instant::now();
            if let Ok(current) = port.baud_rate() {
                if current != baudrate && port.set_baud_rate(baudrate).is_ok() {
                    if port.baud_rate().ok() == Some(baudrate) {
                        sink(SerialEvent::Notice(format!(
                            "Serial bridge: baud rate was changed externally; restored to {baudrate}."
                        )));
                    } else {
                        // Virtual USB ports (e.g. the `option` modem driver)
                        // ignore the speed and always read back 9600: nothing
                        // changed it and nothing can restore it. Re-applying the
                        // termios every second only disturbs the port.
                        guard_baud = false;
                    }
                }
            }
        }
    };
    stop.store(true, Ordering::SeqCst);
    drop(port);
    sink(SerialEvent::Closed {
        code: exit.0,
        message: exit.1,
    });
}

/// Encode text plus a line ending (`none`, `lf`, `cr`, `crlf`; anything else is
/// `crlf`), exactly like `encodeTextPayload`.
pub fn encode_text_payload(text: &str, line_ending: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 2);
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(match line_ending {
        "none" => b"".as_slice(),
        "lf" => b"\n",
        "cr" => b"\r",
        _ => b"\r\n",
    });
    out
}

pub fn normalize_line_ending(value: &str) -> &'static str {
    match value {
        "none" => "none",
        "lf" => "lf",
        "cr" => "cr",
        _ => "crlf",
    }
}

/// Parse a HEX payload: `0x` prefixes and separators are ignored.
pub fn parse_hex_payload(hex: &str) -> Result<Vec<u8>, ProbeXError> {
    let lowered = hex.replace("0x", "").replace("0X", "");
    let clean: Vec<u8> = lowered.bytes().filter(|c| c.is_ascii_hexdigit()).collect();
    if !clean.len().is_multiple_of(2) {
        return Err(ProbeXError::bad_request(
            "HEX payload must contain an even number of digits",
        ));
    }
    Ok(clean
        .chunks(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).unwrap_or("00");
            u8::from_str_radix(text, 16).unwrap_or(0)
        })
        .collect())
}

pub fn format_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PartialWriter {
        bytes: Vec<u8>,
        fail_after: Option<usize>,
    }

    impl Write for PartialWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.fail_after == Some(self.bytes.len()) {
                return Err(std::io::Error::new(ErrorKind::TimedOut, "write stalled"));
            }
            let n = bytes.len().min(1);
            self.bytes.extend_from_slice(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            panic!("interactive writes must not wait for the transmit queue to drain");
        }
    }

    #[test]
    fn interactive_writes_complete_partial_writes_without_draining() {
        let mut port = PartialWriter {
            bytes: Vec::new(),
            fail_after: None,
        };
        // Repeated keystrokes, UTF-8/paste and terminal escape sequences.
        for bytes in [b"a".as_slice(), b"b", b"\xe4\xb8\xad\r\n", b"\x1b[A"] {
            assert_eq!(write_bytes(&mut port, bytes).unwrap(), bytes.len());
        }
        assert_eq!(port.bytes, b"ab\xe4\xb8\xad\r\n\x1b[A");
    }

    #[test]
    fn interactive_write_reports_partial_failure() {
        let mut port = PartialWriter {
            bytes: Vec::new(),
            fail_after: Some(1),
        };
        let err = write_bytes(&mut port, b"AT").unwrap_err();
        assert_eq!(err.code, ErrorCode::DeviceError);
        assert!(err.message.contains("write stalled"));
        assert_eq!(port.bytes, b"A");
    }

    #[test]
    fn text_payload_line_endings() {
        assert_eq!(encode_text_payload("AT", "crlf"), b"AT\r\n");
        assert_eq!(encode_text_payload("AT", "lf"), b"AT\n");
        assert_eq!(encode_text_payload("AT", "cr"), b"AT\r");
        assert_eq!(encode_text_payload("AT", "none"), b"AT");
        assert_eq!(encode_text_payload("AT", "bogus"), b"AT\r\n");
    }

    #[test]
    fn hex_payload_parsing() {
        assert_eq!(parse_hex_payload("0x41 0x54 0d0a").unwrap(), b"AT\r\n");
        assert_eq!(parse_hex_payload("41:54").unwrap(), b"AT");
        assert!(parse_hex_payload("415").is_err());
        assert_eq!(format_hex(b"AT"), "41 54");
    }

    #[test]
    fn missing_port_is_bad_request() {
        let err = SerialLink::open(SerialOptions::default(), Box::new(|_| {})).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[cfg(unix)]
    #[test]
    fn opening_absent_port_reports_not_found() {
        let options = SerialOptions {
            port: "/dev/ttyPROBEX_DOES_NOT_EXIST".into(),
            ..Default::default()
        };
        let err = SerialLink::open(options, Box::new(|_| {})).unwrap_err();
        assert_eq!(err.code, ErrorCode::PortNotFound, "{err}");
    }
}
