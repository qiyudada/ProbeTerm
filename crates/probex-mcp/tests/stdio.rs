//! End to end over the stdio transport: newline-delimited JSON-RPC through
//! `run_loop` with in-memory reader/writer.

mod common;

use std::io::Cursor;

use common::*;
use probex_mcp::run_loop;
use serde_json::{json, Value};

fn drive(server: &probex_mcp::McpServer, lines: &[String]) -> Vec<String> {
    let input = lines.join("\n") + "\n";
    let mut output = Vec::new();
    run_loop(Cursor::new(input.into_bytes()), &mut output, server).unwrap();
    String::from_utf8(output)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_client_session_over_stdio() {
    let dir = scratch();
    let server = server(None, dir.path());
    let log = dir.path().join("panic.log");
    std::fs::write(&log, "kernel panic - not syncing\n").unwrap();

    let lines = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}).to_string(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        String::new(),
        "this is not json".into(),
        "[1, 2]".into(),
        json!({"jsonrpc": "2.0", "id": "two", "method": "tools/list"}).to_string(),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "scan_log", "arguments": {"log_file": log}}}).to_string(),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "serial_send", "arguments": {"text": "AT"}}}).to_string(),
        json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}).to_string(),
        json!({"jsonrpc": "2.0", "id": 6, "method": "resources/list"}).to_string(),
    ];
    let out = drive(&server, &lines);
    assert_eq!(out.len(), 6, "{out:#?}");
    // Python's json.dumps separators, non-ASCII kept as-is.
    assert!(
        out[0].starts_with(
            r#"{"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2025-06-18""#
        ),
        "{}",
        out[0]
    );

    let responses: Vec<Value> = out
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "probeterm");
    assert_eq!(responses[1]["id"], "two");
    assert_eq!(
        responses[1]["result"]["tools"].as_array().unwrap().len(),
        11
    );
    assert_eq!(responses[2]["id"], 3);
    assert_eq!(responses[2]["result"]["isError"], false);
    let events: Value = serde_json::from_str(
        responses[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(events[0]["name"], "Kernel Panic");
    assert_eq!(responses[3]["result"]["isError"], true);
    assert_eq!(
        responses[3]["result"]["content"][0]["text"],
        "Missing required argument: port"
    );
    assert_eq!(
        responses[4],
        json!({"jsonrpc": "2.0", "id": 5, "result": {}})
    );
    assert_eq!(responses[5]["error"]["code"], -32601);
    assert_eq!(
        responses[5]["error"]["message"],
        "Method not found: resources/list"
    );
}

#[test]
fn a_routed_session_over_stdio() {
    let dir = scratch();
    let app = FakeApp::start();
    let server = server(Some(routing(&app)), dir.path());
    app.reply(json!({"ok": true, "port": "/dev/ttyUSB0", "baudrate": 921600, "written_bytes": 4, "response": "OK", "state": "connected"}));

    let lines = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}).to_string(),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "serial_send", "arguments": {"text": "AT"}}}).to_string(),
    ];
    let out = drive(&server, &lines);
    let responses: Vec<Value> = out
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
    let text = responses[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    // The tool text itself is `json.dumps(..., indent=2)`.
    assert!(
        text.starts_with("{\n  \"port\": \"/dev/ttyUSB0\",\n  \"baudrate\": 921600,"),
        "{text}"
    );
    assert_eq!(app.posted()[0].headers["x-probex-token"], "tok_secret");
}
