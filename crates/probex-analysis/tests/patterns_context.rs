//! Port of tests/test_failure_patterns.py and tests/test_context_packer.py.

use probex_analysis::context::ContextPacker;
use probex_analysis::models::SessionMetadata;
use probex_analysis::patterns::{FailureMatcher, DEFAULT_PATTERNS, LIVE_FAILURE_PATTERNS};

#[test]
fn kernel_panic_is_detected() {
    let events =
        FailureMatcher::default().scan_lines(&["boot ok", "[10.123] Kernel panic - not syncing"]);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].pattern_id, "kernel_panic");
    assert_eq!(events[0].severity, "Critical");
    assert_eq!(events[0].timestamp.as_deref(), Some("10.123"));
}

#[test]
fn python_and_live_tables_differ_where_upstream_differs() {
    let find = |table: &[probex_analysis::patterns::FailurePattern], id: &str| {
        table.iter().find(|p| p.id == id).unwrap().clone()
    };
    let py_ftp = find(&DEFAULT_PATTERNS, "ftp_permission_denied");
    let js_ftp = find(&LIVE_FAILURE_PATTERNS, "ftp_permission_denied");
    assert!(!py_ftp.is_match("retry 550 times"));
    assert!(js_ftp.is_match("retry 550 times"));
    assert!(py_ftp.is_match("550 No such file"));
    let py_rdp = find(&DEFAULT_PATTERNS, "rdp_connection_failed");
    let js_rdp = find(&LIVE_FAILURE_PATTERNS, "rdp_connection_failed");
    assert!(py_rdp.is_match("password required"));
    assert!(!js_rdp.is_match("password required"));
}

#[test]
fn context_markdown_contains_failure_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("session.log");
    std::fs::write(&log_file, "boot ok\nKernel panic - not syncing\n").unwrap();
    let packer = ContextPacker::new(None, 1);
    let package = packer
        .build_from_log(
            &log_file,
            Some(SessionMetadata {
                module: Some("RG255AA".into()),
                sdk_version: Some("v2.1".into()),
                ..SessionMetadata::default()
            }),
        )
        .unwrap();
    let markdown = packer.to_markdown(&package);
    assert!(markdown.contains("RG255AA"));
    assert!(markdown.contains("Kernel Panic"));
    assert!(markdown.contains("Kernel panic - not syncing"));
}
