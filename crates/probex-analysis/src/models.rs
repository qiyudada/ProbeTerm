//! Shared data types ported from `src/models.py`.

use std::path::PathBuf;

use chrono::NaiveDateTime;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::util::py_isoformat_ms;

/// One decoded serial log line with its collection timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub timestamp: NaiveDateTime,
    pub text: String,
    pub raw: Vec<u8>,
}

impl LogRecord {
    pub fn new(timestamp: NaiveDateTime, text: impl Into<String>) -> Self {
        Self {
            timestamp,
            text: text.into(),
            raw: Vec::new(),
        }
    }

    /// `[<iso ms>] text`, or the bare text when `with_timestamp` is false.
    pub fn format(&self, with_timestamp: bool) -> String {
        if !with_timestamp {
            return self.text.clone();
        }
        format!("[{}] {}", py_isoformat_ms(&self.timestamp), self.text)
    }
}

/// A matched failure pattern in a log stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureEvent {
    pub pattern_id: String,
    pub name: String,
    pub severity: String,
    pub line_number: usize,
    pub line: String,
    pub hint: String,
    pub timestamp: Option<String>,
}

/// Metadata attached to one debugging session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub module: Option<String>,
    pub sdk_version: Option<String>,
    pub firmware: Option<String>,
    pub port: Option<String>,
    pub baudrate: Option<i64>,
    pub started_at: NaiveDateTime,
    pub extra: Map<String, Value>,
}

impl Default for SessionMetadata {
    fn default() -> Self {
        Self {
            module: None,
            sdk_version: None,
            firmware: None,
            port: None,
            baudrate: None,
            started_at: chrono::Local::now().naive_local(),
            extra: Map::new(),
        }
    }
}

/// Structured context generated for an AI agent or a ticket.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextPackage {
    pub metadata: SessionMetadata,
    pub log_path: Option<PathBuf>,
    pub events: Vec<FailureEvent>,
    pub window_lines: Vec<String>,
    pub full_log_line_count: usize,
}

/// One keyword match captured during real-time log tracking.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedEvent {
    pub match_line_number: usize,
    pub timestamp: NaiveDateTime,
    pub match_line: String,
    /// `(line_number, text)` pairs of the context window around the match.
    pub context_lines: Vec<(usize, String)>,
}

/// Structured report from a keyword tracking session.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackingReport {
    pub metadata: SessionMetadata,
    pub events: Vec<TrackedEvent>,
    pub session_start: NaiveDateTime,
    pub session_end: NaiveDateTime,
    pub keyword: String,
    pub window_size: usize,
    pub total_lines: usize,
    pub events_discarded: usize,
    pub is_regex: bool,
}

/// One pattern match captured during an observe session.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedHit {
    pub watch_name: String,
    pub group: String,
    pub line_number: usize,
    pub timestamp: NaiveDateTime,
    pub match_line: String,
    pub context_lines: Vec<(usize, String)>,
}

/// Result of one expect or absence assertion check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssertionResult {
    pub pattern: String,
    pub hint: String,
    pub passed: bool,
    /// First few matching lines (for absence failures).
    pub evidence: Vec<String>,
}

/// Result of running a verify script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VerifyScriptResult {
    pub script_path: String,
    pub passed: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timeout: bool,
    pub not_found: bool,
}

/// Structured report from an observe session.
#[derive(Debug, Clone, PartialEq)]
pub struct ObserveReport {
    pub session_name: String,
    pub port: String,
    pub baudrate: i64,
    pub duration_seconds: f64,
    pub total_lines: usize,
    /// Group name -> hits, in order of first appearance.
    pub watch_hits: IndexMap<String, Vec<ObservedHit>>,
    pub expect_results: Vec<AssertionResult>,
    pub absence_results: Vec<AssertionResult>,
    pub verify_result: Option<VerifyScriptResult>,
    pub full_log_path: String,
    pub config_path: String,
}

impl ObserveReport {
    pub fn passed(&self) -> bool {
        if self.expect_results.iter().any(|item| !item.passed) {
            return false;
        }
        if self.absence_results.iter().any(|item| !item.passed) {
            return false;
        }
        if let Some(verify) = &self.verify_result {
            if !verify.passed {
                return false;
            }
        }
        true
    }
}
