//! Port of tests/test_purity.py.

use chrono::{NaiveDate, NaiveDateTime};
use probex_analysis::provenance::{decode_raw, CaptureData, CaptureSource, Provenance, RawLine};
use probex_analysis::purity::{
    build_digest, fold_runs, grep_lines, normalize, render_body, slice_around, DigestOptions,
    Normalized, SliceOptions, StampKind, MIN_REPEAT,
};
use serde_json::json;

const GAP: f64 = 1.0;

fn base() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 9, 20)
        .unwrap()
        .and_hms_opt(10, 0, 0)
        .unwrap()
}

fn offset(seconds: f64) -> NaiveDateTime {
    base() + chrono::Duration::microseconds((seconds * 1e6).round() as i64)
}

fn host_lines(entries: &[(&str, f64)]) -> Vec<RawLine> {
    entries
        .iter()
        .enumerate()
        .map(|(i, (text, off))| RawLine {
            line_no: i + 1,
            text: text.to_string(),
            timestamp: Some(offset(*off)),
            raw_bytes: text.len() + 1,
        })
        .collect()
}

fn warnings(normalized: &Normalized) -> Vec<String> {
    let mut provenance = Provenance::new("c", CaptureSource::new("file"));
    provenance.lines_total = normalized.lines.len();
    provenance.gaps = normalized.gaps.clone();
    provenance.decode = normalized.decode.clone();
    provenance.timeline = normalized.timeline.clone();
    provenance.trust_warnings()
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

// L1 -- normalize

#[test]
fn normalize_strips_ansi_and_counts_control_bytes() {
    let mut line = RawLine::new(1, "\x1b[31mERROR\x1b[0m\x07 done");
    line.raw_bytes = 20;
    let normalized = normalize(&[line], GAP);
    assert_eq!(normalized.lines[0].text, "ERROR done");
    assert_eq!(normalized.decode.nonprintable, 1);
}

#[test]
fn normalize_counts_undecodable_bytes_instead_of_hiding_them() {
    let normalized = normalize(&decode_raw(b"ok\n\xff\xfe\n"), GAP);
    assert_eq!(normalized.decode.replacements, 2);
    assert!(warnings(&normalized)
        .iter()
        .any(|w| w.contains("could not be decoded")));
}

#[test]
fn normalize_detects_gaps_from_host_timestamps() {
    let normalized = normalize(
        &host_lines(&[("boot", 0.0), ("reboot", 5.0), ("ready", 5.2)]),
        GAP,
    );
    assert_eq!(
        normalized.lines.iter().map(|l| l.gap_s).collect::<Vec<_>>(),
        vec![None, Some(5.0), None]
    );
    assert_eq!(normalized.gaps[0].after_line, 1);
    assert!(approx(normalized.gaps[0].duration_s, 5.0));
    assert_eq!(normalized.timeline["timestamps_present"], 3);
}

#[test]
fn normalize_detects_gaps_from_embedded_timestamps_on_import() {
    let normalized = normalize(
        &decode_raw(b"[10:00:00.000] boot\n[10:00:07.500] ready\n"),
        GAP,
    );
    assert!(approx(normalized.lines[1].gap_s.unwrap(), 7.5));
    assert_eq!(normalized.lines[1].stamp.kind, StampKind::Clock);
}

#[test]
fn normalize_treats_clock_going_backwards_as_a_reset_not_a_gap() {
    let normalized = normalize(
        &decode_raw(b"[10:00:05.000] up\n[10:00:01.000] modem restarted\n"),
        GAP,
    );
    assert!(normalized.gaps.is_empty());
    assert_eq!(normalized.timeline["clock_resets"], 1);
    assert_eq!(normalized.lines[1].gap_s, None);
}

#[test]
fn normalize_prefers_host_clock_over_the_modules_own_clock() {
    let records = vec![
        RawLine {
            line_no: 1,
            text: "[00:00:00.000] a".into(),
            timestamp: Some(base()),
            raw_bytes: 20,
        },
        RawLine {
            line_no: 2,
            text: "[00:01:00.000] b".into(),
            timestamp: Some(offset(0.1)),
            raw_bytes: 20,
        },
    ];
    let normalized = normalize(&records, GAP);
    assert_eq!(normalized.lines[0].stamp.kind, StampKind::Host);
    assert!(normalized.gaps.is_empty());
}

#[test]
fn trust_warnings_report_gaps_and_undecodable_bytes_together() {
    let normalized = normalize(
        &decode_raw(b"[10:00:00.000] a\n\xff\n[10:00:09.000] b\n"),
        GAP,
    );
    let warnings = warnings(&normalized);
    assert!(warnings.iter().any(|w| w.contains("gap")));
    assert!(warnings.iter().any(|w| w.contains("decoded")));
}

#[test]
fn trust_warnings_flag_a_capture_with_no_usable_timestamps() {
    let normalized = normalize(&decode_raw(b"no timestamps here\n"), GAP);
    assert!(warnings(&normalized)
        .iter()
        .any(|w| w.contains("stalled capture")));
}

// L2 -- fold

#[test]
fn fold_runs_collapses_repeats_and_keeps_the_line_range() {
    let lines = normalize(
        &host_lines(&[
            ("start", 0.0),
            ("retry", 0.1),
            ("retry", 0.2),
            ("retry", 0.3),
            ("done", 0.4),
        ]),
        GAP,
    )
    .lines;
    let runs = fold_runs(&lines, MIN_REPEAT);
    assert_eq!(
        runs.iter().map(|r| r.count).collect::<Vec<_>>(),
        vec![1, 3, 1]
    );
    let folded = &runs[1];
    assert_eq!((folded.first_line, folded.last_line), (2, 4));
    assert_eq!(folded.text, "retry");
    assert_ne!(folded.first_stamp.text, folded.last_stamp.text);
}

#[test]
fn fold_runs_leaves_alternating_lines_alone() {
    let lines = normalize(
        &host_lines(&[("a", 0.0), ("b", 0.1), ("a", 0.2), ("b", 0.3)]),
        GAP,
    )
    .lines;
    let runs = fold_runs(&lines, MIN_REPEAT);
    assert_eq!(
        runs.iter().map(|r| r.count).collect::<Vec<_>>(),
        vec![1, 1, 1, 1]
    );
    assert!(!runs.iter().any(|r| r.folded()));
}

#[test]
fn fold_runs_does_not_fold_across_a_gap() {
    let normalized = normalize(
        &host_lines(&[
            ("retry", 0.0),
            ("retry", 0.1),
            ("retry", 0.2),
            ("retry", 30.0),
            ("retry", 30.1),
            ("retry", 30.2),
        ]),
        GAP,
    );
    let runs = fold_runs(&normalized.lines, MIN_REPEAT);
    assert_eq!(runs.iter().map(|r| r.count).collect::<Vec<_>>(), vec![3, 3]);
    assert!(approx(runs[1].gap_s.unwrap(), 29.8));
}

#[test]
fn fold_runs_preserves_short_runs_line_by_line_with_their_timestamps() {
    let lines = normalize(
        &host_lines(&[("a", 0.0), ("b", 0.1), ("b", 0.2), ("c", 0.3)]),
        GAP,
    )
    .lines;
    let runs = fold_runs(&lines, MIN_REPEAT);
    let two: Vec<_> = runs.iter().filter(|r| r.text == "b").collect();
    assert_eq!(two.len(), 2);
    assert!(two.iter().all(|r| r.count == 1));
    assert_ne!(two[0].first_stamp.text, two[1].first_stamp.text);
}

#[test]
fn render_body_marks_the_gap_inline() {
    let normalized = normalize(&host_lines(&[("a", 0.0), ("b", 12.0)]), GAP);
    let body = render_body(&fold_runs(&normalized.lines, MIN_REPEAT));
    let marker = body.find("--- gap 12.0s ---").expect("gap marker");
    assert!(marker < body.rfind('b').unwrap());
}

#[test]
fn folding_compares_the_body_not_the_embedded_timestamp() {
    let raw: String = (0..100)
        .step_by(10)
        .map(|t| format!("[10:00:10.{t:03}] register retry\n"))
        .collect();
    let runs = fold_runs(
        &normalize(&decode_raw(raw.as_bytes()), GAP).lines,
        MIN_REPEAT,
    );
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].count, 10);
    assert_eq!(runs[0].body, "register retry");
}

#[test]
fn a_folded_run_does_not_repeat_the_timestamp_once_per_line() {
    let raw: String = (0..50)
        .step_by(10)
        .map(|t| format!("[10:00:10.{t:03}] link down\n"))
        .collect();
    let body = render_body(&fold_runs(
        &normalize(&decode_raw(raw.as_bytes()), GAP).lines,
        MIN_REPEAT,
    ));
    assert_eq!(body.matches("10:00:").count(), 2);
    assert!(body.contains("x5"));
}

#[test]
fn an_unfolded_line_does_not_print_its_timestamp_twice() {
    let body = render_body(&fold_runs(
        &normalize(&decode_raw(b"[10:00:10.000] modem boot\n"), GAP).lines,
        MIN_REPEAT,
    ));
    assert_eq!(body, "1 [10:00:10.000] modem boot");
}

#[test]
fn an_unparsed_timestamp_is_left_in_the_line() {
    let body = render_body(&fold_runs(
        &normalize(
            &decode_raw(b"[   12.345678] usb 1-1: new high-speed USB device\n"),
            GAP,
        )
        .lines,
        MIN_REPEAT,
    ));
    assert_eq!(body, "1 [   12.345678] usb 1-1: new high-speed USB device");
}

#[test]
fn a_changing_counter_stops_the_fold() {
    let raw: String = (0..60)
        .step_by(10)
        .map(|t| format!("[10:00:10.{t:03}] retry n={t}\n"))
        .collect();
    let runs = fold_runs(
        &normalize(&decode_raw(raw.as_bytes()), GAP).lines,
        MIN_REPEAT,
    );
    assert_eq!(runs.len(), 6);
    assert!(!runs.iter().any(|r| r.folded()));
}

#[test]
fn folding_still_works_when_timestamps_are_the_same_text() {
    let lines = normalize(
        &host_lines(&[("retry", 0.0), ("retry", 0.1), ("retry", 0.2)]),
        GAP,
    )
    .lines;
    assert_eq!(
        fold_runs(&lines, MIN_REPEAT)
            .iter()
            .map(|r| r.count)
            .collect::<Vec<_>>(),
        vec![3]
    );
}

// Digest

fn noisy_capture() -> CaptureData {
    let mut entries: Vec<(String, f64)> = vec![("[10:00:00.000] modem boot".into(), 0.0)];
    entries.extend((0..40).map(|i| ("[10:00:01.000] +CREG: 2".to_string(), 1.0 + i as f64 * 0.1)));
    entries.push(("[10:00:20.000] kernel panic - not syncing".into(), 20.0));
    entries.extend((0..40).map(|i| {
        (
            "[10:00:21.000] link down".to_string(),
            21.0 + i as f64 * 0.1,
        )
    }));
    let raw = entries
        .iter()
        .map(|(t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let lines = entries
        .iter()
        .enumerate()
        .map(|(i, (text, off))| RawLine {
            line_no: i + 1,
            text: text.clone(),
            timestamp: Some(offset(*off)),
            raw_bytes: 0,
        })
        .collect();
    let mut source = CaptureSource::new("live");
    source.port = Some("/dev/ttyUSB0".into());
    source.baudrate = Some(115200);
    CaptureData::create(
        "cap-1",
        raw.as_bytes(),
        lines,
        source,
        Some(base()),
        Some(offset(25.0)),
        "duration",
        "/captures/cap-1/raw.bin",
    )
}

#[test]
fn digest_levels_are_monotone_in_size() {
    let mut capture = noisy_capture();
    let sizes: Vec<usize> = ["L1", "L2", "L3", "L4"]
        .iter()
        .map(|level| {
            build_digest(&mut capture, &DigestOptions::level(level))
                .unwrap()
                .body
                .len()
        })
        .collect();
    let mut sorted = sizes.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(sizes, sorted);
    assert_eq!(*sizes.last().unwrap(), 0);
}

#[test]
fn digest_folding_cuts_the_capture_down_to_a_fraction() {
    let digest = build_digest(&mut noisy_capture(), &DigestOptions::level("L2")).unwrap();
    assert_eq!(digest.stats["lines_total"], 82);
    assert_eq!(digest.stats["lines_folded"], 78);
    assert!(digest.stats["ratio_pct"].as_f64().unwrap() < 50.0);
}

#[test]
fn digest_surfaces_builtin_failure_patterns() {
    let digest = build_digest(&mut noisy_capture(), &DigestOptions::level("L2")).unwrap();
    assert_eq!(
        digest
            .events
            .iter()
            .map(|e| e.pattern_id.as_str())
            .collect::<Vec<_>>(),
        vec!["kernel_panic"]
    );
    assert_eq!(digest.stats["events_truncated"], false);
}

#[test]
fn digest_focus_patterns_are_matched_and_a_bad_regex_is_rejected() {
    let mut capture = noisy_capture();
    let options = DigestOptions {
        focus: vec![json!({"name": "creg", "pattern": r"\+CREG:\s*\d", "is_regex": true})],
        ..DigestOptions::level("L3")
    };
    let digest = build_digest(&mut capture, &options).unwrap();
    assert!(digest.events.iter().any(|e| e.pattern_id == "focus:creg"));

    let bad = DigestOptions {
        focus: vec![json!({"name": "bad", "pattern": "(", "is_regex": true})],
        ..DigestOptions::default()
    };
    let err = build_digest(&mut capture, &bad).unwrap_err();
    assert!(err.message.contains("not valid regex"), "{}", err.message);
}

#[test]
fn digest_can_be_narrowed_to_a_line_range() {
    let options = DigestOptions {
        since_line: Some(40),
        until_line: Some(45),
        ..DigestOptions::level("L2")
    };
    let digest = build_digest(&mut noisy_capture(), &options).unwrap();
    assert_eq!(digest.stats["lines_total"], 6);
}

#[test]
fn digest_reports_a_truncated_event_list() {
    let options = DigestOptions {
        max_events: 1,
        ..DigestOptions::level("L3")
    };
    let digest = build_digest(&mut noisy_capture(), &options).unwrap();
    assert_eq!(digest.stats["events_truncated"], true);
}

#[test]
fn digest_carries_provenance_and_trust_warnings() {
    let mut capture = noisy_capture();
    let digest = build_digest(&mut capture, &DigestOptions::level("L2")).unwrap();
    let payload = digest.to_dict();
    assert_eq!(
        payload["provenance"]["capture_id"],
        capture.capture_id.as_str()
    );
    assert!(!payload["provenance"]["raw_sha256"]
        .as_str()
        .unwrap()
        .is_empty());
    assert_eq!(payload["provenance"]["source"]["port"], "/dev/ttyUSB0");
    let markdown = digest.to_markdown();
    assert!(markdown.contains("Trust Warnings"));
    assert!(markdown.contains("gap"));
    // The measurements were folded back into the capture's provenance.
    assert!(!capture.provenance.gaps.is_empty());
}

#[test]
fn digest_is_reproducible() {
    let mut capture = noisy_capture();
    let first = build_digest(&mut capture, &DigestOptions::level("L2")).unwrap();
    let second = build_digest(&mut capture, &DigestOptions::level("L2")).unwrap();
    assert_eq!(first.body, second.body);
    assert_eq!(first.stats, second.stats);
}

#[test]
fn digest_rejects_an_unknown_level() {
    let err = build_digest(&mut noisy_capture(), &DigestOptions::level("L9")).unwrap_err();
    assert!(err.message.contains("Unknown level"));
}

// Targeted reads

#[test]
fn slice_around_returns_only_the_window() {
    let capture = noisy_capture();
    let options = SliceOptions {
        pattern: Some("kernel panic".into()),
        context: 2,
        ..SliceOptions::default()
    };
    let (body, stats) = slice_around(&capture.lines, &options).unwrap();
    assert_eq!(stats["anchors_found"], 1);
    assert_eq!(stats["lines_rendered"], 5);
    assert!(body.contains("kernel panic"));
    assert!(!body.contains("modem boot"));
}

#[test]
fn slice_around_reports_when_nothing_matches() {
    let capture = noisy_capture();
    let options = SliceOptions {
        pattern: Some("never appears anywhere".into()),
        ..SliceOptions::default()
    };
    let (body, stats) = slice_around(&capture.lines, &options).unwrap();
    assert_eq!(body, "");
    assert_eq!(stats["anchors_found"], 0);
}

#[test]
fn grep_lines_returns_hits_without_the_body() {
    let capture = noisy_capture();
    let (hits, stats) = grep_lines(&capture.lines, "+CREG:", false, 3, GAP).unwrap();
    assert_eq!(stats["hits_total"], 40);
    assert_eq!(stats["truncated"], true);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0]["line"], 2);
}

#[test]
fn grep_lines_treats_a_plain_pattern_as_literal_text() {
    let capture = noisy_capture();
    let (hits, _) = grep_lines(&capture.lines, "+CREG: [", false, 100, GAP).unwrap();
    assert!(hits.is_empty());
}

// Capture bundle (pure part)

#[test]
fn raw_bytes_are_hashed_exactly_as_received() {
    let raw = b"\x00\xff binary-ish \x1b[31m payload\n";
    let capture = CaptureData::create(
        "c",
        raw,
        decode_raw(raw),
        CaptureSource::new("live"),
        None,
        None,
        "eof",
        "",
    );
    assert_eq!(capture.provenance.raw_bytes, raw.len());
    assert_eq!(
        capture.provenance.raw_sha256,
        probex_analysis::provenance::sha256_bytes(raw)
    );
    let round_trip = Provenance::from_dict(&capture.provenance.to_dict(false));
    assert_eq!(round_trip, capture.provenance);
}
