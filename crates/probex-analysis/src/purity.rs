//! Log purity pipeline: raw lines in, evidence out (`src/purity.py`).
//!
//! ```text
//! L1  normalize   strip ANSI/control noise, canonicalize timestamps, measure gaps
//! L2  fold        collapse runs of identical consecutive lines to one `text xN`
//! L3  events      keep only pattern matches plus their context windows
//! L4  digest      keep only the event table
//! ```
//!
//! Folding never destroys text and degradation is always rendered inline.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::NaiveDateTime;
use once_cell::sync::Lazy;
use probex_domain::ProbeXError;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::models::FailureEvent;
use crate::patterns::{FailurePattern, DEFAULT_PATTERNS};
use crate::provenance::{
    CaptureData, DecodeStats, Gap, Provenance, RawLine, DEFAULT_GAP_THRESHOLD_S,
};
use crate::util::{naive_seconds, py_isoformat, py_round, py_str_json};

pub const LEVELS: [&str; 4] = ["L1", "L2", "L3", "L4"];
pub const DEFAULT_LEVEL: &str = "L2";
/// A line must repeat at least this many times in a row before folding pays.
pub const MIN_REPEAT: usize = 3;
pub const DEFAULT_CONTEXT_LINES: usize = 8;
pub const DEFAULT_MAX_EVENTS: usize = 200;
pub const MAX_GAPS_REPORTED: usize = 50;
pub const REPLACEMENT_CHAR: char = '\u{FFFD}';

// ---------------------------------------------------------------------------
// Noise stripping
// ---------------------------------------------------------------------------

static ANSI_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"\x1b\[[0-?]*[ -/]*[@-~]",
        r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)",
        r"|\x1b[()][A-Za-z0-9]",
        r"|\x1b[@-Z\\-_]",
    ))
    .expect("compiles")
});

static CONTROL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[\x00-\x08\x0b-\x1f\x7f]").expect("compiles"));

/// Remove ANSI escapes and non-printable control bytes (tab is kept).
/// Returns the cleaned text and how many control bytes were dropped.
pub fn strip_noise(text: &str) -> (String, usize) {
    let cleaned = ANSI_RE.replace_all(text, "");
    let removed = CONTROL_RE.find_iter(&cleaned).count();
    let without = CONTROL_RE.replace_all(&cleaned, "").into_owned();
    (without, removed)
}

// ---------------------------------------------------------------------------
// Timestamps
// ---------------------------------------------------------------------------

static TS_WALL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\[(\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(?:\.\d{1,6})?)\]").expect("compiles")
});
static TS_CLOCK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\[(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?\]").expect("compiles"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampKind {
    Host,
    Wall,
    Clock,
    None,
}

impl StampKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Wall => "wall",
            Self::Clock => "clock",
            Self::None => "none",
        }
    }
}

/// A timestamp reduced to something comparable. Deltas are only meaningful
/// between stamps of the same kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    pub kind: StampKind,
    pub value: Option<f64>,
    pub text: String,
}

impl Stamp {
    pub fn none() -> Self {
        Self {
            kind: StampKind::None,
            value: None,
            text: String::new(),
        }
    }

    pub fn usable(&self) -> bool {
        self.kind != StampKind::None && self.value.is_some()
    }
}

pub fn stamp_from_host(moment: Option<&NaiveDateTime>) -> Stamp {
    match moment {
        Some(moment) => Stamp {
            kind: StampKind::Host,
            value: Some(naive_seconds(moment)),
            text: py_isoformat(moment),
        },
        None => Stamp::none(),
    }
}

fn parse_wall(token: &str) -> Option<NaiveDateTime> {
    let normalized = token.replacen(' ', "T", 1);
    let (base, fraction) = match normalized.split_once('.') {
        Some((base, fraction)) => (base.to_string(), Some(fraction.to_string())),
        None => (normalized.clone(), None),
    };
    let parsed = NaiveDateTime::parse_from_str(&base, "%Y-%m-%dT%H:%M:%S").ok()?;
    match fraction {
        // Python 3.10 `fromisoformat` only accepts 3 or 6 fraction digits.
        Some(digits) if digits.len() != 3 && digits.len() != 6 => None,
        Some(digits) => {
            let padded = format!("{digits:0<6}");
            let micros: i64 = padded.parse().ok()?;
            Some(parsed + chrono::Duration::microseconds(micros))
        }
        None => Some(parsed),
    }
}

/// Split a leading timestamp token off a line; returns the stamp and the rest.
pub fn parse_leading_stamp(text: &str) -> (Stamp, String) {
    if let Some(caps) = TS_WALL_RE.captures(text) {
        let token = caps.get(1).expect("group").as_str();
        let end = caps.get(0).expect("match").end();
        return match parse_wall(token) {
            Some(parsed) => (
                Stamp {
                    kind: StampKind::Wall,
                    value: Some(naive_seconds(&parsed)),
                    text: token.to_string(),
                },
                text[end..].trim_start().to_string(),
            ),
            None => (Stamp::none(), text.to_string()),
        };
    }
    if let Some(caps) = TS_CLOCK_RE.captures(text) {
        let number = |index: usize| -> f64 {
            caps.get(index)
                .map(|m| m.as_str().parse::<f64>().unwrap_or(0.0))
                .unwrap_or(0.0)
        };
        let fraction = caps
            .get(4)
            .map(|m| format!("0.{}", m.as_str()).parse::<f64>().unwrap_or(0.0))
            .unwrap_or(0.0);
        let whole = caps.get(0).expect("match");
        let inner = &whole.as_str()[1..whole.as_str().len() - 1];
        return (
            Stamp {
                kind: StampKind::Clock,
                value: Some(number(1) * 3600.0 + number(2) * 60.0 + number(3) + fraction),
                text: inner.to_string(),
            },
            text[whole.end()..].trim_start().to_string(),
        );
    }
    (Stamp::none(), text.to_string())
}

pub fn stamp_from_text(text: &str) -> Stamp {
    parse_leading_stamp(text).0
}

// ---------------------------------------------------------------------------
// L1 -- normalize
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedLine {
    pub line_no: usize,
    pub text: String,
    pub stamp: Stamp,
    /// Seconds since the previous comparable line when the gap was reportable.
    pub gap_s: Option<f64>,
    pub raw_bytes: usize,
    /// The line with its leading timestamp token removed (defaults to `text`).
    pub body: String,
}

impl NormalizedLine {
    pub fn new(
        line_no: usize,
        text: String,
        stamp: Stamp,
        gap_s: Option<f64>,
        raw_bytes: usize,
        body: String,
    ) -> Self {
        let body = if body.is_empty() { text.clone() } else { body };
        Self {
            line_no,
            text,
            stamp,
            gap_s,
            raw_bytes,
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Normalized {
    pub lines: Vec<NormalizedLine>,
    pub decode: DecodeStats,
    pub gaps: Vec<Gap>,
    pub timeline: Map<String, Value>,
}

fn truthy(gap: Option<f64>) -> bool {
    matches!(gap, Some(value) if value != 0.0 && !value.is_nan())
}

/// L1: make a decoded line stream comparable and measurable. Prefers the
/// recorder's host clock over the module's embedded clock.
pub fn normalize(lines: &[RawLine], gap_threshold_s: f64) -> Normalized {
    let prefer_host = lines.iter().any(|line| line.timestamp.is_some());

    let mut normalized = Vec::with_capacity(lines.len());
    let mut gaps = Vec::new();
    let mut replacements = 0;
    let mut nonprintable = 0;
    let mut timestamped = 0;
    let mut clock_resets = 0;
    let mut previous = Stamp::none();
    let mut previous_line_no = 0;

    for line in lines {
        let (text, removed) = strip_noise(&line.text);
        nonprintable += removed;
        replacements += line.text.chars().filter(|c| *c == REPLACEMENT_CHAR).count();

        let (embedded, body) = parse_leading_stamp(&text);
        let mut stamp = if prefer_host {
            stamp_from_host(line.timestamp.as_ref())
        } else {
            embedded.clone()
        };
        if !stamp.usable() {
            stamp = embedded;
        }
        if stamp.usable() {
            timestamped += 1;
        }

        let mut gap_s = None;
        if stamp.usable() {
            if previous.usable() && stamp.kind == previous.kind {
                let delta = stamp.value.unwrap_or(0.0) - previous.value.unwrap_or(0.0);
                if delta < 0.0 {
                    clock_resets += 1;
                } else if delta >= gap_threshold_s {
                    gap_s = Some(delta);
                    if gaps.len() < MAX_GAPS_REPORTED {
                        gaps.push(Gap {
                            after_line: previous_line_no,
                            duration_s: delta,
                            at: if previous.text.is_empty() {
                                None
                            } else {
                                Some(previous.text.clone())
                            },
                        });
                    }
                }
            }
            previous = stamp.clone();
            previous_line_no = line.line_no;
        }

        normalized.push(NormalizedLine::new(
            line.line_no,
            text,
            stamp,
            gap_s,
            line.raw_bytes,
            body,
        ));
    }

    let mut timeline = Map::new();
    timeline.insert("timestamps_present".into(), json!(timestamped));
    timeline.insert("timestamps_total".into(), json!(normalized.len()));
    timeline.insert("gap_threshold_s".into(), json!(gap_threshold_s));
    timeline.insert("clock_resets".into(), json!(clock_resets));
    timeline.insert("gaps_reported".into(), json!(gaps.len()));
    if gaps.len() >= MAX_GAPS_REPORTED {
        timeline.insert("gaps_truncated".into(), json!(true));
    }

    Normalized {
        lines: normalized,
        decode: DecodeStats {
            encoding: "utf-8".into(),
            replacements,
            nonprintable,
        },
        gaps,
        timeline,
    }
}

// ---------------------------------------------------------------------------
// L2 -- fold repeats
// ---------------------------------------------------------------------------

/// One renderable unit: a single line, or a repeated block folded to one.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub first_line: usize,
    pub last_line: usize,
    pub count: usize,
    /// Full original text of the first line, timestamp included.
    pub text: String,
    pub first_stamp: Stamp,
    pub last_stamp: Stamp,
    pub gap_s: Option<f64>,
    /// Text with the leading timestamp stripped; what the folder compared.
    pub body: String,
}

impl Run {
    pub fn folded(&self) -> bool {
        self.count > 1
    }

    fn single(line: &NormalizedLine, last_stamp: Stamp) -> Self {
        Self {
            first_line: line.line_no,
            last_line: line.line_no,
            count: 1,
            text: line.text.clone(),
            first_stamp: line.stamp.clone(),
            last_stamp,
            gap_s: line.gap_s,
            body: line.body.clone(),
        }
    }
}

/// L2: collapse consecutive lines whose timestamp-stripped bodies are equal.
/// A gap always breaks a run.
pub fn fold_runs(lines: &[NormalizedLine], min_repeat: usize) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut pending: Vec<&NormalizedLine> = Vec::new();

    let flush = |pending: &mut Vec<&NormalizedLine>, runs: &mut Vec<Run>| {
        if pending.is_empty() {
            return;
        }
        if pending.len() >= min_repeat {
            let first = pending[0];
            let last = pending[pending.len() - 1];
            runs.push(Run {
                first_line: first.line_no,
                last_line: last.line_no,
                count: pending.len(),
                text: first.text.clone(),
                first_stamp: first.stamp.clone(),
                last_stamp: last.stamp.clone(),
                gap_s: pending
                    .iter()
                    .map(|item| item.gap_s)
                    .find(|gap| truthy(*gap))
                    .flatten(),
                body: first.body.clone(),
            });
        } else {
            for item in pending.iter() {
                runs.push(Run::single(item, item.stamp.clone()));
            }
        }
        pending.clear();
    };

    for line in lines {
        if !pending.is_empty() && (line.body != pending[0].body || truthy(line.gap_s)) {
            flush(&mut pending, &mut runs);
        }
        pending.push(line);
    }
    flush(&mut pending, &mut runs);
    runs
}

// ---------------------------------------------------------------------------
// L3 -- events
// ---------------------------------------------------------------------------

/// Turn agent-supplied watch specs into patterns. Each spec is a string or
/// `{"name", "pattern", "is_regex"?, "severity"?, "hint"?}`. An invalid regex
/// is an error, never silently dropped.
pub fn compile_focus(focus: &[Value]) -> Result<Vec<FailurePattern>, ProbeXError> {
    let mut patterns = Vec::new();
    for (index, spec) in focus.iter().enumerate() {
        let spec = match spec {
            Value::String(text) => json!({"name": text, "pattern": text}),
            other => other.clone(),
        };
        let field = |key: &str| -> Option<String> {
            spec.get(key)
                .filter(|value| crate::util::py_truthy(value))
                .map(py_str_json)
        };
        let name = field("name")
            .or_else(|| field("pattern"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let raw_pattern = field("pattern").unwrap_or_default().trim().to_string();
        if name.is_empty() || raw_pattern.is_empty() {
            return Err(ProbeXError::bad_request(format!(
                "focus[{index}] needs both 'name' and 'pattern'"
            )));
        }
        let is_regex = spec
            .get("is_regex")
            .map(crate::util::py_truthy)
            .unwrap_or(false);
        let compiled = Regex::new(&if is_regex {
            format!("(?i){raw_pattern}")
        } else {
            raw_pattern.clone()
        });
        let compiled = match compiled {
            Ok(regex) => regex,
            Err(exc) => {
                return Err(ProbeXError::bad_request(format!(
                    "focus[{index}] pattern {} is not valid regex: {exc}",
                    crate::util::py_repr_str(&raw_pattern)
                )))
            }
        };
        let regex = if is_regex {
            compiled
        } else {
            Regex::new(&format!("(?i){}", regex::escape(&raw_pattern))).expect("escaped")
        };
        patterns.push(FailurePattern {
            id: format!("focus:{name}"),
            name,
            severity: field("severity").unwrap_or_else(|| "info".to_string()),
            regex,
            hint: field("hint").unwrap_or_default(),
        });
    }
    Ok(patterns)
}

/// L3: built-in failure patterns plus any focus. Returns the events and
/// whether the list was cut short.
pub fn find_events(
    lines: &[NormalizedLine],
    focus: &[Value],
    max_events: usize,
) -> Result<(Vec<FailureEvent>, bool), ProbeXError> {
    let mut patterns: Vec<FailurePattern> = DEFAULT_PATTERNS.clone();
    patterns.extend(compile_focus(focus)?);
    let mut events = Vec::new();
    for line in lines {
        for pattern in &patterns {
            if pattern.regex.is_match(&line.text) {
                events.push(FailureEvent {
                    pattern_id: pattern.id.clone(),
                    name: pattern.name.clone(),
                    severity: pattern.severity.clone(),
                    line_number: line.line_no,
                    line: line.text.clone(),
                    hint: pattern.hint.clone(),
                    timestamp: if line.stamp.text.is_empty() {
                        None
                    } else {
                        Some(line.stamp.text.clone())
                    },
                });
                if events.len() >= max_events {
                    return Ok((events, true));
                }
            }
        }
    }
    Ok((events, false))
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub fn render_stamp(stamp: &Stamp) -> String {
    if stamp.text.is_empty() {
        String::new()
    } else {
        format!("[{}]", stamp.text)
    }
}

/// `<n> [<time>] <body>`.
pub fn render_line(line_no: usize, stamp: &Stamp, text: &str, body: &str) -> String {
    let parts = [
        line_no.to_string(),
        render_stamp(stamp),
        if body.is_empty() { text } else { body }.to_string(),
    ];
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn render_run(run: &Run) -> String {
    if !run.folded() {
        return render_line(run.first_line, &run.first_stamp, &run.text, &run.body);
    }
    let first = if run.first_stamp.text.is_empty() {
        "?"
    } else {
        &run.first_stamp.text
    };
    let last = if run.last_stamp.text.is_empty() {
        "?"
    } else {
        &run.last_stamp.text
    };
    let span = if first != last {
        format!("{first}..{last}")
    } else {
        first.to_string()
    };
    format!(
        "{}..{} x{} [{}] {}",
        run.first_line, run.last_line, run.count, span, run.body
    )
}

/// Render folded runs with a visible marker wherever the log went quiet.
pub fn render_body(runs: &[Run]) -> String {
    let mut out = Vec::new();
    for run in runs {
        if let Some(gap) = run.gap_s.filter(|g| truthy(Some(*g))) {
            out.push(format!("--- gap {gap:.1}s ---"));
        }
        out.push(render_run(run));
    }
    out.join("\n")
}

/// Lines around each event, merged so overlapping windows are not repeated.
pub fn select_windows(
    lines: &[NormalizedLine],
    events: &[FailureEvent],
    context_lines: usize,
) -> Vec<NormalizedLine> {
    if events.is_empty() {
        return Vec::new();
    }
    let by_number: BTreeMap<usize, &NormalizedLine> =
        lines.iter().map(|line| (line.line_no, line)).collect();
    let ordered: Vec<usize> = by_number.keys().copied().collect();
    if ordered.is_empty() {
        return Vec::new();
    }
    let positions: HashMap<usize, usize> =
        ordered.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let mut selected = BTreeSet::new();
    for event in events {
        let Some(&index) = positions.get(&event.line_number) else {
            continue;
        };
        let start = index.saturating_sub(context_lines);
        let end = (index + context_lines + 1).min(ordered.len());
        selected.extend(ordered[start..end].iter().copied());
    }
    selected
        .into_iter()
        .map(|number| by_number[&number].clone())
        .collect()
}

/// Render folded runs, marking stretches the caller chose not to include.
pub fn render_omitted(runs: &[Run]) -> String {
    let mut out = Vec::new();
    let mut previous: Option<usize> = None;
    for run in runs {
        if let Some(prev) = previous {
            if run.first_line != prev + 1 {
                out.push("--- omitted ---".to_string());
            }
        }
        if let Some(gap) = run.gap_s.filter(|g| truthy(Some(*g))) {
            out.push(format!("--- gap {gap:.1}s ---"));
        }
        out.push(render_run(run));
        previous = Some(run.last_line);
    }
    out.join("\n")
}

fn event_table(events: &[FailureEvent], truncated: bool) -> String {
    if events.is_empty() {
        return "_No failure pattern matched._".to_string();
    }
    let mut rows: Vec<String> = events
        .iter()
        .map(|event| {
            format!(
                "- [{}] {} @ line {}: {}",
                event.severity, event.name, event.line_number, event.line
            )
        })
        .collect();
    if truncated {
        rows.push("- _(event list truncated; more matches exist)_".to_string());
    }
    rows.join("\n")
}

// ---------------------------------------------------------------------------
// L4 -- digest
// ---------------------------------------------------------------------------

/// A view of one capture at one purity level, with its own cost accounting.
#[derive(Debug, Clone, PartialEq)]
pub struct Digest {
    pub capture_id: String,
    pub level: String,
    pub events: Vec<FailureEvent>,
    pub body: String,
    pub stats: Map<String, Value>,
    pub provenance: Option<Provenance>,
}

impl Digest {
    pub fn to_dict(&self) -> Value {
        let mut payload = json!({
            "capture_id": self.capture_id,
            "level": self.level,
            "stats": Value::Object(self.stats.clone()),
            "events": self.events.iter().map(|event| json!({
                "pattern_id": event.pattern_id,
                "name": event.name,
                "severity": event.severity,
                "line": event.line_number,
                "timestamp": event.timestamp,
                "text": event.line,
                "hint": event.hint,
            })).collect::<Vec<_>>(),
        });
        if let Some(provenance) = &self.provenance {
            payload["provenance"] = provenance.to_dict(true);
        }
        if !self.body.is_empty() {
            payload["body"] = Value::String(self.body.clone());
        }
        payload
    }

    pub fn to_markdown(&self) -> String {
        let mut lines = vec![format!("## Log Digest ({})", self.level), String::new()];
        if let Some(meta) = &self.provenance {
            let source = &meta.source;
            let source_line = match &source.port {
                Some(port) if !port.is_empty() => format!(
                    "- **Source**: {} on `{}` @ {}",
                    source.kind,
                    port,
                    source
                        .baudrate
                        .map(|b| b.to_string())
                        .unwrap_or_else(|| "None".into())
                ),
                _ => format!("- **Source**: {}", source.kind),
            };
            let body_lines = self
                .stats
                .get("body_lines")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let ratio = self
                .stats
                .get("ratio_pct")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            lines.extend([
                format!("- **Capture**: `{}`", self.capture_id),
                source_line,
                format!(
                    "- **Window**: {} → {} ({:.1}s)",
                    meta.started_at.as_deref().unwrap_or("None"),
                    meta.ended_at.as_deref().unwrap_or("None"),
                    meta.duration_s
                ),
                format!(
                    "- **Lines**: {} captured, {} rendered",
                    meta.lines_total, body_lines
                ),
                format!("- **Compression**: {ratio:.2}% of raw bytes"),
                format!(
                    "- **Stopped by**: {}",
                    if meta.stopped_by.is_empty() {
                        "unknown"
                    } else {
                        &meta.stopped_by
                    }
                ),
            ]);
            let warnings = meta.trust_warnings();
            if warnings.is_empty() {
                lines.extend([
                    String::new(),
                    "_No trust warnings: capture is complete and continuous._".to_string(),
                ]);
            } else {
                lines.extend([
                    String::new(),
                    "### Trust Warnings".to_string(),
                    String::new(),
                ]);
                lines.extend(warnings.into_iter().map(|warning| format!("- {warning}")));
            }
        }
        let truncated = self
            .stats
            .get("events_truncated")
            .map(crate::util::js_truthy)
            .unwrap_or(false);
        lines.extend([
            String::new(),
            "### Events".to_string(),
            String::new(),
            event_table(&self.events, truncated),
        ]);
        if !self.body.is_empty() {
            lines.extend([
                String::new(),
                "### Log".to_string(),
                String::new(),
                "```text".to_string(),
                self.body.clone(),
                "```".to_string(),
            ]);
        }
        lines.join("\n") + "\n"
    }
}

/// Options for [`build_digest`]; defaults match the Python keyword defaults.
#[derive(Debug, Clone)]
pub struct DigestOptions {
    pub level: String,
    pub focus: Vec<Value>,
    pub since_line: Option<usize>,
    pub until_line: Option<usize>,
    pub context_lines: usize,
    pub max_events: usize,
    pub gap_threshold_s: f64,
}

impl Default for DigestOptions {
    fn default() -> Self {
        Self {
            level: DEFAULT_LEVEL.to_string(),
            focus: Vec::new(),
            since_line: None,
            until_line: None,
            context_lines: DEFAULT_CONTEXT_LINES,
            max_events: DEFAULT_MAX_EVENTS,
            gap_threshold_s: DEFAULT_GAP_THRESHOLD_S,
        }
    }
}

impl DigestOptions {
    pub fn level(level: &str) -> Self {
        Self {
            level: level.to_string(),
            ..Self::default()
        }
    }
}

/// Build the requested view of `capture`.
///
/// Like the Python version this folds the level-independent measurements
/// (decode stats, gaps, timeline, line total) back into `capture.provenance`;
/// the caller is responsible for persisting it (`Capture.save()` upstream).
pub fn build_digest(
    capture: &mut CaptureData,
    options: &DigestOptions,
) -> Result<Digest, ProbeXError> {
    let level = if options.level.is_empty() {
        DEFAULT_LEVEL.to_string()
    } else {
        options.level.to_uppercase()
    };
    if !LEVELS.contains(&level.as_str()) {
        return Err(ProbeXError::bad_request(format!(
            "Unknown level {}; expected one of {}",
            crate::util::py_repr_str(&level),
            LEVELS.join(", ")
        )));
    }

    let normalized = normalize(&capture.lines, options.gap_threshold_s);
    let mut lines: Vec<NormalizedLine> = normalized.lines.clone();
    if options.since_line.is_some() || options.until_line.is_some() {
        let lower = options.since_line.filter(|v| *v != 0).unwrap_or(1);
        let upper = options
            .until_line
            .filter(|v| *v != 0)
            .unwrap_or(1_000_000_000);
        lines.retain(|line| lower <= line.line_no && line.line_no <= upper);
    }

    let (events, events_truncated) = find_events(&lines, &options.focus, options.max_events)?;
    let runs = fold_runs(&lines, MIN_REPEAT);

    let body = match level.as_str() {
        "L1" => render_body(
            &lines
                .iter()
                .map(|line| Run::single(line, Stamp::none()))
                .collect::<Vec<_>>(),
        ),
        "L2" => render_body(&runs),
        "L3" => render_omitted(&fold_runs(
            &select_windows(&lines, &events, options.context_lines),
            MIN_REPEAT,
        )),
        _ => String::new(),
    };

    let l1_chars: usize = normalized
        .lines
        .iter()
        .map(|line| line.text.chars().count())
        .sum();
    let body_chars = body.chars().count();
    let raw_bytes = capture.provenance.raw_bytes;

    let mut stats = Map::new();
    stats.insert(
        "body_lines".into(),
        json!(if body.is_empty() {
            0
        } else {
            body.matches('\n').count() + 1
        }),
    );
    stats.insert(
        "runs_rendered".into(),
        json!(if level == "L1" || level == "L2" {
            runs.len()
        } else {
            0
        }),
    );
    stats.insert(
        "lines_folded".into(),
        json!(runs
            .iter()
            .filter(|run| run.folded())
            .map(|run| run.count - 1)
            .sum::<usize>()),
    );
    stats.insert("events_total".into(), json!(events.len()));
    stats.insert("events_truncated".into(), json!(events_truncated));
    stats.insert("lines_total".into(), json!(lines.len()));
    stats.insert("l0_bytes".into(), json!(raw_bytes));
    stats.insert("l1_chars".into(), json!(l1_chars));
    stats.insert("body_chars".into(), json!(body_chars));
    stats.insert(
        "ratio_pct".into(),
        json!(if raw_bytes > 0 {
            py_round(100.0 * body_chars as f64 / raw_bytes as f64, 3)
        } else {
            0.0
        }),
    );

    let provenance = &mut capture.provenance;
    if provenance.decode != normalized.decode {
        provenance.decode = normalized.decode.clone();
    }
    provenance.gaps = normalized.gaps.clone();
    provenance.timeline = normalized.timeline.clone();
    if provenance.lines_total == 0 {
        provenance.lines_total = normalized.lines.len();
    }

    Ok(Digest {
        capture_id: capture.capture_id.clone(),
        level,
        events,
        body,
        stats,
        provenance: Some(capture.provenance.clone()),
    })
}

// ---------------------------------------------------------------------------
// Targeted reads (used by log_slice / log_grep)
// ---------------------------------------------------------------------------

fn compile_search(pattern: &str, is_regex: bool) -> Result<Regex, ProbeXError> {
    let source = if is_regex {
        format!("(?i){pattern}")
    } else {
        format!("(?i){}", regex::escape(pattern))
    };
    Regex::new(&source).map_err(|exc| {
        ProbeXError::bad_request(format!(
            "pattern {} is not valid regex: {exc}",
            crate::util::py_repr_str(pattern)
        ))
    })
}

/// Options for [`slice_around`].
#[derive(Debug, Clone)]
pub struct SliceOptions {
    pub pattern: Option<String>,
    pub is_regex: bool,
    pub line_no: Option<usize>,
    pub context: usize,
    pub max_windows: usize,
    pub gap_threshold_s: f64,
}

impl Default for SliceOptions {
    fn default() -> Self {
        Self {
            pattern: None,
            is_regex: false,
            line_no: None,
            context: 5,
            max_windows: 10,
            gap_threshold_s: DEFAULT_GAP_THRESHOLD_S,
        }
    }
}

/// Raw normalized text around a pattern or line number.
pub fn slice_around(
    raw_lines: &[RawLine],
    options: &SliceOptions,
) -> Result<(String, Map<String, Value>), ProbeXError> {
    let normalized = normalize(raw_lines, options.gap_threshold_s);
    let lines = &normalized.lines;
    if lines.is_empty() {
        let mut stats = Map::new();
        stats.insert("error".into(), json!("capture holds no lines"));
        return Ok((String::new(), stats));
    }

    let anchors: Vec<usize> = match (&options.pattern, options.line_no) {
        (Some(pattern), _) if !pattern.is_empty() => {
            let regex = compile_search(pattern, options.is_regex)?;
            lines
                .iter()
                .enumerate()
                .filter(|(_, line)| regex.is_match(&line.text))
                .map(|(index, _)| index)
                .collect()
        }
        (_, Some(line_no)) => lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.line_no == line_no)
            .map(|(index, _)| index)
            .collect(),
        _ => {
            return Err(ProbeXError::bad_request(
                "Provide either 'pattern' or 'line_no'",
            ))
        }
    };

    if anchors.is_empty() {
        let mut stats = Map::new();
        stats.insert("anchors_found".into(), json!(0));
        stats.insert("hint".into(), json!("No matching line in this capture."));
        stats.insert("lines_total".into(), json!(lines.len()));
        return Ok((String::new(), stats));
    }

    let mut selected = BTreeSet::new();
    for anchor in anchors.iter().take(options.max_windows) {
        let start = anchor.saturating_sub(options.context);
        let end = (anchor + options.context + 1).min(lines.len());
        selected.extend(start..end);
    }

    let mut out = Vec::new();
    let mut previous: Option<usize> = None;
    for &index in &selected {
        if let Some(prev) = previous {
            if index != prev + 1 {
                out.push("--- omitted ---".to_string());
            }
        }
        let line = &lines[index];
        out.push(render_line(
            line.line_no,
            &line.stamp,
            &line.text,
            &line.body,
        ));
        previous = Some(index);
    }

    let mut stats = Map::new();
    stats.insert("anchors_found".into(), json!(anchors.len()));
    stats.insert(
        "windows_rendered".into(),
        json!(anchors.len().min(options.max_windows)),
    );
    stats.insert("lines_total".into(), json!(lines.len()));
    stats.insert("lines_rendered".into(), json!(selected.len()));
    stats.insert(
        "truncated".into(),
        json!(anchors.len() > options.max_windows),
    );
    Ok((out.join("\n"), stats))
}

/// Matching lines with their numbers, never the surrounding body.
pub fn grep_lines(
    raw_lines: &[RawLine],
    pattern: &str,
    is_regex: bool,
    max_hits: usize,
    gap_threshold_s: f64,
) -> Result<(Vec<Value>, Map<String, Value>), ProbeXError> {
    let regex = compile_search(pattern, is_regex)?;
    let normalized = normalize(raw_lines, gap_threshold_s);
    let mut hits = Vec::new();
    let mut total = 0;
    for line in &normalized.lines {
        if !regex.is_match(&line.text) {
            continue;
        }
        total += 1;
        if hits.len() < max_hits {
            hits.push(json!({
                "line": line.line_no,
                "timestamp": if line.stamp.text.is_empty() { None } else { Some(line.stamp.text.clone()) },
                "text": line.text,
            }));
        }
    }
    let mut stats = Map::new();
    stats.insert("hits_total".into(), json!(total));
    stats.insert("hits_returned".into(), json!(hits.len()));
    stats.insert("lines_total".into(), json!(normalized.lines.len()));
    stats.insert("truncated".into(), json!(total > hits.len()));
    Ok((hits, stats))
}
