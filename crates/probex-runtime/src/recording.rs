//! User-started recordings: every byte a session receives between Start and
//! Stop, written to one bundle directory containing the exact `raw.bin`, a
//! readable `recording.log`, and `meta.json`.
//!
//! A recording is independent of the terminal scrollback and of the
//! per-session evidence capture. It is owned by the service rather than by a
//! session, so a serial device that resets mid-test (the port drops and the
//! UI reconnects) keeps appending to the same file instead of ending it.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use bytes::Bytes;
use serde_json::{json, Value};

use crate::capture::{CaptureBackend, CaptureHandle, RawFileBackend};

pub const RAW_NAME: &str = "raw.bin";
pub const LOG_NAME: &str = "recording.log";
pub const META_NAME: &str = "meta.json";

struct RecordingBackend {
    raw: RawFileBackend,
    text: ReadableLogWriter,
    text_error: Option<String>,
}

impl RecordingBackend {
    fn create(raw_path: &Path, text_path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            raw: RawFileBackend::create(raw_path)?,
            text: ReadableLogWriter::create(text_path)?,
            text_error: None,
        })
    }
}

impl CaptureBackend for RecordingBackend {
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.raw.append(bytes)?;
        if self.text_error.is_none() {
            if let Err(err) = self.text.append(bytes) {
                self.text_error = Some(err.to_string());
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.raw.flush()?;
        if self.text_error.is_none() {
            if let Err(err) = self.text.flush() {
                self.text_error = Some(err.to_string());
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> std::io::Result<()> {
        let Self {
            raw,
            text,
            text_error,
        } = *self;
        Box::new(raw).finish()?;
        let text_result = text.finish();
        if let Some(err) = text_error {
            return Err(std::io::Error::other(format!(
                "readable recording log failed: {err}"
            )));
        }
        text_result
    }
}

#[derive(Clone, Copy, Default)]
enum EscapeState {
    #[default]
    None,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

/// Streams a human-readable copy beside the exact raw bytes. Invalid UTF-8 is
/// replaced, terminal control sequences are removed, and CR/CRLF/LF all become
/// one newline; `raw.bin` remains the authority for evidence.
struct ReadableLogWriter {
    out: BufWriter<std::fs::File>,
    utf8_pending: Vec<u8>,
    escape: EscapeState,
    after_cr: bool,
}

impl ReadableLogWriter {
    fn create(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Self {
            out: BufWriter::new(std::fs::File::create(path)?),
            utf8_pending: Vec::with_capacity(4),
            escape: EscapeState::None,
            after_cr: false,
        })
    }

    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        for &byte in bytes {
            match self.escape {
                EscapeState::Esc => {
                    self.escape = match byte {
                        b'[' => EscapeState::Csi,
                        b']' => EscapeState::Osc,
                        _ => EscapeState::None,
                    };
                }
                EscapeState::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.escape = EscapeState::None;
                    }
                }
                EscapeState::Osc => {
                    self.escape = match byte {
                        0x07 => EscapeState::None,
                        0x1b => EscapeState::OscEsc,
                        _ => EscapeState::Osc,
                    };
                }
                EscapeState::OscEsc => {
                    self.escape = if byte == b'\\' {
                        EscapeState::None
                    } else if byte == 0x1b {
                        EscapeState::OscEsc
                    } else {
                        EscapeState::Osc
                    };
                }
                EscapeState::None if byte == 0x1b => {
                    self.flush_pending()?;
                    self.escape = EscapeState::Esc;
                    self.after_cr = false;
                }
                EscapeState::None if byte == b'\r' => {
                    self.flush_pending()?;
                    self.out.write_all(b"\n")?;
                    self.after_cr = true;
                }
                EscapeState::None if byte == b'\n' => {
                    self.flush_pending()?;
                    if !self.after_cr {
                        self.out.write_all(b"\n")?;
                    }
                    self.after_cr = false;
                }
                EscapeState::None if byte == b'\t' || (0x20..0x7f).contains(&byte) => {
                    self.after_cr = false;
                    self.feed_utf8(byte)?;
                }
                EscapeState::None => {
                    self.after_cr = false;
                    if !(0x80..=0xff).contains(&byte) {
                        continue;
                    }
                    self.feed_utf8(byte)?;
                }
            }
        }
        Ok(())
    }

    fn feed_utf8(&mut self, byte: u8) -> std::io::Result<()> {
        self.utf8_pending.push(byte);
        loop {
            match std::str::from_utf8(&self.utf8_pending) {
                Ok(text) => {
                    if !text.is_empty() {
                        self.out.write_all(text.as_bytes())?;
                        self.utf8_pending.clear();
                    }
                    break;
                }
                Err(err) if err.valid_up_to() > 0 => {
                    let valid = err.valid_up_to();
                    self.out.write_all(&self.utf8_pending[..valid])?;
                    self.utf8_pending.drain(..valid);
                }
                Err(err) if err.error_len().is_some() => {
                    let invalid = err.error_len().unwrap_or(1);
                    self.out.write_all("�".as_bytes())?;
                    self.utf8_pending
                        .drain(..invalid.min(self.utf8_pending.len()));
                }
                Err(_) => break,
            }
        }
        Ok(())
    }

    fn flush_pending(&mut self) -> std::io::Result<()> {
        if !self.utf8_pending.is_empty() {
            self.out.write_all("�".as_bytes())?;
            self.utf8_pending.clear();
        }
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_pending()?;
        self.out.flush()
    }

    fn finish(mut self) -> std::io::Result<()> {
        self.flush()
    }
}

pub struct Recording {
    pub id: String,
    pub kind: String,
    /// The endpoint the recording follows (`/dev/ttyUSB0`, `COM3`, `host:22`).
    pub port: String,
    pub path: PathBuf,
    log_path: PathBuf,
    metadata_path: PathBuf,
    started_at: String,
    started: Instant,
    max_bytes: u64,
    bytes: AtomicU64,
    lines: AtomicU64,
    reconnects: AtomicU64,
    limit_reached: std::sync::atomic::AtomicBool,
    session_id: Mutex<Option<String>>,
    ended: Mutex<Option<(String, u64, String)>>,
    events: Mutex<Vec<Value>>,
    writer: CaptureHandle,
    on_limit: Box<dyn Fn() + Send + Sync + 'static>,
}

pub struct RecordingOptions {
    pub id: String,
    pub kind: String,
    pub port: String,
    pub session_id: String,
    pub path: PathBuf,
    pub max_bytes: u64,
}

impl Recording {
    pub fn start(
        options: RecordingOptions,
        on_error: impl Fn(String) + Send + 'static,
        on_limit: impl Fn() + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let RecordingOptions {
            id,
            kind,
            port,
            session_id,
            path,
            max_bytes,
        } = options;
        let log_path = path.with_file_name(LOG_NAME);
        let metadata_path = path.with_file_name(META_NAME);
        let backend = RecordingBackend::create(&path, &log_path)?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let started_at = crate::ids::now_iso();
        Ok(Self {
            id,
            kind,
            port,
            writer: CaptureHandle::start(dir, path.clone(), Box::new(backend), on_error),
            path,
            log_path,
            metadata_path,
            started: Instant::now(),
            max_bytes,
            bytes: AtomicU64::new(0),
            lines: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            limit_reached: std::sync::atomic::AtomicBool::new(false),
            session_id: Mutex::new(Some(session_id.clone())),
            ended: Mutex::new(None),
            events: Mutex::new(vec![
                json!({ "at": started_at, "event": "start", "sessionId": session_id }),
            ]),
            started_at,
            on_limit: Box::new(on_limit),
        })
    }

    pub fn write(&self, bytes: &Bytes) {
        let accepted = self.reserve_bytes(bytes.len());
        if accepted == 0 {
            return;
        }
        let bytes = bytes.slice(..accepted);
        let newlines = bytes.iter().filter(|b| **b == b'\n').count() as u64;
        self.lines.fetch_add(newlines, Ordering::Relaxed);
        self.writer.write(bytes.clone());
        if self.bytes.load(Ordering::Relaxed) >= self.max_bytes
            && !self.limit_reached.swap(true, Ordering::SeqCst)
        {
            self.finish("size_limit", false);
            (self.on_limit)();
        }
    }

    fn reserve_bytes(&self, requested: usize) -> usize {
        let mut current = self.bytes.load(Ordering::Relaxed);
        loop {
            if current >= self.max_bytes {
                return 0;
            }
            let accepted = (self.max_bytes - current).min(requested as u64);
            match self.bytes.compare_exchange_weak(
                current,
                current + accepted,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => return accepted as usize,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().unwrap().clone()
    }

    pub fn is_stopped(&self) -> bool {
        self.ended.lock().unwrap().is_some()
    }

    /// The session carrying the stream went away; keep the file open.
    pub fn detach(&self, reason: &str) {
        let mut sid = self.session_id.lock().unwrap();
        if let Some(previous) = sid.take() {
            self.events.lock().unwrap().push(json!({
                "at": crate::ids::now_iso(),
                "event": "detached",
                "sessionId": previous,
                "reason": reason,
            }));
        }
    }

    pub fn attach(&self, session_id: &str) {
        *self.session_id.lock().unwrap() = Some(session_id.to_string());
        self.reconnects.fetch_add(1, Ordering::Relaxed);
        self.events.lock().unwrap().push(json!({
            "at": crate::ids::now_iso(),
            "event": "attached",
            "sessionId": session_id,
        }));
    }

    fn finish(&self, stopped_by: &str, detach: bool) -> Value {
        {
            let mut ended = self.ended.lock().unwrap();
            if ended.is_none() {
                if detach {
                    self.detach("stopped");
                }
                if stopped_by == "size_limit" {
                    self.events.lock().unwrap().push(json!({
                        "at": crate::ids::now_iso(),
                        "event": "size_limit",
                        "maxBytes": self.max_bytes,
                    }));
                }
                self.writer.finish();
                *ended = Some((
                    crate::ids::now_iso(),
                    self.started.elapsed().as_millis() as u64,
                    stopped_by.to_string(),
                ));
                let meta = self.snapshot_locked(ended.as_ref());
                let mut meta = meta;
                meta["events"] = Value::Array(self.events.lock().unwrap().clone());
                let _ = std::fs::write(
                    &self.metadata_path,
                    serde_json::to_vec_pretty(&meta).unwrap_or_default(),
                );
            }
        }
        self.snapshot()
    }

    /// Close the file and write its bundle metadata. Idempotent.
    pub fn stop(&self) -> Value {
        self.finish("user", true)
    }

    pub fn snapshot(&self) -> Value {
        let ended = self.ended.lock().unwrap();
        self.snapshot_locked(ended.as_ref())
    }

    fn snapshot_locked(&self, ended: Option<&(String, u64, String)>) -> Value {
        let session_id = self.session_id();
        let state = match (ended, &session_id) {
            (Some(_), _) => "stopped",
            (None, Some(_)) => "recording",
            (None, None) => "waiting",
        };
        json!({
            "recordingId": self.id,
            "type": self.kind,
            "port": self.port,
            "sessionId": session_id,
            "state": state,
            "path": self.path.display().to_string(),
            "rawPath": self.path.display().to_string(),
            "logPath": self.log_path.display().to_string(),
            "directory": self.path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
            "metadataPath": self.metadata_path.display().to_string(),
            "startedAt": self.started_at,
            "stoppedAt": ended.map(|e| e.0.clone()),
            "durationMs": ended.map(|e| e.1).unwrap_or_else(|| self.started.elapsed().as_millis() as u64),
            "stoppedBy": ended.map(|e| e.2.clone()),
            "maxBytes": self.max_bytes,
            "bytes": self.bytes.load(Ordering::Relaxed),
            "lines": self.lines.load(Ordering::Relaxed),
            "reconnects": self.reconnects.load(Ordering::Relaxed),
        })
    }
}

/// `<port token>-<YYYYmmdd-HHMMSS>` for user-started recording files.
pub fn default_file_stem(port: &str, at: &chrono::NaiveDateTime) -> String {
    format!("{}-{}", file_token(port), at.format("%Y%m%d-%H%M%S"))
}

/// `COM3` / `/dev/ttyUSB0` / `host:22` → a file-name-safe token.
pub fn file_token(port: &str) -> String {
    let base = port.rsplit(['/', '\\']).next().unwrap_or(port);
    let token: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if token.trim_matches('_').is_empty() {
        "session".into()
    } else {
        token
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn counts_and_survives_a_reattach() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("rec").join("COM3-20261218-120000");
        let path = bundle.join(RAW_NAME);
        let rec = Recording::start(
            RecordingOptions {
                id: "rec_1".into(),
                kind: "serial".into(),
                port: "COM3".into(),
                session_id: "sess_a".into(),
                path: path.clone(),
                max_bytes: 1024,
            },
            |_| {},
            || {},
        )
        .unwrap();
        rec.write(&Bytes::from_static(b"boot\r\nline 2\n"));
        rec.detach("session_closed");
        assert_eq!(rec.snapshot()["state"], "waiting");
        rec.attach("sess_b");
        rec.write(&Bytes::from_static(b"\x00\xffafter reset\n"));
        let done = rec.stop();
        assert_eq!(done["state"], "stopped");
        assert_eq!(done["lines"], 3);
        assert_eq!(done["reconnects"], 1);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"boot\r\nline 2\n\x00\xffafter reset\n"
        );
        assert_eq!(
            std::fs::read(bundle.join(LOG_NAME)).unwrap(),
            "boot\nline 2\n�after reset\n".as_bytes()
        );
        let meta: Value =
            serde_json::from_slice(&std::fs::read(bundle.join(META_NAME)).unwrap()).unwrap();
        assert_eq!(meta["events"].as_array().unwrap().len(), 4);
        assert_eq!(rec.stop()["bytes"], done["bytes"]);
    }

    #[test]
    fn readable_log_strips_terminal_sequences_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("rec").join("COM3-20261218-120000");
        let path = bundle.join(RAW_NAME);
        let rec = Recording::start(
            RecordingOptions {
                id: "rec_text".into(),
                kind: "serial".into(),
                port: "COM3".into(),
                session_id: "sess_a".into(),
                path: path.clone(),
                max_bytes: 1024,
            },
            |_| {},
            || {},
        )
        .unwrap();
        rec.write(&Bytes::from_static(b"\x1b[31mred"));
        rec.write(&Bytes::from_static(b" \x1b[0mok\r\nnext\rok\n"));
        rec.write(&Bytes::from_static(b"\x1b]0;title\x07done\n"));
        let done = rec.stop();

        assert_eq!(done["logPath"], bundle.join(LOG_NAME).display().to_string());
        assert_eq!(
            std::fs::read(bundle.join(LOG_NAME)).unwrap(),
            b"red ok\nnext\nok\ndone\n"
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            b"\x1b[31mred \x1b[0mok\r\nnext\rok\n\x1b]0;title\x07done\n"
        );
    }

    #[test]
    fn seals_the_file_at_the_configured_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("rec").join("COM3-20261218-120000");
        let path = bundle.join(RAW_NAME);
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reached_by_callback = reached.clone();
        let rec = Recording::start(
            RecordingOptions {
                id: "rec_limit".into(),
                kind: "serial".into(),
                port: "COM3".into(),
                session_id: "sess_a".into(),
                path: path.clone(),
                max_bytes: 8,
            },
            |_| {},
            move || reached_by_callback.store(true, Ordering::SeqCst),
        )
        .unwrap();
        rec.write(&Bytes::from_static(b"12345"));
        rec.write(&Bytes::from_static(b"67890"));
        rec.write(&Bytes::from_static(b"ignored"));

        let snapshot = rec.snapshot();
        assert_eq!(snapshot["bytes"], 8);
        assert_eq!(snapshot["maxBytes"], 8);
        assert_eq!(snapshot["state"], "stopped");
        assert_eq!(snapshot["stoppedBy"], "size_limit");
        assert!(reached.load(Ordering::SeqCst));
        assert_eq!(std::fs::read(&path).unwrap(), b"12345678");
        let meta: Value =
            serde_json::from_slice(&std::fs::read(bundle.join(META_NAME)).unwrap()).unwrap();
        assert_eq!(meta["stoppedBy"], "size_limit");
        assert!(meta["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "size_limit"));
    }

    #[test]
    fn file_token_keeps_names_readable() {
        assert_eq!(file_token("/dev/ttyUSB0"), "ttyUSB0");
        assert_eq!(file_token("COM299"), "COM299");
        assert_eq!(file_token("10.0.0.1:22"), "10.0.0.1_22");
        let at = chrono::NaiveDateTime::parse_from_str("2026-12-17T15:30:00", "%Y-%m-%dT%H:%M:%S")
            .unwrap();
        assert_eq!(
            default_file_stem("/dev/ttyUSB0", &at),
            "ttyUSB0-20261217-153000"
        );
    }
}
