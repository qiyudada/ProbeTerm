//! Port of tests/test_log_tracking.py.

use chrono::{NaiveDate, NaiveDateTime};
use probex_analysis::models::{LogRecord, SessionMetadata, TrackedEvent, TrackingReport};
use probex_analysis::tracker::{save_report, to_markdown, LogTracker, DEFAULT_MAX_EVENTS};

fn at(h: u32, m: u32, s: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 7, 15)
        .unwrap()
        .and_hms_opt(h, m, s)
        .unwrap()
}

fn record(text: &str, offset: f64) -> LogRecord {
    LogRecord::new(
        at(14, 30, 0) + chrono::Duration::milliseconds((offset * 1000.0) as i64),
        text,
    )
}

fn tracker(keyword: &str, window: usize) -> LogTracker {
    LogTracker::new(keyword, window, false, DEFAULT_MAX_EVENTS, None).unwrap()
}

#[test]
fn picks_up_keyword_match() {
    let mut t = tracker("ERROR", 3);
    for (i, line) in ["line one", "line two", "FATAL ERROR detected", "line four"]
        .iter()
        .enumerate()
    {
        t.on_line(record(line, i as f64));
    }
    assert_eq!(t.hit_count(), 1);
}

#[test]
fn no_match_without_keyword() {
    let mut t = tracker("PANIC", 3);
    for line in ["INFO start", "DEBUG ready", "INFO done"] {
        t.on_line(record(line, 0.0));
    }
    assert_eq!(t.hit_count(), 0);
}

#[test]
fn case_insensitive_match() {
    let t = tracker("error", 3);
    assert!(t.matches("FATAL ERROR"));
    assert!(t.matches("minor error"));
    assert!(t.matches("Error: timeout"));
}

#[test]
fn regex_match() {
    let t = LogTracker::new(r"\+CME ERROR: \d+", 2, true, DEFAULT_MAX_EVENTS, None).unwrap();
    assert!(t.matches("+CME ERROR: 50"));
    assert!(t.matches("prefix +CME ERROR: 514 suffix"));
    assert!(!t.matches("+CME ERROR:"));
    assert!(!t.matches("OK"));
}

#[test]
fn context_window_full() {
    let mut t = tracker("HIT", 2);
    for i in 1..=10 {
        let text = if i == 5 {
            "HIT HERE".to_string()
        } else {
            format!("line-{i:02}")
        };
        t.on_line(record(&text, i as f64));
    }
    assert_eq!(t.hit_count(), 1);
    let event = t.events().next().unwrap();
    assert_eq!(event.match_line_number, 5);
    assert_eq!(event.match_line, "HIT HERE");
    assert_eq!(
        event
            .context_lines
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
}

#[test]
fn context_window_at_start() {
    let mut t = tracker("START", 10);
    t.on_line(record("line1", 1.0));
    t.on_line(record("line2", 2.0));
    t.on_line(record("START here", 3.0));
    let event = t.events().next().unwrap();
    let numbers: Vec<usize> = event.context_lines.iter().map(|(n, _)| *n).collect();
    assert_eq!(*numbers.iter().min().unwrap(), 1);
    assert!(numbers.contains(&3));
}

#[test]
fn multiple_hits_and_eviction() {
    let mut t = tracker("ERR", 1);
    for (i, line) in [
        "line 1", "ERR at 2", "line 3", "line 4", "ERR at 5", "line 6",
    ]
    .iter()
    .enumerate()
    {
        t.on_line(record(line, i as f64));
    }
    let numbers: Vec<usize> = t.events().map(|e| e.match_line_number).collect();
    assert_eq!(numbers, vec![2, 5]);

    let mut t = LogTracker::new("X", 1, false, 3, None).unwrap();
    for i in 1..8 {
        t.on_line(record(&format!("X-{i}"), i as f64));
    }
    assert_eq!(t.hit_count(), 3);
    assert_eq!(t.events_discarded(), 4);
    assert!(t.limit_warned());
    let numbers: Vec<usize> = t.events().map(|e| e.match_line_number).collect();
    assert_eq!(numbers, vec![5, 6, 7]);
}

#[test]
fn generate_report_structure() {
    let mut t = tracker("MATCH", 2);
    for i in 1..7 {
        let text = if i % 2 == 0 {
            format!("MATCH at {i}")
        } else {
            format!("plain {i}")
        };
        t.on_line(record(&text, i as f64));
    }
    let report = t.generate_report();
    assert_eq!(report.keyword, "MATCH");
    assert_eq!(report.window_size, 2);
    assert_eq!(report.total_lines, 6);
    assert_eq!(report.events.len(), 3);
    assert_eq!(report.events_discarded, 0);
    assert!(!report.is_regex);
}

#[test]
fn line_count_and_return_value() {
    let mut t = tracker("ANY", 2);
    for i in 1..=100 {
        t.on_line(record(&format!("data {i}"), 0.0));
    }
    assert_eq!(t.line_count(), 100);
    let mut t = tracker("TARGET", 2);
    assert!(!t.on_line(record("no match", 0.0)));
    assert!(t.on_line(record("TARGET found", 0.0)));
}

fn make_report(events: Vec<TrackedEvent>) -> TrackingReport {
    TrackingReport {
        metadata: SessionMetadata {
            module: Some("RG255AA".into()),
            port: Some("/dev/ttyUSB0".into()),
            baudrate: Some(115200),
            ..SessionMetadata::default()
        },
        events,
        session_start: at(14, 0, 0),
        session_end: at(14, 5, 30),
        keyword: "ERROR".into(),
        window_size: 50,
        total_lines: 1000,
        events_discarded: 0,
        is_regex: false,
    }
}

fn make_event(line_no: usize, text: &str) -> TrackedEvent {
    let start = (line_no.saturating_sub(2)).max(1);
    TrackedEvent {
        match_line_number: line_no,
        timestamp: at(14, 1, (line_no % 60) as u32),
        match_line: text.into(),
        context_lines: (start..start + 5)
            .map(|n| (n, format!("log line {n}")))
            .collect(),
    }
}

#[test]
fn report_sections() {
    let md = to_markdown(&make_report(vec![]));
    assert!(md.contains("# Serial Log Tracking Report"));
    assert!(md.contains("No keyword matches found"));
    assert!(md.contains("**Keyword**: `ERROR`"));
    assert!(md.contains("**Window size**: +/-50 lines"));
    assert!(md.contains("**Module**: RG255AA"));
    assert!(md.contains("**Port**: /dev/ttyUSB0 @ 115200"));
    assert!(md.contains("**Total lines processed**: 1000"));
    assert!(md.contains("**Duration**: 5m 30s"));

    let md = to_markdown(&make_report(vec![make_event(
        100,
        "ERROR: something failed",
    )]));
    for needle in [
        "**Total hits**: 1",
        "**First hit**:",
        "**Last hit**:",
        "**Average hit rate**:",
        "### Match #1",
        ">>> L100:",
        "```text",
        "    L",
    ] {
        assert!(md.contains(needle), "{needle}");
    }

    let md = to_markdown(&make_report(vec![
        make_event(100, "ERROR: first"),
        make_event(200, "ERROR: second"),
    ]));
    assert!(md.contains("## Match Timeline"));
    assert!(md.contains("| 1 | 100 |"));
    assert!(md.contains("| 2 | 200 |"));
}

#[test]
fn dropped_events_warning_and_regex_keyword() {
    let mut report = make_report(vec![]);
    report.events_discarded = 100;
    let md = to_markdown(&report);
    assert!(md.contains("Event limit exceeded"));
    assert!(md.contains("100 events discarded"));

    let mut report = make_report(vec![]);
    report.is_regex = true;
    report.keyword = r"\+CME ERROR: \d+".into();
    let md = to_markdown(&report);
    assert!(md.contains("(regex)"));
    assert!(md.contains(r"\+CME ERROR: \d+"));
}

#[test]
fn save_report_writes_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = save_report(
        &make_report(vec![]),
        &dir.path().join("nested").join("test-report.md"),
    )
    .unwrap();
    assert!(std::fs::read_to_string(path)
        .unwrap()
        .contains("# Serial Log Tracking Report"));
}

#[test]
fn full_pipeline() {
    let mut t = tracker("ERR", 5);
    for i in 1..=200 {
        let text = if i % 25 == 0 {
            format!("[2026-07-15 14:30:{i:02}] ERR: something failed at step {i}")
        } else {
            format!("[2026-07-15 14:30:{i:02}] INFO: processing step {i}")
        };
        t.on_line(record(&text, i as f64 * 0.01));
    }
    assert_eq!(t.hit_count(), 8);
    let md = to_markdown(&t.generate_report());
    assert!(md.contains("**Total hits**: 8"));
    for i in 1..=8 {
        assert!(md.contains(&format!("Match #{i}")));
    }
    assert!(md.contains(">>> L25:"));
    assert!(md.contains(">>> L200:"));
    assert!(md.contains("**Average hit rate**:"));
    assert!(md.contains("**Total lines processed**: 200"));
}
