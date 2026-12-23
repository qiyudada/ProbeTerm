//! Port of tests/test_ai_export.py.

use probex_analysis::export::{build_ai_prompt_from_log, extract_tracking_meta, PromptOptions};
use probex_analysis::models::SessionMetadata;

#[test]
fn prompt_includes_metadata_and_failures() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("serial.log");
    std::fs::write(&log, "boot\nwatchdog reset\nAT timeout\n").unwrap();
    let options = PromptOptions {
        metadata: SessionMetadata {
            module: Some("RG255AA".into()),
            port: Some("COM132".into()),
            baudrate: Some(115200),
            ..SessionMetadata::default()
        },
        workspace_paths: vec![dir.path().to_path_buf()],
        ..PromptOptions::default()
    };
    let package = build_ai_prompt_from_log(&log, &options).unwrap();
    assert!(package.prompt.contains("Module Log Analysis Request"));
    assert!(package.prompt.contains("RG255AA"));
    assert!(package.prompt.contains("COM132 @ 115200"));
    assert!(package.prompt.contains(&dir.path().display().to_string()));
    assert!(package.prompt.contains("Reboot Loop"));
    assert!(package.prompt.contains("AT Timeout"));
    assert_eq!(package.events.len(), 2);
}

#[test]
fn prompt_truncates_large_logs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("large.log");
    std::fs::write(&log, "A".repeat(200)).unwrap();
    let options = PromptOptions {
        max_log_chars: 50,
        ..PromptOptions::default()
    };
    let package = build_ai_prompt_from_log(&log, &options).unwrap();
    assert!(package.truncated);
    assert!(package
        .prompt
        .contains("truncated to the last 50 characters"));
    assert!(package.prompt.contains(&"A".repeat(50)));
    assert!(!package.prompt.contains(&"A".repeat(51)));
}

#[test]
fn tracking_report_header_is_detected_but_fields_keep_upstream_defaults() {
    // The upstream field regexes are anchored at `**` while the report renders
    // `- **...`, so only the header is ever recognised.
    let meta =
        extract_tracking_meta("# Serial Log Tracking Report\n\n- **Keyword**: `ERR`\n").unwrap();
    assert_eq!(meta.keyword, "");
    let meta = extract_tracking_meta(
        "# Serial Log Tracking Report\n**Keyword**: `ERR`\n**Total hits**: 3\n",
    )
    .unwrap();
    assert_eq!(meta.keyword, "ERR");
    assert_eq!(meta.hit_count, 3);
    assert!(extract_tracking_meta("plain log").is_none());
}
