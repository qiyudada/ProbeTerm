//! Golden comparisons against outputs captured from the Python / Node
//! reference implementation (`tests/fixtures/gen_golden*.{py,js}`).

use chrono::{NaiveDate, NaiveDateTime};
use probex_analysis::context::ContextPacker;
use probex_analysis::export::{build_ai_prompt_from_text, PromptOptions};
use probex_analysis::models::{LogRecord, SessionMetadata};
use probex_analysis::observe::{
    dry_run_summary, format_report_markdown, parse_observe_yaml_str, ObserveEngine,
};
use probex_analysis::patterns::{match_markers, match_problems, FailureMatcher};
use probex_analysis::provenance::{decode_raw, CaptureData, CaptureSource, RawLine};
use probex_analysis::purity::{
    build_digest, fold_runs, normalize, render_body, DigestOptions, MIN_REPEAT,
};
use probex_analysis::quick_commands::default_quick_commands;
use probex_analysis::skill_kb::{CorpusRoot, SkillKnowledgeBase, BUILTIN_PREFIX};
use probex_analysis::sms::{decode_pdu, encode_pdu, parse_int_base0};
use probex_analysis::tracker::{to_markdown, LogTracker};
use probex_analysis::{api, util};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn python() -> Value {
    serde_json::from_str(include_str!("fixtures/golden_python.json")).unwrap()
}

fn js() -> Value {
    serde_json::from_str(include_str!("fixtures/golden_js.json")).unwrap()
}

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, mo, d)
        .unwrap()
        .and_hms_opt(h, mi, s)
        .unwrap()
}

fn s(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn sms_encode_matches_python() {
    for case in python()["sms_encode"].as_array().unwrap() {
        let input = case["input"].as_array().unwrap();
        let dcs = match &input[3] {
            Value::Null => Ok(None),
            Value::String(raw) => parse_int_base0(raw)
                .map(Some)
                .ok_or_else(|| format!("Invalid integer value: {raw}")),
            _ => unreachable!(),
        };
        let result = dcs.and_then(|dcs| {
            encode_pdu(s(&input[0]), s(&input[1]), s(&input[2]), 0, dcs)
                .map(|r| r.to_json())
                .map_err(|e| e.message)
        });
        match (result, case.get("ok")) {
            (Ok(actual), Some(expected)) => assert_eq!(&actual, expected, "input {input:?}"),
            (Err(actual), None) => assert_eq!(actual, s(&case["error"]), "input {input:?}"),
            (other, _) => panic!("mismatch for {input:?}: {other:?} vs {case}"),
        }
    }
}

#[test]
fn sms_decode_matches_python() {
    for case in python()["sms_decode"].as_array().unwrap() {
        let input = s(&case["input"]);
        match (decode_pdu(input), case.get("ok")) {
            (Ok(actual), Some(expected)) => {
                assert_eq!(&actual.to_json(), expected, "input {input}")
            }
            (Err(err), None) => {
                let message = if err.kind == "ValueError" {
                    err.message
                } else {
                    format!("{}: {}", err.kind, err.message)
                };
                assert_eq!(message, s(&case["error"]), "input {input}");
            }
            (other, _) => panic!("mismatch for {input}: {other:?} vs {case}"),
        }
    }
}

#[test]
fn purity_rendering_matches_python() {
    for case in python()["purity_render"].as_array().unwrap() {
        let raw = hex::decode(s(&case["raw_hex"])).unwrap();
        let normalized = normalize(&decode_raw(&raw), 1.0);
        let body = render_body(&fold_runs(&normalized.lines, MIN_REPEAT));
        assert_eq!(
            body,
            s(&case["body"]),
            "raw {:?}",
            String::from_utf8_lossy(&raw)
        );
        assert_eq!(normalized.decode.to_dict(), case["decode"]);
        assert_eq!(
            Value::Array(normalized.gaps.iter().map(|g| g.to_dict()).collect()),
            case["gaps"]
        );
        assert_eq!(Value::Object(normalized.timeline.clone()), case["timeline"]);
    }
}

#[test]
fn purity_digests_match_python() {
    let golden = python();
    let fixture = &golden["purity_digest"];
    let entries: Vec<(String, f64)> = fixture["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (s(&e[0]).to_string(), e[1].as_f64().unwrap()))
        .collect();
    let raw_text = entries
        .iter()
        .map(|(t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let base = at(2026, 9, 20, 10, 0, 0);
    for (key, case) in fixture["digests"].as_object().unwrap() {
        let lines = entries
            .iter()
            .enumerate()
            .map(|(i, (text, offset))| RawLine {
                line_no: i + 1,
                text: text.clone(),
                timestamp: Some(
                    base + chrono::Duration::microseconds((offset * 1e6).round() as i64),
                ),
                raw_bytes: 0,
            })
            .collect();
        let mut source = CaptureSource::new("live");
        source.port = Some("/dev/ttyUSB0".into());
        source.baudrate = Some(115200);
        let mut capture = CaptureData::create(
            "cap-fixed",
            raw_text.as_bytes(),
            lines,
            source,
            Some(base),
            Some(at(2026, 9, 20, 10, 0, 25)),
            "duration",
            "/fixed/raw.bin",
        );
        let kwargs = &case["kwargs"];
        let options = DigestOptions {
            level: s(&case["level"]).to_string(),
            focus: kwargs["focus"].as_array().cloned().unwrap_or_default(),
            since_line: kwargs["since_line"].as_u64().map(|v| v as usize),
            until_line: kwargs["until_line"].as_u64().map(|v| v as usize),
            context_lines: kwargs["context_lines"]
                .as_u64()
                .map(|v| v as usize)
                .unwrap_or(8),
            max_events: kwargs["max_events"]
                .as_u64()
                .map(|v| v as usize)
                .unwrap_or(200),
            ..DigestOptions::default()
        };
        let digest = build_digest(&mut capture, &options).unwrap();
        assert_eq!(digest.to_dict(), case["dict"], "digest {key}");
        assert_eq!(digest.to_markdown(), s(&case["markdown"]), "markdown {key}");
    }
}

#[test]
fn observe_matches_python() {
    let golden = python();
    let fixture = &golden["observe"];
    let mut config =
        parse_observe_yaml_str(s(&fixture["yaml"]), "observe.yaml", PathBuf::from("/x")).unwrap();
    config.config_dir = PathBuf::from("/fixed/dir");
    assert_eq!(dry_run_summary(&config), s(&fixture["summary"]));
    let mut engine = ObserveEngine::new(config);
    engine.start();
    for (i, line) in fixture["lines"].as_array().unwrap().iter().enumerate() {
        let ts = at(2026, 7, 16, 10, 0, 0) + chrono::Duration::milliseconds(1500 * i as i64);
        engine.on_line(LogRecord::new(ts, s(line)));
    }
    engine.stop();
    let mut report = engine.generate_report(None);
    report.duration_seconds = 0.0;
    assert_eq!(format_report_markdown(&report), s(&fixture["markdown"]));
}

#[test]
fn tracker_report_matches_python() {
    let golden = python();
    let fixture = &golden["tracker"];
    let metadata = SessionMetadata {
        module: Some("RG255AA".into()),
        port: Some("COM3".into()),
        baudrate: Some(115200),
        ..SessionMetadata::default()
    };
    let start = at(2026, 7, 15, 14, 0, 0);
    let mut tracker = LogTracker::starting_at("err", 2, false, 3, Some(metadata), start).unwrap();
    for (i, line) in fixture["lines"].as_array().unwrap().iter().enumerate() {
        tracker.on_line(LogRecord::new(
            start + chrono::Duration::seconds(7 * i as i64),
            s(line),
        ));
    }
    let report = tracker.generate_report_at(at(2026, 7, 15, 15, 2, 3));
    assert_eq!(to_markdown(&report), s(&fixture["markdown"]));
}

#[test]
fn context_and_export_match_python() {
    let golden = python();
    let log_text = s(&golden["context"]["log_text"]);
    let packer = ContextPacker::new(None, 3);
    let mut extra = serde_json::Map::new();
    extra.insert("protocol".into(), json!("serial"));
    let metadata = SessionMetadata {
        module: Some("RG255AA".into()),
        sdk_version: Some("v2.1".into()),
        port: Some("COM3".into()),
        baudrate: Some(115200),
        started_at: at(2026, 1, 2, 3, 4, 5),
        extra,
        ..SessionMetadata::default()
    };
    let package = packer.build_from_text(log_text, Some(PathBuf::from("<LOG>")), Some(metadata));
    assert_eq!(
        packer.to_markdown(&package),
        s(&golden["context"]["markdown"])
    );

    let export = &golden["export"];
    let options = PromptOptions {
        metadata: SessionMetadata {
            module: Some("RG255AA".into()),
            port: Some("COM3".into()),
            baudrate: Some(115200),
            ..SessionMetadata::default()
        },
        workspace_paths: vec![PathBuf::from("/ws/sdk")],
        max_log_chars: 120,
        exported_at: Some(at(2026, 1, 1, 0, 0, 0)),
        matcher: FailureMatcher::default(),
    };
    let package = build_ai_prompt_from_text(
        &util::universal_newlines(s(&export["log_text"])),
        Some(Path::new("<LOG>")),
        &options,
    );
    let mask = |text: &str| {
        text.lines()
            .map(|line| {
                if line.starts_with("- Exported: ") {
                    "- Exported: <T>"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(mask(&package.prompt), mask(s(&export["prompt"])));
    assert_eq!(package.truncated, export["truncated"].as_bool().unwrap());
    assert_eq!(
        package.line_count as u64,
        export["line_count"].as_u64().unwrap()
    );
    assert_eq!(
        package.events.len() as u64,
        export["events"].as_u64().unwrap()
    );
}

#[test]
fn quick_commands_default_preset_matches_python() {
    let expected = python()["quick_commands_default"].clone();
    assert_eq!(
        serde_json::to_value(default_quick_commands()).unwrap(),
        expected
    );
}

#[test]
fn skill_kb_builtin_corpus_matches_python() {
    let kb = SkillKnowledgeBase::new(vec![CorpusRoot::Builtin]);
    for (query, expected) in python()["skill_kb"].as_object().unwrap() {
        let actual: Vec<Value> = kb
            .search(query, 10)
            .into_iter()
            .map(|r| {
                json!({
                    "rel": r.path.strip_prefix(BUILTIN_PREFIX).unwrap().to_string_lossy(),
                    "title": r.title,
                    "score": r.score,
                    "snippet": r.snippet,
                })
            })
            .collect();
        assert_eq!(&Value::Array(actual), expected, "query {query}");
    }
}

#[test]
fn scan_log_matches_app_server() {
    let golden = js();
    let sample = golden["live"]["chunks"][2].as_str().unwrap();
    let body = json!({"sessionId": "s1", "logText": sample});
    assert_eq!(api::scan_log(&body, |_| None), golden["scan"]);
    let context = api::scan_log(&json!({"contextId": "c1"}), |id| {
        (id == "c1").then(|| "a\nwatchdog\n".to_string())
    });
    assert_eq!(context, golden["scanContext"]);
    assert_eq!(api::scan_log(&json!({}), |_| None), golden["scanEmpty"]);
}

#[test]
fn analysis_model_problems_and_markers_match_js() {
    let golden = js();
    let sample = golden["live"]["chunks"][2].as_str().unwrap();
    let lines: Vec<&str> = sample.trim_end_matches('\n').split("\r\n").collect();
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(
            Value::Array(match_problems(line)),
            golden["problems"][i],
            "line {line:?}"
        );
        assert_eq!(
            Value::Array(match_markers(line)),
            golden["markers"][i],
            "line {line:?}"
        );
    }
}

#[test]
fn live_failure_detection_matches_app_server() {
    let golden = js();
    let live = &golden["live"];
    let mut detector = api::LiveFailureDetector::new();
    for (chunk, expected) in live["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .zip(live["perChunk"].as_array().unwrap())
    {
        let events = detector.push("sess-1", s(chunk));
        assert_eq!(&Value::Array(events), expected);
    }
    assert_eq!(detector.pending(), s(&live["pending"]));
}
