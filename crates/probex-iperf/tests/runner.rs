//! The machine-facing routes: report files, probe, run and the SSE stream.
//! Stream/run tests drive a fake `iperf3` shell script so they need no real
//! binary; `real_iperf3_loopback` (ignored) uses the installed one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use probex_domain::ErrorCode;
use probex_iperf::*;
use serde_json::{json, Value};
use tokio::sync::mpsc;

/// Scratch space under `target/tmp`, never the system temp directory.
fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// ── report / save-report ─────────────────────────────────────────────

#[test]
fn report_route_analyzes_raw_json_and_saves_into_output_dir() {
    let dir = scratch();
    let out_dir = dir.path().join("out");
    let raw = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tcp-forward.json"),
    )
    .unwrap();
    let body = json!({ "rawJson": raw, "role": "client", "outputDir": out_dir.to_string_lossy() });
    let response = report(&body, dir.path()).unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(
        response["analysis"]["primary"]["direction"],
        "clientToServer"
    );
    let saved_path = PathBuf::from(response["saved"]["outputPath"].as_str().unwrap());
    assert_eq!(saved_path.parent().unwrap(), out_dir);
    let name = saved_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        regex::Regex::new(r"^iperf3-report-\d{8}-\d{6}\.md$")
            .unwrap()
            .is_match(&name),
        "{name}"
    );
    let written = std::fs::read_to_string(&saved_path).unwrap();
    assert_eq!(written, response["report"].as_str().unwrap());
    assert_eq!(response["saved"]["bytes"], written.len());
}

#[test]
fn report_route_without_output_does_not_write_and_validates_input() {
    let dir = scratch();
    let response = report(&json!({ "result": { "end": {} } }), dir.path()).unwrap();
    assert_eq!(response["saved"], Value::Null);
    assert!(!dir.path().join("exports").exists());

    let missing = report(&json!({ "rawJson": "   ", "result": 5 }), dir.path()).unwrap_err();
    assert_eq!(missing.code, ErrorCode::BadRequest);
    assert_eq!(missing.message, "result or rawJson is required");
    // JSON.parse threw a plain Error → APP_ERROR.
    assert_eq!(
        report(&json!({ "rawJson": "{oops" }), dir.path())
            .unwrap_err()
            .code,
        ErrorCode::AppError
    );
}

#[test]
fn save_report_writes_to_user_data_exports_or_explicit_path() {
    let dir = scratch();
    let saved = save_report(&json!({ "report": "# r\n" }), dir.path()).unwrap();
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["bytes"], 4);
    let path = PathBuf::from(saved["outputPath"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), dir.path().join("exports"));

    let explicit = dir.path().join("a/b/../c.md");
    let saved = save_report(
        &json!({ "report": "ü", "outputPath": explicit.to_string_lossy() }),
        dir.path(),
    )
    .unwrap();
    // path.resolve normalizes `..` lexically.
    assert_eq!(
        PathBuf::from(saved["outputPath"].as_str().unwrap()),
        dir.path().join("a/c.md")
    );
    assert_eq!(saved["bytes"], 2);

    let err = save_report(&json!({ "report": "  \n" }), dir.path()).unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (ErrorCode::BadRequest, "report content is required")
    );
}

// ── probe ────────────────────────────────────────────────────────────

#[tokio::test]
async fn probe_tells_listening_from_refused() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let open = probe("127.0.0.1", port, 3000.0).await;
    assert_eq!(
        (open["reachable"].clone(), open["listening"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(open["host"], "127.0.0.1");
    assert_eq!(open["port"], port);
    drop(listener);

    // Bound but not listening: the port stays reserved and connects are refused.
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = reserved.local_addr().unwrap().port();
    let closed = probe("127.0.0.1", port, 3000.0).await;
    assert_eq!(closed["listening"], false);
    assert_eq!(closed["reachable"], true);
    assert_eq!(
        closed["message"],
        "Host answered but refused the port. Start `iperf3 -s` on the peer."
    );
    let keys: Vec<&str> = closed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "host",
            "port",
            "latencyMs",
            "reachable",
            "listening",
            "message"
        ]
    );
}

#[tokio::test]
async fn probe_request_validates_like_the_route() {
    let err = probe_request(&json!({})).await.unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (ErrorCode::AppError, "Missing required field: host")
    );
    let err = probe_request(&json!({ "host": "h", "port": 0.5 }))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (
            ErrorCode::BadRequest,
            "Port must be an integer in [1, 65535]"
        )
    );
    let resolved = probe_request(&json!({ "host": "no-such-host.invalid", "port": "5201" }))
        .await
        .unwrap();
    assert_eq!(resolved["reachable"], false);
    assert!(resolved["message"]
        .as_str()
        .unwrap()
        .starts_with("Host name did not resolve"));
}

// ── SSE / stream pump ────────────────────────────────────────────────

#[test]
fn sse_frame_matches_begin_sse() {
    let frame = sse_frame(&StreamEvent::new(
        "done",
        json!({ "exitCode": 0, "cancelled": false }),
    ));
    assert_eq!(
        frame,
        "event: done\ndata: {\"exitCode\":0,\"cancelled\":false}\n\n"
    );
}

#[test]
fn json_stream_pump_survives_split_objects_and_braces_in_strings() {
    let mut pump = JsonStreamPump::new();
    assert!(pump
        .push("noise {\"event\":\"start\",\"data\":{\"s\":\"a}")
        .is_empty());
    let events = pump.push("b\"}}{\"end\":{}}{\"partial\":");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].0, "start");
    assert_eq!(events[0].1["data"]["s"], "a}b");
    assert_eq!(events[1].0, "end");
    assert_eq!(find_json_object_end("{\"a\":\"\\\"}\"}"), Some(10));
    assert_eq!(find_json_object_end("{"), None);
}

// ── fake iperf3 ──────────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn executable_lookup_skips_directories_and_resolves_unpack_folders() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch();
    let tool_dir = dir.path().join("iperf3");
    std::fs::create_dir(&tool_dir).unwrap();
    let extra = vec![dir.path().to_string_lossy().into_owned()];
    // A folder named like the tool is what made spawning fail with os error 5.
    assert_eq!(find_executable("iperf3-not-on-path", &extra), "");
    std::fs::create_dir(dir.path().join("iperf3-not-on-path")).unwrap();
    assert_eq!(find_executable("iperf3-not-on-path", &extra), "");

    let binary = tool_dir.join("iperf3");
    std::fs::write(&binary, "#!/bin/sh\necho 'iperf 3.17'\n").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(IPERF_PATH_ENV, &tool_dir);
    let found = iperf_executable();
    std::env::remove_var(IPERF_PATH_ENV);
    assert_eq!(found, binary.to_string_lossy());
}

/// Writes a fake `iperf3` script. Each script gets a fresh file: rewriting one
/// that a concurrently forked test process still holds open fails with
/// ETXTBSY, and the short pause lets such forks reach exec.
#[cfg(unix)]
fn fake_iperf(dir: &Path, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = dir.join(format!("iperf3-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = --help ]; then echo '  -J, --json  --forceflush  --bidir -R'; exit 1; fi; done\n{body}\n"
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    path.to_string_lossy().into_owned()
}

async fn collect(mut rx: mpsc::Receiver<StreamEvent>) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("stream stalled")
    {
        events.push(event);
    }
    events
}

/// Like [`fake_iperf`], but the `--help` text has no `--forceflush`: the old
/// iperf3 that block-buffers a pipe.
#[cfg(unix)]
fn fake_old_iperf(dir: &Path, body: &str) -> String {
    let path = fake_iperf(dir, body);
    let script = std::fs::read_to_string(&path)
        .unwrap()
        .replace("--forceflush  ", "");
    let fresh = format!("{path}-old");
    std::fs::write(&fresh, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    fresh
}

#[cfg(unix)]
#[tokio::test]
async fn an_iperf_without_forceflush_runs_on_a_terminal_and_streams_live() {
    let dir = scratch();
    // Prints only to a terminal, like a block-buffered iperf3 would appear to
    // a pipe; the run then keeps going, so a live interval must beat the exit.
    let exe = fake_old_iperf(
        dir.path(),
        r#"[ -t 1 ] || { echo 'not a terminal' >&2; exit 3; }
echo 'Connecting to host 127.0.0.1, port 5201'
echo '[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes'
sleep 2
echo '[  5]   1.00-2.00   sec  11.1 MBytes  93.4 Mbits/sec    1    131 KBytes'
echo '- - - - - - - - - - - - - - - - - - - - - - - - -'
echo '[  5]   0.00-2.00   sec  22.3 MBytes  93.6 Mbits/sec    1             sender'
echo '[  5]   0.00-2.00   sec  22.2 MBytes  93.2 Mbits/sec                  receiver'"#,
    );
    let started_at = std::time::Instant::now();
    let mut rx = start_stream_with_executable(
        json!({ "host": "127.0.0.1", "duration": 2 }),
        &exe,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let started = loop {
        let event = rx.recv().await.unwrap();
        if event.event == "started" {
            break event;
        }
    };
    assert_eq!(started.data["mode"], "text-pty");
    assert_eq!(started.data["live"], true);
    assert!(!started.data["args"]
        .as_array()
        .unwrap()
        .contains(&json!("--forceflush")));
    assert_eq!(next_event(&mut rx).await, "interval");
    assert!(
        started_at.elapsed() < Duration::from_millis(1800),
        "the first interval waited for the exit"
    );
    let rest = collect(rx).await;
    let result = rest.iter().find(|e| e.event == "result").expect("result");
    assert_eq!(result.data["exitCode"], 0);
    assert_eq!(result.data["intervals"], 2);
    assert_eq!(
        result.data["analysis"]["primary"]["bitsPerSecond"],
        93_200_000
    );
    let console: String = rest
        .iter()
        .filter(|e| e.event == "output")
        .map(|e| e.data["text"].as_str().unwrap())
        .collect();
    assert!(console.contains("receiver"));
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_a_terminal_run_kills_it_and_keeps_the_intervals() {
    let dir = scratch();
    let exe = fake_old_iperf(
        dir.path(),
        "echo '[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes'\nsleep 300",
    );
    let cancel = CancellationToken::new();
    let mut rx = start_stream_with_executable(json!({ "host": "h" }), &exe, cancel.clone())
        .await
        .unwrap();
    assert_eq!(next_event(&mut rx).await, "started");
    assert_eq!(next_event(&mut rx).await, "interval");
    cancel.cancel();
    let rest: Vec<StreamEvent> = tokio::time::timeout(Duration::from_secs(10), collect(rx))
        .await
        .expect("a stopped terminal run must end");
    let result = rest
        .iter()
        .find(|e| e.event == "result")
        .expect("partial result");
    assert_eq!(result.data["cancelled"], true);
    assert_eq!(result.data["intervals"], 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_terminal_run_reports_iperf_errors() {
    let dir = scratch();
    let exe = fake_old_iperf(
        dir.path(),
        "echo 'iperf3: error - unable to connect to server: Connection refused' >&2\nexit 1",
    );
    let rx = start_stream_with_executable(json!({ "host": "h" }), &exe, CancellationToken::new())
        .await
        .unwrap();
    let events = collect(rx).await;
    let error = events
        .iter()
        .find(|e| e.event == "error")
        .expect("error event");
    assert_eq!(
        error.data["message"],
        "iperf3: error - unable to connect to server: Connection refused"
    );
    assert_eq!(error.data["exitCode"], 1);
}

/// The next event that is not raw console output.
async fn next_event(rx: &mut mpsc::Receiver<StreamEvent>) -> String {
    loop {
        let event = rx.recv().await.expect("stream ended");
        if event.event != "output" {
            return event.event;
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn stream_samples_the_monitor_while_iperf_runs() {
    let dir = scratch();
    let exe = fake_iperf(dir.path(), &format!("sleep 0.5\n{TEXT_RUN}"));
    let body = json!({
        "host": "127.0.0.1", "duration": 2,
        "monitor": { "source": "local", "intervalSec": 1, "processes": "sh" },
    });
    let rx = start_stream_with_executable(body, &exe, CancellationToken::new())
        .await
        .unwrap();
    let events = collect(rx).await;
    let sample = events
        .iter()
        .find(|e| e.event == "monitor")
        .expect("a monitor sample during the run");
    assert_eq!(sample.data["index"], 1);
    assert_eq!(sample.data["source"], "this machine");
    let result = events.iter().find(|e| e.event == "result").unwrap();
    assert!(result.data["monitor"]["samples"].as_u64().unwrap() >= 1);
    assert!(result.data["report"]
        .as_str()
        .unwrap()
        .contains("## Monitor during the run"));
}

#[tokio::test]
async fn stream_rejects_a_bad_monitor_spec() {
    let err = start_stream_with_executable(
        json!({ "host": "h", "monitor": { "source": "serial" } }),
        "/nonexistent/iperf3",
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[cfg(unix)]
const TEXT_RUN: &str = r#"echo 'Connecting to host 127.0.0.1, port 5201'
echo '[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes'
sleep 0.1
printf '[  5]   1.00-2.00   sec  11.1 MBytes  93.4 '
sleep 0.1
echo 'Mbits/sec    1    131 KBytes'
echo '- - - - - - - - - - - - - - - - - - - - - - - - -'
echo '[  5]   0.00-2.00   sec  22.3 MBytes  93.6 Mbits/sec    1             sender'
echo '[  5]   0.00-2.00   sec  22.2 MBytes  93.2 Mbits/sec                  receiver'
echo 'warn: something' >&2
exit 0"#;

#[cfg(unix)]
#[tokio::test]
async fn stream_emits_the_js_event_sequence_in_text_mode() {
    let dir = scratch();
    let exe = fake_iperf(dir.path(), TEXT_RUN);
    let body = json!({ "host": "127.0.0.1", "duration": 2, "jsonStream": true, "title": "t" });
    let rx = start_stream_with_executable(body, &exe, CancellationToken::new())
        .await
        .unwrap();
    let all = collect(rx).await;
    let stdout: String = all
        .iter()
        .filter(|e| e.event == "output" && e.data["stream"] == "stdout")
        .map(|e| e.data["text"].as_str().unwrap())
        .collect();
    assert!(stdout.starts_with("Connecting to host 127.0.0.1"));
    assert!(stdout.contains("93.4 Mbits/sec    1    131 KBytes\n"));
    assert!(all.iter().any(|e| e.event == "output"
        && e.data["stream"] == "stderr"
        && e.data["text"] == "warn: something\n"));
    let mut events: Vec<StreamEvent> = all.into_iter().filter(|e| e.event != "output").collect();
    // stdout and stderr are separate pipes, so only stderr's position
    // relative to the final events is deterministic.
    let names: Vec<&str> = events
        .iter()
        .map(|e| e.event.as_str())
        .filter(|n| *n != "stderr")
        .collect();
    assert_eq!(names, ["started", "interval", "interval", "result", "done"]);
    let stderr_at = events
        .iter()
        .position(|e| e.event == "stderr")
        .expect("stderr event");
    assert!(stderr_at < events.len() - 2);
    let stderr = events.remove(stderr_at);
    assert_eq!(stderr.data, json!({ "message": "warn: something" }));

    let started = &events[0].data;
    assert_eq!(started["mode"], "text"); // help has no --json-stream
    assert_eq!(started["live"], true);
    assert_eq!(
        started["args"],
        json!(["-c", "127.0.0.1", "--forceflush", "-t", "2", "-T", "t"])
    );
    let keys: Vec<&str> = started
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "command",
            "commandText",
            "args",
            "path",
            "mode",
            "live",
            "startedAt",
            "runId"
        ]
    );

    assert_eq!(events[1].data["index"], 1);
    assert_eq!(events[1].data["text"], true);
    assert_eq!(events[1].data["series"]["clientToServer"], 93_800_000);
    // The row split across two writes is still one interval.
    assert_eq!(events[2].data["raw"]["retransmits"], 1);
    let result = &events[3].data;
    assert_eq!(result["ok"], true);
    assert_eq!(result["exitCode"], 0);
    assert_eq!(result["cancelled"], false);
    assert_eq!(result["intervals"], 2);
    assert_eq!(result["stderr"], "warn: something");
    assert_eq!(result["analysis"]["primary"]["bitsPerSecond"], 93_200_000);
    assert!(result["report"].as_str().unwrap().starts_with("# t\n"));
    assert_eq!(events[4].data, json!({ "exitCode": 0, "cancelled": false }));
}

#[cfg(unix)]
#[tokio::test]
async fn parallel_text_stream_emits_one_sum_interval_per_window() {
    let dir = scratch();
    let exe = fake_iperf(
        dir.path(),
        r#"echo '[  4]   0.00-1.00   sec  5.88 MBytes  49.4 Mbits/sec'
echo '[  6]   0.00-1.00   sec  6.00 MBytes  50.4 Mbits/sec'
echo '[  8]   0.00-1.00   sec  5.75 MBytes  48.3 Mbits/sec'
echo '[ 10]   0.00-1.00   sec  5.75 MBytes  48.3 Mbits/sec'
echo '[SUM]   0.00-1.00   sec  23.4 MBytes   196 Mbits/sec'
echo '- - - - - - - - - - - - - - - - - - - - - - - - -'
echo '[  4]   1.00-2.00   sec  7.88 MBytes  66.3 Mbits/sec'
echo '[  6]   1.00-2.00   sec  7.62 MBytes  64.2 Mbits/sec'
echo '[  8]   1.00-2.00   sec  7.62 MBytes  64.2 Mbits/sec'
echo '[ 10]   1.00-2.00   sec  7.88 MBytes  66.3 Mbits/sec'
echo '[SUM]   1.00-2.00   sec  31.0 MBytes   261 Mbits/sec'
echo '- - - - - - - - - - - - - - - - - - - - - - - - -'"#,
    );
    let rx = start_stream_with_executable(
        json!({ "host": "127.0.0.1", "duration": 2, "parallel": 4 }),
        &exe,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let events = collect(rx).await;
    let intervals: Vec<&StreamEvent> = events
        .iter()
        .filter(|event| event.event == "interval")
        .collect();
    assert_eq!(intervals.len(), 2, "{:?}", events);
    assert_eq!(intervals[0].data["series"]["clientToServer"], 196_000_000.0);
    assert_eq!(intervals[1].data["series"]["clientToServer"], 261_000_000.0);
    assert_eq!(intervals[0].data["raw"]["sum"]["sum"], true);
    assert_eq!(
        intervals[0].data["raw"]["streams"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(intervals[1].data["index"], 2);
    let result = events.iter().find(|event| event.event == "result").unwrap();
    assert_eq!(result.data["intervals"], 2);
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
async fn wait_for_pid(file: &Path) -> i32 {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(file) {
            if let Ok(pid) = text.trim().parse() {
                return pid;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("fake iperf3 never wrote its child pid");
}

#[cfg(unix)]
async fn assert_dies(pid: i32) {
    for _ in 0..100 {
        if !alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("process {pid} outlived the cancelled stream");
}

#[cfg(unix)]
fn long_run(pid_file: &Path) -> String {
    format!(
        "echo '[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes'\nsleep 300 &\necho $! > '{}'\nwait",
        pid_file.display()
    )
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_the_process_tree_and_still_reports_what_arrived() {
    let dir = scratch();
    let pid_file = dir.path().join("child.pid");
    let exe = fake_iperf(dir.path(), &long_run(&pid_file));
    let cancel = CancellationToken::new();
    let mut rx = start_stream_with_executable(json!({ "host": "h" }), &exe, cancel.clone())
        .await
        .unwrap();
    let started = loop {
        let event = rx.recv().await.unwrap();
        if event.event == "started" {
            break event;
        }
    };
    assert_eq!(next_event(&mut rx).await, "interval");
    let grandchild = wait_for_pid(&pid_file).await;
    assert!(alive(grandchild));
    // Stop by id, as the page does: the stream stays open for the result.
    let run_id = started.data["runId"].as_str().unwrap().to_string();
    assert_eq!(
        stop_request(&json!({ "runId": run_id })).unwrap()["stopped"],
        true
    );
    let _ = &cancel;
    let rest: Vec<StreamEvent> = collect(rx)
        .await
        .into_iter()
        .filter(|e| e.event != "output")
        .collect();
    let names: Vec<&str> = rest.iter().map(|e| e.event.as_str()).collect();
    assert_eq!(names, ["result", "done"]);
    assert_eq!(rest[0].data["cancelled"], true);
    assert_eq!(rest[0].data["exitCode"], 130);
    assert_eq!(rest[0].data["intervals"], 1);
    assert_eq!(rest[1].data, json!({ "exitCode": 130, "cancelled": true }));
    assert_dies(grandchild).await;
    // The run is gone once it ended; a late Stop is a no-op, not an error.
    assert_eq!(
        stop_request(&json!({ "runId": run_id })).unwrap()["stopped"],
        false
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_receiver_kills_iperf() {
    let dir = scratch();
    let pid_file = dir.path().join("child.pid");
    let exe = fake_iperf(dir.path(), &long_run(&pid_file));
    let rx = start_stream_with_executable(json!({ "host": "h" }), &exe, CancellationToken::new())
        .await
        .unwrap();
    let grandchild = wait_for_pid(&pid_file).await;
    drop(rx);
    assert_dies(grandchild).await;
}

#[tokio::test]
async fn stream_spawn_failure_is_an_error_event() {
    let rx = start_stream_with_executable(
        json!({ "host": "h" }),
        "/nonexistent/iperf3",
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let events = collect(rx).await;
    let names: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
    // A failed spawn never emitted a process, so it must not announce that the
    // test started (the page would otherwise begin its countdown).
    assert_eq!(names, ["error", "done"]);
    assert_eq!(events[0].data["exitCode"], 1);
    assert!(events[0].data["message"]
        .as_str()
        .unwrap()
        .starts_with("spawn /nonexistent/iperf3"));
    assert_eq!(events[1].data, json!({ "exitCode": 1, "cancelled": false }));
}

#[tokio::test]
async fn stream_and_run_reject_bad_input_before_starting() {
    let err = start_stream_with_executable(
        json!({ "host": "h", "port": 0 }),
        "/nonexistent/iperf3",
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (ErrorCode::BadRequest, "-p must be an integer in [1, 65535]")
    );
    let err = run_with_executable(&json!({}), "/nonexistent/iperf3")
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (ErrorCode::BadRequest, "host is required")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn run_returns_the_js_payload_and_legacy_errors() {
    let dir = scratch();
    let doc = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tcp-forward.json"),
    )
    .unwrap();
    let doc_path = dir.path().join("doc.json");
    std::fs::write(&doc_path, &doc).unwrap();
    let exe = fake_iperf(
        dir.path(),
        &format!("cat '{}'; echo oops >&2; exit 1", doc_path.display()),
    );
    let response = run_with_executable(&json!({ "host": "127.0.0.1", "reverse": true }), &exe)
        .await
        .unwrap();
    let keys: Vec<&str> = response
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "ok",
            "command",
            "commandText",
            "args",
            "exitCode",
            "stderr",
            "result",
            "analysis",
            "report",
            "path"
        ]
    );
    assert_eq!(response["ok"], false);
    assert_eq!(response["exitCode"], 1);
    assert_eq!(response["stderr"], "oops\n");
    assert_eq!(
        response["analysis"]["primary"]["direction"],
        "serverToClient"
    );
    assert_eq!(response["result"]["start"]["version"], "iperf 3.9");

    let exe = fake_iperf(
        dir.path(),
        "echo 'iperf3: error - \x1b[1mrefused' >&2; exit 1",
    );
    let err = run_with_executable(&json!({ "host": "h" }), &exe)
        .await
        .unwrap_err();
    assert_eq!(err.message, "iperf3: error - refused\n");
    assert_eq!(err.details.as_ref().unwrap()["legacyCode"], "IPERF3_FAILED");

    let exe = fake_iperf(dir.path(), "echo 'not json'");
    let err = run_with_executable(&json!({ "host": "h" }), &exe)
        .await
        .unwrap_err();
    assert!(err
        .message
        .starts_with("iperf3 did not return valid JSON: "));
    assert_eq!(err.details.as_ref().unwrap()["httpStatus"], 502);
}

#[test]
fn data_path_and_direction_text() {
    let path = iperf_data_path_for(&json!({ "mode": "server", "protocol": "udp" }), "10.0.0.7");
    assert_eq!(
        path["local"],
        json!({ "label": "This machine", "address": "10.0.0.7", "role": "server" })
    );
    assert_eq!(path["peerCommand"], "iperf3 -c 10.0.0.7 -p 5201 -u");
    assert_eq!(
        path["directionText"],
        "Peer → this machine: the peer (client) sends, this machine (server) receives."
    );
    assert_eq!(iperf_direction_text("client", "forward", Some(&json!("udp"))), "This machine → peer: this machine (client) sends UDP, the peer (server) measures loss and jitter.");
}

#[tokio::test]
async fn status_has_the_js_shape() {
    let status = status().await;
    let keys: Vec<&str> = status
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "available",
            "executable",
            "source",
            "version",
            "versionInfo",
            "capabilities",
            "message",
            "install",
            "localAddresses",
            "helpers",
            "managed",
            "skipped"
        ]
    );
    for entry in status["localAddresses"].as_array().unwrap() {
        assert_ne!(entry["address"], "127.0.0.1");
        assert!(entry["netmask"].is_string());
    }
    if status["available"] == true {
        assert!(status["version"].as_str().unwrap().starts_with("iperf "));
        assert_eq!(status["capabilities"]["json"], true);
        assert_eq!(status["install"], Value::Null);
    } else {
        assert!(!status["install"]["commands"].as_array().unwrap().is_empty());
    }
}

// ── real iperf3 ──────────────────────────────────────────────────────

/// `cargo test -p probex-iperf -- --ignored real_iperf3_loopback`
#[tokio::test]
#[ignore = "needs iperf3 on PATH and a free loopback port"]
async fn real_iperf3_loopback() {
    assert!(!iperf_executable().is_empty(), "iperf3 not on PATH");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    // Buffered: a one-off server and a client, both through `run`. A client
    // that raced the server's listen() is refused without consuming the
    // one-off test, so it is simply retried.
    let server = tokio::spawn(run_owned(
        json!({ "mode": "server", "port": port, "role": "server" }),
    ));
    wait_listening(port).await;
    let mut client = Value::Null;
    for _ in 0..30 {
        client = run(&json!({ "host": "127.0.0.1", "port": port, "duration": 1, "interval": 0.5 }))
            .await
            .unwrap_or(Value::Null);
        if client["ok"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(client["ok"], true, "{}", client["stderr"]);
    assert!(
        client["analysis"]["primary"]["bitsPerSecond"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    let server = server.await.unwrap().unwrap();
    assert_eq!(server["analysis"]["role"], "server");

    // Streamed: intervals arrive live, then result and done.
    let server = tokio::spawn(run_owned(json!({ "mode": "server", "port": port })));
    wait_listening(port).await;
    let mut events = Vec::new();
    for _ in 0..30 {
        let body = json!({ "host": "127.0.0.1", "port": port, "duration": 2, "interval": 0.5, "direction": "reverse", "reverse": true });
        events = collect(start_stream(body, CancellationToken::new()).await.unwrap()).await;
        if events.iter().any(|e| e.event == "result") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let names: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
    assert_eq!(names.first(), Some(&"started"));
    assert!(
        names.iter().filter(|n| **n == "interval").count() >= 3,
        "{names:?}"
    );
    assert_eq!(&names[names.len() - 2..], ["result", "done"]);
    let result = &events[events.len() - 2].data;
    assert_eq!(result["ok"], true);
    assert_eq!(result["analysis"]["primary"]["direction"], "serverToClient");
    server.await.unwrap().unwrap();

    // Cancelling a waiting server kills it.
    let cancel = CancellationToken::new();
    let rx = start_stream(json!({ "mode": "server", "port": port }), cancel.clone())
        .await
        .unwrap();
    wait_listening(port).await;
    cancel.cancel();
    let events = collect(rx).await;
    assert_eq!(events.last().unwrap().data["cancelled"], true);
    assert!(probe("127.0.0.1", port, 1000.0).await["listening"] == false);
}

#[allow(clippy::result_large_err)]
async fn run_owned(body: Value) -> probex_domain::Result<Value> {
    run(&body).await
}

async fn wait_listening(port: u16) {
    // Connecting would consume a one-off server's only test, so "listening"
    // is detected by the port being taken instead.
    for _ in 0..100 {
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("iperf3 server did not start listening");
}
