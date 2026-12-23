use super::*;
use crate::test_support::test_dir;
use serde_json::json;

fn ts(s: &str) -> chrono::NaiveDateTime {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.3f").unwrap()
}

fn record(store: &CaptureStore, chunks: &[&[u8]]) -> Capture {
    let mut writer = store
        .begin(CaptureOptions {
            source: CaptureSource::live("/dev/ttyUSB0", Some(115200)),
            ..CaptureOptions::default()
        })
        .unwrap();
    for chunk in chunks {
        writer.write(chunk).unwrap();
    }
    writer.finish(FinishOptions::default()).unwrap()
}

fn texts(lines: &[RawLine]) -> Vec<String> {
    lines.iter().map(|l| l.text.clone()).collect()
}

// ── Line assembly (ported from test_collector.py) ─────────────────────────

#[test]
fn lines_are_reassembled_across_chunk_boundaries() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let capture = record(&store, &[b"fir", b"st li", b"ne\nsec", b"ond line\n"]);
    assert_eq!(
        texts(&capture.read_lines().unwrap()),
        ["first line", "second line"]
    );
}

#[test]
fn a_partial_final_line_is_kept() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let capture = record(&store, &[b"complete\n", b"cut off here"]);
    assert_eq!(
        texts(&capture.read_lines().unwrap()),
        ["complete", "cut off here"]
    );
}

#[test]
fn lines_are_numbered_from_one_with_byte_counts() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let lines = record(&store, &[b"alpha\nbeta\n"]).read_lines().unwrap();
    assert_eq!(lines.iter().map(|l| l.line_no).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(
        lines.iter().map(|l| l.raw_bytes).collect::<Vec<_>>(),
        [5, 4]
    );
    assert!(lines.iter().all(|l| l.timestamp_parsed().is_some()));
}

#[test]
fn carriage_returns_are_trimmed_from_line_text() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let capture = record(&store, &[b"crlf line\r", b"\n"]);
    assert_eq!(texts(&capture.read_lines().unwrap()), ["crlf line"]);
}

#[test]
fn streaming_split_matches_decode_raw_for_any_chunking() {
    let samples: &[&[u8]] = &[
        b"",
        b"\n",
        b"\r\n",
        b"a\n\n",
        b"a\n\r",
        b"a\r\nb\rc\n",
        b"\xff\xfeok\n\xe4\xb8",
        b"no newline",
        b"x\n\n\ny",
    ];
    for sample in samples {
        let expected: Vec<(String, u64)> = decode_raw(sample)
            .into_iter()
            .map(|l| (l.text, l.raw_bytes))
            .collect();
        for size in 1..=sample.len().max(1) {
            let mut splitter = LineSplitter::unbounded();
            let mut got: Vec<(String, u64)> = Vec::new();
            let mut emit = |b: &[u8]| -> Result<()> {
                got.push((decode_lossy(b).0, b.len() as u64));
                Ok(())
            };
            for chunk in sample.chunks(size) {
                splitter.push(chunk, &mut emit).unwrap();
            }
            splitter.finish(&mut emit).unwrap();
            assert_eq!(got, expected, "{sample:?} in chunks of {size}");
        }
    }
}

#[test]
fn an_oversized_line_is_split_to_bound_memory() {
    let mut splitter = LineSplitter::new(4);
    let mut got = Vec::new();
    let mut emit = |b: &[u8]| -> Result<()> {
        got.push(b.to_vec());
        Ok(())
    };
    splitter.push(b"abcdefghij", &mut emit).unwrap();
    assert!(splitter.pending_len() <= 4);
    splitter.push(b"k\n", &mut emit).unwrap();
    splitter.finish(&mut emit).unwrap();
    assert_eq!(got, [b"abcd".to_vec(), b"efgh".to_vec(), b"ijk".to_vec()]);
}

// ── Writer ────────────────────────────────────────────────────────────────

#[test]
fn writer_meta_matches_the_bytes() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let mut writer = store
        .begin(CaptureOptions {
            capture_id: Some("live-1".into()),
            source: CaptureSource {
                session_id: Some("s1".into()),
                holder: Some("agent".into()),
                ..CaptureSource::live("COM3", Some(921600))
            },
            started_at: Some(ts("2026-01-02T03:04:05.000")),
            ..CaptureOptions::default()
        })
        .unwrap();

    // Provisional meta exists from the start, and says it is incomplete.
    let provisional = store.get("live-1").unwrap();
    assert_eq!(provisional.provenance.stopped_by, "recording");
    assert!(provisional.provenance.truncated);

    writer
        .write_at(b"boot\r\nbad \xff byte\n", ts("2026-01-02T03:04:05.500"))
        .unwrap();
    writer.flush().unwrap();
    let mid = store.get("live-1").unwrap();
    assert_eq!(mid.provenance.raw_bytes, 17);
    assert_eq!(mid.provenance.lines_total, 2);
    assert_eq!(
        mid.provenance.raw_sha256,
        sha256_bytes(b"boot\r\nbad \xff byte\n")
    );

    writer
        .write_at(b"tail", ts("2026-01-02T03:04:06.000"))
        .unwrap();
    let capture = writer
        .finish(FinishOptions {
            stopped_by: "duration".into(),
            ended_at: Some(ts("2026-01-02T03:04:07.250")),
            ..FinishOptions::default()
        })
        .unwrap();

    let raw = b"boot\r\nbad \xff byte\ntail";
    assert_eq!(capture.read_raw().unwrap(), raw);
    let p = &store.get("live-1").unwrap().provenance;
    assert_eq!(p, &capture.provenance);
    assert_eq!(p.raw_sha256, sha256_bytes(raw));
    assert_eq!(p.raw_bytes, raw.len() as u64);
    assert_eq!(p.lines_total, 3);
    assert_eq!(p.stopped_by, "duration");
    assert!(!p.truncated);
    assert_eq!(p.started_at.as_deref(), Some("2026-01-02T03:04:05.000"));
    assert_eq!(p.ended_at.as_deref(), Some("2026-01-02T03:04:07.250"));
    assert_eq!(p.duration_s, 2.25);
    assert_eq!(p.decode.replacements, 1);
    assert_eq!(p.source.holder.as_deref(), Some("agent"));
    assert!(p.trust_warnings()[0].starts_with("1 byte(s) could not be decoded"));

    let lines = capture.read_lines().unwrap();
    assert_eq!(texts(&lines), ["boot", "bad \u{fffd} byte", "tail"]);
    assert_eq!(
        lines[0].timestamp.as_deref(),
        Some("2026-01-02T03:04:05.500")
    );
    assert_eq!(
        lines[2].timestamp.as_deref(),
        Some("2026-01-02T03:04:07.250")
    );
    let jsonl = std::fs::read_to_string(capture.lines_path()).unwrap();
    assert_eq!(
        jsonl.lines().next().unwrap(),
        r#"{"line": 1, "ts": "2026-01-02T03:04:05.500", "text": "boot", "raw_bytes": 4}"#
    );

    let info = capture.info();
    assert_eq!(info.session_id.as_deref(), Some("s1"));
    assert_eq!(info.raw_sha256.as_deref(), Some(p.raw_sha256.as_str()));
}

#[test]
fn a_dropped_writer_leaves_a_loadable_truncated_capture() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let mut writer = store
        .begin(CaptureOptions {
            capture_id: Some("crash".into()),
            ..CaptureOptions::default()
        })
        .unwrap();
    writer.write(b"one\ntwo").unwrap();
    drop(writer);
    let capture = store.get("crash").unwrap();
    assert_eq!(capture.read_raw().unwrap(), b"one\ntwo");
    assert_eq!(capture.provenance.raw_sha256, sha256_bytes(b"one\ntwo"));
    assert!(capture.provenance.truncated);
    assert!(capture
        .provenance
        .trust_warnings()
        .iter()
        .any(|w| w.contains("stopped early")));
}

#[test]
fn abort_removes_the_capture() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let writer = store.begin(CaptureOptions::default()).unwrap();
    let directory = writer.directory().to_path_buf();
    writer.abort();
    assert!(!directory.exists());
}

// ── Store / import ────────────────────────────────────────────────────────

#[test]
fn import_is_content_addressed_and_reused() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path().join("store"));
    let log = dir.path().join("boot.log");
    std::fs::write(&log, b"line one\r\nline two\n\nlast").unwrap();

    let first = store.import_file(&log, None, None).unwrap();
    let digest = sha256_file(&log).unwrap();
    assert_eq!(first.capture_id, format!("imp-{}", &digest[..16]));
    assert_eq!(first.provenance.raw_sha256, digest);
    assert_eq!(first.provenance.source.kind.as_deref(), Some("file"));
    assert!(first
        .provenance
        .source
        .original_path
        .as_deref()
        .unwrap()
        .ends_with("boot.log"));
    assert_eq!(first.provenance.started_at, first.provenance.ended_at);
    assert_eq!(first.provenance.stopped_by, "eof");
    assert!(first.provenance.timeline.is_empty());
    let lines = first.read_lines().unwrap();
    assert_eq!(texts(&lines), ["line one", "line two", "", "last"]);
    assert!(lines.iter().all(|l| l.timestamp.is_none()));
    assert_eq!(
        lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>(),
        texts(&decode_raw(&std::fs::read(&log).unwrap()))
    );

    // Re-import resolves to the same capture without rewriting it.
    let meta_mtime = std::fs::metadata(first.meta_path())
        .unwrap()
        .modified()
        .unwrap();
    let again = store.import_file(&log, None, None).unwrap();
    assert_eq!(again.capture_id, first.capture_id);
    assert_eq!(
        std::fs::metadata(again.meta_path())
            .unwrap()
            .modified()
            .unwrap(),
        meta_mtime
    );
    assert_eq!(store.list_captures(20).len(), 1);

    // resolve() accepts both an id and a path.
    assert_eq!(
        store.resolve(&first.capture_id).unwrap().capture_id,
        first.capture_id
    );
    assert_eq!(
        store.resolve(log.to_str().unwrap()).unwrap().capture_id,
        first.capture_id
    );
    assert_eq!(store.resolve("  ").unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(store.resolve("nope").unwrap_err().code, ErrorCode::NotFound);
    assert!(store.get("../store").is_none());
}

#[test]
fn missing_lines_cache_is_rebuilt_from_raw() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let capture = store
        .create(b"a\nb\n", &decode_raw(b"a\nb\n"), CreateOptions::default())
        .unwrap();
    std::fs::remove_file(capture.lines_path()).unwrap();
    assert_eq!(texts(&store.read_lines(&capture).unwrap()), ["a", "b"]);
    assert!(capture.lines_path().exists());
    let cached = store.read_lines(&capture).unwrap();
    assert!(Arc::ptr_eq(&cached, &store.read_lines(&capture).unwrap()));
}

#[test]
fn create_from_lines_joins_text_and_lists_newest_first() {
    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let lines = decode_raw(b"x\ny");
    let older = store
        .create_from_lines(
            &lines,
            None,
            CreateOptions {
                capture_id: Some("older".into()),
                started_at: Some(ts("2026-01-01T00:00:00.000")),
                ended_at: Some(ts("2026-01-01T00:00:01.500")),
                ..CreateOptions::default()
            },
        )
        .unwrap();
    assert_eq!(older.read_raw().unwrap(), b"x\ny\n");
    assert_eq!(older.provenance.duration_s, 1.5);
    store
        .create_from_lines(
            &lines,
            Some(b"x\r\ny"),
            CreateOptions {
                capture_id: Some("newer".into()),
                started_at: Some(ts("2026-02-01T00:00:00.000")),
                ..CreateOptions::default()
            },
        )
        .unwrap();
    let ids: Vec<String> = store
        .list_captures(20)
        .into_iter()
        .map(|c| c.capture_id)
        .collect();
    assert_eq!(ids, ["newer", "older"]);
    assert_eq!(store.list_captures(0).len(), 1);
}

#[test]
fn bundle_export_import_round_trip_and_dedupe() {
    let dir = test_dir();
    let a = CaptureStore::new(dir.path().join("a"));
    let b = CaptureStore::new(dir.path().join("b"));
    let capture = record(&a, &[b"hello\nworld\n"]);
    let bundle = capture.export_bundle(&dir.path().join("out")).unwrap();

    let imported = b.import_bundle(&bundle).unwrap();
    assert_eq!(imported.capture_id, capture.capture_id);
    assert_eq!(
        imported.provenance.raw_sha256,
        capture.provenance.raw_sha256
    );
    assert!(imported.provenance.raw_path.starts_with(
        &*dir
            .path()
            .join("b")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
    ));
    assert_eq!(
        imported.read_lines().unwrap(),
        capture.read_lines().unwrap()
    );
    // Same bytes again: reused.
    assert_eq!(
        b.import_bundle(&bundle).unwrap().directory,
        imported.directory
    );

    // Tampered bytes are refused.
    std::fs::write(bundle.join(RAW_NAME), b"tampered").unwrap();
    assert_eq!(
        b.import_bundle(&bundle).unwrap_err().code,
        ErrorCode::BadRequest
    );

    let raw_copy = dir.path().join("raw-copy.bin");
    assert_eq!(capture.export_raw(&raw_copy).unwrap(), 12);
}

/// A capture written by the Python `CaptureStore` (fixture generated with
/// `tests/fixtures/gen_python_capture.py`) loads and re-imports unchanged.
#[test]
fn python_capture_bundle_imports() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python_capture");
    let id = std::fs::read_to_string(fixture.join("capture_id.txt")).unwrap();
    let source = CaptureStore::new(&fixture);
    let capture = source.get(id.trim()).unwrap();
    assert_eq!(capture.provenance.source.kind.as_deref(), Some("live"));
    assert_eq!(capture.provenance.source.holder.as_deref(), Some("agent"));
    assert_eq!(capture.provenance.schema_version, 2);
    let lines = capture.read_lines().unwrap();
    assert_eq!(
        texts(&lines),
        ["boot ok", "AT+CSQ", "+CSQ: 23,99", "", "OK"]
    );
    assert!(lines[0].timestamp_parsed().is_some());

    let dir = test_dir();
    let store = CaptureStore::new(dir.path());
    let imported = store.import_bundle(&capture.directory).unwrap();
    assert_eq!(
        imported.provenance.raw_sha256,
        capture.provenance.raw_sha256
    );
    assert_eq!(imported.provenance.lines_total, 5);
    assert_eq!(imported.read_lines().unwrap(), lines);
    // The python raw bytes imported as a plain log give the same lines.
    let as_file = store.import_file(&capture.raw_path(), None, None).unwrap();
    assert_eq!(texts(&as_file.read_lines().unwrap()), texts(&lines));
    assert_eq!(
        capture.provenance.to_dict(true)["trust_warnings"],
        json!(capture.provenance.trust_warnings())
    );

    // Writing the same capture from Rust produces byte-identical files.
    let start = ts("2026-01-02T03:04:05.000");
    let raw = capture.read_raw().unwrap();
    let rust_lines: Vec<RawLine> = decode_raw(&raw)
        .into_iter()
        .enumerate()
        .map(|(i, l)| RawLine {
            timestamp: Some(crate::provenance::iso_ms(
                &(start + chrono::Duration::milliseconds(250 * i as i64)),
            )),
            ..l
        })
        .collect();
    let other = test_dir();
    let rust = CaptureStore::new(other.path())
        .create_from_lines(
            &rust_lines,
            Some(&raw),
            CreateOptions {
                capture_id: Some(capture.capture_id.clone()),
                source: CaptureSource {
                    session_id: Some("s-42".into()),
                    holder: Some("agent".into()),
                    ..CaptureSource::live("/dev/ttyUSB0", Some(115200))
                },
                started_at: Some(start),
                ended_at: Some(start + chrono::Duration::seconds(2)),
                stopped_by: "duration".into(),
                ..CreateOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        std::fs::read(rust.lines_path()).unwrap(),
        std::fs::read(capture.lines_path()).unwrap()
    );
    let python_meta = std::fs::read_to_string(capture.meta_path()).unwrap();
    let rust_meta = std::fs::read_to_string(rust.meta_path())
        .unwrap()
        .replace(&rust.provenance.raw_path, &capture.provenance.raw_path);
    assert_eq!(rust_meta, python_meta);
}

// ── app-server.js save helpers ────────────────────────────────────────────

#[test]
fn file_name_helpers_match_app_server() {
    assert_eq!(sanitize_file_token("a/b\\c d__.log"), "a-b-c-d__.log");
    assert_eq!(sanitize_file_token("--.x.--"), "x");
    assert_eq!(sanitize_file_token("串口😀1"), "1");
    assert_eq!(ensure_log_file_name("my capture.txt"), "my-capture.log");
    assert_eq!(ensure_log_file_name("  .hidden "), "serial.log");
    assert_eq!(ensure_log_file_name("a.b.c"), "a.b.log");
    assert_eq!(sanitize_context_kind(" Sess#1 "), "sess1");
    assert_eq!(sanitize_context_kind(""), "unknown");
    let at = ts("2026-03-04T05:06:07.000");
    assert_eq!(format_file_timestamp(&at), "20260304-050607");
    assert_eq!(
        default_export_log_file_name_at("/dev/ttyUSB0", &at),
        "ttyUSB0-20260304-050607.log"
    );
    assert_eq!(
        default_export_log_file_name_at("", &at),
        "serial-20260304-050607.log"
    );
    assert_eq!(count_lines(""), 0);
    assert_eq!(count_lines("a\r\nb\rc\n"), 4);
}

#[test]
fn export_and_save_write_files() {
    let dir = test_dir();
    let data = dir.path().join("data");
    let out = export_log_to_path(
        &json!({ "content": "a\nb", "outputDir": dir.path().join("exp").to_str().unwrap(), "fileName": "boot.txt" }),
        &data,
    )
    .unwrap();
    assert_eq!(out["fileName"], "boot.log");
    assert_eq!(out["bytes"], 3);
    assert_eq!(out["lineCount"], 2);
    let again = export_log_to_path(
        &json!({ "content": "x", "outputDir": dir.path().join("exp").to_str().unwrap(), "fileName": "boot" }),
        &data,
    )
    .unwrap();
    assert_eq!(again["fileName"], "boot-1.log");

    let default = resolve_export_log_output_path(&json!({ "port": "COM3" }), &data);
    assert!(default.starts_with(data.join("exports")));
    assert!(default
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("COM3-"));

    let saved = save_session_capture("S-1", "x\ny\n", None, &data).unwrap();
    let path = PathBuf::from(saved["outputPath"].as_str().unwrap());
    assert!(path.starts_with(data.join("captures")));
    assert!(path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("capture_s-1_"));
    assert_eq!(saved["lineCount"], 3);

    let port_saved =
        save_session_capture_for_port("S-2", Some("/dev/ttyUSB0"), "x", None, &data).unwrap();
    let port_path = PathBuf::from(port_saved["outputPath"].as_str().unwrap());
    assert!(port_path.starts_with(data.join("captures")));
    assert!(port_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("ttyUSB0-"));

    let file = dir.path().join("nested").join("f.log");
    let r = save_log_file(&json!({ "filePath": file.to_str().unwrap(), "content": "é" })).unwrap();
    assert_eq!(r["bytes"], 2);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "é");
    assert!(save_log_file(&json!({ "filePath": "  " })).is_err());
}

#[test]
fn unique_paths_follow_node_path_parse() {
    let dir = test_dir();
    let target = dir.path().join(".bashrc");
    std::fs::write(&target, "").unwrap();
    assert_eq!(
        ensure_unique_output_path(&target),
        dir.path().join(".bashrc-1")
    );
    let target = dir.path().join("a.tar.gz");
    std::fs::write(&target, "").unwrap();
    std::fs::write(dir.path().join("a.tar-1.gz"), "").unwrap();
    assert_eq!(
        ensure_unique_output_path(&target),
        dir.path().join("a.tar-2.gz")
    );
}
