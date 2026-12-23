//! Capture provenance -- the trust envelope carried by every digest
//! (`src/provenance.py`), plus the in-memory half of `src/capture_store.py`
//! (`RawLine`, `decode_raw`).  Persisting bundles on disk is the storage
//! crate's job; this module only models and measures them.

use chrono::NaiveDateTime;
use serde_json::{json, Map, Value};
use sha2::{Digest as _, Sha256};

use crate::util::{py_isoformat_ms, py_round};

/// Schema 2 added the session/holder fields to `CaptureSource`.
pub const SCHEMA_VERSION: i64 = 2;
/// A gap at least this long is reported as a capture gap rather than jitter.
pub const DEFAULT_GAP_THRESHOLD_S: f64 = 1.0;

pub fn sha256_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn iso(moment: Option<&NaiveDateTime>) -> Option<String> {
    moment.map(py_isoformat_ms)
}

/// Where the captured bytes physically came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CaptureSource {
    /// `live` (read off a serial port) or `file` (imported from disk).
    pub kind: String,
    pub port: Option<String>,
    pub baudrate: Option<i64>,
    pub session_id: Option<String>,
    pub holder: Option<String>,
    pub serial_number: Option<String>,
    pub usb_path: Option<String>,
    pub module_hint: Option<String>,
    pub original_path: Option<String>,
}

impl CaptureSource {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            ..Self::default()
        }
    }

    pub fn to_dict(&self) -> Value {
        let mut map = Map::new();
        map.insert("kind".into(), Value::String(self.kind.clone()));
        let optional = [
            ("port", self.port.clone().map(Value::String)),
            ("baudrate", self.baudrate.map(|v| json!(v))),
            ("session_id", self.session_id.clone().map(Value::String)),
            ("holder", self.holder.clone().map(Value::String)),
            (
                "serial_number",
                self.serial_number.clone().map(Value::String),
            ),
            ("usb_path", self.usb_path.clone().map(Value::String)),
            ("module_hint", self.module_hint.clone().map(Value::String)),
            (
                "original_path",
                self.original_path.clone().map(Value::String),
            ),
        ];
        for (key, value) in optional {
            if let Some(value) = value {
                map.insert(key.into(), value);
            }
        }
        Value::Object(map)
    }

    pub fn from_dict(raw: &Value) -> Self {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            kind: text("kind").unwrap_or_else(|| "file".to_string()),
            port: text("port"),
            baudrate: raw.get("baudrate").and_then(Value::as_i64),
            session_id: text("session_id"),
            holder: text("holder"),
            serial_number: text("serial_number"),
            usb_path: text("usb_path"),
            module_hint: text("module_hint"),
            original_path: text("original_path"),
        }
    }
}

/// How well the raw bytes decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeStats {
    pub encoding: String,
    pub replacements: usize,
    pub nonprintable: usize,
}

impl Default for DecodeStats {
    fn default() -> Self {
        Self {
            encoding: "utf-8".to_string(),
            replacements: 0,
            nonprintable: 0,
        }
    }
}

impl DecodeStats {
    pub fn to_dict(&self) -> Value {
        json!({
            "encoding": self.encoding,
            "replacements": self.replacements,
            "nonprintable": self.nonprintable,
        })
    }

    pub fn from_dict(raw: &Value) -> Self {
        Self {
            encoding: raw
                .get("encoding")
                .and_then(Value::as_str)
                .unwrap_or("utf-8")
                .to_string(),
            replacements: raw.get("replacements").and_then(Value::as_u64).unwrap_or(0) as usize,
            nonprintable: raw.get("nonprintable").and_then(Value::as_u64).unwrap_or(0) as usize,
        }
    }
}

/// A stretch of wall-clock time with no bytes on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub after_line: usize,
    pub duration_s: f64,
    pub at: Option<String>,
}

impl Gap {
    pub fn to_dict(&self) -> Value {
        json!({
            "after_line": self.after_line,
            "duration_s": py_round(self.duration_s, 3),
            "at": self.at,
        })
    }

    pub fn from_dict(raw: &Value) -> Self {
        Self {
            after_line: raw.get("after_line").and_then(Value::as_u64).unwrap_or(0) as usize,
            duration_s: raw.get("duration_s").and_then(Value::as_f64).unwrap_or(0.0),
            at: raw.get("at").and_then(Value::as_str).map(str::to_string),
        }
    }
}

/// Everything a consumer needs to decide whether to trust a capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Provenance {
    pub capture_id: String,
    pub source: CaptureSource,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub duration_s: f64,
    pub raw_path: String,
    pub raw_bytes: usize,
    pub raw_sha256: String,
    pub lines_total: usize,
    pub schema_version: i64,
    pub truncated: bool,
    /// Why collection ended: `duration`, `until_pattern`, `max_bytes`, `eof`, `signal` or `error`.
    pub stopped_by: String,
    pub gaps: Vec<Gap>,
    pub decode: DecodeStats,
    /// `timestamps_present` / `timestamps_total` / `gap_threshold_s` / ...
    pub timeline: Map<String, Value>,
    pub error: Option<String>,
}

impl Provenance {
    /// A provenance record with the Python dataclass defaults.
    pub fn new(capture_id: impl Into<String>, source: CaptureSource) -> Self {
        Self {
            capture_id: capture_id.into(),
            source,
            started_at: None,
            ended_at: None,
            duration_s: 0.0,
            raw_path: String::new(),
            raw_bytes: 0,
            raw_sha256: String::new(),
            lines_total: 0,
            schema_version: SCHEMA_VERSION,
            truncated: false,
            stopped_by: String::new(),
            gaps: Vec::new(),
            decode: DecodeStats::default(),
            timeline: Map::new(),
            error: None,
        }
    }

    /// Reasons a consumer should treat this capture as incomplete.
    pub fn trust_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(error) = self.error.as_deref().filter(|e| !e.is_empty()) {
            warnings.push(format!("Collection ended with an error: {error}"));
        }
        if self.decode.replacements > 0 {
            warnings.push(format!(
                "{} byte(s) could not be decoded and were replaced; the text is lossy at those positions.",
                self.decode.replacements
            ));
        }
        if self.decode.nonprintable > 0 {
            warnings.push(format!(
                "{} non-printable byte(s) were dropped during line normalization (binary payloads in the stream).",
                self.decode.nonprintable
            ));
        }
        if !self.gaps.is_empty() {
            // max() keeps the first of equal maxima, like Python.
            let mut longest = &self.gaps[0];
            for gap in &self.gaps[1..] {
                if gap.duration_s > longest.duration_s {
                    longest = gap;
                }
            }
            warnings.push(format!(
                "{} gap(s) in the capture timeline; longest {:.1}s after line {}. The log is NOT continuous across those points.",
                self.gaps.len(),
                longest.duration_s,
                longest.after_line
            ));
        }
        if self.truncated {
            warnings.push(
                "Capture stopped early and does not cover the full window requested.".to_string(),
            );
        }
        if self.lines_total == 0 {
            warnings.push(
                "Capture holds no log lines; absence of a pattern proves nothing.".to_string(),
            );
        } else if !self.timeline.is_empty()
            && !self
                .timeline
                .get("timestamps_present")
                .map(crate::util::js_truthy)
                .unwrap_or(false)
        {
            warnings.push(
                "No line carried a usable timestamp, so a stalled capture cannot be told apart from a quiet module. Treat timing conclusions as unverified."
                    .to_string(),
            );
        }
        warnings
    }

    pub fn to_dict(&self, with_warnings: bool) -> Value {
        let mut payload = json!({
            "schema_version": self.schema_version,
            "capture_id": self.capture_id,
            "source": self.source.to_dict(),
            "started_at": self.started_at,
            "ended_at": self.ended_at,
            "duration_s": py_round(self.duration_s, 3),
            "raw_path": self.raw_path,
            "raw_bytes": self.raw_bytes,
            "raw_sha256": self.raw_sha256,
            "lines_total": self.lines_total,
            "truncated": self.truncated,
            "stopped_by": self.stopped_by,
            "gaps": self.gaps.iter().map(Gap::to_dict).collect::<Vec<_>>(),
            "decode": self.decode.to_dict(),
            "timeline": Value::Object(self.timeline.clone()),
            "error": self.error,
        });
        if with_warnings {
            payload["trust_warnings"] = json!(self.trust_warnings());
        }
        payload
    }

    pub fn from_dict(raw: &Value) -> Self {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            capture_id: text("capture_id").unwrap_or_default(),
            source: CaptureSource::from_dict(raw.get("source").unwrap_or(&Value::Null)),
            started_at: text("started_at"),
            ended_at: text("ended_at"),
            duration_s: raw.get("duration_s").and_then(Value::as_f64).unwrap_or(0.0),
            raw_path: text("raw_path").unwrap_or_default(),
            raw_bytes: raw.get("raw_bytes").and_then(Value::as_u64).unwrap_or(0) as usize,
            raw_sha256: text("raw_sha256").unwrap_or_default(),
            lines_total: raw.get("lines_total").and_then(Value::as_u64).unwrap_or(0) as usize,
            schema_version: raw
                .get("schema_version")
                .and_then(Value::as_i64)
                .unwrap_or(SCHEMA_VERSION),
            truncated: raw
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            stopped_by: text("stopped_by").unwrap_or_default(),
            gaps: raw
                .get("gaps")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(Gap::from_dict).collect())
                .unwrap_or_default(),
            decode: DecodeStats::from_dict(raw.get("decode").unwrap_or(&Value::Null)),
            timeline: raw
                .get("timeline")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            error: text("error"),
        }
    }
}

/// One decoded log line as stored on disk, before normalization.
#[derive(Debug, Clone, PartialEq)]
pub struct RawLine {
    pub line_no: usize,
    pub text: String,
    pub timestamp: Option<NaiveDateTime>,
    pub raw_bytes: usize,
}

impl RawLine {
    pub fn new(line_no: usize, text: impl Into<String>) -> Self {
        Self {
            line_no,
            text: text.into(),
            timestamp: None,
            raw_bytes: 0,
        }
    }
}

/// Split raw bytes into lines, tolerating bad bytes and mixed line endings.
///
/// Splits on bytes so `raw_bytes` stays exact; a trailing empty piece produced
/// by the final newline is not a line.
pub fn decode_raw(raw: &[u8]) -> Vec<RawLine> {
    let mut lines: Vec<RawLine> = raw
        .split(|byte| *byte == b'\n')
        .enumerate()
        .map(|(index, chunk)| {
            let body = chunk.strip_suffix(b"\r").unwrap_or(chunk);
            RawLine {
                line_no: index + 1,
                text: String::from_utf8_lossy(body).into_owned(),
                timestamp: None,
                raw_bytes: body.len(),
            }
        })
        .collect();
    if lines
        .last()
        .map(|line| line.raw_bytes == 0 && line.text.is_empty())
        .unwrap_or(false)
    {
        lines.pop();
    }
    lines
}

/// A capture held in memory: the provenance record plus its decoded lines.
///
/// This replaces `capture_store.Capture` for the pure pipeline: whoever owns
/// the bundle on disk loads it into this shape, runs the digest, and persists
/// the (possibly updated) provenance afterwards.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureData {
    pub capture_id: String,
    pub provenance: Provenance,
    pub lines: Vec<RawLine>,
}

impl CaptureData {
    /// Build a capture the way `CaptureStore.create` does, without touching disk.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        capture_id: impl Into<String>,
        raw: &[u8],
        lines: Vec<RawLine>,
        source: CaptureSource,
        started_at: Option<NaiveDateTime>,
        ended_at: Option<NaiveDateTime>,
        stopped_by: &str,
        raw_path: impl Into<String>,
    ) -> Self {
        let capture_id = capture_id.into();
        let duration = match (started_at, ended_at) {
            (Some(start), Some(end)) => {
                ((end - start).num_microseconds().unwrap_or(0) as f64 / 1_000_000.0).max(0.0)
            }
            _ => 0.0,
        };
        let mut provenance = Provenance::new(capture_id.clone(), source);
        provenance.started_at = iso(started_at.as_ref());
        provenance.ended_at = iso(ended_at.as_ref());
        provenance.duration_s = duration;
        provenance.raw_path = raw_path.into();
        provenance.raw_bytes = raw.len();
        provenance.raw_sha256 = sha256_bytes(raw);
        provenance.lines_total = lines.len();
        provenance.stopped_by = stopped_by.to_string();
        Self {
            capture_id,
            provenance,
            lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_raw_keeps_exact_byte_counts() {
        let lines = decode_raw("abc\n雪\n".as_bytes());
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["abc", "雪"]
        );
        assert_eq!(
            lines.iter().map(|l| l.raw_bytes).collect::<Vec<_>>(),
            vec![3, 3]
        );
    }

    #[test]
    fn decode_raw_does_not_invent_a_trailing_line() {
        assert_eq!(decode_raw(b"only\n").len(), 1);
        assert_eq!(decode_raw(b"only").len(), 1);
    }

    #[test]
    fn decode_raw_handles_crlf_without_leaving_carriage_returns() {
        let lines = decode_raw(b"a\r\nb\r\n");
        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }
}
