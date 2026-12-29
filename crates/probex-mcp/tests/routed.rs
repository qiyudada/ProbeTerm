//! Routed mode: the desktop app owns the port (fake app over real loopback HTTP).

mod common;

use std::time::Duration;

use base64::Engine as _;
use common::*;
use probex_mcp::{SessionRouting, SessionTarget};
use serde_json::json;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[test]
fn routed_send_posts_to_the_session_and_keeps_the_standalone_shape() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({
        "ok": true, "port": "/dev/ttyUSB0", "baudrate": 921600, "written_bytes": 5,
        "response": "AT\r\nOK", "stopped_by": "quiet", "state": "connected",
    }));

    let payload = call_ok(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB0", "text": "AT"}),
    );

    let posted = app.posted();
    assert_eq!(posted[0].method, "POST");
    assert_eq!(posted[0].path, "/api/serial/sess_abc/agent-exec");
    assert_eq!(posted[0].headers["x-probex-token"], "tok_secret");
    assert_eq!(posted[0].headers["x-probex-client"], "mcp");
    assert_eq!(posted[0].headers["content-type"], "application/json");
    assert_eq!(
        posted[0].body,
        json!({"agentId": "agt_1", "port": "/dev/ttyUSB0", "readResponse": true, "responseTimeoutMs": 2000, "text": "AT", "lineEnding": "crlf"})
    );
    assert_eq!(
        payload,
        json!({
            "port": "/dev/ttyUSB0", "baudrate": 921600, "written_bytes": 5, "response": "AT\r\nOK",
            "response_lines": 2, "stopped_by": "quiet", "read_failed": false,
        })
    );
}

#[test]
fn routed_send_names_no_port_and_defaults_to_the_session_baudrate() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 2}));

    let payload = call_ok(&server, "serial_send", json!({"text": "AT"}));

    let body = &app.posted()[0].body;
    assert_eq!(body["text"], "AT");
    assert_eq!(body["port"], "/dev/ttyUSB0");
    assert_eq!(body["responseTimeoutMs"], 2000);
    // Falls back to the session's port and baud rate, not to 115200.
    assert_eq!(payload["port"], "/dev/ttyUSB0");
    assert_eq!(payload["baudrate"], 921600);
}

#[test]
fn routed_send_refuses_a_different_port_or_baudrate_without_posting() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 2}));

    let message = call_err(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB9", "text": "AT"}),
    );
    assert!(
        message.contains("/dev/ttyUSB9") && message.contains("/dev/ttyUSB0"),
        "{message}"
    );

    let message = call_err(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB0", "text": "AT", "baudrate": 115200}),
    );
    assert!(message.contains("921600"));
    assert!(
        app.posted().is_empty(),
        "a mismatched request must not reach the device"
    );
}

#[test]
fn routed_send_selects_another_attached_session_by_port() {
    let dir = scratch();
    let app = FakeApp::start();
    let mut routing = routing(&app);
    routing.targets = vec![
        SessionTarget::new("sess_abc", "/dev/ttyUSB0", Some(921600)),
        SessionTarget::new("sess_other", "/dev/ttyUSB1", Some(115200)),
    ];
    let server = server(Some(routing), dir.path());
    app.reply(json!({"ok": true, "port": "/dev/ttyUSB1", "baudrate": 115200, "written_bytes": 4, "response": "OK", "state": "connected"}));

    let payload = call_ok(
        &server,
        "serial_send",
        json!({"port": "/dev/ttyUSB1", "text": "AT"}),
    );
    assert_eq!(app.posted()[0].path, "/api/serial/sess_other/agent-exec");
    assert_eq!(payload["port"], "/dev/ttyUSB1");

    app.reply(json!({"ok": true, "session_id": "sess_other", "port": "/dev/ttyUSB1", "state": "connected", "baudrate": 115200}));
    let info = call_ok(&server, "session_info", json!({"port": "/dev/ttyUSB1"}));
    assert_eq!(app.posted()[1].path, "/api/serial/sess_other/agent-session");
    assert_eq!(app.posted()[1].body, json!({}));
    assert_eq!(info["session_id"], "sess_other");
    assert_eq!(info["last_error"], "");
    assert_eq!(info["log_bytes"], 0);
    assert_eq!(
        info["available_sessions"],
        json!([{"port": "/dev/ttyUSB0", "baudrate": 921600, "note": ""}, {"port": "/dev/ttyUSB1", "baudrate": 115200, "note": ""}])
    );
}

#[test]
fn several_ports_must_be_named_and_never_default_to_one() {
    let dir = scratch();
    let app = FakeApp::start();
    let mut routing = routing(&app);
    routing.targets = vec![
        SessionTarget::new("sess_abc", "/dev/ttyUSB0", Some(921600)).with_note("image A"),
        SessionTarget::new("sess_other", "/dev/ttyUSB1", Some(921600)).with_note("image B"),
    ];
    let server = server(Some(routing), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 4}));

    for tool in ["serial_send", "serial_capture", "serial_read"] {
        let message = call_err(&server, tool, json!({"text": "AT", "duration_s": 1}));
        assert!(
            message.contains("/dev/ttyUSB0 (image A)")
                && message.contains("/dev/ttyUSB1 (image B)"),
            "{tool}: {message}"
        );
    }
    assert!(
        app.posted().is_empty(),
        "an unnamed port must not reach any device"
    );

    let overview = call_ok(&server, "session_info", json!({}));
    assert_eq!(overview["port_required"], true);
    assert_eq!(overview["available_sessions"][1]["note"], "image B");
    assert!(app.posted().is_empty());

    let tools = tools_by_name(&server);
    assert_eq!(
        tools["serial_send"]["inputSchema"]["required"],
        json!(["port", "text"])
    );
    assert_eq!(
        tools["serial_read"]["inputSchema"]["required"],
        json!(["port"])
    );
}

#[test]
fn com_ports_select_sessions_case_insensitively() {
    let dir = scratch();
    let app = FakeApp::start();
    let mut routing = SessionRouting::new(app.endpoint(), "sess_a");
    routing.targets = vec![SessionTarget::new("sess_a", "COM3", None)];
    let server = server(Some(routing), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 2}));
    let payload = call_ok(
        &server,
        "serial_send",
        json!({"port": "com3", "text": "AT", "read_response": false}),
    );
    assert_eq!(app.posted()[0].path, "/api/serial/sess_a/agent-exec");
    assert!(!app.posted()[0].headers.contains_key("x-probex-token"));
    // No session baud rate: the payload reports the 115200 fallback.
    assert_eq!(
        payload,
        json!({"port": "COM3", "baudrate": 115200, "written_bytes": 2})
    );
}

#[test]
fn routed_send_surfaces_a_denied_dangerous_command() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": false, "denied": true, "risk": "reboot", "hint": "重启或断电：未获批准，命令没有发送到设备。"}));
    let message = call_err(&server, "serial_send", json!({"text": "reboot"}));
    assert!(message.contains("拒绝"));
    assert!(message.contains("重启或断电"));
    assert!(message.contains("不要重复重试"));
}

#[test]
fn routed_send_sends_hex_as_exact_bytes() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 3}));
    call_ok(
        &server,
        "serial_send",
        json!({"text": "1b 5b 41", "hex": true}),
    );
    let body = &app.posted()[0].body;
    assert_eq!(body["hex"], "1b5b41");
    assert_eq!(body["text"], "");
    assert!(body.get("lineEnding").is_none());
}

#[test]
fn routed_send_calls_an_empty_reply_from_a_dead_link_a_failure() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "written_bytes": 5, "response": "", "state": "failed"}));
    let payload = call_ok(&server, "serial_send", json!({"text": "AT"}));
    assert_eq!(payload["read_failed"], true);
    assert!(payload["error"].as_str().unwrap().contains("failed"));
}

#[test]
fn routed_send_reports_a_failed_write_without_pretending_it_landed() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": false, "written_bytes": 0, "stopped_by": "write_failed", "error": "Session sess_abc is not writable", "state": "failed"}));
    let payload = call_ok(&server, "serial_send", json!({"text": "AT"}));
    assert_eq!(payload["read_failed"], true);
    assert_eq!(payload["written_bytes"], 0);
    assert!(payload["error"].as_str().unwrap().contains("not writable"));
}

#[test]
fn a_bad_token_is_reported_as_its_own_problem() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply_raw(401, r#"{"error":{"code":"UNAUTHORIZED"}}"#);
    let message = call_err(&server, "serial_send", json!({"text": "AT"}));
    assert!(message.contains("令牌无效"));
    assert!(message.contains("重试"));
}

#[test]
fn other_http_errors_carry_the_status_and_detail() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply_raw(403, r#"{"error":{"code":"ATTACH_SCOPE"}}"#);
    let message = call_err(&server, "serial_send", json!({"text": "AT"}));
    assert!(
        message.starts_with("ProbeTerm 返回 HTTP 403："),
        "{message}"
    );
    assert!(message.contains("ATTACH_SCOPE"));

    app.reply_raw(200, "[1]");
    assert!(call_err(&server, "session_info", json!({})).contains("不是对象"));
    app.reply_raw(200, "not json");
    assert!(call_err(&server, "session_info", json!({})).contains("不是合法 JSON"));
}

#[test]
fn an_unreachable_app_says_so_instead_of_looking_like_silence() {
    let dir = scratch();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = free.local_addr().unwrap();
    drop(free);
    let mut routing = SessionRouting::new(format!("http://{addr}/"), "sess_abc");
    routing.port = "/dev/ttyUSB0".into();
    let server = server(Some(routing), dir.path());
    let message = call_err(&server, "serial_send", json!({"text": "AT"}));
    assert!(message.contains("连不上"), "{message}");
    assert!(message.contains(&format!("http://{addr}/api/serial/sess_abc/agent-exec")));
    assert!(message.contains("不要改用其它方式打开串口"));
}

#[test]
fn a_silent_app_times_out_with_a_do_not_resend_warning() {
    let dir = scratch();
    let app = FakeApp::start();
    app.delay(Duration::from_millis(1500));
    let mut routing = routing(&app);
    routing.timeout_s = 0.3;
    let server = server(Some(routing), dir.path());
    let message = call_err(&server, "serial_send", json!({"text": "AT"}));
    assert!(message.contains("没有响应"), "{message}");
    assert!(message.contains("不要重复发送"));
}

#[test]
fn routed_capture_builds_a_real_capture_from_the_returned_bytes() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    let body = b"[10:00:00] modem boot\n[10:00:01] retry\n[10:00:20] kernel panic - not syncing\n";
    app.reply(json!({
        "ok": true, "raw_base64": b64(body), "response_bytes": body.len(), "stopped_by": "timeout",
        "started_at": "2026-09-25T10:00:00.000+00:00", "ended_at": "2026-09-25T10:00:04.000Z",
        "state": "connected",
    }));

    let digest = call_ok(&server, "serial_capture", json!({"duration_s": 4}));

    let posted = app.posted();
    assert_eq!(posted[0].path, "/api/serial/sess_abc/agent-capture");
    assert_eq!(posted[0].headers["x-probex-token"], "tok_secret");
    assert_eq!(
        posted[0].body,
        json!({"port": "/dev/ttyUSB0", "durationS": 4.0, "untilPattern": null, "maxBytes": null})
    );
    let provenance = &digest["provenance"];
    assert!(!digest["capture_id"].as_str().unwrap().is_empty());
    assert!(!provenance["raw_sha256"].as_str().unwrap().is_empty());
    assert_eq!(provenance["raw_bytes"], body.len());
    // The window is the app's, not a guess made from the requested duration.
    assert_eq!(provenance["duration_s"], 4.0);
    assert_eq!(provenance["stopped_by"], "duration");
    assert_eq!(provenance["source"]["port"], "/dev/ttyUSB0");
    assert_eq!(provenance["source"]["baudrate"], 921600);
    assert_eq!(provenance["source"]["session_id"], "sess_abc");
    assert_eq!(provenance["source"]["holder"], "agent");
    assert_eq!(digest["session_id"], "sess_abc");
    assert!(digest.get("read_errors").is_none());
    let names: Vec<_> = digest["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("Kernel Panic")]);

    // A first-class capture afterwards: greppable by id, envelope persisted.
    let grep = call_ok(
        &server,
        "log_grep",
        json!({"capture": digest["capture_id"], "pattern": "modem boot"}),
    );
    assert_eq!(grep["stats"]["hits_total"], 1);
    assert_eq!(grep["provenance"]["source"]["holder"], "agent");
}

#[test]
fn routed_capture_flags_a_window_the_link_cut_short() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "raw_base64": b64(b"half a line"), "stopped_by": "quiet", "state": "closed"}));
    let digest = call_ok(&server, "serial_capture", json!({"duration_s": 4}));
    assert!(digest["provenance"]["error"]
        .as_str()
        .unwrap()
        .contains("closed"));
    assert!(digest["hint"].as_str().unwrap().contains("不完整"));
    // `quiet` is not `duration`: silence is not a window running out.
    assert_eq!(digest["provenance"]["stopped_by"], "quiet");
}

#[test]
fn routed_capture_waits_as_long_as_a_local_one_would_for_a_pattern() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "raw_base64": "", "stopped_by": "timeout"}));
    let digest = call_ok(
        &server,
        "serial_capture",
        json!({"until_pattern": "login:", "max_bytes": 4096}),
    );
    let body = &app.posted()[0].body;
    assert_eq!(body["durationS"], 30.0);
    assert_eq!(body["untilPattern"], "login:");
    assert_eq!(body["maxBytes"], 4096);
    assert_eq!(digest["provenance"]["stopped_by"], "until_timeout");
}

#[test]
fn routed_capture_still_requires_a_stop_condition() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    assert!(call_err(&server, "serial_capture", json!({})).contains("stop condition"));
    assert!(app.posted().is_empty());
}

#[test]
fn serial_read_maps_the_tail_request_and_reply() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({
        "ok": true, "session_id": "sess_abc", "port": "/dev/ttyUSB0", "baudrate": 921600, "state": "closed",
        "log_bytes": 100, "tail": "OK\r\n", "tail_bytes": 4, "tail_lines": 2, "truncated": 1,
    }));
    let payload = call_ok(
        &server,
        "serial_read",
        json!({"tail_bytes": 512, "tail_lines": "3"}),
    );
    let posted = app.posted();
    assert_eq!(posted[0].path, "/api/serial/sess_abc/agent-session");
    assert_eq!(posted[0].body, json!({"tailBytes": 512, "tailLines": 3}));
    assert_eq!(
        payload,
        json!({
            "session_id": "sess_abc", "port": "/dev/ttyUSB0", "baudrate": 921600, "state": "closed",
            "log_bytes": 100, "tail_bytes": 4, "tail_lines": 2, "truncated": true, "tail": "OK\r\n",
            "hint": "会话当前不在 connected 状态；这段日志可能不是设备的最新输出。",
        })
    );
}

#[test]
fn routed_tool_schemas_point_at_the_open_probex_session() {
    let dir = scratch();
    let app = FakeApp::start();
    let tools = tools_by_name(&server(Some(routing(&app)), dir.path()));

    let send = &tools["serial_send"];
    assert_eq!(send["inputSchema"]["required"], json!(["text"]));
    assert!(
        tools["serial_capture"]["inputSchema"]["properties"]["port"]["description"]
            .as_str()
            .unwrap()
            .contains("/dev/ttyUSB0")
    );
    let description = send["description"].as_str().unwrap();
    assert!(description.contains("already open"));
    assert!(description.contains("session_info first"));
    assert!(description.contains("the currently selected session (/dev/ttyUSB0)"));
    assert!(tools["session_info"]["inputSchema"]["properties"]
        .get("port")
        .is_some());
    assert!(tools["serial_read"]["description"]
        .as_str()
        .unwrap()
        .ends_with("Omit port to use the currently selected session (/dev/ttyUSB0); name another listed port to select that session."));
    assert!(send["inputSchema"]["properties"]["baudrate"]
        .get("default")
        .is_none());
    assert!(!tools.contains_key("serial_list_ports"));
    assert!(!tools.contains_key("usb_device_tree"));
    assert!(tools.contains_key("log_digest"));
}

#[test]
fn work_memory_tools_are_scoped_and_use_the_routed_api() {
    let dir = scratch();
    let app = FakeApp::start();
    let mut routing = routing(&app);
    routing.memory_access = true;
    routing.memory_board_ids = vec!["bench_a".into(), "bench_b".into()];
    let server = server(Some(routing), dir.path());

    let message = call_err(&server, "work_memory_search", json!({"query": "panic"}));
    assert!(message.contains("bench_a") && message.contains("bench_b"));

    app.reply(json!({"matches": []}));
    let result = call_ok(
        &server,
        "work_memory_search",
        json!({"board_id": "bench_b", "query": "panic", "context": 2}),
    );
    assert_eq!(result["matches"], json!([]));
    let posted = app.posted();
    assert_eq!(posted[0].path, "/api/work-memory/search");
    assert_eq!(posted[0].body["boardId"], "bench_b");
    assert_eq!(posted[0].body["query"], "panic");
    assert_eq!(posted[0].body["context"], 2);
    assert_eq!(posted[0].headers["x-probex-token"], "tok_secret");

    app.reply(json!({
        "boardId": "bench_b",
        "date": "2026-12-22",
        "lines": 1,
        "returned": 1,
        "truncated": false,
        "text": "2026-12-22T01:00:00Z [dev] #1 boot ok",
    }));
    let day = call_ok(
        &server,
        "work_memory_day",
        json!({"board_id": "bench_b", "date": "2026-12-22", "limit": 100}),
    );
    assert_eq!(day["date"], "2026-12-22");
    assert!(day["text"].as_str().unwrap().contains("[dev]"));
    let posted = app.posted();
    assert_eq!(posted[1].path, "/api/work-memory/day-text");
    assert_eq!(posted[1].body["boardId"], "bench_b");
    assert_eq!(posted[1].body["date"], "2026-12-22");
    assert_eq!(posted[1].body["limit"], 100);

    let tools = tools_by_name(&server);
    for name in [
        "serial_reset",
        "terminal_act",
        "serial_send_file",
        "session_screen",
        "session_list",
        "work_memory_info",
        "work_memory_search",
        "work_memory_context",
        "work_memory_day",
    ] {
        assert!(tools.contains_key(name), "{name}");
    }
}

#[test]
fn work_memory_tool_list_matches_access_and_file_location() {
    let dir = scratch();
    let app = FakeApp::start();
    let mut routing = routing(&app);
    routing.memory_access = true;
    routing.memory_board_ids = vec!["bench_a".into()];

    // Local file access: only the small pointer tool is listed; the agent
    // greps Work Memory's day file itself.
    routing.memory_file_access = true;
    let local = tools_by_name(&server(Some(routing.clone()), dir.path()));
    assert!(local.contains_key("work_memory_info"));
    for hidden in [
        "work_memory_search",
        "work_memory_context",
        "work_memory_day",
    ] {
        assert!(
            !local.contains_key(hidden),
            "{hidden} must stay off the local MCP list"
        );
    }

    // Remote access keeps the structured tools because it cannot read the
    // desktop's local Work Memory files.
    routing.memory_file_access = false;
    let remote = tools_by_name(&server(Some(routing.clone()), dir.path()));
    for name in [
        "work_memory_info",
        "work_memory_search",
        "work_memory_context",
        "work_memory_day",
    ] {
        assert!(remote.contains_key(name), "{name}");
    }

    routing.memory_access = false;
    routing.memory_board_ids.clear();
    let denied = tools_by_name(&server(Some(routing), dir.path()));
    for name in [
        "work_memory_info",
        "work_memory_search",
        "work_memory_context",
        "work_memory_day",
    ] {
        assert!(!denied.contains_key(name), "{name} without memory access");
    }
}

#[test]
fn reset_and_terminal_actions_stay_inside_the_authorised_session() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());

    app.reply(json!({"ok": true, "method": "dtr"}));
    let reset = call_ok(
        &server,
        "serial_reset",
        json!({"method": "dtr", "release_ms": 80}),
    );
    assert_eq!(reset["method"], "dtr");
    assert_eq!(app.posted()[0].path, "/api/serial/sess_abc/reset");
    assert_eq!(
        app.posted()[0].body,
        json!({"method": "dtr", "releaseMs": 80})
    );

    app.reply(json!({"ok": true, "actions": [{"type": "key", "key": "Enter"}]}));
    let acted = call_ok(
        &server,
        "terminal_act",
        json!({"actions": [{"type": "key", "key": "Enter"}], "response_timeout_ms": 900}),
    );
    assert_eq!(acted["ok"], true);
    assert_eq!(app.posted()[1].path, "/api/serial/sess_abc/terminal-act");
    assert_eq!(app.posted()[1].body["responseTimeoutMs"], 900);
}

#[test]
fn session_screen_and_send_file_use_bounded_agent_endpoints() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());

    app.reply(json!({"screen": {"supported": true, "text": "U-Boot>"}}));
    let screen = call_ok(&server, "session_screen", json!({}));
    assert_eq!(screen["screen"]["text"], "U-Boot>");
    assert_eq!(app.posted()[0].path, "/api/serial/sess_abc/agent-screen");

    app.reply(json!({"ok": true, "bytesSent": 4}));
    let sent = call_ok(
        &server,
        "serial_send_file",
        json!({"local_path": "/tmp/image.bin", "protocol": "ymodem", "max_bytes": 4096}),
    );
    assert_eq!(sent["bytesSent"], 4);
    assert_eq!(app.posted()[1].path, "/api/serial/sess_abc/agent-send-file");
    assert_eq!(app.posted()[1].body["protocol"], "ymodem");
    assert_eq!(app.posted()[1].body["maxBytes"], 4096);
}
