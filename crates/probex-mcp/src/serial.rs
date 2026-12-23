//! Standalone serial access and the bounded collector (`src/collector.py`).
//!
//! The collector polls, so every stop condition is evaluated on every tick
//! whether or not data arrived, and it keeps read failures distinct from
//! silence: an empty result must never be indistinguishable from a broken one.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use probex_device::serial::{SerialEvent, SerialLink, SerialOptions};
use probex_domain::ProbeXError;
use probex_storage::capture::decode_raw;
use probex_storage::provenance::{iso_ms, now_local};
use probex_storage::RawLine;
use regex::Regex;

pub const DEFAULT_UNTIL_TIMEOUT_S: f64 = 30.0;

pub const STOP_DURATION: &str = "duration";
pub const STOP_UNTIL_PATTERN: &str = "until_pattern";
pub const STOP_UNTIL_TIMEOUT: &str = "until_timeout";
pub const STOP_MAX_BYTES: &str = "max_bytes";
pub const STOP_ERROR: &str = "error";
pub const STOP_PORT_CLOSED: &str = "port_closed";

/// How often the collector re-checks its deadlines while the port is silent.
const POLL: Duration = Duration::from_millis(50);

/// What the tools ask a port to be opened with. DTR/RTS default low: on an
/// embedded module's debug UART a level change resets the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialConfig {
    pub port: String,
    pub baudrate: u32,
    pub dtr: bool,
    pub rts: bool,
}

/// One poll of an open port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    Data(Vec<u8>),
    /// Nothing arrived within the timeout.
    Idle,
    /// The port closed cleanly (no error to report).
    Closed,
    /// The link failed; the text says why.
    Failed(String),
}

/// An open serial port as the tools use it.
/// Errors are the workspace-wide `ProbeXError`, large by design.
#[allow(clippy::result_large_err)]
pub trait SerialConn: Send {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ProbeXError>;
    fn read(&mut self, timeout: Duration) -> ReadOutcome;
    fn close(&mut self);
}

/// Opens ports. The default is [`SystemSerial`]; tests substitute a fake.
#[allow(clippy::result_large_err)]
pub trait SerialConnector: Send + Sync {
    fn open(&self, config: &SerialConfig) -> Result<Box<dyn SerialConn>, ProbeXError>;
}

/// Real ports through [`probex_device::serial::SerialLink`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSerial;

struct LinkConn {
    link: Arc<SerialLink>,
    events: Receiver<SerialEvent>,
    closed: bool,
}

impl SerialConnector for SystemSerial {
    fn open(&self, config: &SerialConfig) -> Result<Box<dyn SerialConn>, ProbeXError> {
        let (tx, rx) = mpsc::channel();
        let options = SerialOptions {
            port: config.port.clone(),
            baudrate: config.baudrate,
            dtr: Some(config.dtr),
            rts: Some(config.rts),
            ..SerialOptions::default()
        };
        let link = SerialLink::open(
            options,
            Box::new(move |event| {
                let _ = tx.send(event);
            }),
        )?;
        Ok(Box::new(LinkConn {
            link,
            events: rx,
            closed: false,
        }))
    }
}

impl SerialConn for LinkConn {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ProbeXError> {
        self.link.write_all(bytes)
    }

    fn read(&mut self, timeout: Duration) -> ReadOutcome {
        if self.closed {
            return ReadOutcome::Closed;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(SerialEvent::Data(bytes)) => return ReadOutcome::Data(bytes),
                Ok(SerialEvent::Notice(_)) => continue,
                Ok(SerialEvent::Closed { code: 0, .. }) | Err(RecvTimeoutError::Disconnected) => {
                    self.closed = true;
                    return ReadOutcome::Closed;
                }
                Ok(SerialEvent::Closed { message, .. }) => {
                    self.closed = true;
                    return ReadOutcome::Failed(format!("SerialException: {message}"));
                }
                Err(RecvTimeoutError::Timeout) => return ReadOutcome::Idle,
            }
        }
    }

    fn close(&mut self) {
        self.link.close();
    }
}

/// When to stop reading. At least one of `duration_s`, `until` or `max_bytes`
/// must be set.
#[derive(Debug, Clone, Default)]
pub struct CollectOptions {
    pub duration_s: Option<f64>,
    pub until: Option<Regex>,
    pub until_timeout_s: Option<f64>,
    pub max_bytes: Option<i64>,
}

/// `collector.py`'s `until_pattern` compile: case-insensitive, literal unless
/// `is_regex`.
pub fn compile_until(pattern: &str, is_regex: bool) -> Result<Regex, String> {
    let source = if is_regex {
        format!("(?i){pattern}")
    } else {
        format!("(?i){}", regex::escape(pattern))
    };
    Regex::new(&source).map_err(|exc| {
        format!(
            "until_pattern {} is not valid regex: {exc}",
            probex_analysis::util::py_repr_str(pattern)
        )
    })
}

/// Everything a capture produced, including how it went wrong.
#[derive(Debug, Clone)]
pub struct CollectResult {
    pub raw: Vec<u8>,
    pub lines: Vec<RawLine>,
    pub stopped_by: String,
    pub truncated: bool,
    pub error: Option<String>,
    pub read_errors: u32,
    pub started_at: NaiveDateTime,
    pub ended_at: NaiveDateTime,
}

impl CollectResult {
    /// The port failed mid-capture rather than simply falling quiet.
    pub fn read_failed(&self) -> bool {
        self.error.is_some()
    }
}

/// Read from an open port until one of the stop conditions fires.
///
/// Unlike Python, a capture bounded only by `max_bytes` still gives up after
/// [`DEFAULT_UNTIL_TIMEOUT_S`] (reported as `until_timeout`): a silent module
/// must not hang an unattended caller.
pub fn collect(conn: &mut dyn SerialConn, options: &CollectOptions) -> CollectResult {
    let start = Instant::now();
    let mut result = CollectResult {
        raw: Vec::new(),
        lines: Vec::new(),
        stopped_by: STOP_PORT_CLOSED.to_string(),
        truncated: false,
        error: None,
        read_errors: 0,
        started_at: now_local(),
        ended_at: now_local(),
    };
    let duration_deadline = options
        .duration_s
        .map(|secs| start + Duration::from_secs_f64(secs.max(0.0)));
    let until_deadline = if options.until.is_some() || options.duration_s.is_none() {
        let budget = options
            .until_timeout_s
            .or(options.duration_s)
            .unwrap_or(DEFAULT_UNTIL_TIMEOUT_S);
        Some(start + Duration::from_secs_f64(budget.max(0.0)))
    } else {
        None
    };

    let mut buffer: Vec<u8> = Vec::new();
    let mut total: i64 = 0;
    let mut line_no: u64 = 0;
    let mut emit = |chunk: &[u8], lines: &mut Vec<RawLine>| {
        // The same splitter as file import, so a live capture and an imported
        // log of the same bytes yield identical lines.
        for raw_line in decode_raw(chunk) {
            line_no += 1;
            lines.push(RawLine {
                line_no,
                text: raw_line.text,
                timestamp: Some(iso_ms(&now_local())),
                raw_bytes: raw_line.raw_bytes,
            });
        }
    };

    loop {
        let now = Instant::now();
        if duration_deadline.is_some_and(|deadline| now >= deadline) {
            result.stopped_by = STOP_DURATION.into();
            break;
        }
        if until_deadline.is_some_and(|deadline| now >= deadline) {
            result.stopped_by = STOP_UNTIL_TIMEOUT.into();
            result.truncated = true;
            break;
        }
        let next_deadline = [duration_deadline, until_deadline]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(now + POLL);
        let wait = next_deadline.saturating_duration_since(now).min(POLL);

        let chunk = match conn.read(wait) {
            ReadOutcome::Data(chunk) => chunk,
            ReadOutcome::Idle => continue,
            ReadOutcome::Closed => {
                result.stopped_by = STOP_PORT_CLOSED.into();
                break;
            }
            ReadOutcome::Failed(message) => {
                result.read_errors += 1;
                result.error = Some(message);
                result.stopped_by = STOP_ERROR.into();
                break;
            }
        };
        if chunk.is_empty() {
            continue;
        }
        result.raw.extend_from_slice(&chunk);
        total += chunk.len() as i64;
        buffer.extend_from_slice(&chunk);

        let mut matched = false;
        while let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=index).collect();
            emit(&line[..index], &mut result.lines);
            if let (Some(until), Some(last)) = (&options.until, result.lines.last()) {
                if until.is_match(&last.text) {
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            result.stopped_by = STOP_UNTIL_PATTERN.into();
            break;
        }
        if options.max_bytes.is_some_and(|limit| total >= limit) {
            result.stopped_by = STOP_MAX_BYTES.into();
            result.truncated = true;
            break;
        }
    }

    // A partial line at the end is still real output from the module.
    if !buffer.is_empty() {
        emit(&buffer, &mut result.lines);
    }
    result.ended_at = now_local();
    result
}

/// `read_for`: read for a fixed window, tolerating a read error without
/// losing what was read before it.
pub fn read_for(conn: &mut dyn SerialConn, seconds: f64) -> CollectResult {
    collect(
        conn,
        &CollectOptions {
            duration_s: Some(seconds.max(0.0)),
            ..CollectOptions::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Scripted(VecDeque<ReadOutcome>);

    impl SerialConn for Scripted {
        fn write(&mut self, bytes: &[u8]) -> Result<usize, ProbeXError> {
            Ok(bytes.len())
        }
        fn read(&mut self, _timeout: Duration) -> ReadOutcome {
            self.0.pop_front().unwrap_or(ReadOutcome::Closed)
        }
        fn close(&mut self) {}
    }

    fn scripted(items: Vec<ReadOutcome>) -> Scripted {
        Scripted(items.into())
    }

    #[test]
    fn stops_on_the_until_pattern_and_keeps_crlf_out_of_lines() {
        let mut conn = scripted(vec![
            ReadOutcome::Data(b"boot\r\nlog".to_vec()),
            ReadOutcome::Data(b"in: \r\nafter\n".to_vec()),
        ]);
        let result = collect(
            &mut conn,
            &CollectOptions {
                until: Some(compile_until("LOGIN:", false).unwrap()),
                ..CollectOptions::default()
            },
        );
        assert_eq!(result.stopped_by, STOP_UNTIL_PATTERN);
        let texts: Vec<_> = result.lines.iter().map(|l| l.text.as_str()).collect();
        // The rest of the chunk after the match is still kept as a partial line.
        assert_eq!(texts, ["boot", "login: ", "after"]);
    }

    #[test]
    fn a_read_failure_is_not_silence() {
        let mut conn = scripted(vec![
            ReadOutcome::Data(b"half".to_vec()),
            ReadOutcome::Failed("SerialException: gone".into()),
        ]);
        let result = read_for(&mut conn, 5.0);
        assert!(result.read_failed());
        assert_eq!(result.stopped_by, STOP_ERROR);
        assert_eq!(result.read_errors, 1);
        assert_eq!(result.lines[0].text, "half");
    }

    #[test]
    fn max_bytes_truncates() {
        let mut conn = scripted(vec![ReadOutcome::Data(b"0123456789\n".to_vec())]);
        let result = collect(
            &mut conn,
            &CollectOptions {
                max_bytes: Some(4),
                ..CollectOptions::default()
            },
        );
        assert_eq!(result.stopped_by, STOP_MAX_BYTES);
        assert!(result.truncated);
    }

    #[test]
    fn a_silent_port_still_ends_on_the_duration() {
        struct Silent;
        impl SerialConn for Silent {
            fn write(&mut self, bytes: &[u8]) -> Result<usize, ProbeXError> {
                Ok(bytes.len())
            }
            fn read(&mut self, timeout: Duration) -> ReadOutcome {
                std::thread::sleep(timeout);
                ReadOutcome::Idle
            }
            fn close(&mut self) {}
        }
        let started = Instant::now();
        let result = read_for(&mut Silent, 0.2);
        assert_eq!(result.stopped_by, STOP_DURATION);
        assert!(result.lines.is_empty() && !result.read_failed());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_bad_until_regex_is_reported() {
        assert!(compile_until("(", true)
            .unwrap_err()
            .contains("not valid regex"));
        assert!(compile_until("(", false).is_ok());
    }
}
