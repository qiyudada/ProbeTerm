//! Port of tests/test_observe.py. Verify scripts run through a stub
//! `VerifyRunner` because this crate never spawns processes.

use std::cell::RefCell;
use std::path::Path;

use chrono::{NaiveDate, NaiveDateTime};
use probex_analysis::models::{LogRecord, VerifyScriptResult};
use probex_analysis::observe::{
    dry_run_summary, format_report_markdown, parse_observe_config, AssertionItem, ObserveConfig,
    ObserveEngine, VerifyRequest, VerifyRunner, WatchItem,
};

fn record(text: &str, offset: i64) -> LogRecord {
    let base: NaiveDateTime = NaiveDate::from_ymd_opt(2026, 7, 16)
        .unwrap()
        .and_hms_opt(10, 0, 0)
        .unwrap();
    LogRecord::new(base + chrono::Duration::seconds(offset), text)
}

fn dedent(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| {
            if l.len() >= indent {
                &l[indent..]
            } else {
                l.trim_start()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn write_yaml(dir: &Path, content: &str) -> std::path::PathBuf {
    let path = dir.join("observe.yaml");
    std::fs::write(&path, dedent(content)).unwrap();
    path
}

fn parse_err(content: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    parse_observe_config(&write_yaml(dir.path(), content))
        .unwrap_err()
        .message
}

fn watch(name: &str, pattern: &str, is_regex: bool, context: usize, group: &str) -> WatchItem {
    WatchItem::with(name, pattern, is_regex, context, group, "info").unwrap()
}

fn assertion(pattern: &str, is_regex: bool, hint: &str) -> AssertionItem {
    AssertionItem::new(pattern, is_regex, hint).unwrap()
}

fn config() -> ObserveConfig {
    ObserveConfig::new("test", "/dev/ttyUSB0")
}

// parsing

#[test]
fn valid_minimal_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_yaml(
        dir.path(),
        r#"
        session: test-session
        port: /dev/ttyUSB0
        watch:
          - name: errors
            pattern: "ERROR"
        "#,
    );
    let cfg = parse_observe_config(&path).unwrap();
    assert_eq!(cfg.session, "test-session");
    assert_eq!(cfg.port, "/dev/ttyUSB0");
    assert_eq!(cfg.baudrate, 115200);
    assert_eq!(cfg.watch.len(), 1);
    assert_eq!(cfg.watch[0].name, "errors");
    assert_eq!(cfg.watch[0].pattern, "ERROR");
    assert!(!cfg.watch[0].is_regex);
    assert_eq!(cfg.watch[0].context_lines, 5);
}

#[test]
fn all_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_yaml(
        dir.path(),
        r#"
        session: full-test
        port: auto
        watch: []
        expect:
          - pattern: "init_done"
            is_regex: true
            hint: "should init"
        "#,
    );
    let cfg = parse_observe_config(&path).unwrap();
    assert_eq!(cfg.baudrate, 115200);
    assert_eq!(cfg.capture_duration, 0);
    assert_eq!(cfg.full_log, "");
    assert_eq!(cfg.verify_script, "");
}

#[test]
fn full_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_yaml(
        dir.path(),
        r#"
        session: full-test
        port: COM3
        baudrate: 921600
        capture_duration: 30
        full_log: sessions/test.log
        watch:
          - name: "UART init"
            pattern: "uart_init|UART.*config"
            is_regex: true
            context_lines: 3
            group: "init"
            severity: critical
          - name: "plain match"
            pattern: "hello world"
            is_regex: false
            context_lines: 0
            group: "misc"
        expect:
          - pattern: "uart_init_complete"
            is_regex: true
            hint: "UART should init"
        absence:
          - pattern: "UART_RX_TIMEOUT"
            is_regex: true
            hint: "no timeout"
        verify_script: verify.py
        "#,
    );
    let cfg = parse_observe_config(&path).unwrap();
    assert_eq!(cfg.session, "full-test");
    assert_eq!(cfg.port, "COM3");
    assert_eq!(cfg.baudrate, 921600);
    assert_eq!(cfg.capture_duration, 30);
    assert_eq!(cfg.full_log, "sessions/test.log");
    assert_eq!(cfg.watch.len(), 2);
    assert_eq!(cfg.watch[0].name, "UART init");
    assert!(cfg.watch[0].is_regex);
    assert_eq!(cfg.watch[0].context_lines, 3);
    assert_eq!(cfg.watch[0].group, "init");
    assert_eq!(cfg.watch[0].severity, "critical");
    assert!(!cfg.watch[1].is_regex);
    assert_eq!(cfg.watch[1].context_lines, 0);
    assert_eq!(cfg.expect.len(), 1);
    assert_eq!(cfg.expect[0].pattern, "uart_init_complete");
    assert_eq!(cfg.expect[0].hint, "UART should init");
    assert_eq!(cfg.absence.len(), 1);
    assert_eq!(cfg.verify_script, "verify.py");
}

#[test]
fn validation_errors() {
    assert!(
        parse_err("port: /dev/ttyUSB0\nwatch:\n  - name: errors\n    pattern: \"ERROR\"\n")
            .contains("session")
    );
    assert!(
        parse_err("session: test\nwatch:\n  - name: errors\n    pattern: \"ERROR\"\n")
            .contains("port")
    );
    assert!(parse_err("session: test\nport: /dev/ttyUSB0\n").contains("At least one of"));
    assert!(parse_err("session: test\nport: /dev/ttyUSB0\nwatch:\n  - name: bad\n    pattern: \"[invalid(regex\"\n    is_regex: true\n")
        .contains("not a valid regex"));
    assert!(parse_err(
        "session: test\nport: /dev/ttyUSB0\nexpect:\n  - pattern: \"[bad\"\n    is_regex: true\n"
    )
    .contains("not a valid regex"));
    assert!(parse_err("session: test\nport: /dev/ttyUSB0\nwatch:\n  - name: errors\n    pattern: \"ERROR\"\n    context_lines: -1\n")
        .contains("context_lines"));
    assert!(parse_err(
        "session: test\nport: /dev/ttyUSB0\ncapture_duration: -5\nexpect:\n  - pattern: \"ok\"\n"
    )
    .contains("capture_duration"));
}

#[test]
fn invalid_yaml_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("observe.yaml");
    std::fs::write(&path, "session: [unclosed\n  port: bad\n").unwrap();
    assert!(parse_observe_config(&path)
        .unwrap_err()
        .message
        .contains("Invalid YAML"));
}

#[test]
fn config_file_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let err = parse_observe_config(&dir.path().join("nonexistent.yaml")).unwrap_err();
    assert!(err.message.contains("Config file not found"));
}

#[test]
fn config_dir_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_yaml(
        dir.path(),
        "session: test\nport: /dev/ttyUSB0\nexpect:\n  - pattern: \"hello\"\n",
    );
    let cfg = parse_observe_config(&path).unwrap();
    assert_eq!(cfg.config_dir, std::fs::canonicalize(dir.path()).unwrap());
}

#[test]
fn dry_run_output_contains_key_info() {
    let mut cfg = ObserveConfig::new("dry-session", "/dev/ttyACM0");
    cfg.baudrate = 460800;
    cfg.capture_duration = 10;
    cfg.watch = vec![
        WatchItem::with("errors", "ERROR", false, 3, "err", "critical").unwrap(),
        WatchItem::with("warnings", "WARN", true, 1, "default", "info").unwrap(),
    ];
    cfg.expect = vec![assertion("init done", false, "should init")];
    cfg.absence = vec![assertion("panic", false, "no panic")];
    cfg.verify_script = "check.py".into();
    let out = dry_run_summary(&cfg);
    for needle in [
        "dry-session",
        "/dev/ttyACM0",
        "460800",
        "10s",
        "errors",
        "ERROR",
        "regex",
        "warnings",
        "check.py",
    ] {
        assert!(out.contains(needle), "{needle}");
    }
}

// engine

fn run(cfg: ObserveConfig, lines: &[&str]) -> ObserveEngine {
    let mut engine = ObserveEngine::new(cfg);
    engine.start();
    for (i, line) in lines.iter().enumerate() {
        engine.on_line(record(line, i as i64));
    }
    engine.stop();
    engine
}

#[test]
fn single_watch_substring_match() {
    let mut cfg = config();
    cfg.watch = vec![watch("errors", "ERROR", false, 2, "default")];
    let engine = run(
        cfg,
        &[
            "INFO  start",
            "DEBUG init",
            "ERROR something broke",
            "INFO  continuing",
            "DEBUG done",
        ],
    );
    assert_eq!(engine.hit_count(), 1);
    assert_eq!(engine.line_count(), 5);
    assert_eq!(engine.hit_count_for("errors"), 1);
    let hit = &engine.hits()[0];
    assert_eq!(hit.watch_name, "errors");
    assert_eq!(hit.line_number, 3);
    assert!(hit.match_line.contains("ERROR something broke"));
    let expected: Vec<(usize, String)> = [
        (1, "INFO  start"),
        (2, "DEBUG init"),
        (3, "ERROR something broke"),
        (4, "INFO  continuing"),
        (5, "DEBUG done"),
    ]
    .iter()
    .map(|(n, t)| (*n, t.to_string()))
    .collect();
    assert_eq!(hit.context_lines, expected);
}

#[test]
fn regex_match() {
    let mut cfg = config();
    cfg.watch = vec![watch("cme", r"\+CME ERROR: \d+", true, 1, "default")];
    let engine = run(cfg, &["AT+CSQ", "+CME ERROR: 50", "OK"]);
    assert_eq!(engine.hit_count(), 1);
    assert_eq!(engine.hit_count_for("cme"), 1);
}

#[test]
fn multiple_watch_items_and_groups() {
    let mut cfg = config();
    cfg.watch = vec![
        watch("errors", "ERROR", false, 1, "err"),
        watch("warn", "WARN", false, 1, "warn-grp"),
    ];
    let engine = run(
        cfg,
        &[
            "ERROR disk full",
            "WARN memory low",
            "ERROR timeout",
            "INFO ok",
        ],
    );
    assert_eq!(engine.hit_count(), 3);
    assert_eq!(engine.hit_count_for("errors"), 2);
    assert_eq!(engine.hit_count_for("warn"), 1);

    let mut cfg = config();
    cfg.watch = vec![
        watch("e1", "ERROR", false, 0, "errors"),
        watch("e2", "FATAL", false, 0, "errors"),
        watch("w1", "WARN", false, 0, "warnings"),
    ];
    let report = run(cfg, &["ERROR A", "WARN B", "FATAL C"]).generate_report(None);
    assert_eq!(report.watch_hits["errors"].len(), 2);
    assert_eq!(report.watch_hits["warnings"].len(), 1);
}

#[test]
fn zero_context_lines() {
    let mut cfg = config();
    cfg.watch = vec![watch("tag", "TAG", false, 0, "default")];
    let engine = run(cfg, &["prefix", "TAG matched", "suffix"]);
    assert_eq!(engine.hits()[0].context_lines.len(), 1);
}

#[test]
fn context_lines_include_following_lines() {
    let mut cfg = config();
    cfg.watch = vec![watch("tag", "TAG", false, 1, "default")];
    let engine = run(cfg, &["before", "TAG matched", "after one", "after two"]);
    assert_eq!(
        engine.hits()[0].context_lines,
        vec![
            (1, "before".to_string()),
            (2, "TAG matched".to_string()),
            (3, "after one".to_string())
        ]
    );
}

#[test]
fn assertions_read_full_log_when_no_memory_lines() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("existing.log");
    std::fs::write(&log, "boot\ninit_complete\n").unwrap();
    let mut cfg = config();
    cfg.expect = vec![assertion("init_complete", false, "")];
    cfg.full_log = log.display().to_string();
    cfg.config_dir = dir.path().to_path_buf();
    let engine = run(cfg, &[]);
    let (expect, _) = engine.evaluate_assertions(None);
    assert!(expect[0].passed);
}

#[test]
fn full_log_streaming() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sessions").join("full.log");
    let mut cfg = config();
    cfg.watch = vec![watch("errors", "ERROR", false, 1, "default")];
    cfg.full_log = log.display().to_string();
    cfg.config_dir = dir.path().to_path_buf();
    run(cfg, &["line one", "ERROR bad", "line three"]);
    let content = std::fs::read_to_string(&log).unwrap();
    assert!(content.contains("line one"));
    assert!(content.contains("[2026-07-16T10:00:01.000] ERROR bad"));
    assert!(content.contains("line three"));
}

#[test]
fn assertion_results() {
    let mut cfg = config();
    cfg.watch = vec![watch("e", "ERROR", false, 0, "default")];
    cfg.expect = vec![assertion("init_complete", false, "should init")];
    let engine = run(cfg, &["init_start", "init_complete"]);
    let lines = vec!["init_start".to_string(), "init_complete".to_string()];
    let (expect, _) = engine.evaluate_assertions(Some(&lines));
    assert_eq!(expect.len(), 1);
    assert!(expect[0].passed);

    let mut cfg = config();
    cfg.expect = vec![assertion("MISSING_LINE", false, "should exist")];
    let (expect, _) = run(cfg, &[]).evaluate_assertions(Some(&["other line".to_string()]));
    assert!(!expect[0].passed);

    let mut cfg = config();
    cfg.expect = vec![assertion(r"init_\w+_done", true, "init done")];
    let (expect, _) = run(cfg, &[]).evaluate_assertions(Some(&["init_uart_done".to_string()]));
    assert!(expect[0].passed);
}

#[test]
fn absence_assertions() {
    let mut cfg = config();
    cfg.absence = vec![assertion("TIMEOUT", false, "no timeout")];
    let engine = run(cfg, &[]);
    let (_, absence) =
        engine.evaluate_assertions(Some(&["all good".to_string(), "no issues".to_string()]));
    assert!(absence[0].passed);
    assert!(absence[0].evidence.is_empty());

    let lines: Vec<String> = [
        "normal log",
        "TIMEOUT on port 1",
        "more normal",
        "TIMEOUT again",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let (_, absence) = engine.evaluate_assertions(Some(&lines));
    assert!(!absence[0].passed);
    assert!(absence[0].evidence[0].contains("TIMEOUT on port 1"));
}

#[test]
fn overall_result() {
    let mut cfg = config();
    cfg.expect = vec![assertion("ok", false, "ok")];
    cfg.absence = vec![assertion("err", false, "no err")];
    assert!(run(cfg, &["all ok"]).generate_report(None).passed());

    let mut cfg = config();
    cfg.expect = vec![assertion("missing", false, "nope")];
    assert!(!run(cfg, &[]).generate_report(None).passed());

    let mut cfg = config();
    cfg.absence = vec![assertion("found", false, "nope")];
    assert!(!run(cfg, &["found"]).generate_report(None).passed());
}

#[test]
fn report_markdown_contains_sections() {
    let mut cfg = config();
    cfg.watch = vec![watch("err", "ERROR", false, 1, "main")];
    cfg.expect = vec![assertion("init", false, "init ok")];
    cfg.absence = vec![assertion("panic", false, "no panic")];
    let md =
        format_report_markdown(&run(cfg, &["init started", "ERROR found"]).generate_report(None));
    for needle in [
        "# Observe Report: test",
        "Session Info",
        "Watch Results",
        "Expect Assertions",
        "Absence Assertions",
        "Full Log",
        "ERROR found",
    ] {
        assert!(md.contains(needle), "{needle}");
    }
}

#[test]
fn report_no_watch_items() {
    let mut cfg = config();
    cfg.expect = vec![assertion("something", false, "test")];
    let md = format_report_markdown(&run(cfg, &[]).generate_report(None));
    assert!(md.contains("No watch items configured"));
}

/// Stands in for `python <script>`: answers from a fixed exit code/stdout and
/// records the request it was given.
struct StubRunner {
    exit_code: i32,
    stdout: String,
    seen: RefCell<Option<VerifyRequest>>,
}

impl VerifyRunner for StubRunner {
    fn run(&self, request: &VerifyRequest) -> VerifyScriptResult {
        *self.seen.borrow_mut() = Some(request.clone());
        VerifyScriptResult {
            script_path: request.script_path.display().to_string(),
            passed: self.exit_code == 0,
            exit_code: self.exit_code,
            stdout: self.stdout.clone(),
            ..VerifyScriptResult::default()
        }
    }
}

fn verify_config(dir: &Path, script: &str) -> ObserveConfig {
    let mut cfg = config();
    cfg.expect = vec![assertion("x", false, "dummy")];
    cfg.verify_script = script.into();
    cfg.config_dir = dir.to_path_buf();
    cfg
}

#[test]
fn verify_script_pass_and_fail() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("verify.py"), "print('x')").unwrap();
    let runner = StubRunner {
        exit_code: 0,
        stdout: "PASS: all good".into(),
        seen: RefCell::new(None),
    };
    let report = run(verify_config(dir.path(), "verify.py"), &[]).generate_report(Some(&runner));
    let verify = report.verify_result.clone().unwrap();
    assert!(verify.passed);
    assert!(verify.stdout.contains("PASS: all good"));

    let runner = StubRunner {
        exit_code: 1,
        stdout: "FAIL: broken".into(),
        seen: RefCell::new(None),
    };
    let report = run(verify_config(dir.path(), "verify.py"), &[]).generate_report(Some(&runner));
    let verify = report.verify_result.clone().unwrap();
    assert!(!verify.passed);
    assert_eq!(verify.exit_code, 1);
    assert!(!report.passed());
    assert!(format_report_markdown(&report).contains("FAIL (exit code: 1)"));
}

#[test]
fn verify_script_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let report = run(verify_config(dir.path(), "missing.py"), &[]).generate_report(None);
    assert!(report.verify_result.unwrap().not_found);
}

#[test]
fn verify_script_env_vars() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("verify.py"), "print('x')").unwrap();
    std::fs::write(dir.path().join("log.txt"), "test").unwrap();
    let mut cfg = verify_config(dir.path(), "verify.py");
    cfg.full_log = dir.path().join("log.txt").display().to_string();
    let runner = StubRunner {
        exit_code: 0,
        stdout: String::new(),
        seen: RefCell::new(None),
    };
    run(cfg, &[]).generate_report(Some(&runner));
    let request = runner.seen.borrow().clone().unwrap();
    let env: std::collections::HashMap<_, _> = request.env.into_iter().collect();
    assert_eq!(env["PROBEX_SESSION"], "test");
    assert_eq!(env["PROBEX_PORT"], "/dev/ttyUSB0");
    assert_eq!(env["PROBEX_BAUDRATE"], "115200");
    assert_eq!(
        env["PROBEX_LOG_PATH"],
        dir.path().join("log.txt").display().to_string()
    );
    assert_eq!(request.cwd, dir.path());
    assert_eq!(request.timeout.as_secs(), 60);
}

#[test]
fn verify_without_runner_is_reported_not_silently_passed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("verify.py"), "print('x')").unwrap();
    let report = run(verify_config(dir.path(), "verify.py"), &[]).generate_report(None);
    let verify = report.verify_result.clone().unwrap();
    assert!(!verify.passed);
    assert!(!verify.stderr.is_empty());
    assert!(!report.passed());
}
