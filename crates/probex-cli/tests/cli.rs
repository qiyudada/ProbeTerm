//! End-to-end checks of the command surface through `run_with` (no process
//! spawning): parsing, exit codes and output shapes against goldens produced
//! by the Python CLI (`python3 -m src.cli ...`).

use std::path::{Path, PathBuf};

use probex_cli::{is_cli_invocation, run_with, Io, SUBCOMMANDS};
use serde_json::Value;

fn run(args: &[&str]) -> (i32, String, String) {
    let mut argv = vec!["probeterm".to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with(argv, &mut Io::new(&mut out, &mut err));
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

fn golden(name: &str) -> String {
    std::fs::read_to_string(golden_dir().join(name)).unwrap()
}

fn scratch() -> tempfile::TempDir {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("probex-cli-tests");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("t")
        .tempdir_in(base)
        .unwrap()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

// ── surface ──────────────────────────────────────────────────────────────────

#[test]
fn version_forms_print_the_app_version() {
    for form in [["version"], ["--version"], ["-V"]] {
        let (code, out, _) = run(&form);
        assert_eq!(code, 0);
        assert_eq!(out, format!("ProbeTerm {}\n", probex_domain::APP_VERSION));
    }
}

#[test]
fn every_top_level_command_makes_the_desktop_binary_headless() {
    for name in [
        "list",
        "ports",
        "usb",
        "hwinfo",
        "doctor",
        "tools",
        "monitor",
        "bridge",
        "send",
        "send-file",
        "transfer-file",
        "capture",
        "track",
        "observe",
        "scan",
        "pack-context",
        "export-to-ai",
        "skill-search",
        "sms",
        "tool",
        "mcp",
        "serve",
        "settings",
        "version",
    ] {
        assert!(SUBCOMMANDS.contains(&name), "{name}");
        assert!(
            is_cli_invocation(&["ProbeTerm".into(), name.into()]),
            "{name}"
        );
    }
    assert!(!is_cli_invocation(&["ProbeTerm".into()]));
    assert!(!is_cli_invocation(&[
        "probeX".into(),
        "--some-gui-flag".into()
    ]));
}

#[test]
fn usage_errors_exit_2_and_help_exits_0() {
    let (code, _, err) = run(&["no-such-command"]);
    assert_eq!(code, 2);
    assert!(err.contains("no-such-command"), "{err}");

    let (code, _, err) = run(&["send", "/dev/ttyUSB0"]);
    assert_eq!(code, 2, "missing TEXT");
    assert!(err.contains("<TEXT>"), "{err}");

    let (code, _, _) = run(&["send", "COM3", "AT", "--baud", "fast"]);
    assert_eq!(code, 2);

    let (code, out, _) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("transfer-file") && out.contains("skill-search"),
        "{out}"
    );

    let (code, out, _) = run(&["tool", "sftp", "--help"]);
    assert_eq!(code, 0);
    for action in [
        "ls", "upload", "download", "delete", "mkdir", "rename", "move", "copy", "cat", "write",
    ] {
        assert!(out.contains(action), "{action}: {out}");
    }
}

#[test]
fn the_extensions_serial_flag_set_parses_for_every_serial_command() {
    // `appendSerialOptions` in extension.ts, with and without --line-ending.
    let framing = [
        "--baud",
        "921600",
        "--bytesize",
        "8",
        "--parity",
        "N",
        "--stopbits",
        "1",
        "--rtscts",
        "--no-dtr",
        "--rts",
    ];
    let missing = "/dev/probex-cli-test-missing-port";
    let commands: Vec<Vec<&str>> = vec![
        vec!["send", missing, "AT"],
        vec!["send", missing, "41 54", "--hex"],
        vec!["bridge", missing],
        vec!["capture", missing, "-o", "never.log", "--duration", "1"],
    ];
    for mut command in commands {
        command.extend(framing);
        if command[0] == "send" {
            command.extend(["--line-ending", "crlf"]);
        }
        let (code, _, err) = run(&command);
        assert_eq!(code, 1, "{command:?}: {err}");
        assert!(err.contains("port not found"), "{command:?}: {err}");
    }
}

// ── sms ──────────────────────────────────────────────────────────────────────

#[test]
fn sms_encode_json_matches_python() {
    let cases: [(&[&str], &str); 3] = [
        (&["+8613800138000", "Hello 世界"], "sms_encode_ucs2.json"),
        (
            &["10086", "hello [x] €", "--smsc", "+8613800100500"],
            "sms_encode_gsm7_smsc.json",
        ),
        (&["10086", "hi", "--dcs", "0x08"], "sms_encode_dcs.json"),
    ];
    for (extra, file) in cases {
        let mut args = vec!["sms", "pdu", "encode"];
        args.extend(extra);
        args.push("--json");
        let (code, out, err) = run(&args);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, golden(file), "{file}");
    }
}

#[test]
fn sms_encode_without_json_prints_the_bare_pdu() {
    let (code, out, _) = run(&["sms", "pdu", "encode", "10086", "hello"]);
    assert_eq!(code, 0);
    assert_eq!(out, "00010005910180F6000005E8329BFD06\n");
}

#[test]
fn sms_decode_defaults_to_json_matching_python() {
    for name in ["sms_decode_gsm7", "sms_decode_ucs2"] {
        let pdu = golden(&format!("{name}.pdu"));
        let (code, out, err) = run(&["sms", "pdu", "decode", pdu.trim()]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, golden(&format!("{name}.json")), "{name}");
        let (code, explicit, _) = run(&["sms", "pdu", "decode", pdu.trim(), "--json"]);
        assert_eq!((code, explicit), (0, out));
    }
    let pdu = golden("sms_decode_gsm7.pdu");
    let (code, out, _) = run(&["sms", "pdu", "decode", pdu.trim(), "--text"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("sender") && out.contains("+8613800138000") && out.contains("Hello"),
        "{out}"
    );
}

#[test]
fn sms_errors_exit_1_with_the_python_message() {
    let (code, out, err) = run(&["sms", "pdu", "decode", "ZZZZ"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(err.trim(), "PDU hex string is empty after cleaning");

    let (code, _, err) = run(&[
        "sms", "pdu", "encode", "10086", "hi", "--dcs", "zz", "--json",
    ]);
    assert_eq!(code, 1);
    assert_eq!(err.trim(), "Invalid integer value: zz");
}

// ── observe ──────────────────────────────────────────────────────────────────

fn with_config_dir(text: &str) -> String {
    text.replace("{CONFIG_DIR}", &golden_dir().display().to_string())
}

#[test]
fn observe_dry_run_matches_python() {
    let config = golden_dir().join("observe.yaml");
    let config = config.to_str().unwrap();
    let (code, out, err) = run(&["observe", "--config", config, "--dry-run"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, with_config_dir(&golden("observe_dry_run.txt")));

    let (code, out, _) = run(&[
        "observe",
        "-c",
        config,
        "--port",
        "/dev/ttyUSB9",
        "--baud",
        "115200",
        "--dry-run",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        with_config_dir(&golden("observe_dry_run_override.txt"))
    );
}

#[test]
fn observe_missing_or_invalid_config_exits_1() {
    let (code, _, err) = run(&["observe", "-c", "/nonexistent/observe.yaml", "--dry-run"]);
    assert_eq!(code, 1);
    assert_eq!(
        err.trim(),
        "Config file not found: /nonexistent/observe.yaml"
    );

    let dir = scratch();
    let bad = dir.path().join("observe.yaml");
    std::fs::write(&bad, "session: x\n").unwrap();
    let (code, _, err) = run(&["observe", "-c", bad.to_str().unwrap(), "--dry-run"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("Config error:"), "{err}");
}

#[test]
fn observe_replays_an_existing_log_into_a_report() {
    let dir = scratch();
    let log = dir.path().join("run.log");
    std::fs::write(&log, "boot\nuart_init_complete\nhello world\n").unwrap();
    let report = dir.path().join("reports").join("observe.md");
    let config = golden_dir().join("observe.yaml");
    let (code, out, err) = run(&[
        "observe",
        "-c",
        config.to_str().unwrap(),
        "-i",
        log.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Hits: 2 | Lines: 3"), "{out}");
    assert!(
        out.contains(&format!("Verify report saved to: {}", report.display())),
        "{out}"
    );
    // verify.py does not exist next to the config, so the run cannot pass.
    assert!(out.trim_end().ends_with("Overall: FAIL"), "{out}");
    let markdown = std::fs::read_to_string(&report).unwrap();
    assert!(markdown.contains("uart_init_complete"), "{markdown}");
}

// ── analysis ─────────────────────────────────────────────────────────────────

#[test]
fn pack_context_to_stdout_matches_python() {
    let log = golden_dir().join("sample.log");
    let (code, out, err) = run(&[
        "pack-context",
        log.to_str().unwrap(),
        "--module",
        "RG255AA",
        "--baudrate",
        "115200",
    ]);
    assert_eq!(code, 0, "{err}");
    let normalized: String = out
        .lines()
        .map(|line| match line.split_once("会话开始时间: ") {
            Some((head, _)) => format!("{head}会话开始时间: {{TS}}"),
            None => line.replace(&golden_dir().display().to_string(), "{GOLDEN_DIR}"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(normalized + "\n", golden("pack_context.md"));
}

#[test]
fn pack_context_and_export_to_ai_write_their_output_file() {
    let dir = scratch();
    let log = golden_dir().join("sample.log");
    let context = dir.path().join("ctx").join("context.md");
    let (code, out, _) = run(&[
        "pack-context",
        log.to_str().unwrap(),
        "-o",
        context.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    assert_eq!(out, format!("Context written to {}\n", context.display()));
    assert!(std::fs::read_to_string(&context)
        .unwrap()
        .contains("Kernel Panic"));

    let prompt = dir.path().join("prompt.md");
    let (code, out, _) = run(&[
        "export-to-ai",
        log.to_str().unwrap(),
        "-o",
        prompt.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    assert!(
        out.starts_with(&format!("AI prompt written to {}\n", prompt.display())),
        "{out}"
    );
    assert!(out.contains("Scanned 5 log lines; matched"), "{out}");
    assert!(prompt.is_file());
}

#[test]
fn scan_reports_failure_events() {
    let log = golden_dir().join("sample.log");
    let (code, out, _) = run(&["scan", log.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert!(out.starts_with("Failure Events\n"), "{out}");
    assert!(out.contains("Kernel Panic"), "{out}");

    let (code, out, _) = run(&["scan", log.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let events = json(&out);
    assert_eq!(events[0]["line_number"], 3);
    assert_eq!(events[0]["severity"], "Critical");

    let (code, _, err) = run(&["scan", "/nonexistent/x.log"]);
    assert_eq!(code, 1);
    assert!(err.contains("/nonexistent/x.log"), "{err}");
}

#[test]
fn skill_search_finds_local_markdown() {
    let dir = scratch();
    std::fs::write(
        dir.path().join("uart.md"),
        "# UART API\n\nCall Ql_UART_Open before writing.\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let (code, out, _) = run(&["skill-search", "Ql_UART_Open", "--root", root]);
    assert_eq!(code, 0);
    assert!(
        out.contains("Skill Search Results") && out.contains("UART API"),
        "{out}"
    );

    let (code, out, _) = run(&["skill-search", "Ql_UART_Open", "--root", root, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json(&out)[0]["title"], "UART API");

    let (code, out, _) = run(&["skill-search", "nothing-matches-this", "--root", root]);
    assert_eq!(
        (code, out.as_str()),
        (0, "No local knowledge result found.\n")
    );
}

// ── serial (no hardware) ─────────────────────────────────────────────────────

#[test]
fn transfer_file_rejects_unknown_protocols_with_exit_2() {
    let log = golden_dir().join("sample.log");
    let (code, _, err) = run(&[
        "transfer-file",
        "COM3",
        log.to_str().unwrap(),
        "--protocol",
        "kermit",
    ]);
    assert_eq!(code, 2);
    assert_eq!(
        err.trim(),
        "Unsupported protocol. Use raw, xmodem, ymodem, or zmodem."
    );

    let (code, _, err) = run(&[
        "transfer-file",
        "COM3",
        "/nonexistent/fw.bin",
        "-p",
        "ymodem",
        "--line-ending",
        "crlf",
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("File not found"), "{err}");
}

#[test]
fn send_file_reports_unreadable_command_files() {
    let (code, _, err) = run(&["send-file", "COM3", "/nonexistent/cmds.txt", "--delay", "0"]);
    assert_eq!(code, 1);
    assert!(err.contains("/nonexistent/cmds.txt"), "{err}");
}

// ── devices, tools, settings ─────────────────────────────────────────────────

#[test]
fn list_json_is_a_parseable_document() {
    let (code, out, err) = run(&["list", "--json", "--device-tree", "--no-enrich"]);
    assert_eq!(code, 0, "{err}");
    let payload = json(&out);
    for key in ["ports", "groups", "devices_without_ports"] {
        assert!(payload[key].is_array(), "{key}: {out}");
    }
    let (code, out, _) = run(&["ports", "--json", "--no-enrich"]);
    assert_eq!(code, 0);
    assert!(json(&out).is_array());
}

#[test]
fn usb_and_hwinfo_json_are_parseable() {
    let (code, out, _) = run(&["usb", "--json", "--no-descriptors"]);
    assert_eq!(code, 0);
    let tree = json(&out);
    assert!(
        tree["hosts"].is_array() && tree["devices"].is_array(),
        "{out}"
    );

    let (code, _, err) = run(&["usb", "--details", "no-such-node"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("未找到节点 no-such-node"), "{err}");

    let (code, out, _) = run(&["hwinfo", "--format", "json"]);
    assert_eq!(code, 0);
    assert!(json(&out).is_object());
}

#[test]
fn tools_json_has_the_python_keys() {
    let (code, out, _) = run(&["tools", "--json"]);
    assert_eq!(code, 0);
    let payload = json(&out);
    let keys: Vec<&String> = payload.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["roots", "tools", "skipped_manifests"]);
}

#[test]
fn settings_set_get_and_init_use_the_given_env_file() {
    let dir = scratch();
    let env = dir.path().join(".env");
    let env = env.to_str().unwrap();
    let (code, out, _) = run(&["settings", "init", "--env-file", env]);
    assert_eq!(code, 0);
    assert!(out.starts_with(&format!("Created {env}")), "{out}");

    let (code, out, _) = run(&[
        "settings",
        "set",
        "SERIAL_DEFAULT_BAUDRATE=921600",
        "-e",
        env,
    ]);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("Set SERIAL_DEFAULT_BAUDRATE = 921600"),
        "{out}"
    );

    let (code, out, _) = run(&["settings-get", "SERIAL_DEFAULT_BAUDRATE", "-e", env]);
    assert_eq!(code, 0);
    assert!(out.contains("Current value: 921600"), "{out}");

    let (code, _, err) = run(&["settings", "set", "NOPE=1", "-e", env]);
    assert_eq!(code, 1);
    assert!(err.starts_with("Unknown setting key: NOPE"), "{err}");

    let (code, _, err) = run(&["settings", "set", "SERIAL_DEFAULT_BAUDRATE=fast", "-e", env]);
    assert_eq!(code, 1);
    assert!(
        err.contains("Invalid value for SERIAL_DEFAULT_BAUDRATE (int)"),
        "{err}"
    );
}

// ── remote tools, mcp ────────────────────────────────────────────────────────

#[test]
fn remote_tools_fail_with_exit_1_when_the_host_refuses() {
    let (code, _, err) = run(&[
        "tool",
        "ftp",
        "ls",
        "127.0.0.1",
        "--port",
        "1",
        "--timeout",
        "2",
        "--json",
    ]);
    assert_eq!(code, 1, "{err}");
    assert!(!err.trim().is_empty());

    let (code, _, err) = run(&[
        "tool",
        "ssh",
        "127.0.0.1",
        "--port",
        "1",
        "--timeout",
        "2",
        "--command",
        "uname",
        "--no-log",
    ]);
    assert_eq!(code, 1, "{err}");
}

#[test]
fn rdp_print_command_never_launches_and_hides_the_password() {
    let (code, out, _) = run(&[
        "tool",
        "rdp",
        "10.0.0.5",
        "--port",
        "3390",
        "--user",
        "admin",
        "--password",
        "s3cret",
        "--print-command",
    ]);
    assert_eq!(code, 0);
    assert!(out.starts_with("Native client: "), "{out}");
    assert!(out.contains("10.0.0.5") && !out.contains("s3cret"), "{out}");
}

#[test]
fn mcp_flags_are_handed_to_the_mcp_parser() {
    let (code, _, err) = run(&["mcp", "--definitely-not-a-flag"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("probeterm mcp: error:"), "{err}");
}
