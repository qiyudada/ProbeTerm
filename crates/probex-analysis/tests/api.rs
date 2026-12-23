//! Route-shaped functions: response bodies and errors as app-server.js sent them.

use chrono::{Local, NaiveDate, TimeZone};
use probex_analysis::api;
use probex_domain::ErrorCode;
use serde_json::json;
use std::path::Path;

#[test]
fn sms_encode_returns_the_cli_json() {
    let body = json!({"da": " 8613800138000 ", "text": "Hello", "dcs": ""});
    let result = api::sms_encode(&body).unwrap();
    assert_eq!(
        result,
        json!({
            "pdu": "0001000D91683108108300F0000005C8329BFD06",
            "tp_mr": 0,
            "tp_dcs": 0,
            "tp_dcs_label": "GSM 7-bit default alphabet",
            "tp_udl": 5,
            "tp_ud_hex": "C8329BFD06",
            "smsc_hex": "00",
        })
    );
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "pdu",
            "tp_mr",
            "tp_dcs",
            "tp_dcs_label",
            "tp_udl",
            "tp_ud_hex",
            "smsc_hex"
        ]
    );

    let forced =
        api::sms_encode(&json!({"da": "8613800138000", "text": "Hello", "dcs": 8})).unwrap();
    assert_eq!(forced["tp_dcs"], 8);
    let forced = api::sms_encode(
        &json!({"da": "8613800138000", "text": "Hello", "dcs": "0x08", "smsc": "+8613012345000"}),
    )
    .unwrap();
    assert_eq!(forced["tp_dcs_label"], "UCS-2 (16-bit)");
    assert_eq!(forced["smsc_hex"], "0D91683110325400F0");
}

#[test]
fn sms_encode_errors_match_app_server() {
    let err = api::sms_encode(&json!({"text": "x"})).unwrap_err();
    assert_eq!(err.code, ErrorCode::AppError);
    assert_eq!(err.message, "Missing required field: da");
    let err = api::sms_encode(&json!({"da": "1", "text": "   "})).unwrap_err();
    assert_eq!(err.message, "Missing required field: text");
    let err = api::sms_encode(&json!({"da": "1", "text": "x", "dcs": "08"})).unwrap_err();
    assert_eq!(err.message, "Invalid integer value: 08");
    let err = api::sms_encode(&json!({"da": "1", "text": "中", "dcs": 0})).unwrap_err();
    assert_eq!(
        err.message,
        "Character '中' is not in the GSM 7-bit default alphabet"
    );
}

#[test]
fn sms_decode_returns_the_cli_json() {
    let pdu = "0D91683110325400F000 0D91683108108300F0000026071014300040 05C8329BFD06";
    let result = api::sms_decode(&json!({"pduHex": pdu})).unwrap();
    assert_eq!(
        result,
        json!({
            "smsc": "+8613012345000",
            "sender": "+8613800138000",
            "sender_ton_npi": 0x91,
            "scts": "2026-07-10T06:30:00+00:00",
            "tp_dcs": 0,
            "tp_dcs_label": "GSM 7-bit default alphabet",
            "text": "Hello",
            "raw_hex": "0D91683110325400F0000D91683108108300F000002607101430004005C8329BFD06",
        })
    );
    let err = api::sms_decode(&json!({"pduHex": ""})).unwrap_err();
    assert_eq!(err.message, "Missing required field: pduHex");
    let err = api::sms_decode(&json!({"pduHex": "0D91"})).unwrap_err();
    assert_eq!(err.message, "IndexError: index out of range");
}

const YAML: &str = "session: s\nport: auto\nwatch:\n  - name: errors\n    pattern: ERROR\n  - name: cme\n    pattern: '\\+CME ERROR'\n    is_regex: true\nexpect:\n  - pattern: ready\nabsence:\n  - pattern: panic\n    is_regex: true\n";

#[test]
fn observe_run_writes_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let body = json!({"yamlText": YAML, "logText": "boot\nERROR x\n+CME ERROR: 3\nready\n"});
    let result = api::observe_run(&body, dir.path(), None).unwrap();
    assert_eq!(result["executed"], true);
    let report_path = result["reportPath"].as_str().unwrap();
    assert!(report_path.ends_with("observe-report.md"));
    let on_disk = std::fs::read_to_string(report_path).unwrap();
    assert_eq!(result["report"].as_str().unwrap(), on_disk);
    assert!(on_disk.contains("**Overall result: PASS**"));
    assert!(on_disk.contains("#### Watch: cme (1 hits)"));
    assert!(on_disk.contains("observe-input.log (4 lines)"));
    let stdout = result["stdout"].as_str().unwrap();
    assert!(stdout.contains("Hits: 3 | Lines: 4"));
    assert!(stdout.contains("Overall: PASS"));

    let err = api::observe_run(&json!({"yamlText": YAML}), dir.path(), None).unwrap_err();
    assert_eq!(err.message, "logText is empty");
}

#[test]
fn build_prompt_writes_log_and_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let now = Local
        .from_local_datetime(
            &NaiveDate::from_ymd_opt(2026, 1, 2)
                .unwrap()
                .and_hms_opt(3, 4, 5)
                .unwrap(),
        )
        .unwrap();
    let body = json!({
        "sessionId": "COM3/ttyUSB 0",
        "logText": "boot\r\nwatchdog reset\n",
        "metadata": {"port": "COM3", "baudrate": 115200, "sdk_version": "v1", "range": {"a": 1}},
    });
    let result =
        api::build_prompt_at(&body, dir.path(), &[Path::new("/ws").to_path_buf()], now).unwrap();
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["prompt", "promptPath", "truncated", "lineCount", "warnings"]
    );
    assert_eq!(result["truncated"], false);
    assert_eq!(result["lineCount"], 3);
    assert_eq!(result["warnings"], json!([]));
    let stamp = now.timestamp_millis();
    let prompt_path = dir.path().join(format!("COM3_ttyUSB_0_{stamp}_prompt.md"));
    assert_eq!(result["promptPath"], prompt_path.display().to_string());
    let prompt = result["prompt"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(&prompt_path).unwrap(), prompt);
    assert!(prompt.contains("- Port: COM3 @ 115200"));
    assert!(prompt.contains("- SDK version: v1"));
    assert!(prompt.contains("- Exported: 2026-01-02T03:04:05"));
    assert!(prompt.contains(&format!(
        "- Log file: {}",
        dir.path()
            .join(format!("COM3_ttyUSB_0_{stamp}.log"))
            .display()
    )));
    assert!(prompt.contains("- /ws"));
    assert!(prompt.contains("[High] Reboot Loop at line 2"));

    let err = api::build_prompt_at(
        &json!({"metadata": {"baudrate": "fast"}}),
        dir.path(),
        &[],
        now,
    )
    .unwrap_err();
    assert!(err.message.contains("'fast' is not a valid integer"));
    let adhoc = api::build_prompt_at(&json!({}), dir.path(), &[], now).unwrap();
    assert_eq!(adhoc["lineCount"], 0);
    assert!(adhoc["promptPath"].as_str().unwrap().contains("adhoc_"));
}

#[test]
fn tracker_report_route() {
    let dir = tempfile::tempdir().unwrap();
    let body = json!({"filename": "../../escape/monitor.md", "content": "# report\n雪"});
    let result = api::tracker_report(&body, Some(dir.path())).unwrap();
    let path = dir.path().join("monitor.md");
    assert_eq!(
        result,
        json!({"ok": true, "outputPath": path.display().to_string(), "bytes": 12})
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "# report\n雪");

    let result =
        api::tracker_report(&json!({"filename": "..", "content": "x"}), Some(dir.path())).unwrap();
    assert!(result["outputPath"]
        .as_str()
        .unwrap()
        .contains("monitor-report-"));

    let err = api::tracker_report(&json!({"content": " "}), Some(dir.path())).unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (ErrorCode::BadRequest, "report content is required")
    );
    let err = api::tracker_report(&json!({"content": "x"}), None).unwrap_err();
    assert_eq!(err.code.http_status(), 400);
    assert_eq!(err.details.unwrap()["legacyCode"], "NO_REPORT_DIR");

    let root = Path::new("/project");
    let home = Path::new("/home/u");
    assert_eq!(api::resolve_tracker_report_dir("  ", root, home), None);
    assert_eq!(
        api::resolve_tracker_report_dir("~", root, home).unwrap(),
        home
    );
    assert_eq!(
        api::resolve_tracker_report_dir("~/r", root, home).unwrap(),
        home.join("r")
    );
    assert_eq!(
        api::resolve_tracker_report_dir("out/r", root, home).unwrap(),
        root.join("out/r")
    );
    assert_eq!(
        api::resolve_tracker_report_dir("/abs", root, home).unwrap(),
        Path::new("/abs")
    );
}

#[test]
fn live_detector_waits_for_the_threshold_and_alerts_once() {
    let mut detector = api::LiveFailureDetector::new();
    assert!(detector.push("s", "watchdog reset\n").is_empty());
    let events = detector.push("s", &"x".repeat(2048));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "failure.detected");
    assert_eq!(events[0]["pattern"]["patternId"], "reboot_loop");
    assert_eq!(events[0]["pattern"]["lineNumber"], 1);
    assert!(detector.pending().is_empty());
    assert!(detector
        .push("s", &format!("watchdog again\n{}", "y".repeat(2048)))
        .is_empty());
}

#[test]
fn log_export_helpers() {
    assert_eq!(
        api::strip_ansi("\x1b[31mred\x1b[0m \x1b]0;t\x07ok"),
        "red ok"
    );
    assert_eq!(
        api::sanitize_file_token("COM3:/dev ttyUSB0__"),
        "COM3-dev-ttyUSB0"
    );
    assert_eq!(api::ensure_log_file_name(" my log.txt "), "my-log.log");
    assert_eq!(api::ensure_log_file_name("..."), "serial.log");
    let now = NaiveDate::from_ymd_opt(2026, 1, 2)
        .unwrap()
        .and_hms_opt(3, 4, 5)
        .unwrap();
    assert_eq!(
        api::default_export_log_file_name("/dev/ttyUSB0", &now),
        "ttyUSB0-20260102-030405.log"
    );
    assert_eq!(
        api::default_export_log_file_name("", &now),
        "serial-20260102-030405.log"
    );

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.log");
    assert_eq!(api::ensure_unique_output_path(&target, 1), target);
    std::fs::write(&target, "x").unwrap();
    assert_eq!(
        api::ensure_unique_output_path(&target, 1),
        dir.path().join("a-1.log")
    );

    let now_local = Local.from_local_datetime(&now).unwrap();
    let path = api::resolve_export_log_output_path(
        &json!({"port": "COM9"}),
        dir.path(),
        Path::new("/"),
        now_local,
    );
    assert_eq!(
        path,
        dir.path().join("exports").join("COM9-20260102-030405.log")
    );

    assert_eq!(
        api::export_log_response(&target, "a\r\nb"),
        json!({"ok": true, "outputPath": target.display().to_string(), "fileName": "a.log", "bytes": 4, "lineCount": 2})
    );
    assert_eq!(
        api::save_log_file_path(&json!({})).unwrap_err().message,
        "Missing required field: filePath"
    );
    assert_eq!(
        api::save_log_response("/x.log", "雪"),
        json!({"saved": true, "filePath": "/x.log", "bytes": 3})
    );
}
