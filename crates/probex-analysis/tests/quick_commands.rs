//! Port of tests/test_quick_commands.py.

use probex_analysis::quick_commands::{default_quick_commands, load_quick_commands, QuickCommands};

fn load(name: &str, content: &str) -> Result<QuickCommands, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    load_quick_commands(Some(&path)).map_err(|e| e.0)
}

fn pairs(commands: &QuickCommands) -> Vec<(&str, &str)> {
    commands
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

#[test]
fn load_plain_commands() {
    let commands = load("quick.txt", "# common AT\ncsq=AT+CSQ\nreg=AT+CREG?\n").unwrap();
    assert_eq!(
        pairs(&commands),
        vec![("csq", "AT+CSQ"), ("reg", "AT+CREG?")]
    );
}

#[test]
fn rejects_invalid_line_and_missing_file() {
    assert!(load("quick.txt", "AT+CSQ\n").is_err());
    let dir = tempfile::tempdir().unwrap();
    let err = load_quick_commands(Some(&dir.path().join("missing.txt"))).unwrap_err();
    assert!(err.0.contains("not found"));
    assert!(load_quick_commands(None).unwrap().is_empty());
}

#[test]
fn markdown_list_items() {
    let commands = load(
        "quick-at.md",
        "# Quick AT Commands\n\n## Basic\n\n- ati=ATI\n- csq=AT+CSQ\n\n## Network\n\n* creg=AT+CREG?\n+ imei=AT+CGSN\n1. cpin=AT+CPIN?\n",
    )
    .unwrap();
    assert_eq!(
        pairs(&commands),
        vec![
            ("ati", "ATI"),
            ("csq", "AT+CSQ"),
            ("creg", "AT+CREG?"),
            ("imei", "AT+CGSN"),
            ("cpin", "AT+CPIN?")
        ]
    );
}

#[test]
fn markdown_code_fence() {
    let commands = load(
        "quick-at.md",
        "# Quick AT Commands\n\nSome documentation about these commands.\n\n```text\ncsq=AT+CSQ\n\nreg=AT+CREG?\n```\n",
    )
    .unwrap();
    assert_eq!(
        pairs(&commands),
        vec![("csq", "AT+CSQ"), ("reg", "AT+CREG?")]
    );
}

#[test]
fn markdown_ignores_shell_examples_prose_and_comments() {
    let commands = load(
        "quick-at.md",
        "# Quick AT Commands\n\nLoad the file and send a command:\n\n```bash\nprobex monitor COM3 --quick-file quick-at.md --baudrate=115200\n```\n\nCommands:\n\n```text\ncsq=AT+CSQ\n```\n",
    )
    .unwrap();
    assert_eq!(pairs(&commands), vec![("csq", "AT+CSQ")]);
    let commands = load(
        "quick-at.md",
        "# Quick AT Commands\n\nSend csq=AT+CSQ to query signal strength.\n\n<!-- cpin=AT+CPIN? is disabled for now -->\n\n- csq=AT+CSQ\n",
    )
    .unwrap();
    assert_eq!(pairs(&commands), vec![("csq", "AT+CSQ")]);
}

#[test]
fn markdown_skips_malformed_list_item() {
    let commands = load(
        "quick-at.md",
        "## 用法\n\n- 直接点击侧边栏发送\n- AT+CSQ\n\n## Basic\n\n- csq=AT+CSQ\n",
    )
    .unwrap();
    assert_eq!(pairs(&commands), vec![("csq", "AT+CSQ")]);
}

#[test]
fn markdown_falls_back_to_plain_format() {
    let commands = load("quick-at.md", "# Basic\ncsq=AT+CSQ\nreg=AT+CREG?\n").unwrap();
    assert_eq!(
        pairs(&commands),
        vec![("csq", "AT+CSQ"), ("reg", "AT+CREG?")]
    );
}

#[test]
fn bundled_default_preset_loads() {
    let commands = default_quick_commands();
    assert_eq!(commands.get("csq").map(String::as_str), Some("AT+CSQ"));
    assert_eq!(
        commands.get("qcfg?").map(String::as_str),
        Some("AT+QCFG=\"usbcfg\"")
    );
}
