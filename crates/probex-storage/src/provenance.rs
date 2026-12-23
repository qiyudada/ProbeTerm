//! Capture provenance: the trust envelope carried by every capture.
//!
//! Port of `src/provenance.py`. `to_dict`/`from_dict` produce and accept the
//! same `meta.json` shape as Python (snake_case keys, lenient coercion), so
//! captures recorded by either implementation load in the other.

use serde_json::{json, Map, Value};

pub const SCHEMA_VERSION: i64 = 2;
/// A gap at least this long is a capture gap rather than jitter.
pub const DEFAULT_GAP_THRESHOLD_S: f64 = 1.0;

/// `YYYYmmdd-HHMMSS-<6 hex>` in local time.
pub fn new_capture_id() -> String {
    format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        hex::encode(rand::random::<[u8; 3]>())
    )
}

/// Python `datetime.isoformat(timespec="milliseconds")` for a naive local time.
pub fn iso_ms(moment: &chrono::NaiveDateTime) -> String {
    moment.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()
}

pub fn now_local() -> chrono::NaiveDateTime {
    chrono::Local::now().naive_local()
}

/// Parse what Python's `datetime.fromisoformat` wrote (with or without offset).
pub fn parse_iso(text: &str) -> Option<chrono::NaiveDateTime> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(dt.with_timezone(&chrono::Local).naive_local());
    }
    [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d",
    ]
    .iter()
    .find_map(|fmt| {
        chrono::NaiveDateTime::parse_from_str(text, fmt)
            .ok()
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(text, fmt)
                    .ok()
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
            })
    })
}

/// Python `round(x, 3)`.
pub fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn opt_str(raw: &Value, key: &str) -> Option<String> {
    match raw.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn as_f64(raw: &Value, key: &str, default: f64) -> f64 {
    match raw.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => default,
    }
}

fn as_i64(raw: &Value, key: &str, default: i64) -> i64 {
    match raw.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => default,
    }
}

fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Where the captured bytes physically came from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CaptureSource {
    /// `live` (read off a port) or `file` (imported from disk).
    pub kind: Option<String>,
    pub port: Option<String>,
    pub baudrate: Option<i64>,
    /// The app session these bytes were read from, when there was one.
    pub session_id: Option<String>,
    /// `human` or `agent`, only when known.
    pub holder: Option<String>,
    pub serial_number: Option<String>,
    pub usb_path: Option<String>,
    pub module_hint: Option<String>,
    /// Set when `kind == "file"`.
    pub original_path: Option<String>,
}

impl CaptureSource {
    pub fn live(port: impl Into<String>, baudrate: Option<i64>) -> Self {
        Self {
            kind: Some("live".into()),
            port: Some(port.into()),
            baudrate,
            ..Self::default()
        }
    }

    pub fn file() -> Self {
        Self {
            kind: Some("file".into()),
            ..Self::default()
        }
    }

    /// Non-null fields only, in Python's field order.
    pub fn to_dict(&self) -> Value {
        let mut map = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(v) = value {
                map.insert(key.into(), v);
            }
        };
        put("kind", self.kind.clone().map(Value::String));
        put("port", self.port.clone().map(Value::String));
        put("baudrate", self.baudrate.map(Value::from));
        put("session_id", self.session_id.clone().map(Value::String));
        put("holder", self.holder.clone().map(Value::String));
        put(
            "serial_number",
            self.serial_number.clone().map(Value::String),
        );
        put("usb_path", self.usb_path.clone().map(Value::String));
        put("module_hint", self.module_hint.clone().map(Value::String));
        put(
            "original_path",
            self.original_path.clone().map(Value::String),
        );
        Value::Object(map)
    }

    pub fn from_dict(raw: &Value) -> Self {
        Self {
            kind: opt_str(raw, "kind"),
            port: opt_str(raw, "port"),
            baudrate: match raw.get("baudrate") {
                None | Some(Value::Null) => None,
                Some(_) => Some(as_i64(raw, "baudrate", 0)),
            },
            session_id: opt_str(raw, "session_id"),
            holder: opt_str(raw, "holder"),
            serial_number: opt_str(raw, "serial_number"),
            usb_path: opt_str(raw, "usb_path"),
            module_hint: opt_str(raw, "module_hint"),
            original_path: opt_str(raw, "original_path"),
        }
    }
}

/// How well the raw bytes decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodeStats {
    pub encoding: String,
    pub replacements: u64,
    pub nonprintable: u64,
}

impl Default for DecodeStats {
    fn default() -> Self {
        Self {
            encoding: "utf-8".into(),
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
            encoding: opt_str(raw, "encoding").unwrap_or_else(|| "utf-8".into()),
            replacements: as_i64(raw, "replacements", 0).max(0) as u64,
            nonprintable: as_i64(raw, "nonprintable", 0).max(0) as u64,
        }
    }
}

/// A stretch of wall-clock time with no bytes on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub after_line: i64,
    pub duration_s: f64,
    pub at: Option<String>,
}

impl Gap {
    pub fn to_dict(&self) -> Value {
        json!({
            "after_line": self.after_line,
            "duration_s": round3(self.duration_s),
            "at": self.at,
        })
    }

    pub fn from_dict(raw: &Value) -> Self {
        Self {
            after_line: as_i64(raw, "after_line", 0),
            duration_s: as_f64(raw, "duration_s", 0.0),
            at: opt_str(raw, "at"),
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
    pub raw_bytes: u64,
    pub raw_sha256: String,
    pub lines_total: u64,
    pub schema_version: i64,
    pub truncated: bool,
    /// `duration`, `until_pattern`, `max_bytes`, `eof`, `signal`, `error`
    /// (and `recording` while a [`crate::CaptureWriter`] is still open).
    pub stopped_by: String,
    pub gaps: Vec<Gap>,
    pub decode: DecodeStats,
    /// `timestamps_present` / `timestamps_total` / `gap_threshold_s` ...
    pub timeline: Map<String, Value>,
    /// Set when collection failed part-way.
    pub error: Option<String>,
}

impl Provenance {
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
            warnings
                .push("Capture stopped early and does not cover the full window requested.".into());
        }
        if self.lines_total == 0 {
            warnings
                .push("Capture holds no log lines; absence of a pattern proves nothing.".into());
        } else if !self.timeline.is_empty() && !py_truthy(self.timeline.get("timestamps_present")) {
            warnings.push(
                "No line carried a usable timestamp, so a stalled capture cannot be told apart from a quiet module. Treat timing conclusions as unverified."
                    .into(),
            );
        }
        warnings
    }

    pub fn to_dict(&self, with_warnings: bool) -> Value {
        let mut map = Map::new();
        map.insert("schema_version".into(), json!(self.schema_version));
        map.insert("capture_id".into(), json!(self.capture_id));
        map.insert("source".into(), self.source.to_dict());
        map.insert("started_at".into(), json!(self.started_at));
        map.insert("ended_at".into(), json!(self.ended_at));
        map.insert("duration_s".into(), json!(round3(self.duration_s)));
        map.insert("raw_path".into(), json!(self.raw_path));
        map.insert("raw_bytes".into(), json!(self.raw_bytes));
        map.insert("raw_sha256".into(), json!(self.raw_sha256));
        map.insert("lines_total".into(), json!(self.lines_total));
        map.insert("truncated".into(), json!(self.truncated));
        map.insert("stopped_by".into(), json!(self.stopped_by));
        map.insert(
            "gaps".into(),
            Value::Array(self.gaps.iter().map(Gap::to_dict).collect()),
        );
        map.insert("decode".into(), self.decode.to_dict());
        map.insert("timeline".into(), Value::Object(self.timeline.clone()));
        map.insert("error".into(), json!(self.error));
        if with_warnings {
            map.insert("trust_warnings".into(), json!(self.trust_warnings()));
        }
        Value::Object(map)
    }

    pub fn from_dict(raw: &Value) -> Self {
        let source = raw.get("source").filter(|v| py_truthy(Some(v)));
        let decode = raw.get("decode").filter(|v| py_truthy(Some(v)));
        Self {
            capture_id: opt_str(raw, "capture_id").unwrap_or_default(),
            source: source.map(CaptureSource::from_dict).unwrap_or_default(),
            started_at: opt_str(raw, "started_at"),
            ended_at: opt_str(raw, "ended_at"),
            duration_s: as_f64(raw, "duration_s", 0.0),
            raw_path: opt_str(raw, "raw_path").unwrap_or_default(),
            raw_bytes: as_i64(raw, "raw_bytes", 0).max(0) as u64,
            raw_sha256: opt_str(raw, "raw_sha256").unwrap_or_default(),
            lines_total: as_i64(raw, "lines_total", 0).max(0) as u64,
            schema_version: as_i64(raw, "schema_version", SCHEMA_VERSION),
            truncated: py_truthy(raw.get("truncated")),
            stopped_by: opt_str(raw, "stopped_by").unwrap_or_default(),
            gaps: raw
                .get("gaps")
                .and_then(Value::as_array)
                .map(|g| g.iter().map(Gap::from_dict).collect())
                .unwrap_or_default(),
            decode: decode.map(DecodeStats::from_dict).unwrap_or_default(),
            timeline: raw
                .get("timeline")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            error: opt_str(raw, "error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Provenance {
        Provenance::from_dict(&json!({
            "capture_id": "c1",
            "lines_total": 3,
            "raw_bytes": 10,
        }))
    }

    #[test]
    fn clean_capture_has_no_warnings() {
        let p = base();
        assert!(p.trust_warnings().is_empty());
        assert_eq!(p.schema_version, SCHEMA_VERSION);
        assert_eq!(p.decode, DecodeStats::default());
        assert_eq!(p.source.kind, None);
    }

    #[test]
    fn every_degradation_is_reported() {
        let mut p = base();
        p.error = Some("boom".into());
        p.decode.replacements = 2;
        p.decode.nonprintable = 1;
        p.gaps = vec![
            Gap {
                after_line: 1,
                duration_s: 2.0,
                at: None,
            },
            Gap {
                after_line: 5,
                duration_s: 7.25,
                at: None,
            },
            Gap {
                after_line: 9,
                duration_s: 7.25,
                at: None,
            },
        ];
        p.truncated = true;
        p.timeline.insert("timestamps_present".into(), json!(0));
        let w = p.trust_warnings();
        assert_eq!(w.len(), 6);
        assert_eq!(w[0], "Collection ended with an error: boom");
        assert!(w[3].starts_with("3 gap(s) in the capture timeline; longest 7.2s after line 5."));
        assert!(w[5].starts_with("No line carried a usable timestamp"));

        p.lines_total = 0;
        assert!(p
            .trust_warnings()
            .last()
            .unwrap()
            .starts_with("Capture holds no log lines"));
    }

    #[test]
    fn dict_round_trip_keeps_python_shape() {
        let mut p = base();
        p.source = CaptureSource {
            session_id: Some("s1".into()),
            ..CaptureSource::live("/dev/ttyUSB0", Some(115200))
        };
        p.duration_s = 1.23456;
        let d = p.to_dict(true);
        let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "schema_version",
                "capture_id",
                "source",
                "started_at",
                "ended_at",
                "duration_s",
                "raw_path",
                "raw_bytes",
                "raw_sha256",
                "lines_total",
                "truncated",
                "stopped_by",
                "gaps",
                "decode",
                "timeline",
                "error",
                "trust_warnings"
            ]
        );
        assert_eq!(
            d["source"],
            json!({"kind": "live", "port": "/dev/ttyUSB0", "baudrate": 115200, "session_id": "s1"})
        );
        assert_eq!(d["duration_s"], json!(1.235));
        let back = Provenance::from_dict(&d);
        assert_eq!(back.source, p.source);
        assert_eq!(back.duration_s, 1.235);
    }
}
