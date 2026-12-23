//! Golden comparison against the JS reference (`iperf-model.js`).
//!
//! `tests/fixtures/golden.json` is produced by `tests/fixtures/gen-golden.js`
//! from real iperf3 3.9 output captured on loopback plus synthetic edge cases.
//! Each case stores `JSON.stringify(output)` (or the Markdown report with its
//! `Generated:` line masked); the Rust output must match byte for byte.

use std::path::PathBuf;

use probex_iperf::js;
use probex_iperf::*;
use serde_json::{json, Value};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn is_true(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

struct Golden {
    docs: serde_json::Map<String, Value>,
}

impl Golden {
    fn resolve(&self, value: &Value) -> Value {
        match value.get("$doc").and_then(Value::as_str) {
            Some(name) => self
                .docs
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("missing doc {name}")),
            None => value.clone(),
        }
    }

    fn run(&self, kind: &str, args: &[Value]) -> Value {
        let arg = |i: usize| self.resolve(&args[i]);
        let text = |i: usize| arg(i).as_str().unwrap_or_default().to_string();
        let opts = |v: &Value| {
            AnalyzeOptions::new(
                v.get("role"),
                is_true(v.get("reverse")),
                is_true(v.get("bidirectional")),
            )
        };
        let series_flags = |v: &Value| (is_true(v.get("reverse")), is_true(v.get("bidirectional")));
        match kind {
            "args" => match iperf_args(&arg(0)) {
                Ok(argv) => json!({ "ok": argv }),
                Err(message) => json!({ "error": message }),
            },
            "timeouts" => {
                let body = arg(0);
                json!([
                    js::num(iperf_timeout_ms(&body)),
                    js::num(iperf_stream_timeout_ms(&body))
                ])
            }
            "commandText" => {
                let argv: Vec<String> = serde_json::from_value(arg(1)).unwrap();
                json!(build_command_text(&text(0), &argv))
            }
            "caps" => iperf_capabilities_from_help(&text(0)),
            "version" => iperf_version_info(&text(0)),
            "install" => {
                let set: Vec<String> = serde_json::from_value(arg(1)).unwrap();
                iperf_install_plan(&text(0), |name| set.iter().any(|s| s == name))
            }
            "peer" => json!(iperf_peer_command(&arg(0), &text(1))),
            "analyze" => analyze_iperf_json(&arg(0), &opts(&arg(1))).to_value(),
            "report" => {
                let doc = arg(0);
                let analysis = analyze_iperf_json(&doc, &opts(&arg(1)));
                json!(build_iperf_report_at(
                    &analysis,
                    &doc,
                    &arg(2),
                    "<GENERATED>"
                ))
            }
            "normalize" => normalize_iperf_interval(&arg(0)).map_or(Value::Null, |i| i.to_value()),
            "intervalSeries" => {
                let point = normalize_iperf_interval(&arg(0)).unwrap();
                let (reverse, bidir) = series_flags(&arg(1));
                interval_series(&point, reverse, bidir).map_or(Value::Null, |p| p.to_value())
            }
            "textParse" => {
                let direction = arg(1);
                let version = args.get(2).map(|v| self.resolve(v));
                parse_iperf3_text_output(&text(0), Some(&direction), version.as_ref()).to_value()
            }
            "textRow" => parse_iperf_text_row(&text(0)).map_or(Value::Null, |r| r.to_value()),
            "textRowSeries" => {
                let row = parse_iperf_text_row(&text(0)).unwrap();
                let (reverse, bidir) = series_flags(&arg(1));
                text_row_series(&row, reverse, bidir).map_or(Value::Null, |p| p.to_value())
            }
            "pump" => {
                let content = std::fs::read_to_string(fixtures().join(text(0))).unwrap();
                let size = arg(1).as_u64().unwrap() as usize;
                let chars: Vec<char> = content.chars().collect();
                let mut pump = JsonStreamPump::new();
                let mut events = Vec::new();
                for chunk in chars.chunks(size) {
                    for (event, payload) in pump.push(&chunk.iter().collect::<String>()) {
                        events.push(json!([event, payload]));
                    }
                }
                Value::Array(events)
            }
            "assemble" => {
                let name = text(0);
                let mut assembler = JsonStreamAssembler::new();
                let mut accepted = Vec::new();
                if name != "<empty>" {
                    let content = std::fs::read_to_string(fixtures().join(&name)).unwrap();
                    for (event, payload) in JsonStreamPump::new().push(&content) {
                        accepted.push(json!(assembler.push(&event, &payload)));
                    }
                }
                json!({
                    "accepted": accepted,
                    "document": assembler.document(),
                    "last": assembler.last_interval(),
                })
            }
            "format" => {
                let numbers: Vec<f64> = arg(0)
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_f64().unwrap_or(f64::NAN))
                    .collect();
                Value::Array(
                    numbers
                        .iter()
                        .map(|n| {
                            json!([
                                format_bits(*n),
                                format_bytes(*n),
                                format_percent(*n),
                                format_seconds(*n),
                                format_ms(*n)
                            ])
                        })
                        .collect(),
                )
            }
            "dataPath" => iperf_data_path_for(&arg(0), &text(1)),
            "stripAnsi" => json!(strip_ansi(&text(0))),
            "sseFrame" => json!(sse_frame(&StreamEvent::new(&text(0), arg(1)))),
            other => panic!("unknown golden kind {other}"),
        }
    }
}

#[test]
fn rust_port_matches_js_reference_byte_for_byte() {
    let raw = std::fs::read_to_string(fixtures().join("golden.json")).expect("golden.json");
    let golden: Value = serde_json::from_str(&raw).unwrap();
    let runner = Golden {
        docs: golden["docs"].as_object().unwrap().clone(),
    };
    let cases = golden["cases"].as_array().unwrap();
    assert!(cases.len() > 700, "golden file looks truncated");
    let mut failures = Vec::new();
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    for (index, case) in cases.iter().enumerate() {
        let kind = case["kind"].as_str().unwrap();
        *kinds.entry(kind.to_string()).or_default() += 1;
        let actual = runner.run(kind, case["args"].as_array().unwrap());
        let actual = if kind == "report" {
            serde_json::to_string(&actual).unwrap()
        } else {
            js::stringify(&actual)
        };
        let expected = case["expected"].as_str().unwrap();
        if actual != expected {
            let at = expected
                .bytes()
                .zip(actual.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            let from = at.saturating_sub(80);
            let window = |s: &str| s.get(from..(at + 80).min(s.len())).unwrap_or(s).to_string();
            failures.push(format!(
                "#{index} {kind} {}\n  expected: …{}\n  actual:   …{}",
                case["args"],
                window(expected),
                window(&actual)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} golden cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    // Every family of functions is exercised.
    for kind in [
        "args",
        "analyze",
        "report",
        "textParse",
        "textRow",
        "pump",
        "assemble",
        "install",
        "format",
        "dataPath",
        "sseFrame",
    ] {
        assert!(
            kinds.get(kind).copied().unwrap_or(0) > 0,
            "no golden cases for {kind}"
        );
    }
}
