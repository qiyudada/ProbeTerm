//! Ports of app/desktop/tests/iperf-model.test.js.

use probex_iperf::*;
use serde_json::{json, Value};

fn forward_json(overrides: Value) -> Value {
    let mut doc = json!({
        "start": {
            "version": "iperf 3.17.1",
            "timestamp": { "time": "Tue, 01 Dec 2026 10:00:00 GMT" },
            "test_start": { "protocol": "TCP", "remote_host": "192.168.8.1", "server_port": 5201, "duration": 5, "num_streams": 1 },
        },
        "intervals": [
            { "sum": { "start": 0, "end": 1, "seconds": 1, "bytes": 11_500_000, "bits_per_second": 92_000_000, "retransmits": 0 } },
            { "sum": { "start": 1, "end": 2, "seconds": 1, "bytes": 11_400_000, "bits_per_second": 91_200_000, "retransmits": 1 } },
            { "sum": { "start": 2, "end": 3, "seconds": 1, "bytes": 11_600_000, "bits_per_second": 92_800_000, "retransmits": 0 } },
        ],
        "end": {
            "sum_received": { "seconds": 3, "bytes": 34_500_000, "bits_per_second": 92_000_000, "receiver": true },
            "sum_sent": { "seconds": 3, "bytes": 34_600_000, "bits_per_second": 92_266_666, "retransmits": 1, "sender": true },
        },
    });
    if let (Value::Object(target), Value::Object(source)) = (&mut doc, overrides) {
        target.extend(source);
    }
    doc
}

fn client() -> AnalyzeOptions {
    AnalyzeOptions::new(Some(&json!("client")), false, false)
}

fn report_of(analysis: &Analysis, raw: &Value) -> String {
    build_iperf_report(analysis, raw, &json!({}))
}

// ── argv ─────────────────────────────────────────────────────────────

#[test]
fn argv_builds_the_documented_client_command() {
    assert_eq!(
        iperf_args(&json!({ "host": "192.168.8.1", "port": 5201, "duration": 10, "interval": 1 }))
            .unwrap(),
        [
            "-c",
            "192.168.8.1",
            "-J",
            "-p",
            "5201",
            "-i",
            "1",
            "-t",
            "10"
        ]
    );
}

#[test]
fn bidir_drops_reverse() {
    let args = iperf_args(&json!({ "host": "10.0.0.2", "reverse": true, "bidir": true })).unwrap();
    assert!(args.contains(&"--bidir".to_string()));
    assert!(!args.contains(&"-R".to_string()));
}

#[test]
fn json_stream_replaces_dash_j() {
    let args = iperf_args(&json!({ "host": "10.0.0.2", "jsonStream": true })).unwrap();
    assert!(args.contains(&"--json-stream".to_string()));
    assert!(!args.contains(&"-J".to_string()));
}

#[test]
fn argv_rejects_unsafe_values_with_the_js_messages() {
    let err = |body: Value| iperf_args(&body).unwrap_err();
    assert!(err(json!({ "host": "10.0.0.2", "bitrate": "10M;rm" })).starts_with("-b must be"));
    assert_eq!(
        err(json!({ "host": "10.0.0.2", "duration": -1 })),
        "-t must be a number in [1, 86400]"
    );
    assert!(
        err(json!({ "host": "10.0.0.2", "title": "bad\u{0000}title" })).starts_with("-T contains")
    );
    assert_eq!(err(json!({})), "host is required");
}

#[test]
fn client_appends_dscp_and_extra_arguments_safely() {
    let args = iperf_args(&json!({
        "host": "10.0.0.2",
        "dscp": "EF",
        "extraArgs": "--no-delay --get-server-output --title 'quoted value'",
    }))
    .unwrap();
    let dscp = args
        .iter()
        .position(|arg| arg == "--dscp")
        .expect("dscp flag");
    assert_eq!(args[dscp + 1], "EF");
    assert_eq!(
        &args[args.len() - 4..],
        [
            "--no-delay",
            "--get-server-output",
            "--title",
            "quoted value"
        ]
    );
}

#[test]
fn dscp_and_extra_arguments_validate_without_touching_defaults() {
    let plain = iperf_args(&json!({ "host": "10.0.0.2" })).unwrap();
    assert!(!plain.contains(&"--dscp".to_string()));

    assert_eq!(
        iperf_args(&json!({ "host": "10.0.0.2", "dscp": "64" })).unwrap_err(),
        "--dscp must be 0-63 or a DSCP name"
    );
    assert_eq!(
        iperf_args(&json!({ "host": "10.0.0.2", "dscp": "EF;rm" })).unwrap_err(),
        "--dscp must be 0-63 or a DSCP name"
    );
    assert!(
        iperf_args(&json!({ "host": "10.0.0.2", "extraArgs": "--title 'open" }))
            .unwrap_err()
            .contains("unterminated quote")
    );
}

#[test]
fn server_mode_passes_no_client_only_flags() {
    let args = iperf_args(&json!({ "mode": "server", "port": 5201, "interval": 1, "duration": 10, "parallel": 4, "reverse": true })).unwrap();
    assert_eq!(args, ["-s", "-1", "-J", "-p", "5201", "-i", "1"]);
}

// ── version / capabilities ───────────────────────────────────────────

#[test]
fn capabilities_are_read_from_help() {
    let caps = iperf_capabilities_from_help(
        "  -J, --json               output in JSON format\n  --json-stream            output in streaming JSON format\n  --forceflush             force flushing output at every interval\n  --bidir                  bidirectional mode",
    );
    assert_eq!(caps["json"], true);
    assert_eq!(caps["jsonStream"], true);
    assert_eq!(caps["forceflush"], true);
    assert_eq!(caps["bidir"], true);
    assert_eq!(caps["getServerOutput"], false);
}

#[test]
fn modern_versions_skip_the_blocking_help_probe() {
    let caps = iperf_capabilities_from_version("iperf 3.22.1 (cJSON 1.7.19)")
        .expect("3.17+ capabilities are known from the version");
    assert_eq!(caps["jsonStream"], true);
    assert_eq!(caps["forceflush"], true);
    assert_eq!(caps["sctp"], false);
    assert!(iperf_capabilities_from_version("iperf 3.1.3").is_none());
}

#[test]
fn version_parsing_marks_pre_3_7_as_not_recommended() {
    assert_eq!(iperf_version_info("iperf 3.6")["recommended"], false);
    assert_eq!(iperf_version_info("iperf 3.7")["recommended"], true);
    assert_eq!(iperf_version_info("iperf 3.17.1")["recommended"], true);
    assert_eq!(iperf_version_info("not a version")["text"], "not a version");
}

// ── install guidance ─────────────────────────────────────────────────

#[test]
fn install_plan_offers_only_present_package_managers() {
    let plan = iperf_install_plan("linux", |name| name == "apt-get");
    let commands = plan["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 1);
    assert!(commands[0]["command"]
        .as_str()
        .unwrap()
        .contains("apt install -y iperf3"));
    assert!(plan["note"]
        .as_str()
        .unwrap()
        .contains("does not install software"));
    assert!(plan["downloadUrl"].as_str().unwrap().contains("iperf.fr"));
}

#[test]
fn host_without_package_manager_gets_manual_note() {
    let plan = iperf_install_plan("linux", |_| false);
    let commands = plan["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["command"], "");
    assert!(commands[0]["note"].as_str().unwrap().contains("iperf.fr"));
}

#[test]
fn windows_plan_warns_about_firewall() {
    let plan = iperf_install_plan("win32", |name| name == "winget");
    assert!(plan["commands"][0]["command"]
        .as_str()
        .unwrap()
        .contains("winget install"));
    assert!(plan["firewallNote"].as_str().unwrap().contains("Firewall"));
}

#[test]
fn peer_command_names_the_other_end() {
    assert_eq!(
        iperf_peer_command(&json!({ "mode": "client", "port": 5201 }), ""),
        "iperf3 -s -p 5201"
    );
    let server = iperf_peer_command(
        &json!({ "mode": "server", "port": 5201, "duration": 30, "protocol": "udp", "bitrate": "50M", "direction": "reverse" }),
        "192.168.8.20",
    );
    assert_eq!(server, "iperf3 -c 192.168.8.20 -p 5201 -t 30 -u -b 50M -R");
}

// ── analysis ─────────────────────────────────────────────────────────

#[test]
fn forward_client_run_takes_goodput_from_receiver() {
    let analysis = analyze_iperf_json(&forward_json(json!({})), &client());
    assert_eq!(
        analysis.primary.direction.as_deref(),
        Some("clientToServer")
    );
    assert!(analysis.directions.client_to_server.is_some());
    assert!(analysis.directions.server_to_client.is_none());
    assert_eq!(analysis.primary.summary.bits_per_second, 92_000_000.0);
    assert_eq!(analysis.primary.summary.bytes, 34_500_000.0);
    assert_eq!(analysis.interval_stats.count, 3);
}

#[test]
fn reverse_run_reports_server_to_client() {
    let doc = forward_json(
        json!({ "start": { "test_start": { "protocol": "TCP", "remote_host": "192.168.8.1", "duration": 5, "reverse": 1 } } }),
    );
    let analysis = analyze_iperf_json(&doc, &client());
    assert_eq!(
        analysis.primary.direction.as_deref(),
        Some("serverToClient")
    );
    assert!(analysis.directions.server_to_client.is_some());
    assert!(analysis.reverse);
    assert!(report_of(&analysis, &doc).contains("Reverse (server → client)"));
}

#[test]
fn bidirectional_run_keeps_both_flows() {
    let doc = forward_json(json!({
        "start": { "test_start": { "protocol": "TCP", "duration": 5, "bidir": 1 } },
        "end": {
            "sum_bidir_forward": { "seconds": 5, "bytes": 50_000_000, "bits_per_second": 80_000_000, "sender": true },
            "sum_bidir_reverse": { "seconds": 5, "bytes": 25_000_000, "bits_per_second": 40_000_000, "receiver": true },
        },
    }));
    let analysis = analyze_iperf_json(&doc, &client());
    assert_eq!(
        analysis
            .directions
            .client_to_server
            .as_ref()
            .unwrap()
            .bits_per_second,
        80_000_000.0
    );
    assert_eq!(
        analysis
            .directions
            .server_to_client
            .as_ref()
            .unwrap()
            .bits_per_second,
        40_000_000.0
    );
    assert_eq!(analysis.primary.summary.bits_per_second, 120_000_000.0);
    assert_eq!(analysis.primary.direction.as_deref(), Some("bidirectional"));
    assert!(analysis
        .findings
        .iter()
        .any(|f| f.text.to_lowercase().contains("asymmetry")));
}

#[test]
fn udp_loss_and_jitter_are_reported() {
    let doc = forward_json(json!({
        "start": { "test_start": { "protocol": "UDP", "remote_host": "192.168.8.1", "duration": 5 } },
        "end": { "sum": { "seconds": 5, "bytes": 6_000_000, "bits_per_second": 9_600_000, "jitter_ms": 1.8, "lost_packets": 120, "packets": 2000, "lost_percent": 6 } },
    }));
    let analysis = analyze_iperf_json(&doc, &client());
    assert_eq!(analysis.protocol, "UDP");
    assert_eq!(analysis.primary.summary.lost_percent, 6.0);
    assert!(analysis
        .findings
        .iter()
        .any(|f| f.level == "error" && f.text.contains("5%")));
    assert!(report_of(&analysis, &doc).contains("Jitter: 1.80 ms"));
}

// ── text output ──────────────────────────────────────────────────────

const FORWARD_TEXT: &str = "Connecting to host 192.168.8.1, port 5201
[  5] local 192.168.8.20 port 53012 connected to 192.168.8.1 port 5201
[ ID] Interval           Transfer     Bitrate         Retr  Cwnd
[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes
[  5]   1.00-2.00   sec  11.1 MBytes  93.4 Mbits/sec    1    131 KBytes
[  5]   2.00-3.00   sec  11.3 MBytes  94.5 Mbits/sec    0    142 KBytes
- - - - - - - - - - - - - - - - - - - - - - - - -
[ ID] Interval           Transfer     Bitrate         Retr
[  5]   0.00-3.00   sec  33.6 MBytes  93.6 Mbits/sec    1             sender
[  5]   0.00-3.00   sec  33.4 MBytes  93.2 Mbits/sec                  receiver";

#[test]
fn text_table_parses_into_the_same_document_shape() {
    let parsed = parse_iperf3_text_output(FORWARD_TEXT, Some(&json!("forward")), None);
    assert_eq!(parsed.remote_host, "192.168.8.1");
    let analysis = analyze_iperf_json(parsed.document.as_ref().unwrap(), &client());
    assert_eq!(
        analysis.primary.direction.as_deref(),
        Some("clientToServer")
    );
    assert_eq!(analysis.primary.summary.bits_per_second, 93_200_000.0);
    assert_eq!(analysis.interval_stats.count, 3);
    let c2s: Vec<f64> = analysis.series.iter().map(|p| p.client_to_server).collect();
    assert_eq!(c2s, [93_800_000.0, 93_400_000.0, 94_500_000.0]);
}

#[test]
fn same_text_in_reverse_mode_is_server_to_client() {
    let parsed = parse_iperf3_text_output(FORWARD_TEXT, Some(&json!("reverse")), None);
    let analysis = analyze_iperf_json(parsed.document.as_ref().unwrap(), &client());
    assert_eq!(
        analysis.primary.direction.as_deref(),
        Some("serverToClient")
    );
    assert_eq!(analysis.series[0].server_to_client, 93_800_000.0);
    assert_eq!(analysis.series[0].client_to_server, 0.0);
}

#[test]
fn per_stream_table_is_summed_through_sum_rows() {
    let text = "[ ID] Interval           Transfer     Bitrate         Retr
[  5]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec    0
[  7]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec    0
[SUM]   0.00-1.00   sec  10.0 MBytes  83.9 Mbits/sec    0
[  5]   1.00-2.00   sec  5.00 MBytes  41.9 Mbits/sec    0
[  7]   1.00-2.00   sec  5.00 MBytes  41.9 Mbits/sec    0
[SUM]   1.00-2.00   sec  10.0 MBytes  83.9 Mbits/sec    0
- - - - - - - - - - - - - - - - - - - - - - - - -
[SUM]   0.00-2.00   sec  20.0 MBytes  83.9 Mbits/sec    0             sender
[SUM]   0.00-2.00   sec  20.0 MBytes  83.9 Mbits/sec                  receiver";
    let parsed = parse_iperf3_text_output(text, Some(&json!("forward")), None);
    assert_eq!(parsed.stream_count, 2.0);
    let analysis = analyze_iperf_json(parsed.document.as_ref().unwrap(), &client());
    assert_eq!(analysis.interval_stats.count, 2);
    let c2s: Vec<f64> = analysis.series.iter().map(|p| p.client_to_server).collect();
    assert_eq!(c2s, [83_900_000.0, 83_900_000.0]);
}

#[test]
fn bidir_text_table_splits_tx_and_rx() {
    let text = "[ ID][Role] Interval           Transfer     Bitrate         Retr
[  5][TX-C]   0.00-1.00   sec  10.0 MBytes  83.9 Mbits/sec    0
[  7][RX-C]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec
- - - - - - - - - - - - - - - - - - - - - - - - -
[  5][TX-C]   0.00-1.00   sec  10.0 MBytes  83.9 Mbits/sec    0             sender
[  7][RX-C]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec                  receiver";
    let parsed = parse_iperf3_text_output(text, Some(&json!("bidir")), None);
    let analysis = analyze_iperf_json(parsed.document.as_ref().unwrap(), &client());
    assert_eq!(
        analysis
            .directions
            .client_to_server
            .as_ref()
            .unwrap()
            .bits_per_second,
        83_900_000.0
    );
    assert_eq!(
        analysis
            .directions
            .server_to_client
            .as_ref()
            .unwrap()
            .bits_per_second,
        41_900_000.0
    );
}

#[test]
fn run_without_intervals_yields_no_document() {
    let parsed = parse_iperf3_text_output(
        "iperf3: error - unable to connect to server: Connection refused\n",
        None,
        None,
    );
    assert!(parsed.document.is_none());
}

// ── json-stream assembler ────────────────────────────────────────────

#[test]
fn stream_assembler_stitches_events_into_a_dash_j_document() {
    let mut assembler = JsonStreamAssembler::new();
    assembler.push(
        "start",
        &json!({ "data": { "test_start": { "protocol": "TCP", "remote_host": "192.168.8.1" } } }),
    );
    assembler.push("interval", &json!({ "data": { "sum": { "start": 0, "end": 1, "seconds": 1, "bytes": 1_000_000, "bits_per_second": 8_000_000 } } }));
    assembler.push("interval", &json!({ "data": { "sum": { "start": 1, "end": 2, "seconds": 1, "bytes": 1_000_000, "bits_per_second": 8_000_000 } } }));
    assembler.push("end", &json!({ "data": { "sum_received": { "seconds": 2, "bytes": 2_000_000, "bits_per_second": 8_000_000, "receiver": true } } }));
    let analysis = analyze_iperf_json(&assembler.document().unwrap(), &client());
    assert_eq!(analysis.primary.summary.bits_per_second, 8_000_000.0);
    assert_eq!(
        analysis.primary.direction.as_deref(),
        Some("clientToServer")
    );
    assert_eq!(analysis.interval_stats.count, 2);
}

// ── report ───────────────────────────────────────────────────────────

#[test]
fn report_records_data_path_command_and_both_flows() {
    let doc = forward_json(json!({}));
    let analysis = analyze_iperf_json(&doc, &client());
    let report = build_iperf_report(
        &analysis,
        &doc,
        &json!({
            "title": "wifi-dl",
            "command": "iperf3 -c 192.168.8.1 -J -p 5201",
            "path": {
                "localLabel": "This machine",
                "localAddress": "192.168.8.20",
                "remoteLabel": "module eth0",
                "remoteAddress": "192.168.8.1",
                "link": "PC ─eth→ module ─WiFi→ phone",
                "directionText": "This machine → peer: this machine (client) sends, the peer (server) receives.",
            },
        }),
    );
    assert!(report.starts_with("# wifi-dl"));
    assert!(report.contains("## Data path"));
    assert!(report.contains("PC ─eth→ module ─WiFi→ phone"));
    assert!(report.contains("Client → server: 92.0 Mbps"));
    assert!(report.contains("iperf3 -c 192.168.8.1 -J -p 5201"));
    assert!(report.contains("## Per-interval Throughput"));
    assert_eq!(format_bits(92_000_000.0), "92.0 Mbps");
    // Generated: is an ISO-8601 UTC timestamp with milliseconds, like toISOString().
    let generated = report
        .lines()
        .find(|l| l.starts_with("Generated: "))
        .unwrap();
    assert!(
        regex::Regex::new(r"^Generated: \d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$")
            .unwrap()
            .is_match(generated)
    );
}
