//! Capture bundles: raw bytes on disk plus the metadata needed to trust them.
//!
//! Port of `src/capture_store.py`, same on-disk layout:
//!
//! ```text
//! <root>/<capture_id>/raw.bin      the bytes exactly as they arrived (ground truth)
//! <root>/<capture_id>/lines.jsonl  {"line": n, "ts": ..., "text": ..., "raw_bytes": n} per line
//! <root>/<capture_id>/meta.json    the Provenance record
//! ```
//!
//! [`CaptureWriter`] records a long-running stream with bounded memory: raw
//! bytes are appended as they arrive, lines are split incrementally, sha256
//! is computed on the fly, buffers are flushed periodically together with a
//! provisional `meta.json` (so a crash still leaves a loadable, clearly
//! truncated capture), and [`CaptureWriter::finish`] writes the final meta.
//! File imports stream through the same writer and are content-addressed
//! (`imp-<sha256[:16]>`), so re-importing the same bytes is free.

mod save;
mod writer;

pub use save::*;
pub use writer::{CaptureOptions, CaptureWriter, FinishOptions, LineSplitter};

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use probex_domain::{CaptureInfo, ErrorCode, ProbeXError, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::paths::AppPaths;
use crate::provenance::{iso_ms, parse_iso, CaptureSource, DecodeStats, Gap, Provenance};

pub const META_NAME: &str = "meta.json";
pub const RAW_NAME: &str = "raw.bin";
pub const LINES_NAME: &str = "lines.jsonl";
pub const IMPORT_ID_PREFIX: &str = "imp-";
const HASH_PREFIX_CHARS: usize = 16;
const HASH_CHUNK: usize = 1 << 20;
const LINES_CACHE_LIMIT: usize = 4;

/// One decoded log line as stored on disk, before normalization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLine {
    pub line_no: u64,
    pub text: String,
    /// Host time the line completed, ISO-8601 as Python wrote it.
    pub timestamp: Option<String>,
    /// Bytes of the line itself, excluding the terminator.
    pub raw_bytes: u64,
}

impl RawLine {
    pub fn timestamp_parsed(&self) -> Option<chrono::NaiveDateTime> {
        self.timestamp.as_deref().and_then(parse_iso)
    }

    /// One `lines.jsonl` record, formatted like Python's `json.dumps`.
    pub fn to_jsonl(&self) -> String {
        let ts = match &self.timestamp {
            Some(ts) => serde_json::to_string(ts).unwrap_or_else(|_| "null".into()),
            None => "null".into(),
        };
        let text = serde_json::to_string(&self.text).unwrap_or_else(|_| "\"\"".into());
        format!(
            "{{\"line\": {}, \"ts\": {ts}, \"text\": {text}, \"raw_bytes\": {}}}",
            self.line_no, self.raw_bytes
        )
    }
}

/// Lossy UTF-8 decode that also counts how many invalid sequences were replaced.
pub fn decode_lossy(bytes: &[u8]) -> (String, u64) {
    let mut text = String::with_capacity(bytes.len());
    let mut replaced = 0;
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
            replaced += 1;
        }
    }
    (text, replaced)
}

/// Split raw bytes into lines: `\n` separates, one trailing `\r` is dropped,
/// and the empty piece after a final newline is not a line. Identical to the
/// Python `decode_raw`.
pub fn decode_raw(raw: &[u8]) -> Vec<RawLine> {
    let mut lines: Vec<RawLine> = raw
        .split(|b| *b == b'\n')
        .enumerate()
        .map(|(i, chunk)| {
            let body = chunk.strip_suffix(b"\r").unwrap_or(chunk);
            RawLine {
                line_no: i as u64 + 1,
                text: decode_lossy(body).0,
                timestamp: None,
                raw_bytes: body.len() as u64,
            }
        })
        .collect();
    if lines
        .last()
        .is_some_and(|l| l.raw_bytes == 0 && l.text.is_empty())
    {
        lines.pop();
    }
    lines
}

pub fn sha256_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn read_jsonl(path: &Path) -> Result<Vec<RawLine>> {
    let reader = BufReader::new(fs::File::open(path)?);
    let mut lines = Vec::new();
    for (index, line) in reader.split(b'\n').enumerate() {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let int = |key: &str, default: u64| match payload.get(key) {
            Some(Value::Number(n)) => n
                .as_u64()
                .or_else(|| n.as_f64().map(|f| f as u64))
                .unwrap_or(default),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
            _ => default,
        };
        lines.push(RawLine {
            line_no: int("line", index as u64 + 1),
            text: match payload.get("text") {
                Some(Value::String(s)) => s.clone(),
                None => String::new(),
                Some(other) => other.to_string(),
            },
            timestamp: payload
                .get("ts")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from),
            raw_bytes: int("raw_bytes", 0),
        });
    }
    Ok(lines)
}

fn not_found(message: impl Into<String>) -> ProbeXError {
    ProbeXError::new(ErrorCode::NotFound, message)
}

/// A capture id must name a single directory under the root.
fn valid_capture_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', '\0'])
        && !(cfg!(windows) && id.contains(':'))
}

fn absolute(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| crate::fsutil::resolve_path(path))
        .to_string_lossy()
        .into_owned()
}

/// A capture bundle on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub capture_id: String,
    pub directory: PathBuf,
    pub provenance: Provenance,
}

impl Capture {
    pub fn raw_path(&self) -> PathBuf {
        self.directory.join(RAW_NAME)
    }

    pub fn lines_path(&self) -> PathBuf {
        self.directory.join(LINES_NAME)
    }

    pub fn meta_path(&self) -> PathBuf {
        self.directory.join(META_NAME)
    }

    /// The whole raw stream. Prefer [`Capture::open_raw`] for big captures.
    pub fn read_raw(&self) -> Result<Vec<u8>> {
        match fs::read(self.raw_path()) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn open_raw(&self) -> Result<fs::File> {
        Ok(fs::File::open(self.raw_path())?)
    }

    /// Decoded lines, rebuilding `lines.jsonl` from `raw.bin` (streamed) if absent.
    pub fn read_lines(&self) -> Result<Vec<RawLine>> {
        if !self.lines_path().exists() {
            self.rebuild_lines()?;
        }
        read_jsonl(&self.lines_path())
    }

    /// Regenerate `lines.jsonl` from `raw.bin` without loading it whole.
    pub fn rebuild_lines(&self) -> Result<u64> {
        let mut out = BufWriter::new(fs::File::create(self.lines_path())?);
        let mut splitter = LineSplitter::unbounded();
        let mut line_no = 0u64;
        let mut emit = |body: &[u8]| -> Result<()> {
            line_no += 1;
            let line = RawLine {
                line_no,
                text: decode_lossy(body).0,
                timestamp: None,
                raw_bytes: body.len() as u64,
            };
            writeln!(out, "{}", line.to_jsonl())?;
            Ok(())
        };
        if let Ok(mut raw) = self.open_raw() {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = raw.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                splitter.push(&buf[..n], &mut emit)?;
            }
        }
        splitter.finish(&mut emit)?;
        out.flush()?;
        Ok(line_no)
    }

    pub fn write_lines(&self, lines: &[RawLine]) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let mut out = BufWriter::new(fs::File::create(self.lines_path())?);
        for line in lines {
            writeln!(out, "{}", line.to_jsonl())?;
        }
        out.flush()?;
        Ok(())
    }

    /// Write `meta.json` (indent 2, like Python).
    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let text = serde_json::to_string_pretty(&self.provenance.to_dict(true))?;
        crate::fsutil::write_atomic(&self.meta_path(), text.as_bytes())
    }

    pub fn delete(&self) {
        let _ = fs::remove_dir_all(&self.directory);
    }

    pub fn to_dict(&self) -> Value {
        serde_json::json!({
            "capture_id": self.capture_id,
            "directory": self.directory.to_string_lossy(),
            "provenance": self.provenance.to_dict(true),
        })
    }

    pub fn info(&self) -> CaptureInfo {
        CaptureInfo {
            capture_id: self.capture_id.clone(),
            session_id: self.provenance.source.session_id.clone(),
            raw_path: self.raw_path().to_string_lossy().into_owned(),
            raw_sha256: Some(self.provenance.raw_sha256.clone()).filter(|s| !s.is_empty()),
            line_index_path: Some(self.lines_path().to_string_lossy().into_owned()),
            metadata: self.provenance.to_dict(false),
            trust_warnings: self.provenance.trust_warnings(),
        }
    }

    /// Copy the raw bytes to `destination`. Returns the byte count.
    pub fn export_raw(&self, destination: &Path) -> Result<u64> {
        if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        Ok(fs::copy(self.raw_path(), destination)?)
    }

    /// Copy the bundle to `<dest_parent>/<capture_id>/` for transfer to
    /// another machine; [`CaptureStore::import_bundle`] reads it back.
    pub fn export_bundle(&self, dest_parent: &Path) -> Result<PathBuf> {
        let target = dest_parent.join(&self.capture_id);
        fs::create_dir_all(&target)?;
        fs::copy(self.raw_path(), target.join(RAW_NAME))?;
        if !self.lines_path().exists() {
            self.rebuild_lines()?;
        }
        fs::copy(self.lines_path(), target.join(LINES_NAME))?;
        fs::copy(self.meta_path(), target.join(META_NAME))?;
        Ok(target)
    }
}

/// Options for [`CaptureStore::create`] (the Python `create` keywords).
#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub source: CaptureSource,
    pub started_at: Option<chrono::NaiveDateTime>,
    pub ended_at: Option<chrono::NaiveDateTime>,
    pub stopped_by: String,
    pub truncated: bool,
    pub error: Option<String>,
    pub decode: Option<DecodeStats>,
    pub gaps: Vec<Gap>,
    pub timeline: Map<String, Value>,
    pub capture_id: Option<String>,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            source: CaptureSource::file(),
            started_at: None,
            ended_at: None,
            stopped_by: "eof".into(),
            truncated: false,
            error: None,
            decode: None,
            gaps: Vec::new(),
            timeline: Map::new(),
            capture_id: None,
        }
    }
}

type LinesCacheEntry = (String, Option<SystemTime>, Arc<Vec<RawLine>>);

/// Read/write access to capture bundles under a root directory.
#[derive(Debug)]
pub struct CaptureStore {
    root: PathBuf,
    lines_cache: Mutex<VecDeque<LinesCacheEntry>>,
}

impl CaptureStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lines_cache: Mutex::new(VecDeque::new()),
        }
    }

    /// `capture_root()`: `PROBEX_CAPTURE_DIR`, else `<output>/captures`.
    pub fn for_paths(paths: &AppPaths) -> Self {
        Self::new(paths.capture_dir.clone())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Start recording a stream. See [`CaptureWriter`].
    pub fn begin(&self, options: CaptureOptions) -> Result<CaptureWriter> {
        let capture_id = options
            .capture_id
            .clone()
            .unwrap_or_else(crate::provenance::new_capture_id);
        if !valid_capture_id(&capture_id) {
            return Err(ProbeXError::bad_request(format!(
                "Invalid capture id: {capture_id}"
            )));
        }
        CaptureWriter::create(self.root.join(&capture_id), capture_id, options)
    }

    /// Persist a capture from bytes and already-decoded lines.
    pub fn create(&self, raw: &[u8], lines: &[RawLine], options: CreateOptions) -> Result<Capture> {
        let capture_id = options
            .capture_id
            .clone()
            .unwrap_or_else(crate::provenance::new_capture_id);
        if !valid_capture_id(&capture_id) {
            return Err(ProbeXError::bad_request(format!(
                "Invalid capture id: {capture_id}"
            )));
        }
        let directory = self.root.join(&capture_id);
        fs::create_dir_all(&directory)?;
        let raw_path = directory.join(RAW_NAME);
        fs::write(&raw_path, raw)?;
        let duration_s = match (options.started_at, options.ended_at) {
            (Some(s), Some(e)) => ((e - s).num_microseconds().unwrap_or(0) as f64 / 1e6).max(0.0),
            _ => 0.0,
        };
        let provenance = Provenance {
            capture_id: capture_id.clone(),
            source: options.source,
            started_at: options.started_at.as_ref().map(iso_ms),
            ended_at: options.ended_at.as_ref().map(iso_ms),
            duration_s,
            raw_path: absolute(&raw_path),
            raw_bytes: raw.len() as u64,
            raw_sha256: sha256_bytes(raw),
            lines_total: lines.len() as u64,
            schema_version: crate::provenance::SCHEMA_VERSION,
            truncated: options.truncated,
            stopped_by: options.stopped_by,
            gaps: options.gaps,
            decode: options.decode.unwrap_or_default(),
            timeline: options.timeline,
            error: options.error,
        };
        let capture = Capture {
            capture_id,
            directory,
            provenance,
        };
        capture.write_lines(lines)?;
        capture.save()?;
        Ok(capture)
    }

    /// Create a capture from live records; `raw` defaults to the lines joined
    /// with `\n`.
    pub fn create_from_lines(
        &self,
        lines: &[RawLine],
        raw: Option<&[u8]>,
        options: CreateOptions,
    ) -> Result<Capture> {
        match raw {
            Some(raw) => self.create(raw, lines, options),
            None => {
                let mut joined = Vec::new();
                for line in lines {
                    joined.extend_from_slice(line.text.as_bytes());
                    joined.push(b'\n');
                }
                self.create(&joined, lines, options)
            }
        }
    }

    /// Import a log file, reusing a previous import of identical bytes.
    pub fn import_file(
        &self,
        path: &Path,
        source: Option<CaptureSource>,
        capture_id: Option<&str>,
    ) -> Result<Capture> {
        if !path.exists() {
            return Err(not_found(format!("Log file not found: {}", path.display())));
        }
        let digest = sha256_file(path)?;
        let resolved_id = capture_id
            .map(String::from)
            .unwrap_or_else(|| format!("{IMPORT_ID_PREFIX}{}", &digest[..HASH_PREFIX_CHARS]));
        if let Some(existing) = self.get(&resolved_id) {
            return Ok(existing);
        }
        let mut source = source.unwrap_or_else(CaptureSource::file);
        source.original_path = Some(absolute(path));
        let mtime = fs::metadata(path)?
            .modified()
            .ok()
            .map(|t| chrono::DateTime::<chrono::Local>::from(t).naive_local());
        let mut writer = self.begin(CaptureOptions {
            capture_id: Some(resolved_id),
            source,
            started_at: mtime,
            timestamps: false,
            max_line_bytes: usize::MAX,
            ..CaptureOptions::default()
        })?;
        let mut file = fs::File::open(path)?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write(&buf[..n])?;
        }
        writer.finish(FinishOptions {
            stopped_by: "eof".into(),
            ended_at: mtime,
            ..FinishOptions::default()
        })
    }

    /// Import a bundle directory written by [`Capture::export_bundle`] (or a
    /// capture directory copied from another machine, Python or Rust). The
    /// raw bytes must match the recorded sha256; an identical capture already
    /// in the store is reused.
    pub fn import_bundle(&self, bundle_dir: &Path) -> Result<Capture> {
        let meta_path = bundle_dir.join(META_NAME);
        let raw_path = bundle_dir.join(RAW_NAME);
        if !meta_path.is_file() || !raw_path.is_file() {
            return Err(not_found(format!(
                "Not a capture bundle (needs {META_NAME} and {RAW_NAME}): {}",
                bundle_dir.display()
            )));
        }
        let meta: Value = serde_json::from_slice(&fs::read(&meta_path)?)?;
        let mut provenance = Provenance::from_dict(&meta);
        let digest = sha256_file(&raw_path)?;
        if !provenance.raw_sha256.is_empty() && provenance.raw_sha256 != digest {
            return Err(ProbeXError::bad_request(format!(
                "{RAW_NAME} does not match the sha256 recorded in {META_NAME}; refusing to import a modified capture"
            )));
        }
        let capture_id = if provenance.capture_id.is_empty() {
            bundle_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            provenance.capture_id.clone()
        };
        if !valid_capture_id(&capture_id) {
            return Err(ProbeXError::bad_request(format!(
                "Invalid capture id: {capture_id}"
            )));
        }
        if let Some(existing) = self.get(&capture_id) {
            if existing.provenance.raw_sha256 == digest {
                return Ok(existing);
            }
            return Err(ProbeXError::new(
                ErrorCode::BadRequest,
                format!("A different capture with id {capture_id} already exists"),
            ));
        }
        let directory = self.root.join(&capture_id);
        fs::create_dir_all(&directory)?;
        let target_raw = directory.join(RAW_NAME);
        let raw_bytes = fs::copy(&raw_path, &target_raw)?;
        provenance.capture_id = capture_id.clone();
        provenance.raw_path = absolute(&target_raw);
        provenance.raw_bytes = raw_bytes;
        provenance.raw_sha256 = digest;
        let mut capture = Capture {
            capture_id,
            directory,
            provenance,
        };
        let lines = bundle_dir.join(LINES_NAME);
        if lines.is_file() {
            fs::copy(&lines, capture.lines_path())?;
        } else {
            capture.provenance.lines_total = capture.rebuild_lines()?;
        }
        capture.save()?;
        Ok(capture)
    }

    pub fn get(&self, capture_id: &str) -> Option<Capture> {
        if !valid_capture_id(capture_id) {
            return None;
        }
        let directory = self.root.join(capture_id);
        let bytes = fs::read(directory.join(META_NAME)).ok()?;
        let payload: Value = serde_json::from_slice(&bytes).ok()?;
        Some(Capture {
            capture_id: capture_id.to_string(),
            directory,
            provenance: Provenance::from_dict(&payload),
        })
    }

    /// Newest first (by `started_at`), at most `max(1, limit)`.
    pub fn list_captures(&self, limit: usize) -> Vec<Capture> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut captures: Vec<Capture> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| self.get(&e.file_name().to_string_lossy()))
            .collect();
        captures.sort_by(|a, b| {
            let key = |c: &Capture| c.provenance.started_at.clone().unwrap_or_default();
            key(b).cmp(&key(a))
        });
        captures.truncate(limit.max(1));
        captures
    }

    /// Resolve a capture id *or* a log file path (imported on demand).
    pub fn resolve(&self, reference: &str) -> Result<Capture> {
        let reference = reference.trim();
        if reference.is_empty() {
            return Err(not_found("Empty capture reference"));
        }
        if let Some(direct) = self.get(reference) {
            return Ok(direct);
        }
        let candidate = Path::new(reference);
        if candidate.is_file() {
            return self.import_file(candidate, None, None);
        }
        Err(not_found(format!(
            "No capture '{reference}' in {} and no such file. Use serial_capture to create one, or pass an existing log path.",
            self.root.display()
        )))
    }

    /// [`Capture::read_lines`] with a small in-process cache keyed by
    /// capture id and `lines.jsonl` mtime.
    pub fn read_lines(&self, capture: &Capture) -> Result<Arc<Vec<RawLine>>> {
        if !capture.lines_path().exists() {
            capture.rebuild_lines()?;
        }
        let stamp = fs::metadata(capture.lines_path())
            .and_then(|m| m.modified())
            .ok();
        let mut cache = self.lines_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, cached_stamp, lines)) =
            cache.iter().find(|(id, _, _)| *id == capture.capture_id)
        {
            if stamp.is_some() && *cached_stamp == stamp {
                return Ok(Arc::clone(lines));
            }
        }
        let lines = Arc::new(read_jsonl(&capture.lines_path())?);
        cache.retain(|(id, _, _)| *id != capture.capture_id);
        cache.push_back((capture.capture_id.clone(), stamp, Arc::clone(&lines)));
        while cache.len() > LINES_CACHE_LIMIT {
            cache.pop_front();
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests;
