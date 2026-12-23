//! Real-time keyword tracking (`src/log_tracker.py`) and its Markdown report
//! (`src/tracking_report.py`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use probex_domain::ProbeXError;
use regex::Regex;

use crate::models::{LogRecord, SessionMetadata, TrackedEvent, TrackingReport};
use crate::util::{py_isoformat_s, py_prefix};

pub const DEFAULT_MAX_EVENTS: usize = 5000;

/// Keyword/regex tracker with a ring buffer of recent lines.
#[derive(Debug, Clone)]
pub struct LogTracker {
    pub keyword: String,
    pub window_size: usize,
    pub use_regex: bool,
    pub max_events: usize,
    regex: Option<Regex>,
    buffer: VecDeque<(usize, LogRecord)>,
    buffer_size: usize,
    events: VecDeque<TrackedEvent>,
    events_discarded: usize,
    line_count: usize,
    session_start: NaiveDateTime,
    metadata: SessionMetadata,
    limit_warned: bool,
}

impl LogTracker {
    /// Session start is "now" (local time).
    pub fn new(
        keyword: &str,
        window_size: usize,
        use_regex: bool,
        max_events: usize,
        metadata: Option<SessionMetadata>,
    ) -> Result<Self, ProbeXError> {
        Self::starting_at(
            keyword,
            window_size,
            use_regex,
            max_events,
            metadata,
            chrono::Local::now().naive_local(),
        )
    }

    pub fn starting_at(
        keyword: &str,
        window_size: usize,
        use_regex: bool,
        max_events: usize,
        metadata: Option<SessionMetadata>,
        session_start: NaiveDateTime,
    ) -> Result<Self, ProbeXError> {
        // Python compiles the keyword as-is: regex tracking is case-sensitive.
        let regex = if use_regex {
            Some(Regex::new(keyword).map_err(|e| ProbeXError::bad_request(e.to_string()))?)
        } else {
            None
        };
        Ok(Self {
            keyword: keyword.to_string(),
            window_size,
            use_regex,
            max_events,
            regex,
            buffer: VecDeque::new(),
            buffer_size: window_size * 2 + 1,
            events: VecDeque::new(),
            events_discarded: 0,
            line_count: 0,
            session_start,
            metadata: metadata.unwrap_or_default(),
            limit_warned: false,
        })
    }

    pub fn hit_count(&self) -> usize {
        self.events.len()
    }

    pub fn events_discarded(&self) -> usize {
        self.events_discarded
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn limit_warned(&self) -> bool {
        self.limit_warned
    }

    pub fn events(&self) -> impl Iterator<Item = &TrackedEvent> {
        self.events.iter()
    }

    /// Feed one line; returns true when it matched.
    pub fn on_line(&mut self, record: LogRecord) -> bool {
        self.line_count += 1;
        self.buffer.push_back((self.line_count, record.clone()));
        while self.buffer.len() > self.buffer_size {
            self.buffer.pop_front();
        }
        if self.matches(&record.text) {
            self.capture_event(&record);
            return true;
        }
        false
    }

    pub fn matches(&self, text: &str) -> bool {
        match &self.regex {
            Some(regex) => regex.is_match(text),
            None => text.to_lowercase().contains(&self.keyword.to_lowercase()),
        }
    }

    fn capture_event(&mut self, record: &LogRecord) {
        let event = TrackedEvent {
            match_line_number: self.line_count,
            timestamp: record.timestamp,
            match_line: record.text.clone(),
            context_lines: self
                .buffer
                .iter()
                .map(|(line_no, rec)| (*line_no, rec.text.clone()))
                .collect(),
        };
        if self.events.len() >= self.max_events {
            self.events.pop_front();
            self.events_discarded += 1;
            self.limit_warned = true;
        }
        self.events.push_back(event);
    }

    pub fn generate_report(&self) -> TrackingReport {
        self.generate_report_at(chrono::Local::now().naive_local())
    }

    pub fn generate_report_at(&self, session_end: NaiveDateTime) -> TrackingReport {
        TrackingReport {
            metadata: self.metadata.clone(),
            events: self.events.iter().cloned().collect(),
            session_start: self.session_start,
            session_end,
            keyword: self.keyword.clone(),
            window_size: self.window_size,
            total_lines: self.line_count,
            events_discarded: self.events_discarded,
            is_regex: self.use_regex,
        }
    }
}

fn format_duration(start: &NaiveDateTime, end: &NaiveDateTime) -> String {
    let micros = (*end - *start).num_microseconds().unwrap_or(0);
    // int(total_seconds()) truncates toward zero.
    let seconds = (micros as f64 / 1_000_000.0).trunc() as i64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let (minutes, secs) = (seconds / 60, seconds % 60);
    if minutes < 60 {
        return format!("{minutes}m {secs}s");
    }
    let (hours, mins) = (minutes / 60, minutes % 60);
    format!("{hours}h {mins}m {secs}s")
}

fn escape_markdown(text: &str) -> String {
    text.replace('|', "\\|").replace('`', "\\`")
}

/// Render a [`TrackingReport`] as Markdown (`TrackingReportFormatter.to_markdown`).
pub fn to_markdown(report: &TrackingReport) -> String {
    let meta = &report.metadata;
    let mut lines = vec![
        "# Serial Log Tracking Report".to_string(),
        String::new(),
        "## Session Metadata".to_string(),
        String::new(),
        format!(
            "- **Keyword**: `{}`{}",
            report.keyword,
            if report.is_regex { " (regex)" } else { "" }
        ),
        format!("- **Window size**: +/-{} lines", report.window_size),
        format!(
            "- **Module**: {}",
            meta.module
                .as_deref()
                .filter(|m| !m.is_empty())
                .unwrap_or("Not specified")
        ),
        format!(
            "- **Port**: {}{}",
            meta.port
                .as_deref()
                .filter(|p| !p.is_empty())
                .unwrap_or("Not specified"),
            meta.baudrate
                .filter(|b| *b != 0)
                .map(|b| format!(" @ {b}"))
                .unwrap_or_default()
        ),
        format!(
            "- **Session start**: {}",
            py_isoformat_s(&report.session_start)
        ),
        format!("- **Session end**: {}", py_isoformat_s(&report.session_end)),
        format!(
            "- **Duration**: {}",
            format_duration(&report.session_start, &report.session_end)
        ),
        format!("- **Total lines processed**: {}", report.total_lines),
        String::new(),
    ];

    if report.events_discarded > 0 {
        lines.extend([
            format!(
                "> **Warning**: Event limit exceeded. {} events captured, {} events discarded.",
                report.events.len(),
                report.events_discarded
            ),
            String::new(),
        ]);
    }

    lines.extend([
        "## Statistics".to_string(),
        String::new(),
        format!("- **Total hits**: {}", report.events.len()),
    ]);

    if let (Some(first), Some(last)) = (report.events.first(), report.events.last()) {
        lines.push(format!(
            "- **First hit**: line {} @ {}",
            first.match_line_number,
            py_isoformat_s(&first.timestamp)
        ));
        lines.push(format!(
            "- **Last hit**: line {} @ {}",
            last.match_line_number,
            py_isoformat_s(&last.timestamp)
        ));
        let total_seconds = (report.session_end - report.session_start)
            .num_microseconds()
            .unwrap_or(0) as f64
            / 1_000_000.0;
        let duration_minutes = (total_seconds / 60.0).max(0.0167);
        let rate = report.events.len() as f64 / duration_minutes;
        lines.push(format!("- **Average hit rate**: {rate:.1} hits/minute"));
    } else {
        lines.push("- No keyword matches found during this session.".to_string());
    }
    lines.push(String::new());

    if report.events.is_empty() {
        lines.extend([
            "## Result".to_string(),
            String::new(),
            "No keyword matches found during this session.".to_string(),
            String::new(),
        ]);
    } else {
        lines.extend([
            "## Match Timeline".to_string(),
            String::new(),
            "| # | Line | Timestamp | Match Preview |".to_string(),
            "|---|------|-----------|---------------|".to_string(),
        ]);
        for (index, event) in report.events.iter().enumerate() {
            let stripped = event.match_line.trim();
            let mut preview = py_prefix(stripped, 80).to_string();
            if stripped.chars().count() > 80 {
                preview.push_str("...");
            }
            lines.push(format!(
                "| {} | {} | {} | `{}` |",
                index + 1,
                event.match_line_number,
                py_isoformat_s(&event.timestamp),
                escape_markdown(&preview)
            ));
        }
        lines.push(String::new());
        lines.push("## Context Windows".to_string());
        lines.push(String::new());
        for (index, event) in report.events.iter().enumerate() {
            lines.extend([
                format!(
                    "### Match #{} — Line {} @ {}",
                    index + 1,
                    event.match_line_number,
                    py_isoformat_s(&event.timestamp)
                ),
                String::new(),
                "```text".to_string(),
            ]);
            for (line_no, text) in &event.context_lines {
                if *line_no == event.match_line_number {
                    lines.push(format!(">>> L{line_no}: {text}"));
                } else {
                    lines.push(format!("    L{line_no}: {text}"));
                }
            }
            lines.extend(["```".to_string(), String::new()]);
        }
    }
    lines.join("\n") + "\n"
}

/// Write a tracking report and return its resolved path (`save_report`).
pub fn save_report(report: &TrackingReport, output_path: &Path) -> std::io::Result<PathBuf> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(output_path, to_markdown(report))?;
    std::fs::canonicalize(output_path)
}
