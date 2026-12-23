//! Incremental capture recording with bounded memory.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use probex_domain::Result;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{absolute, decode_lossy, Capture, RawLine, LINES_NAME, RAW_NAME};
use crate::provenance::{
    iso_ms, now_local, CaptureSource, DecodeStats, Gap, Provenance, SCHEMA_VERSION,
};

/// `stopped_by` of the provisional `meta.json` written while recording.
pub const STOPPED_BY_RECORDING: &str = "recording";

/// Splits a byte stream into lines exactly like `decode_raw` does on the
/// whole buffer, holding at most one partial line (capped at
/// `max_line_bytes`; a longer line is emitted in pieces).
#[derive(Debug)]
pub struct LineSplitter {
    pending: Vec<u8>,
    max_line_bytes: usize,
}

impl LineSplitter {
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            pending: Vec::new(),
            max_line_bytes: max_line_bytes.max(1),
        }
    }

    pub fn unbounded() -> Self {
        Self::new(usize::MAX)
    }

    /// Bytes of the current partial line.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Feed a chunk; `emit` receives each completed line body (no `\n`, one
    /// trailing `\r` removed).
    pub fn push(&mut self, chunk: &[u8], emit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let mut start = 0;
        while let Some(offset) = chunk[start..].iter().position(|b| *b == b'\n') {
            let end = start + offset;
            if self.pending.is_empty() {
                emit(strip_cr(&chunk[start..end]))?;
            } else {
                self.pending.extend_from_slice(&chunk[start..end]);
                let line = std::mem::take(&mut self.pending);
                emit(strip_cr(&line))?;
            }
            start = end + 1;
        }
        self.pending.extend_from_slice(&chunk[start..]);
        while self.pending.len() > self.max_line_bytes {
            let rest = self.pending.split_off(self.max_line_bytes);
            let line = std::mem::replace(&mut self.pending, rest);
            emit(&line)?;
        }
        Ok(())
    }

    /// Flush a final partial line. A lone `\r` is not a line.
    pub fn finish(&mut self, emit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let line = std::mem::take(&mut self.pending);
        let body = strip_cr(&line);
        if !body.is_empty() {
            emit(body)?;
        }
        Ok(())
    }
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// How a [`CaptureWriter`] records.
#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub capture_id: Option<String>,
    pub source: CaptureSource,
    /// Defaults to now.
    pub started_at: Option<chrono::NaiveDateTime>,
    /// Stamp each line with the host time it completed (live captures).
    pub timestamps: bool,
    /// Flush buffers and the provisional meta at least this often...
    pub flush_interval: Duration,
    /// ...or after this many new raw bytes.
    pub flush_bytes: usize,
    /// Longest partial line held in memory before it is split.
    pub max_line_bytes: usize,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            capture_id: None,
            source: CaptureSource::default(),
            started_at: None,
            timestamps: true,
            flush_interval: Duration::from_secs(1),
            flush_bytes: 64 * 1024,
            max_line_bytes: 1024 * 1024,
        }
    }
}

/// How a recording ended.
#[derive(Debug, Clone)]
pub struct FinishOptions {
    pub stopped_by: String,
    pub truncated: bool,
    pub error: Option<String>,
    /// Defaults to now.
    pub ended_at: Option<chrono::NaiveDateTime>,
    pub gaps: Vec<Gap>,
    pub timeline: Map<String, Value>,
    /// Bytes dropped by later normalization, if the caller measured them.
    pub nonprintable: u64,
}

impl Default for FinishOptions {
    fn default() -> Self {
        Self {
            stopped_by: "eof".into(),
            truncated: false,
            error: None,
            ended_at: None,
            gaps: Vec::new(),
            timeline: Map::new(),
            nonprintable: 0,
        }
    }
}

/// Appends a live stream to a capture bundle.
///
/// Memory use is bounded by the I/O buffers plus one partial line. Dropping a
/// writer without [`finish`](Self::finish) flushes what it has and leaves the
/// provisional meta (`stopped_by: "recording"`, `truncated: true`) in place.
#[derive(Debug)]
pub struct CaptureWriter {
    capture_id: String,
    directory: PathBuf,
    raw: BufWriter<fs::File>,
    lines: BufWriter<fs::File>,
    hasher: Sha256,
    splitter: LineSplitter,
    source: CaptureSource,
    started_at: chrono::NaiveDateTime,
    timestamps: bool,
    raw_bytes: u64,
    lines_total: u64,
    replacements: u64,
    flush_interval: Duration,
    flush_bytes: usize,
    unflushed: usize,
    last_flush: Instant,
    finished: bool,
}

impl CaptureWriter {
    pub(super) fn create(
        directory: PathBuf,
        capture_id: String,
        options: CaptureOptions,
    ) -> Result<Self> {
        fs::create_dir_all(&directory)?;
        let raw = BufWriter::new(fs::File::create(directory.join(RAW_NAME))?);
        let lines = BufWriter::new(fs::File::create(directory.join(LINES_NAME))?);
        let writer = Self {
            capture_id,
            directory,
            raw,
            lines,
            hasher: Sha256::new(),
            splitter: LineSplitter::new(options.max_line_bytes),
            source: options.source,
            started_at: options.started_at.unwrap_or_else(now_local),
            timestamps: options.timestamps,
            raw_bytes: 0,
            lines_total: 0,
            replacements: 0,
            flush_interval: options.flush_interval,
            flush_bytes: options.flush_bytes,
            unflushed: 0,
            last_flush: Instant::now(),
            finished: false,
        };
        writer.write_meta(&writer.provisional())?;
        Ok(writer)
    }

    pub fn capture_id(&self) -> &str {
        &self.capture_id
    }

    pub fn directory(&self) -> &std::path::Path {
        &self.directory
    }

    pub fn raw_bytes(&self) -> u64 {
        self.raw_bytes
    }

    pub fn lines_total(&self) -> u64 {
        self.lines_total
    }

    /// Append bytes as they arrived; completed lines are stamped "now".
    pub fn write(&mut self, chunk: &[u8]) -> Result<()> {
        self.write_at(chunk, now_local())
    }

    /// Append bytes, stamping lines completed by this chunk with `at`.
    pub fn write_at(&mut self, chunk: &[u8], at: chrono::NaiveDateTime) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.raw.write_all(chunk)?;
        self.hasher.update(chunk);
        self.raw_bytes += chunk.len() as u64;
        self.unflushed += chunk.len();
        let ts = self.timestamps.then(|| iso_ms(&at));
        let Self {
            splitter,
            lines,
            lines_total,
            replacements,
            ..
        } = self;
        splitter.push(chunk, &mut |body| {
            emit_line(lines, lines_total, replacements, body, ts.clone())
        })?;
        if self.unflushed >= self.flush_bytes || self.last_flush.elapsed() >= self.flush_interval {
            self.flush()?;
        }
        Ok(())
    }

    /// Flush buffered bytes and refresh the provisional `meta.json`.
    pub fn flush(&mut self) -> Result<()> {
        self.raw.flush()?;
        self.lines.flush()?;
        self.unflushed = 0;
        self.last_flush = Instant::now();
        self.write_meta(&self.provisional())
    }

    /// Finalize: emit the trailing partial line, sync, write the final meta.
    pub fn finish(mut self, options: FinishOptions) -> Result<Capture> {
        let ended_at = options.ended_at.unwrap_or_else(now_local);
        let ts = self.timestamps.then(|| iso_ms(&ended_at));
        {
            let Self {
                splitter,
                lines,
                lines_total,
                replacements,
                ..
            } = &mut self;
            splitter.finish(&mut |body| {
                emit_line(lines, lines_total, replacements, body, ts.clone())
            })?;
        }
        self.raw.flush()?;
        self.lines.flush()?;
        self.raw.get_ref().sync_all()?;
        self.lines.get_ref().sync_all()?;
        let mut provenance = self.provenance(&options.stopped_by, options.truncated);
        provenance.ended_at = Some(iso_ms(&ended_at));
        provenance.duration_s =
            ((ended_at - self.started_at).num_microseconds().unwrap_or(0) as f64 / 1e6).max(0.0);
        provenance.error = options.error;
        provenance.gaps = options.gaps;
        provenance.timeline = options.timeline;
        provenance.decode.nonprintable = options.nonprintable;
        self.write_meta(&provenance)?;
        self.finished = true;
        Ok(Capture {
            capture_id: self.capture_id.clone(),
            directory: self.directory.clone(),
            provenance,
        })
    }

    /// Stop and delete everything recorded.
    pub fn abort(mut self) {
        self.finished = true;
        let _ = fs::remove_dir_all(&self.directory);
    }

    fn provenance(&self, stopped_by: &str, truncated: bool) -> Provenance {
        Provenance {
            capture_id: self.capture_id.clone(),
            source: self.source.clone(),
            started_at: Some(iso_ms(&self.started_at)),
            ended_at: None,
            duration_s: 0.0,
            raw_path: absolute(&self.directory.join(RAW_NAME)),
            raw_bytes: self.raw_bytes,
            raw_sha256: hex::encode(self.hasher.clone().finalize()),
            lines_total: self.lines_total,
            schema_version: SCHEMA_VERSION,
            truncated,
            stopped_by: stopped_by.to_string(),
            gaps: Vec::new(),
            decode: DecodeStats {
                replacements: self.replacements,
                ..DecodeStats::default()
            },
            timeline: Map::new(),
            error: None,
        }
    }

    fn provisional(&self) -> Provenance {
        self.provenance(STOPPED_BY_RECORDING, true)
    }

    fn write_meta(&self, provenance: &Provenance) -> Result<()> {
        let text = serde_json::to_string_pretty(&provenance.to_dict(true))?;
        crate::fsutil::write_atomic(&self.directory.join(super::META_NAME), text.as_bytes())
    }
}

fn emit_line(
    out: &mut BufWriter<fs::File>,
    lines_total: &mut u64,
    replacements: &mut u64,
    body: &[u8],
    timestamp: Option<String>,
) -> Result<()> {
    *lines_total += 1;
    let (text, replaced) = decode_lossy(body);
    *replacements += replaced;
    let line = RawLine {
        line_no: *lines_total,
        text,
        timestamp,
        raw_bytes: body.len() as u64,
    };
    writeln!(out, "{}", line.to_jsonl())?;
    Ok(())
}

impl Drop for CaptureWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.flush();
        }
    }
}
