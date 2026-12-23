//! Standalone mode: the port of tests/test_mcp_server.py's non-routed cases.

mod common;

use std::sync::Arc;

use common::*;
use probex_device::usb::descriptors::parse_descriptors;
use probex_device::usb::model::{DEVICE, HOST, HUB, INTERFACE};
use probex_device::usb::roles::{InterfaceRole, DIAG};
use probex_device::usb::{UsbNode, UsbTree};
use probex_mcp::serial::ReadOutcome;
use serde_json::json;

#[test]
fn initialize_echoes_a_supported_protocol_version() {
    let dir = scratch();
    let server = server(None, dir.path());
    for version in ["2024-11-05", "2025-03-26", "2025-06-18"] {
        let response = server
            .handle_request(&request(
                "initialize",
                Some(json!({"protocolVersion": version})),
                1,
            ))
            .unwrap();
        assert_eq!(response["result"]["protocolVersion"], version);
        assert!(response["result"]["capabilities"]["tools"].is_object());
        assert_eq!(response["result"]["serverInfo"]["name"], "probeterm");
    }
    let response = server
        .handle_request(&request(
            "initialize",
            Some(json!({"protocolVersion": "1999-01-01"})),
            1,
        ))
        .unwrap();
    assert_eq!(response["result"]["protocolVersion"], "2025-06-18");
}

#[test]
fn notifications_return_nothing() {
    let dir = scratch();
    let server = server(None, dir.path());
    assert!(server
        .handle_request(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .is_none());
    assert!(server
        .handle_request(&json!({"jsonrpc": "2.0", "method": "no/such/notification"}))
        .is_none());
}

#[test]
fn tools_list_includes_all_standalone_tools_and_hides_routed_only_ones() {
    let dir = scratch();
    let tools = tools_by_name(&server(None, dir.path()));
    for name in [
        "serial_list_ports",
        "usb_device_tree",
        "serial_send",
        "serial_capture",
        "log_digest",
        "log_slice",
        "log_grep",
        "observe_run",
        "ssh_exec",
        "scan_log",
        "skill_search",
    ] {
        assert!(tools.contains_key(name), "{name}");
    }
    assert!(!tools.contains_key("session_info"));
    assert!(!tools.contains_key("serial_read"));
    assert!(!tools.contains_key("work_memory_search"));
    assert!(!tools.contains_key("work_memory_context"));
    assert!(!tools.contains_key("serial_reset"));
    assert_eq!(
        tools["serial_send"]["inputSchema"]["required"],
        json!(["port", "text"])
    );
}

#[test]
fn tool_definitions_match_the_python_schemas() {
    let tools = probex_mcp::tools::base_definitions();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, probex_mcp::tools::TOOL_NAMES);
    let capture = &tools[3]["inputSchema"]["properties"];
    assert_eq!(capture["level"]["enum"], json!(["L1", "L2", "L3", "L4"]));
    assert_eq!(capture["level"]["default"], "L2");
    assert_eq!(
        capture["focus"]["items"]["required"],
        json!(["name", "pattern"])
    );
    let digest = &tools[6]["inputSchema"]["properties"];
    assert_eq!(digest["context_lines"]["default"], 8);
    assert_eq!(digest["max_events"]["default"], 200);
    // Key order is part of the wire format.
    let keys: Vec<_> = tools[2]["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        keys,
        [
            "port",
            "text",
            "baudrate",
            "line_ending",
            "read_response",
            "response_timeout",
            "hex"
        ]
    );
    assert_eq!(
        serde_json::to_string(&tools[2]["inputSchema"]["properties"]["response_timeout"]).unwrap(),
        r#"{"type":"number","default":2.0}"#
    );
}

#[test]
fn unknown_method_and_tool_are_reported() {
    let dir = scratch();
    let server = server(None, dir.path());
    let response = server
        .handle_request(&request("no/such/method", None, 1))
        .unwrap();
    assert_eq!(response["error"]["code"], -32601);
    assert!(call_err(&server, "nope", json!({})).contains("Unknown tool"));
    let response = server.handle_request(&request("ping", None, 7)).unwrap();
    assert_eq!(response, json!({"jsonrpc": "2.0", "id": 7, "result": {}}));
}

#[test]
fn serial_send_requires_a_port_without_routing() {
    let dir = scratch();
    assert!(call_err(
        &server(None, dir.path()),
        "serial_send",
        json!({"text": "AT"})
    )
    .contains("port"));
}

#[test]
fn routed_only_tools_refuse_in_standalone_mode() {
    let dir = scratch();
    let server = server(None, dir.path());
    assert!(call_err(&server, "session_info", json!({})).contains("会话路由模式"));
    assert!(call_err(&server, "serial_read", json!({})).contains("serial_capture"));
}

#[test]
fn scan_log_detects_kernel_panic_and_reports_no_match() {
    let dir = scratch();
    let server = server(None, dir.path());
    let panic = dir.path().join("panic.log");
    std::fs::write(&panic, "kernel panic - not syncing\n").unwrap();
    let events = call_ok(&server, "scan_log", json!({"log_file": panic}));
    assert_eq!(events[0]["name"], "Kernel Panic");
    assert_eq!(events[0]["line"], 1);

    let clean = dir.path().join("clean.log");
    std::fs::write(&clean, "all good\n").unwrap();
    assert_eq!(
        call_text(&server, "scan_log", json!({"log_file": clean})),
        "No known failure pattern matched."
    );
    assert!(call_err(
        &server,
        "scan_log",
        json!({"log_file": dir.path().join("missing.log")})
    )
    .starts_with("FileNotFoundError"));
}

#[test]
fn skill_search_finds_a_matching_doc() {
    let dir = scratch();
    let docs = dir.path().join("skills").join("api-docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("data.md"), "# data_Open\n\nOpen UART port.\n").unwrap();
    let server = server(None, dir.path());
    let results = call_ok(
        &server,
        "skill_search",
        json!({"query": "UART port", "root": dir.path().join("skills")}),
    );
    assert_eq!(results[0]["title"], "data_Open");
    assert!(results[0]["path"].as_str().unwrap().ends_with("data.md"));
}

// ---------------------------------------------------------------------------
// Log purification tools
// ---------------------------------------------------------------------------

#[test]
fn log_digest_accepts_a_plain_path_and_reports_provenance() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_digest",
        json!({"capture": module_log(dir.path()), "level": "L2"}),
    );
    assert_eq!(payload["provenance"]["source"]["kind"], "file");
    assert!(!payload["provenance"]["raw_sha256"]
        .as_str()
        .unwrap()
        .is_empty());
    assert!(payload["capture_id"].as_str().unwrap().starts_with("imp-"));
}

#[test]
fn log_digest_folds_the_repetition_away() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_digest",
        json!({"capture": module_log(dir.path()), "level": "L2"}),
    );
    assert_eq!(payload["stats"]["lines_total"], 32);
    assert_eq!(payload["stats"]["lines_folded"], 29);
    assert!(payload["body"].as_str().unwrap().contains("x30"));
}

#[test]
fn log_digest_levels_narrow_what_is_returned() {
    let dir = scratch();
    let server = server(None, dir.path());
    let log = module_log(dir.path());
    let folded = call_ok(
        &server,
        "log_digest",
        json!({"capture": log, "level": "L2"}),
    );
    let events_only = call_ok(
        &server,
        "log_digest",
        json!({"capture": log, "level": "L4"}),
    );
    assert!(folded.get("body").is_some());
    assert!(events_only.get("body").is_none());
}

#[test]
fn log_digest_detects_the_builtin_failure_pattern() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_digest",
        json!({"capture": module_log(dir.path())}),
    );
    assert_eq!(payload["events"][0]["pattern_id"], "kernel_panic");
    assert_eq!(payload["events"][0]["line"], 32);
}

#[test]
fn log_digest_persists_what_it_measured() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_digest",
        json!({"capture": module_log(dir.path())}),
    );
    let meta_path = dir
        .path()
        .join("captures")
        .join(payload["capture_id"].as_str().unwrap())
        .join("meta.json");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(meta_path).unwrap()).unwrap();
    assert!(meta["timeline"].as_object().is_some_and(|t| !t.is_empty()));
}

#[test]
fn log_digest_surfaces_undecodable_bytes_as_a_trust_warning() {
    let dir = scratch();
    let server = server(None, dir.path());
    let raw = dir.path().join("binary.log");
    std::fs::write(&raw, b"ok\n\xff\xfe bad bytes\n").unwrap();
    let payload = call_ok(&server, "log_digest", json!({"capture": raw}));
    let warnings = payload["provenance"]["trust_warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("decoded")),
        "{warnings:?}"
    );
}

#[test]
fn log_digest_reports_a_bad_focus_pattern_rather_than_ignoring_it() {
    let dir = scratch();
    let server = server(None, dir.path());
    let message = call_err(
        &server,
        "log_digest",
        json!({"capture": module_log(dir.path()), "focus": [{"name": "x", "pattern": "(", "is_regex": true}]}),
    );
    assert!(message.contains("not valid regex"), "{message}");
}

#[test]
fn log_grep_returns_hits_without_the_body() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_grep",
        json!({"capture": module_log(dir.path()), "pattern": "retry", "max_hits": 5}),
    );
    assert_eq!(payload["stats"]["hits_total"], 30);
    assert_eq!(payload["stats"]["truncated"], true);
    assert_eq!(payload["hits"].as_array().unwrap().len(), 5);
    assert_eq!(payload["hits"][0]["line"], 2);
    assert!(payload.get("body").is_none());
    assert!(payload["provenance"]["trust_warnings"].is_array());
}

#[test]
fn log_slice_returns_only_the_window_around_the_match() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_slice",
        json!({"capture": module_log(dir.path()), "pattern": "kernel panic", "context": 2}),
    );
    assert_eq!(payload["stats"]["anchors_found"], 1);
    assert_eq!(payload["stats"]["lines_rendered"], 3);
    let body = payload["body"].as_str().unwrap();
    assert!(body.contains("kernel panic"));
    assert!(!body.contains("modem boot"));
}

#[test]
fn log_slice_reports_a_miss_instead_of_an_empty_body() {
    let dir = scratch();
    let server = server(None, dir.path());
    let payload = call_ok(
        &server,
        "log_slice",
        json!({"capture": module_log(dir.path()), "pattern": "never printed"}),
    );
    assert_eq!(payload["stats"]["anchors_found"], 0);
    assert_eq!(payload["body"], "");
}

#[test]
fn log_tools_accept_a_capture_id_from_an_earlier_call() {
    let dir = scratch();
    let server = server(None, dir.path());
    let source = dir.path().join("boot.log");
    std::fs::write(&source, "[10:00:00.000] hello\n[10:00:00.100] world\n").unwrap();
    let first = call_ok(&server, "log_digest", json!({"capture": source}));
    let second = call_ok(
        &server,
        "log_grep",
        json!({"capture": first["capture_id"], "pattern": "world"}),
    );
    assert_eq!(second["capture_id"], first["capture_id"]);
    assert_eq!(second["stats"]["hits_total"], 1);
}

#[test]
fn importing_a_missing_file_reports_a_usable_error() {
    let dir = scratch();
    let server = server(None, dir.path());
    let message = call_err(
        &server,
        "log_digest",
        json!({"capture": dir.path().join("no-such.log")}),
    );
    assert!(message.contains("No capture"));
    assert!(message.contains("serial_capture"));
    assert!(
        call_err(&server, "log_digest", json!({})).contains("Missing required argument: capture")
    );
}

// ---------------------------------------------------------------------------
// Serial, capture and observe (fake port)
// ---------------------------------------------------------------------------

#[test]
fn serial_capture_requires_a_stop_condition() {
    let dir = scratch();
    let message = call_err(
        &server(None, dir.path()),
        "serial_capture",
        json!({"port": "/dev/ttyUSB0"}),
    );
    assert!(message.contains("stop condition"));
}

#[test]
fn serial_capture_reports_a_bad_until_pattern_without_opening_the_port() {
    let dir = scratch();
    let fake = FakeSerial::bytes(b"");
    let server = server(None, dir.path()).with_serial(fake.clone());
    let message = call_err(
        &server,
        "serial_capture",
        json!({"port": "/dev/ttyUSB0", "duration_s": 1, "until_pattern": "(", "until_is_regex": true}),
    );
    assert!(message.contains("not valid regex"));
    assert!(fake.opened.lock().unwrap().is_empty());
}

#[test]
fn serial_capture_stores_a_live_capture_and_digests_it() {
    let dir = scratch();
    let fake = FakeSerial::bytes(b"boot\nkernel panic - not syncing\n");
    let server = server(None, dir.path()).with_serial(fake.clone());
    let digest = call_ok(
        &server,
        "serial_capture",
        json!({"port": "/dev/ttyUSB0", "baudrate": "921600", "duration_s": 5, "dtr": 1}),
    );
    let opened = fake.opened.lock().unwrap()[0].clone();
    assert_eq!(
        (opened.baudrate, opened.dtr, opened.rts),
        (921600, true, false)
    );
    assert_eq!(digest["provenance"]["source"]["kind"], "live");
    assert_eq!(digest["provenance"]["source"]["baudrate"], 921600);
    assert_eq!(digest["provenance"]["stopped_by"], "port_closed");
    assert_eq!(digest["events"][0]["pattern_id"], "kernel_panic");
    assert_eq!(digest["read_errors"], 0);
    assert!(digest.get("hint").is_none());
}

#[test]
fn serial_capture_flags_a_read_failure() {
    let dir = scratch();
    let fake = FakeSerial::with(vec![
        ReadOutcome::Data(b"half".to_vec()),
        ReadOutcome::Failed(
            "SerialException: device reports readiness to read but returned no data".into(),
        ),
    ]);
    let server = server(None, dir.path()).with_serial(fake);
    let digest = call_ok(
        &server,
        "serial_capture",
        json!({"port": "/dev/ttyUSB0", "duration_s": 5}),
    );
    assert_eq!(digest["read_errors"], 1);
    assert_eq!(digest["provenance"]["stopped_by"], "error");
    assert!(digest["hint"].as_str().unwrap().contains("incomplete"));
}

#[test]
fn serial_send_writes_the_line_and_returns_the_response() {
    let dir = scratch();
    let fake = FakeSerial::bytes(b"AT\r\nOK\r\n");
    let server = server(None, dir.path()).with_serial(fake.clone());
    let payload = call_ok(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB0", "text": "AT"}),
    );
    assert_eq!(fake.written.lock().unwrap().as_slice(), b"AT\r\n");
    assert_eq!(
        payload,
        json!({"port": "/dev/ttyUSB0", "baudrate": 115200, "written_bytes": 4, "response": "AT\nOK", "response_lines": 2, "read_failed": false})
    );

    let fake = FakeSerial::bytes(b"");
    let server = server_with(dir.path(), fake.clone());
    let payload = call_ok(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB0", "text": "1b 5b 41", "hex": true, "read_response": false}),
    );
    assert_eq!(fake.written.lock().unwrap().as_slice(), &[0x1b, 0x5b, 0x41]);
    assert_eq!(
        payload,
        json!({"port": "/dev/ttyUSB0", "baudrate": 115200, "written_bytes": 3})
    );
}

fn server_with(dir: &std::path::Path, fake: Arc<FakeSerial>) -> probex_mcp::McpServer {
    server(None, dir).with_serial(fake)
}

#[test]
fn serial_send_says_when_the_port_failed_instead_of_returning_silence() {
    let dir = scratch();
    let fake = FakeSerial::with(vec![ReadOutcome::Failed("SerialException: gone".into())]);
    let payload = call_ok(
        &server_with(dir.path(), fake),
        "serial_send",
        json!({"port": "COM3", "text": "AT"}),
    );
    assert_eq!(payload["read_failed"], true);
    assert_eq!(payload["error"], "SerialException: gone");
    assert!(payload["hint"].as_str().unwrap().contains("NOT evidence"));
}

#[test]
fn observe_run_validates_its_input_before_touching_a_port() {
    let dir = scratch();
    let server = server(None, dir.path());
    let message = call_err(
        &server,
        "observe_run",
        json!({"spec": {"session": "s", "port": "/dev/ttyUSB0", "expect": [{"pattern": "OK"}]}}),
    );
    assert!(message.contains("duration_s"));
    let message = call_err(
        &server,
        "observe_run",
        json!({"spec": {"port": "/dev/ttyUSB0"}}),
    );
    assert!(message.contains("'session' is required"), "{message}");
    assert!(call_err(&server, "observe_run", json!({"duration_s": 5})).contains("config_path"));
    assert!(call_err(&server, "observe_run", json!({"spec": [1]})).contains("must be an object"));
}

fn spec() -> serde_json::Value {
    json!({
        "session": "fix-1234",
        "port": "/dev/ttyUSB0",
        "capture_duration": 4,
        "watch": [{"name": "creg", "pattern": "+CREG:"}],
        "expect": [{"pattern": "registered", "hint": "registration succeeded"}],
        "absence": [{"pattern": "kernel panic", "hint": "no crash"}],
    })
}

#[test]
fn observe_run_returns_a_pass_verdict_with_evidence() {
    let dir = scratch();
    let server = server_with(
        dir.path(),
        FakeSerial::bytes(b"boot ok\n+CREG: 1\nnetwork registered\n"),
    );
    let payload = call_ok(&server, "observe_run", json!({"spec": spec()}));
    assert_eq!(payload["passed"], true);
    assert_eq!(payload["session"], "fix-1234");
    assert_eq!(payload["expect"][0]["pattern"], "registered");
    assert_eq!(payload["watch_hits"]["default"][0]["watch"], "creg");
    let id = payload["capture_id"].as_str().unwrap();
    assert!(
        regex::Regex::new(r"^\d{8}-\d{6}-[0-9a-f]{6}$")
            .unwrap()
            .is_match(id),
        "{id}"
    );
    assert!(payload["full_log_path"]
        .as_str()
        .unwrap()
        .ends_with("observe.log"));
}

#[test]
fn observe_run_fails_when_an_expected_pattern_never_appears() {
    let dir = scratch();
    let server = server_with(dir.path(), FakeSerial::bytes(b"boot ok\nnever registers\n"));
    let payload = call_ok(&server, "observe_run", json!({"spec": spec()}));
    assert_eq!(payload["passed"], false);
    assert_eq!(payload["expect"][0]["passed"], false);
}

#[test]
fn observe_run_fails_when_an_absence_assertion_is_violated() {
    let dir = scratch();
    let server = server_with(
        dir.path(),
        FakeSerial::bytes(b"network registered\nkernel panic - not syncing\n"),
    );
    let payload = call_ok(&server, "observe_run", json!({"spec": spec()}));
    assert_eq!(payload["passed"], false);
    assert_eq!(payload["absence"][0]["passed"], false);
    assert_eq!(
        payload["absence"][0]["evidence"],
        json!(["kernel panic - not syncing"])
    );
}

#[test]
fn observe_run_scores_the_capture_it_asserted_against_without_truncating_it() {
    let dir = scratch();
    let server = server_with(dir.path(), FakeSerial::bytes(b"network registered\n"));
    let payload = call_ok(&server, "observe_run", json!({"spec": spec()}));
    let digest = call_ok(
        &server,
        "log_digest",
        json!({"capture": payload["capture_id"], "level": "L4"}),
    );
    let source = &digest["provenance"]["source"];
    assert_eq!(source["port"], "/dev/ttyUSB0");
    assert_eq!(source["kind"], "live");
    // Read directly, so there is no session to name and nobody to name as holder.
    assert!(source.get("session_id").is_none());
    assert!(source.get("holder").is_none());
    let grep = call_ok(
        &server,
        "log_grep",
        json!({"capture": payload["capture_id"], "pattern": "registered"}),
    );
    assert_eq!(grep["stats"]["hits_total"], 1);
}

#[test]
fn observe_run_resolves_port_auto_from_the_port_list() {
    let dir = scratch();
    let fake = FakeSerial::bytes(b"network registered\n");
    let server = server_with(dir.path(), fake.clone())
        .with_port_lister(|| Ok(vec![json!({"device": "/dev/ttyACM7"})]));
    let mut spec = spec();
    spec["port"] = json!("auto");
    let payload = call_ok(
        &server,
        "observe_run",
        json!({"spec": spec, "duration_s": 1}),
    );
    assert_eq!(payload["port"], "/dev/ttyACM7");
    assert_eq!(fake.opened.lock().unwrap()[0].port, "/dev/ttyACM7");
}

#[test]
fn serial_list_ports_wraps_the_listing() {
    let dir = scratch();
    let server = server(None, dir.path()).with_port_lister(|| Ok(vec![json!({"device": "COM3"})]));
    assert_eq!(
        call_ok(&server, "serial_list_ports", json!({})),
        json!({"ports": [{"device": "COM3"}]})
    );
}

// ---------------------------------------------------------------------------
// usb_device_tree
// ---------------------------------------------------------------------------

fn sample_usb_tree(descriptors: bool) -> UsbTree {
    let mut iface = UsbNode::new("1-2:1.2", INTERFACE, "接口 2（Marvell DIAG）");
    iface.usb_path = "1-2".into();
    iface.interface_number = Some(2);
    iface.driver = "option".into();
    iface.tty = vec!["ttyUSB1".into()];
    iface.roles = vec![InterfaceRole {
        kind: DIAG.into(),
        label: "诊断口（DM）".into(),
        confidence: "high".into(),
        basis: vec!["iInterface=\"Marvell DIAG\"（设备自述的接口功能）".into()],
        note: String::new(),
    }];
    if descriptors {
        iface.descriptors =
            parse_descriptors(&[0x09, 0x04, 0x00, 0x00, 0x01, 0xff, 0x00, 0x00, 0x00]);
    }
    let mut device = UsbNode::new("1-2", DEVICE, "EC200A-CNAA");
    device.usb_path = "1-2".into();
    device.port_number = Some(2);
    device.tty = vec!["ttyUSB1".into()];
    device.children = vec![iface];
    let mut hub = UsbNode::new("usb1", HUB, "根集线器 usb1");
    hub.tty = vec!["ttyUSB1".into()];
    hub.children = vec![device];
    let mut host = UsbNode::new("host:usb1", HOST, "主机控制器 usb1");
    host.bus = Some(1);
    host.children = vec![hub];
    let mut tree = UsbTree::new("linux", "sysfs");
    tree.hosts = vec![host];
    tree
}

fn usb_server(dir: &std::path::Path) -> (probex_mcp::McpServer, Arc<std::sync::Mutex<Vec<bool>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = seen.clone();
    let server = server(None, dir).with_usb_tree(move |descriptors| {
        record.lock().unwrap().push(descriptors);
        sample_usb_tree(descriptors)
    });
    (server, seen)
}

#[test]
fn usb_tree_omits_descriptors_unless_asked() {
    let dir = scratch();
    let (server, seen) = usb_server(dir.path());
    let payload = call_ok(&server, "usb_device_tree", json!({}));
    assert_eq!(*seen.lock().unwrap(), vec![false]);
    let iface = &payload["hosts"][0]["children"][0]["children"][0]["children"][0];
    assert_eq!(iface["id"], "1-2:1.2");
    assert!(iface.get("descriptors").is_none());
}

#[test]
fn usb_tree_includes_descriptors_when_asked() {
    let dir = scratch();
    let (server, seen) = usb_server(dir.path());
    let payload = call_ok(&server, "usb_device_tree", json!({"descriptors": true}));
    assert_eq!(*seen.lock().unwrap(), vec![true]);
    let iface = &payload["hosts"][0]["children"][0]["children"][0]["children"][0];
    assert_eq!(iface["descriptors"][0]["type_name"], "INTERFACE");
}

#[test]
fn usb_tree_carries_the_role_evidence() {
    let dir = scratch();
    let (server, _) = usb_server(dir.path());
    let payload = call_ok(&server, "usb_device_tree", json!({}));
    let iface = &payload["hosts"][0]["children"][0]["children"][0]["children"][0];
    assert_eq!(iface["roles"][0]["kind"], DIAG);
    assert_eq!(iface["roles"][0]["confidence"], "high");
    assert!(iface["roles"][0]["basis"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap().contains("Marvell DIAG")));
}

#[test]
fn usb_tree_node_returns_that_node_alone_with_its_descriptors() {
    let dir = scratch();
    let (server, _) = usb_server(dir.path());
    let payload = call_ok(&server, "usb_device_tree", json!({"node": "1-2:1.2"}));
    assert_eq!(payload["id"], "1-2:1.2");
    assert!(payload.get("hosts").is_none());
    assert_eq!(payload["descriptors"][0]["type_name"], "INTERFACE");
}

#[test]
fn usb_tree_names_the_jump_off_points_when_the_node_is_unknown() {
    let dir = scratch();
    let (server, _) = usb_server(dir.path());
    let message = call_err(&server, "usb_device_tree", json!({"node": "nope"}));
    assert!(message.contains("未找到节点 nope"));
    assert!(message.contains("1-2:1.2"));
}
