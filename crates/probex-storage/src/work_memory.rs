//! Continuous, searchable work memory grouped by board rather than by port.
//!
//! Raw evidence remains in the capture store. This module stores normalized,
//! line-oriented events in append-only JSONL files and is deliberately kept off
//! the device reader path: producers use a bounded queue and a background
//! writer. A full queue becomes an explicit `gap` event instead of stalling the
//! serial reader.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, Utc};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use probex_domain::{ErrorCode, ProbeXError};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::fsutil::write_atomic;

pub const WORK_MEMORY_DIR_NAME: &str = "work-memory";
pub const INDEX_FILE: &str = "index.json";
pub const BOARDS_DIR: &str = "boards";
pub const BOARD_FILE: &str = "board.json";
pub const DEFAULT_BOARD_QUOTA_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_GLOBAL_QUOTA_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const DEFAULT_RETENTION_DAYS: u32 = 90;
pub const DEFAULT_QUEUE_CAPACITY: usize = 16_384;
pub const MAX_EVENT_TEXT_CHARS: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BoardFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usb_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteLink {
    pub kind: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BoardProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub fingerprints: Vec<BoardFingerprint>,
    #[serde(default)]
    pub remote_links: Vec<RemoteLink>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
    #[serde(default = "default_quota_bytes")]
    pub quota_bytes: u64,
    pub created_at: String,
    pub updated_at: String,
}

fn default_enabled() -> bool {
    true
}
fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}
fn default_quota_bytes() -> u64 {
    DEFAULT_BOARD_QUOTA_BYTES
}

impl BoardProfile {
    fn new(id: String, name: String, fingerprint: BoardFingerprint, now: String) -> Self {
        Self {
            id,
            name,
            fingerprints: vec![fingerprint],
            remote_links: Vec::new(),
            enabled: true,
            retention_days: DEFAULT_RETENTION_DAYS,
            quota_bytes: DEFAULT_BOARD_QUOTA_BYTES,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkMemoryEvent {
    pub v: u8,
    pub seq: u64,
    #[serde(rename = "eventId")]
    pub event_id: String,
    pub ts: String,
    pub board_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub channel: String,
    pub endpoint: String,
    pub source: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_offset: Option<u64>,
    #[serde(default)]
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BoardRequest {
    pub explicit_id: Option<String>,
    pub name: Option<String>,
    pub kind: String,
    pub endpoint: String,
    pub host: Option<String>,
    pub fingerprint: BoardFingerprint,
}

#[derive(Debug, Clone, Default)]
pub struct OutputRecord {
    pub board_id: String,
    pub session_id: String,
    pub channel: String,
    pub endpoint: String,
    pub capture_id: Option<String>,
    pub raw_offset: Option<u64>,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct InputRecord {
    pub board_id: String,
    pub session_id: String,
    pub channel: String,
    pub endpoint: String,
    pub source: String,
    pub actor: Option<String>,
    pub text: String,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LifecycleRecord {
    pub board_id: String,
    pub session_id: String,
    pub channel: String,
    pub endpoint: String,
    pub source: String,
    pub kind: String,
    pub actor: Option<String>,
    pub text: String,
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub board_id: String,
    pub query: String,
    pub is_regex: bool,
    pub case_sensitive: bool,
    pub source: Option<String>,
    pub kind: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: usize,
    pub context: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub event: WorkMemoryEvent,
    pub before: Vec<WorkMemoryEvent>,
    pub after: Vec<WorkMemoryEvent>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryStatus {
    pub enabled: bool,
    pub queue_capacity: usize,
    pub queued: u64,
    pub dropped: u64,
    pub errors: Vec<String>,
}

enum Command {
    Resolve {
        request: BoardRequest,
        reply: mpsc::Sender<BoardProfile>,
    },
    Output(OutputRecord),
    Input(InputRecord),
    Lifecycle(LifecycleRecord),
    SetBoard {
        profile: Value,
        reply: mpsc::Sender<Result<BoardProfile, String>>,
    },
    SetEnabled {
        board_id: String,
        enabled: bool,
        reply: mpsc::Sender<Result<BoardProfile, String>>,
    },
    Clear {
        board_id: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    FlushSession {
        session_id: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Flush {
        reply: mpsc::Sender<Result<(), String>>,
    },
    Shutdown,
}

#[derive(Clone)]
struct RuntimeBoard {
    profile: BoardProfile,
    seq: u64,
    pending: HashMap<String, String>,
    pending_input: HashMap<String, PendingInput>,
    gaps: HashMap<String, u64>,
    last_output_tail: String,
    last_output_line: HashMap<String, String>,
    writes_since_maintenance: u64,
}

struct DailyWriters {
    day: String,
    jsonl: BufWriter<File>,
    log: BufWriter<File>,
}

const RECENT_MARKER_WINDOW_SECS: i64 = 48 * 60 * 60;

#[derive(Clone, Default)]
struct BoardSummary {
    events: u64,
    max_seq: u64,
    per_day: BTreeMap<String, u64>,
    resets: Vec<i64>,
    crashes: Vec<i64>,
    latest: Option<WorkMemoryEvent>,
}

impl BoardSummary {
    fn from_dir(dir: &Path) -> Self {
        let mut summary = Self::default();
        let cutoff = Utc::now().timestamp() - RECENT_MARKER_WINDOW_SECS;
        for (_, path) in event_paths_by_day(dir) {
            let Ok(events) = load_jsonl_path(&path) else {
                continue;
            };
            for event in events {
                summary.record_at(&event, cutoff);
            }
        }
        summary
    }

    fn record(&mut self, event: &WorkMemoryEvent) {
        let cutoff = Utc::now().timestamp() - RECENT_MARKER_WINDOW_SECS;
        self.record_at(event, cutoff);
    }

    fn record_at(&mut self, event: &WorkMemoryEvent, cutoff: i64) {
        self.events = self.events.saturating_add(1);
        self.max_seq = self.max_seq.max(event.seq);
        let day =
            local_date(&event.ts).unwrap_or_else(|| event.ts.chars().take(10).collect::<String>());
        *self.per_day.entry(day).or_default() += 1;
        if let Some(ts) = parse_ts(&event.ts).map(|ts| ts.timestamp()) {
            let lower = event.text.to_ascii_lowercase();
            let crash = event_marks_crash(event, &lower);
            let reset = event_marks_reset(event, &lower);
            if (crash || reset) && ts >= cutoff {
                if crash {
                    self.crashes.push(ts);
                }
                if reset {
                    self.resets.push(ts);
                }
            }
        }
        if self
            .latest
            .as_ref()
            .is_none_or(|previous| event.seq >= previous.seq)
        {
            self.latest = Some(event.clone());
        }
    }

    fn prune_markers(&mut self, yesterday: i64) {
        let keep = |values: &mut Vec<i64>| values.retain(|ts| *ts >= yesterday);
        keep(&mut self.resets);
        keep(&mut self.crashes);
        // Per-day counts are tiny (one entry per retained day). Drop empty
        // entries left by retention/quota cleanup.
        self.per_day.retain(|_, count| *count > 0);
    }
}

fn event_marks_reset(event: &WorkMemoryEvent, lower: &str) -> bool {
    if event.kind == "reset" {
        return true;
    }
    if event.source != "device" || event.kind != "output" {
        return false;
    }
    lower.starts_with("u-boot")
        || lower.starts_with("booting linux")
        || lower.starts_with("starting kernel")
        || lower.starts_with("linux version")
        || lower.contains("board reset")
        || lower.contains("system reset")
}

fn event_marks_crash(event: &WorkMemoryEvent, lower: &str) -> bool {
    event.kind == "failure"
        || lower.contains("kernel panic")
        || lower.contains("panic - not syncing")
        || lower.contains("oops:")
        || lower.contains("soft lockup")
        || lower.contains("hard lockup")
}

impl DailyWriters {
    fn write_event(&mut self, event: &WorkMemoryEvent) -> Result<(), String> {
        serde_json::to_writer(&mut self.jsonl, event).map_err(|e| e.to_string())?;
        self.jsonl.write_all(b"\n").map_err(|e| e.to_string())?;
        // Materialise the compact, grep-friendly view beside the JSONL source.
        writeln!(self.log, "{}", render_event_line(event)).map_err(|e| e.to_string())
    }

    fn flush(&mut self) -> Result<(), String> {
        self.jsonl.flush().map_err(|e| e.to_string())?;
        self.log.flush().map_err(|e| e.to_string())
    }
}

#[derive(Clone)]
struct PendingInput {
    session_id: String,
    channel: String,
    endpoint: String,
    source: String,
    actor: Option<String>,
    text: String,
    hidden: bool,
}

impl RuntimeBoard {
    fn new(profile: BoardProfile, seq: u64) -> Self {
        Self {
            profile,
            seq,
            pending: HashMap::new(),
            pending_input: HashMap::new(),
            gaps: HashMap::new(),
            last_output_tail: String::new(),
            last_output_line: HashMap::new(),
            writes_since_maintenance: 0,
        }
    }
}

struct WriterState {
    root: PathBuf,
    boards: BTreeMap<String, RuntimeBoard>,
    errors: BTreeMap<String, String>,
    summaries: BTreeMap<String, BoardSummary>,
    dirty_summaries: BTreeSet<String>,
    /// One open JSONL/log pair per board for the current local day. Keeping
    /// these open avoids two open/close/flush cycles for every serial line;
    /// writer_loop flushes the batch when the queue drains.
    daily: HashMap<String, DailyWriters>,
}

impl WriterState {
    fn new(root: PathBuf) -> (Self, BTreeMap<String, BoardSummary>) {
        let mut boards = BTreeMap::new();
        let mut summaries = BTreeMap::new();
        let boards_dir = root.join(BOARDS_DIR);
        if let Ok(entries) = std::fs::read_dir(&boards_dir) {
            for entry in entries.flatten() {
                let path = entry.path().join(BOARD_FILE);
                let Ok(bytes) = std::fs::read(path) else {
                    continue;
                };
                let Ok(profile) = serde_json::from_slice::<BoardProfile>(&bytes) else {
                    continue;
                };
                let summary = BoardSummary::from_dir(&entry.path());
                let seq = summary.max_seq;
                summaries.insert(profile.id.clone(), summary);
                boards.insert(profile.id.clone(), RuntimeBoard::new(profile, seq));
            }
        }
        let initial = summaries.clone();
        (
            Self {
                root,
                boards,
                errors: BTreeMap::new(),
                summaries,
                dirty_summaries: BTreeSet::new(),
                daily: HashMap::new(),
            },
            initial,
        )
    }

    fn board_dir(&self, board_id: &str) -> PathBuf {
        self.root.join(BOARDS_DIR).join(board_id)
    }

    fn persist_profile(&mut self, profile: &BoardProfile) -> Result<(), String> {
        let dir = self.board_dir(&profile.id);
        ensure_private_dir(&dir).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(profile).map_err(|e| e.to_string())?;
        write_atomic(&dir.join(BOARD_FILE), format!("{text}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        self.write_index();
        Ok(())
    }

    fn write_index(&self) {
        let summaries: Vec<Value> = self
            .boards
            .values()
            .map(|board| {
                let days = list_days_in(&self.board_dir(&board.profile.id));
                json!({
                    "id": board.profile.id,
                    "name": board.profile.name,
                    "enabled": board.profile.enabled,
                    "updatedAt": board.profile.updated_at,
                    "days": days.len(),
                    "lastDay": days.last(),
                })
            })
            .collect();
        let index = json!({
            "v": 1,
            "updatedAt": now_iso(),
            "boards": summaries,
        });
        let _ = write_atomic(
            &self.root.join(INDEX_FILE),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&index).unwrap_or_default()
            )
            .as_bytes(),
        );
    }

    fn resolve(&mut self, request: BoardRequest) -> BoardProfile {
        let endpoint = request.endpoint.trim().to_string();
        let existing = request
            .explicit_id
            .as_deref()
            .filter(|id| is_valid_board_id(id))
            .and_then(|id| self.boards.get(id).cloned())
            .or_else(|| {
                self.boards
                    .values()
                    .find(|board| {
                        board.profile.fingerprints.iter().any(|fingerprint| {
                            endpoint_matches(fingerprint, &endpoint, &request.kind)
                                || request.fingerprint.serial.as_deref().is_some_and(|serial| {
                                    !serial.is_empty()
                                        && fingerprint.serial.as_deref() == Some(serial)
                                        && fingerprint.vid.as_deref()
                                            == request.fingerprint.vid.as_deref()
                                        && fingerprint.pid.as_deref()
                                            == request.fingerprint.pid.as_deref()
                                })
                        })
                    })
                    .cloned()
            });
        if let Some(mut board) = existing {
            let mut changed = false;
            let mut fingerprint = request.fingerprint;
            fingerprint.kind = fingerprint
                .kind
                .and_then(nonempty)
                .or_else(|| nonempty(request.kind.clone()));
            fingerprint.endpoint = nonempty(endpoint);
            if !board
                .profile
                .fingerprints
                .iter()
                .any(|item| item == &fingerprint)
            {
                board.profile.fingerprints.push(fingerprint);
                changed = true;
            }
            if let Some(host) = request.host.filter(|host| !host.trim().is_empty()) {
                let already = board
                    .profile
                    .remote_links
                    .iter()
                    .any(|link| link.host == host && link.kind == request.kind);
                if !already {
                    board.profile.remote_links.push(RemoteLink {
                        kind: request.kind,
                        host,
                        port: None,
                        username: None,
                    });
                    changed = true;
                }
            }
            if changed {
                board.profile.updated_at = now_iso();
                let _ = self.persist_profile(&board.profile);
            }
            return board.profile;
        }

        let explicit = request
            .explicit_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_board_id(id));
        let id = explicit
            .map(str::to_string)
            .unwrap_or_else(|| deterministic_board_id(&endpoint, &request.kind));
        let display = request
            .name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .or_else(|| nonempty(endpoint.clone()))
            .unwrap_or_else(|| "Board".into());
        let mut fingerprint = request.fingerprint;
        fingerprint.kind = fingerprint
            .kind
            .and_then(nonempty)
            .or_else(|| nonempty(request.kind.clone()));
        fingerprint.endpoint = nonempty(endpoint);
        let profile = BoardProfile::new(id.clone(), display, fingerprint, now_iso());
        let _ = self.persist_profile(&profile);
        self.boards
            .insert(id.clone(), RuntimeBoard::new(profile.clone(), 0));
        self.summaries.entry(id.clone()).or_default();
        self.dirty_summaries.insert(id);
        profile
    }

    fn append_event(&mut self, board_id: &str, mut event: WorkMemoryEvent) -> Result<(), String> {
        let seq = {
            let Some(board) = self.boards.get(board_id) else {
                return Err(format!("Unknown board: {board_id}"));
            };
            if !board.profile.enabled || board.profile.retention_days == 0 {
                return Ok(());
            }
            board.seq.saturating_add(1)
        };
        event.seq = seq;
        event.event_id = format!("{board_id}:{seq}");
        event.board_id = board_id.to_string();
        event.ts = now_iso();
        event.v = 1;
        event.text = truncate_chars(&event.text, MAX_EVENT_TEXT_CHARS);
        let day = Local::now().format("%Y-%m-%d").to_string();
        self.ensure_daily_writer(board_id, &day)?;
        self.daily
            .get_mut(board_id)
            .ok_or_else(|| format!("Work Memory writer for {board_id} disappeared"))?
            .write_event(&event)?;
        if let Some(board) = self.boards.get_mut(board_id) {
            board.seq = seq;
            board.writes_since_maintenance += 1;
        }
        self.summaries
            .entry(board_id.to_string())
            .or_default()
            .record(&event);
        self.dirty_summaries.insert(board_id.to_string());
        self.errors.remove(board_id);
        Ok(())
    }

    fn ensure_daily_writer(&mut self, board_id: &str, day: &str) -> Result<(), String> {
        if self
            .daily
            .get(board_id)
            .is_some_and(|writer| writer.day == day)
        {
            return Ok(());
        }
        if let Some(mut previous) = self.daily.remove(board_id) {
            if let Err(error) = previous.flush() {
                self.errors.insert(board_id.to_string(), error);
            }
        }
        let dir = self.board_dir(board_id);
        ensure_private_dir(&dir).map_err(|e| e.to_string())?;
        let jsonl = private_open(&dir.join(format!("{day}.jsonl")))?;
        let log = private_open(&dir.join(format!("{day}.log")))?;
        self.daily.insert(
            board_id.to_string(),
            DailyWriters {
                day: day.to_string(),
                jsonl: BufWriter::new(jsonl),
                log: BufWriter::new(log),
            },
        );
        Ok(())
    }

    fn flush_daily(&mut self) -> Result<(), String> {
        let mut first_error = None;
        let mut failed = Vec::new();
        for (board_id, writer) in self.daily.iter_mut() {
            if let Err(error) = writer.flush() {
                failed.push((board_id.clone(), error.clone()));
                first_error.get_or_insert(error);
            }
        }
        for (board_id, error) in failed {
            self.errors.insert(board_id, error);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn close_daily(&mut self) -> Result<(), String> {
        let writers = std::mem::take(&mut self.daily);
        let mut first_error = None;
        let mut failed = Vec::new();
        for (board_id, mut writer) in writers {
            if let Err(error) = writer.flush() {
                failed.push((board_id, error.clone()));
                first_error.get_or_insert(error);
            }
        }
        for (board_id, error) in failed {
            self.errors.insert(board_id, error);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn close_board_daily(&mut self, board_id: &str) -> Result<(), String> {
        let Some(mut writer) = self.daily.remove(board_id) else {
            return Ok(());
        };
        writer.flush().inspect_err(|error| {
            self.errors.insert(board_id.to_string(), error.clone());
        })
    }

    fn output(&mut self, record: OutputRecord) {
        let Some(enabled) = self
            .boards
            .get(&record.board_id)
            .map(|board| board.profile.enabled)
        else {
            return;
        };
        if !enabled {
            return;
        }
        let dropped = self
            .boards
            .get_mut(&record.board_id)
            .and_then(|board| board.gaps.remove(&record.session_id))
            .filter(|n| *n > 0);
        if let Some(dropped) = dropped {
            let event = lifecycle_event(
                &record.board_id,
                &record.session_id,
                &record.channel,
                &record.endpoint,
                "app",
                "gap",
                None,
                format!(
                    "{dropped} work-memory event(s) were dropped while the writer queue was full"
                ),
                vec!["gap".into()],
            );
            let _ = self.append_event(&record.board_id, event);
        }
        let normalized = normalize_text(&record.text);
        let pieces = {
            let Some(board) = self.boards.get_mut(&record.board_id) else {
                return;
            };
            board.last_output_tail = normalized
                .chars()
                .rev()
                .take(256)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let pending = board.pending.entry(record.session_id.clone()).or_default();
            pending.push_str(&normalized);
            let mut pieces = Vec::new();
            while let Some(index) = pending.find('\n') {
                let line: String = pending.drain(..=index).collect();
                pieces.push(line.trim_end_matches('\n').to_string());
            }
            while pending.contains('\r') {
                let Some(index) = pending.find('\r') else {
                    break;
                };
                let line: String = pending.drain(..=index).collect();
                if pending.starts_with('\n') {
                    pending.remove(0);
                }
                pieces.push(line.trim_end_matches('\r').to_string());
            }
            if pending.len() > MAX_EVENT_TEXT_CHARS {
                let mut line = std::mem::take(pending);
                line.push_str(" …");
                pieces.push(line);
            }
            pieces
        };
        let mut offset = record.raw_offset;
        for line in pieces {
            let line_offset = offset;
            if let Some(value) = offset.as_mut() {
                *value = value.saturating_add(line.len() as u64 + 1);
            }
            let clean = line.trim_end().to_string();
            if clean.trim().is_empty() {
                continue;
            }
            let repeated_prompt = self
                .boards
                .get(&record.board_id)
                .and_then(|board| board.last_output_line.get(&record.session_id))
                .is_some_and(|previous| previous == &clean && is_shell_prompt(&clean));
            // A shell redraws the same prompt with CR while the user edits. The
            // capture keeps every redraw; the readable timeline only needs one.
            if repeated_prompt {
                continue;
            }
            let event = WorkMemoryEvent {
                v: 1,
                seq: 0,
                event_id: String::new(),
                ts: String::new(),
                board_id: record.board_id.clone(),
                session_id: Some(record.session_id.clone()),
                channel: record.channel.clone(),
                endpoint: record.endpoint.clone(),
                source: "device".into(),
                kind: "output".into(),
                actor: None,
                text: clean.clone(),
                capture_id: record.capture_id.clone(),
                raw_offset: line_offset,
                flags: vec!["ansi_removed".into()],
            };
            if let Err(error) = self.append_event(&record.board_id, event) {
                self.errors.insert(record.board_id.clone(), error);
                break;
            }
            if let Some(board) = self.boards.get_mut(&record.board_id) {
                board
                    .last_output_line
                    .insert(record.session_id.clone(), clean);
            }
        }
    }

    fn input(&mut self, record: InputRecord) {
        let Some((enabled, tail)) = self
            .boards
            .get(&record.board_id)
            .map(|board| (board.profile.enabled, board.last_output_tail.clone()))
        else {
            return;
        };
        if !enabled {
            return;
        }
        // xterm can hand the API one key at a time. Buffer those writes until
        // Enter so memory contains commands instead of a row per keystroke.
        let normalized = normalize_text(&record.text);
        if normalized.is_empty() {
            return;
        }
        let hidden_for_chunk = record.hidden
            || password_prompt(&tail)
            || looks_like_hidden_input(&format!(
                "{}{}",
                self.boards
                    .get(&record.board_id)
                    .and_then(|board| board.pending_input.get(&record.session_id))
                    .map(|pending| pending.text.as_str())
                    .unwrap_or_default(),
                normalized
            ));
        let compatible = self
            .boards
            .get(&record.board_id)
            .and_then(|board| board.pending_input.get(&record.session_id))
            .is_none_or(|pending| {
                pending.channel == record.channel
                    && pending.endpoint == record.endpoint
                    && pending.source == record.source
                    && pending.actor == record.actor
            });
        if !compatible {
            self.flush_pending_input(&record.board_id, &record.session_id, true);
        }

        let mut pending = self
            .boards
            .get_mut(&record.board_id)
            .and_then(|board| board.pending_input.remove(&record.session_id))
            .unwrap_or_else(|| PendingInput {
                session_id: record.session_id.clone(),
                channel: record.channel.clone(),
                endpoint: record.endpoint.clone(),
                source: record.source.clone(),
                actor: record.actor.clone(),
                text: String::new(),
                hidden: false,
            });
        pending.hidden |= hidden_for_chunk;

        for ch in normalized.chars() {
            match ch {
                '\n' => {
                    let line = std::mem::take(&mut pending.text);
                    let hidden =
                        pending.hidden || hidden_for_chunk || looks_like_hidden_input(&line);
                    self.append_input_line(&record.board_id, &pending, line, false, hidden);
                    pending.hidden = false;
                }
                '\u{7f}' => {
                    pending.text.pop();
                }
                ch if !ch.is_control() => pending.text.push(ch),
                _ => {}
            }
            if pending.text.len() > MAX_EVENT_TEXT_CHARS {
                let line = std::mem::take(&mut pending.text);
                let hidden = pending.hidden || looks_like_hidden_input(&line);
                self.append_input_line(&record.board_id, &pending, line, true, hidden);
                pending.hidden = false;
            }
        }

        if !pending.text.is_empty() || pending.hidden {
            if let Some(board) = self.boards.get_mut(&record.board_id) {
                board
                    .pending_input
                    .insert(record.session_id.clone(), pending);
            }
        }
    }

    fn append_input_line(
        &mut self,
        board_id: &str,
        pending: &PendingInput,
        line: String,
        partial: bool,
        hidden: bool,
    ) {
        let line = line.trim_end().to_string();
        if line.is_empty() {
            return;
        }
        let (text, redacted) = if hidden {
            ("***".to_string(), true)
        } else {
            redact_secrets(&line)
        };
        let mut flags = vec!["ansi_removed".into()];
        if hidden {
            flags.push("hidden_input".into());
        }
        if redacted {
            flags.push("secret_redacted".into());
        }
        if partial {
            flags.push("partial".into());
        }
        let event = lifecycle_event(
            board_id,
            &pending.session_id,
            &pending.channel,
            &pending.endpoint,
            &pending.source,
            "input",
            pending.actor.as_deref(),
            text,
            flags,
        );
        if let Err(error) = self.append_event(board_id, event) {
            self.errors.insert(board_id.to_string(), error);
        }
    }

    fn flush_pending_input(&mut self, board_id: &str, session_id: &str, partial: bool) {
        let Some(pending) = self
            .boards
            .get_mut(board_id)
            .and_then(|board| board.pending_input.remove(session_id))
        else {
            return;
        };
        if pending.text.is_empty() {
            return;
        }
        let hidden = pending.hidden || looks_like_hidden_input(&pending.text);
        self.append_input_line(board_id, &pending, pending.text.clone(), partial, hidden);
    }

    fn lifecycle(&mut self, record: LifecycleRecord) {
        let Some(enabled) = self
            .boards
            .get(&record.board_id)
            .map(|board| board.profile.enabled)
        else {
            return;
        };
        if !enabled {
            return;
        }
        let event = lifecycle_event(
            &record.board_id,
            &record.session_id,
            &record.channel,
            &record.endpoint,
            &record.source,
            &record.kind,
            record.actor.as_deref(),
            normalize_text(&record.text),
            record.flags,
        );
        if let Err(error) = self.append_event(&record.board_id, event) {
            self.errors.insert(record.board_id, error);
        }
    }

    fn flush_session(&mut self, session_id: &str) -> Result<(), String> {
        let input_sessions = self.boards.keys().cloned().collect::<Vec<_>>();
        for board_id in input_sessions {
            self.flush_pending_input(&board_id, session_id, true);
        }
        let mut partials = Vec::new();
        for (id, board) in self.boards.iter_mut() {
            if let Some(text) = board
                .pending
                .remove(session_id)
                .filter(|text| !text.is_empty())
            {
                partials.push((id.clone(), text));
            }
        }
        for (board_id, text) in partials {
            let channel = self
                .boards
                .get(&board_id)
                .and_then(|board| board.profile.fingerprints.first())
                .and_then(|fingerprint| fingerprint.kind.clone())
                .unwrap_or_default();
            let endpoint = self
                .boards
                .get(&board_id)
                .and_then(|board| board.profile.fingerprints.first())
                .and_then(|fingerprint| fingerprint.endpoint.clone())
                .unwrap_or_default();
            let event = WorkMemoryEvent {
                v: 1,
                seq: 0,
                event_id: String::new(),
                ts: String::new(),
                board_id: board_id.clone(),
                session_id: Some(session_id.to_string()),
                channel,
                endpoint,
                source: "device".into(),
                kind: "output".into(),
                actor: None,
                text,
                capture_id: None,
                raw_offset: None,
                flags: vec!["partial".into(), "ansi_removed".into()],
            };
            self.append_event(&board_id, event)?;
        }
        Ok(())
    }

    fn set_board(&mut self, value: Value) -> Result<BoardProfile, String> {
        let requested_id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if !is_valid_board_id(&requested_id) {
            return Err(
                "board id must contain only letters, digits, '-' or '_' (1..96 characters)".into(),
            );
        }
        let mut profile = self
            .boards
            .get(&requested_id)
            .map(|board| board.profile.clone())
            .unwrap_or_else(|| BoardProfile {
                id: requested_id.clone(),
                name: requested_id.clone(),
                fingerprints: Vec::new(),
                remote_links: Vec::new(),
                enabled: true,
                retention_days: DEFAULT_RETENTION_DAYS,
                quota_bytes: DEFAULT_BOARD_QUOTA_BYTES,
                created_at: now_iso(),
                updated_at: now_iso(),
            });
        if let Some(name) = value.get("name").and_then(Value::as_str) {
            let name = name.trim().chars().take(120).collect::<String>();
            if !name.is_empty() {
                profile.name = name;
            }
        }
        if value.get("fingerprints").is_some() {
            profile.fingerprints = serde_json::from_value::<Vec<BoardFingerprint>>(
                value.get("fingerprints").cloned().unwrap_or(json!([])),
            )
            .map_err(|e| format!("invalid fingerprints: {e}"))?;
            for fingerprint in &mut profile.fingerprints {
                fingerprint.vid = normalize_hex_id(fingerprint.vid.take());
                fingerprint.pid = normalize_hex_id(fingerprint.pid.take());
                fingerprint.endpoint = nonempty_string(fingerprint.endpoint.take());
                fingerprint.usb_path = nonempty_string(fingerprint.usb_path.take());
            }
        }
        if value.get("remoteLinks").is_some() {
            profile.remote_links =
                serde_json::from_value(value.get("remoteLinks").cloned().unwrap_or(json!([])))
                    .map_err(|e| format!("invalid remoteLinks: {e}"))?;
        }
        if let Some(enabled) = value.get("enabled").and_then(Value::as_bool) {
            profile.enabled = enabled;
        }
        if let Some(days) = value.get("retentionDays").and_then(Value::as_u64) {
            profile.retention_days = (days as u32).clamp(1, 3650);
        }
        if let Some(bytes) = value.get("quotaBytes").and_then(Value::as_u64) {
            profile.quota_bytes = bytes.clamp(16 * 1024 * 1024, 64 * 1024 * 1024 * 1024);
        }
        profile.updated_at = now_iso();
        self.persist_profile(&profile)?;
        self.boards
            .entry(profile.id.clone())
            .and_modify(|board| board.profile = profile.clone())
            .or_insert_with(|| RuntimeBoard::new(profile.clone(), 0));
        self.summaries.entry(profile.id.clone()).or_default();
        self.dirty_summaries.insert(profile.id.clone());
        Ok(profile)
    }

    fn set_enabled(&mut self, board_id: &str, enabled: bool) -> Result<BoardProfile, String> {
        let Some(board) = self.boards.get_mut(board_id) else {
            return Err(format!("Unknown board: {board_id}"));
        };
        board.profile.enabled = enabled;
        board.profile.updated_at = now_iso();
        let profile = board.profile.clone();
        self.persist_profile(&profile)?;
        Ok(profile)
    }

    fn clear(&mut self, board_id: &str) -> Result<(), String> {
        if !self.boards.contains_key(board_id) {
            return Err(format!("Unknown board: {board_id}"));
        }
        // Close the open day files first: on Windows a live handle would stop
        // the directory cleanup, and on Unix it would keep writing to an
        // unlinked file.
        let _ = self.close_board_daily(board_id);
        let dir = self.board_dir(board_id);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.file_name().and_then(|name| name.to_str()) == Some(BOARD_FILE) {
                    continue;
                }
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        ensure_private_dir(&dir).map_err(|e| e.to_string())?;
        let marker = json!({
            "v": 1,
            "ts": now_iso(),
            "boardId": board_id,
            "kind": "cleared",
        });
        let _ = private_open(&dir.join("deletions.jsonl"))
            .and_then(|mut file| writeln!(file, "{}", marker).map_err(|error| error.to_string()));
        if let Some(board) = self.boards.get_mut(board_id) {
            board.seq = 0;
            board.pending.clear();
            board.pending_input.clear();
            board.gaps.clear();
            board.last_output_tail.clear();
            board.last_output_line.clear();
        }
        self.summaries
            .insert(board_id.to_string(), BoardSummary::default());
        self.dirty_summaries.insert(board_id.to_string());
        self.write_index();
        Ok(())
    }

    fn maintain_all(&mut self) {
        // Closed days must be flushed and have no open handles before they
        // are gzipped, pruned or removed by quota.
        let _ = self.close_daily();
        let boards: Vec<(String, u32, u64)> = self
            .boards
            .values()
            .map(|board| {
                (
                    board.profile.id.clone(),
                    board.profile.retention_days,
                    board.profile.quota_bytes,
                )
            })
            .collect();
        let mut changed = Vec::new();
        for (board_id, retention_days, quota_bytes) in boards {
            let dir = self.board_dir(&board_id);
            let _ = compact_closed_days(&dir);
            let retained = prune_retention(&dir, retention_days).unwrap_or(false);
            let quota = enforce_board_quota(&dir, quota_bytes).unwrap_or(false);
            if retained || quota {
                changed.push(board_id);
            }
        }
        changed.extend(self.enforce_global_quota().unwrap_or_default());
        changed.sort();
        changed.dedup();
        for board_id in changed {
            let summary = BoardSummary::from_dir(&self.board_dir(&board_id));
            self.summaries.insert(board_id.clone(), summary);
            self.dirty_summaries.insert(board_id);
        }
        self.write_index();
    }

    fn enforce_global_quota(&self) -> std::io::Result<Vec<String>> {
        let mut total = 0u64;
        for board in self.boards.values() {
            total = total.saturating_add(board_bytes(&self.board_dir(&board.profile.id)));
        }
        if total <= DEFAULT_GLOBAL_QUOTA_BYTES {
            return Ok(Vec::new());
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let mut bundles = Vec::new();
        for board in self.boards.values() {
            let dir = self.board_dir(&board.profile.id);
            for (day, bytes, paths) in archived_day_bundles(&dir, &today) {
                bundles.push((day, board.profile.id.clone(), bytes, paths));
            }
        }
        bundles.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut changed = Vec::new();
        for (day, board_id, _bytes, paths) in bundles {
            if total <= DEFAULT_GLOBAL_QUOTA_BYTES {
                break;
            }
            let freed = remove_paths(&paths);
            if freed > 0 {
                total = total.saturating_sub(freed);
                record_deletion(&self.board_dir(&board_id), "global_quota", Path::new(&day));
                changed.push(board_id);
            }
        }
        Ok(changed)
    }
}

/// A cloneable handle backed by one bounded writer queue.
#[derive(Clone)]
pub struct WorkMemory {
    root: PathBuf,
    tx: mpsc::SyncSender<Command>,
    dropped: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    queue_capacity: usize,
    errors: Arc<Mutex<Vec<String>>>,
    summaries: Arc<Mutex<BTreeMap<String, BoardSummary>>>,
}

impl std::fmt::Debug for WorkMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkMemory")
            .field("root", &self.root)
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl WorkMemory {
    pub fn open(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        Self::open_with_capacity(root, DEFAULT_QUEUE_CAPACITY)
    }

    pub fn open_with_capacity(root: impl Into<PathBuf>, capacity: usize) -> std::io::Result<Self> {
        let root = root.into();
        ensure_private_dir(&root)?;
        ensure_private_dir(&root.join(BOARDS_DIR))?;
        let (state, initial_summaries) = WriterState::new(root.clone());
        let summaries = Arc::new(Mutex::new(initial_summaries));
        let writer_summaries = summaries.clone();
        let dropped = Arc::new(AtomicU64::new(0));
        let sender_dropped = dropped.clone();
        let capacity = capacity.max(1);
        let (tx, rx) = mpsc::sync_channel(capacity);
        let writer_root = root.clone();
        let errors = Arc::new(Mutex::new(Vec::new()));
        let writer_errors = errors.clone();
        let handle = std::thread::Builder::new()
            .name("work-memory".into())
            .spawn(move || {
                writer_loop(
                    writer_root,
                    state,
                    rx,
                    sender_dropped,
                    writer_errors,
                    writer_summaries,
                )
            })?;
        Ok(Self {
            root,
            tx,
            dropped,
            closed: Arc::new(AtomicBool::new(false)),
            thread: Arc::new(Mutex::new(Some(handle))),
            queue_capacity: capacity,
            errors,
            summaries,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn status(&self) -> MemoryStatus {
        MemoryStatus {
            enabled: !self.closed.load(Ordering::SeqCst),
            queue_capacity: self.queue_capacity,
            queued: 0,
            dropped: self.dropped.load(Ordering::Relaxed),
            errors: self.errors.lock().unwrap().clone(),
        }
    }

    pub fn resolve_board(&self, request: BoardRequest) -> BoardProfile {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .try_send(Command::Resolve { request, reply })
            .is_ok()
        {
            rx.recv_timeout(Duration::from_secs(3))
                .unwrap_or_else(|_| self.fallback_profile())
        } else {
            self.fallback_profile()
        }
    }

    pub fn record_output(&self, record: OutputRecord) {
        if self.tx.try_send(Command::Output(record)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_input(&self, record: InputRecord) {
        if self.tx.try_send(Command::Input(record)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_lifecycle(&self, record: LifecycleRecord) {
        if self.tx.try_send(Command::Lifecycle(record)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn set_board(&self, profile: Value) -> Result<BoardProfile, ProbeXError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::SetBoard { profile, reply })
            .map_err(|_| ProbeXError::app("Work Memory writer is not running"))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| ProbeXError::app("Work Memory writer did not answer"))?
            .map_err(memory_error)
    }

    pub fn set_enabled(&self, board_id: &str, enabled: bool) -> Result<BoardProfile, ProbeXError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::SetEnabled {
                board_id: board_id.to_string(),
                enabled,
                reply,
            })
            .map_err(|_| ProbeXError::app("Work Memory writer is not running"))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| ProbeXError::app("Work Memory writer did not answer"))?
            .map_err(memory_error)
    }

    pub fn clear(&self, board_id: &str) -> Result<(), ProbeXError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::Clear {
                board_id: board_id.to_string(),
                reply,
            })
            .map_err(|_| ProbeXError::app("Work Memory writer is not running"))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| ProbeXError::app("Work Memory writer did not answer"))?
            .map_err(memory_error)
    }

    pub fn flush_session(&self, session_id: &str) -> Result<(), ProbeXError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::FlushSession {
                session_id: session_id.to_string(),
                reply,
            })
            .map_err(|_| ProbeXError::app("Work Memory writer is not running"))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| ProbeXError::app("Work Memory flush timed out"))?
            .map_err(memory_error)
    }

    pub fn flush(&self) -> Result<(), ProbeXError> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::Flush { reply })
            .map_err(|_| ProbeXError::app("Work Memory writer is not running"))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| ProbeXError::app("Work Memory flush timed out"))?
            .map_err(memory_error)
    }

    pub fn board(&self, board_id: &str) -> Option<BoardProfile> {
        read_board(&self.root, board_id)
    }

    pub fn list_boards(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let dir = self.root.join(BOARDS_DIR);
        let Ok(entries) = std::fs::read_dir(dir) else {
            return out;
        };
        for entry in entries.flatten() {
            let Some(profile) = read_board_path(&entry.path().join(BOARD_FILE)) else {
                continue;
            };
            let days = list_days_in(&entry.path());
            let bytes = board_bytes(&entry.path());
            out.push(json!({
                "id": profile.id,
                "name": profile.name,
                "enabled": profile.enabled,
                "retentionDays": profile.retention_days,
                "quotaBytes": profile.quota_bytes,
                "bytes": bytes,
                "days": days,
                "fingerprints": profile.fingerprints,
                "remoteLinks": profile.remote_links,
                "createdAt": profile.created_at,
                "updatedAt": profile.updated_at,
                "directory": entry.path().display().to_string(),
            }));
        }
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out
    }

    pub fn info(&self, board_id: &str) -> Result<Value, ProbeXError> {
        let profile = self
            .board(board_id)
            .ok_or_else(|| ProbeXError::not_found(format!("Unknown board: {board_id}")))?;
        let today = Local::now().date_naive().to_string();
        let yesterday = Utc::now().timestamp() - ChronoDuration::hours(24).num_seconds();
        let mut summary = self
            .summaries
            .lock()
            .unwrap()
            .get(board_id)
            .cloned()
            .unwrap_or_default();
        summary.prune_markers(yesterday);
        let event_count = summary.events;
        let events_today = summary.per_day.get(&today).copied().unwrap_or(0);
        let resets_24h = summary.resets.len() as u64;
        let crashes_24h = summary.crashes.len() as u64;
        let latest = summary.latest;
        let days = list_days_in(&self.root.join(BOARDS_DIR).join(board_id));
        Ok(json!({
            "boardId": profile.id,
            "name": profile.name,
            "enabled": profile.enabled,
            "since": days.first(),
            "days": days.len(),
            "availableDays": days,
            "events": event_count,
            "eventsToday": events_today,
            "resets24h": resets_24h,
            "crashes24h": crashes_24h,
            "latest": latest,
            "retentionDays": profile.retention_days,
            "quotaBytes": profile.quota_bytes,
            "bytes": board_bytes(&self.root.join(BOARDS_DIR).join(board_id)),
            "searchTool": "work_memory_search",
            "contextTool": "work_memory_context",
        }))
    }

    pub fn events(
        &self,
        board_id: &str,
        from: Option<&str>,
        to: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WorkMemoryEvent>, ProbeXError> {
        let dir = self.root.join(BOARDS_DIR).join(board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
        }
        if limit == 0 {
            let mut events = load_events(&self.root, board_id)?
                .into_iter()
                .filter(|event| date_in_range(&event.ts, from, to))
                .collect::<Vec<_>>();
            events.sort_by_key(|event| event.seq);
            return Ok(events);
        }
        // Timeline pages ask for the newest rows. Walk day files backwards so
        // a 100-row page normally reads only today's file, not every retained
        // day (and never decompresses history it cannot return).
        let mut selected = Vec::new();
        for (day, path) in event_paths_by_day(&dir).into_iter().rev() {
            if !day_in_range(&day, from, to) {
                continue;
            }
            let mut day_events = load_jsonl_path(&path)?
                .into_iter()
                .filter(|event| date_in_range(&event.ts, from, to))
                .collect::<Vec<_>>();
            day_events.sort_by_key(|event| event.seq);
            let remaining = limit.saturating_sub(selected.len());
            if day_events.len() > remaining {
                day_events = day_events.split_off(day_events.len() - remaining);
            }
            selected.extend(day_events);
            if selected.len() >= limit {
                break;
            }
        }
        selected.sort_by_key(|event| event.seq);
        Ok(selected)
    }

    /// Load a page immediately older than `before_seq`. The desktop uses this
    /// to keep the first timeline short without making cumulative history
    /// unreachable.
    pub fn events_before(
        &self,
        board_id: &str,
        before_seq: u64,
        from: Option<&str>,
        to: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WorkMemoryEvent>, ProbeXError> {
        let dir = self.root.join(BOARDS_DIR).join(board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
        }
        if limit == 0 {
            let mut events = load_events(&self.root, board_id)?
                .into_iter()
                .filter(|event| event.seq < before_seq && date_in_range(&event.ts, from, to))
                .collect::<Vec<_>>();
            events.sort_by_key(|event| event.seq);
            return Ok(events);
        }
        let mut selected = Vec::new();
        for (day, path) in event_paths_by_day(&dir).into_iter().rev() {
            if !day_in_range(&day, from, to) {
                continue;
            }
            let mut day_events = load_jsonl_path(&path)?
                .into_iter()
                .filter(|event| event.seq < before_seq && date_in_range(&event.ts, from, to))
                .collect::<Vec<_>>();
            day_events.sort_by_key(|event| event.seq);
            let remaining = limit.saturating_sub(selected.len());
            if day_events.len() > remaining {
                day_events = day_events.split_off(day_events.len() - remaining);
            }
            selected.extend(day_events);
            if selected.len() >= limit {
                break;
            }
        }
        selected.sort_by_key(|event| event.seq);
        Ok(selected)
    }

    pub fn search(&self, query: SearchQuery) -> Result<Vec<SearchMatch>, ProbeXError> {
        let matcher = SearchMatcher::new(&query.query, query.is_regex, query.case_sensitive)?;
        let dir = self.root.join(BOARDS_DIR).join(&query.board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!(
                "Unknown board: {}",
                query.board_id
            )));
        }
        let limit = query.limit.clamp(1, 200);
        let context = query.context.min(20);
        let mut hits: Vec<SearchMatch> = Vec::new();
        let mut pending_after: Vec<usize> = Vec::new();
        let mut before: VecDeque<WorkMemoryEvent> = VecDeque::new();
        for (day, path) in event_paths_by_day(&dir) {
            if !day_in_range(&day, query.from.as_deref(), query.to.as_deref()) {
                continue;
            }
            let mut events = load_jsonl_path(&path)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            for event in events {
                if !date_in_range(&event.ts, query.from.as_deref(), query.to.as_deref())
                    || query
                        .source
                        .as_deref()
                        .is_some_and(|value| event.source != value)
                    || query
                        .kind
                        .as_deref()
                        .is_some_and(|value| event.kind != value)
                {
                    continue;
                }
                pending_after.retain(|index| {
                    if hits[*index].after.len() < context {
                        hits[*index].after.push(event.clone());
                    }
                    hits[*index].after.len() < context
                });
                if hits.len() < limit && matcher.matches(&event.text) {
                    hits.push(SearchMatch {
                        event: event.clone(),
                        before: before.iter().cloned().collect(),
                        after: Vec::new(),
                    });
                    if context > 0 {
                        pending_after.push(hits.len() - 1);
                    }
                }
                if context > 0 {
                    before.push_back(event);
                    while before.len() > context {
                        before.pop_front();
                    }
                }
                if hits.len() >= limit && pending_after.is_empty() {
                    return Ok(hits);
                }
            }
        }
        Ok(hits)
    }

    pub fn context(
        &self,
        event_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Value, ProbeXError> {
        let (board_id, seq) = parse_event_id(event_id).ok_or_else(|| {
            ProbeXError::bad_request("eventId must have the form <board-id>:<sequence>")
        })?;
        let dir = self.root.join(BOARDS_DIR).join(board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
        }
        let before = before.min(200);
        let after = after.min(200);
        let paths = event_paths_by_day(&dir);
        let mut found = None;
        // Board sequence numbers increase with writes. Walk newest days first
        // so context for a recent event reads one file instead of the history.
        for index in (0..paths.len()).rev() {
            let mut events = load_jsonl_path(&paths[index].1)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            if let Some(position) = events.iter().position(|event| event.seq == seq) {
                found = Some((index, events, position));
                break;
            }
        }
        let (index, target_day, position) = found.ok_or_else(|| {
            ProbeXError::not_found(format!("Unknown work-memory event: {event_id}"))
        })?;
        let mut before_events = target_day[..position].to_vec();
        for index in (0..index).rev() {
            if before_events.len() >= before {
                break;
            }
            let mut events = load_jsonl_path(&paths[index].1)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            let need = before - before_events.len();
            let start = events.len().saturating_sub(need);
            let mut combined = events.split_off(start);
            combined.extend(before_events);
            before_events = combined;
        }
        if before_events.len() > before {
            before_events = before_events.split_off(before_events.len() - before);
        }
        let mut after_events = target_day[position + 1..].to_vec();
        for path in paths.iter().skip(index + 1) {
            if after_events.len() >= after {
                break;
            }
            let mut events = load_jsonl_path(&path.1)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            let need = after - after_events.len();
            after_events.extend(events.into_iter().take(need));
        }
        if after_events.len() > after {
            after_events.truncate(after);
        }
        let before_count = before_events.len();
        let after_count = after_events.len();
        let mut events = before_events;
        events.push(target_day[position].clone());
        events.extend(after_events);
        Ok(json!({
            "eventId": target_day[position].event_id,
            "events": events,
            "before": before_count,
            "after": after_count,
        }))
    }

    pub fn export(&self, board_id: &str) -> Result<String, ProbeXError> {
        let dir = self.root.join(BOARDS_DIR).join(board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
        }
        let mut out = String::new();
        for (_, path) in event_paths_by_day(&dir) {
            let mut events = load_jsonl_path(&path)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            for event in events {
                out.push_str(&serde_json::to_string(&event).unwrap_or_default());
                out.push('\n');
            }
        }
        Ok(out)
    }

    /// Path of the compact text view for a board and local calendar day.
    pub fn day_file_path(&self, board_id: &str, date: &str) -> PathBuf {
        self.root
            .join(BOARDS_DIR)
            .join(board_id)
            .join(format!("{date}.log"))
    }

    /// Attach a short, local-filesystem pointer to a board info object. Local
    /// agents can grep the day file directly; the bounded pointer is what gets
    /// injected into their instructions, while the structured tools remain
    /// available for remote callers that cannot read this machine's files.
    pub fn attach_grep_pointer(&self, board_id: &str, info: &mut Value) -> String {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let today_file = self.day_file_path(board_id, &today);
        let days = info["days"].as_u64().unwrap_or(0);
        let resets = info["resets24h"].as_u64().unwrap_or(0);
        let crashes = info["crashes24h"].as_u64().unwrap_or(0);
        let last = info["latest"]["ts"]
            .as_str()
            .and_then(compact_local_time)
            .unwrap_or_else(|| "none".into());
        let today_display = today_file.display().to_string();
        let pointer = format!(
            "Work Memory {board_id}: {days}d, last {last}, resets/crashes 24h {resets}/{crashes}. Today: {today_display} (older days .log.gz: zgrep). Tags [dev]/[you]/[agent:*]/[event:*]; #seq is id. Grep it (grep -n \"<word>\" <file>); never read whole. Say when you used it."
        );
        let pointer: String = pointer.chars().take(400).collect();
        info["todayDate"] = json!(today);
        info["todayFile"] = json!(today_display);
        info["olderDaysHint"] = json!(
            "Older days are beside todayFile as YYYY-MM-DD.log.gz; search them with zgrep -n <pattern> <file.gz>."
        );
        info["lineFormat"] = json!("<timestamp> [dev|you|agent:*|event:*] #<seq> <text>");
        info["grepHint"] = json!(
            "Grep todayFile (for example: grep -n <pattern> <file>). Never read the whole file; cite #<seq> when you use a line."
        );
        info["grepPointer"] = json!(pointer);
        pointer
    }

    /// Return a compact, grep-friendly day view. Reads the materialised
    /// `.log`/`.log.gz` when present, otherwise renders legacy JSONL days.
    pub fn day_text(
        &self,
        board_id: &str,
        date: Option<&str>,
        limit: usize,
    ) -> Result<Value, ProbeXError> {
        if !is_valid_board_id(board_id) {
            return Err(ProbeXError::bad_request("invalid board id"));
        }
        let dir = self.root.join(BOARDS_DIR).join(board_id);
        if !dir.exists() {
            return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
        }
        let date = date
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
        if NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_err() {
            return Err(ProbeXError::bad_request("date must use YYYY-MM-DD"));
        }
        let mut text = String::new();
        let text_path = dir.join(format!("{date}.log"));
        let text_gz = dir.join(format!("{date}.log.gz"));
        if text_path.is_file() {
            text = std::fs::read_to_string(&text_path).map_err(|error| {
                ProbeXError::app(format!("Cannot read {}: {error}", text_path.display()))
            })?;
        } else if text_gz.is_file() {
            let file = File::open(&text_gz).map_err(|error| ProbeXError::app(error.to_string()))?;
            let mut reader = GzDecoder::new(BufReader::new(file));
            let mut decoded = String::new();
            reader
                .read_to_string(&mut decoded)
                .map_err(|error| ProbeXError::app(error.to_string()))?;
            text = decoded;
        } else {
            let mut events = load_day_jsonl(&dir, &date)?;
            events.sort_by_key(|event| (event.ts.clone(), event.seq));
            for event in events {
                text.push_str(&render_event_line(&event));
                text.push('\n');
            }
        }
        let total = text.lines().count();
        let max = limit.min(5000);
        let truncated = max > 0 && total > max;
        let lines: Vec<&str> = if truncated {
            text.lines().skip(total - max).collect()
        } else {
            text.lines().collect()
        };
        Ok(json!({
            "boardId": board_id,
            "date": date,
            "lines": total,
            "returned": lines.len(),
            "truncated": truncated,
            "text": lines.join("\n"),
        }))
    }

    fn fallback_profile(&self) -> BoardProfile {
        let now = now_iso();
        BoardProfile {
            id: "board_unavailable".into(),
            name: "Work Memory unavailable".into(),
            fingerprints: Vec::new(),
            remote_links: Vec::new(),
            enabled: false,
            retention_days: DEFAULT_RETENTION_DAYS,
            quota_bytes: DEFAULT_BOARD_QUOTA_BYTES,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.tx.send(Command::Shutdown);
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkMemory {
    fn drop(&mut self) {
        // The last clone owns lifecycle; joined in `close` when callers need a
        // deterministic flush. Dropping the sender lets the writer drain.
        let _ = self.tx.try_send(Command::Flush {
            reply: mpsc::channel().0,
        });
    }
}

fn writer_loop(
    root: PathBuf,
    mut state: WriterState,
    rx: mpsc::Receiver<Command>,
    dropped: Arc<AtomicU64>,
    errors: Arc<Mutex<Vec<String>>>,
    summaries: Arc<Mutex<BTreeMap<String, BoardSummary>>>,
) {
    let _ = root;
    state.maintain_all();
    'outer: loop {
        let Ok(first) = rx.recv() else {
            break;
        };
        let mut command = Some(first);
        while let Some(current) = command.take() {
            let stop = state.handle_command(current, &dropped, &summaries);
            if stop {
                let _ = state.flush_daily();
                break 'outer;
            }
            command = match rx.try_recv() {
                Ok(next) => Some(next),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = state.flush_daily();
                    break 'outer;
                }
            };
        }
        // Process a burst before flushing, so a busy serial line does not pay
        // two open/flush cycles per line while an idle board is still durable
        // as soon as its queue drains.
        let _ = state.flush_daily();
        publish_errors(&state, &errors);
        state.publish_summaries(&summaries);
    }
    let _ = state.close_daily();
    publish_errors(&state, &errors);
    state.publish_summaries(&summaries);
    state.write_index();
}

fn publish_errors(state: &WriterState, errors: &Mutex<Vec<String>>) {
    let mut current = state.errors.values().cloned().collect::<Vec<_>>();
    current.sort();
    current.dedup();
    *errors.lock().unwrap() = current;
}

impl WriterState {
    fn publish_summaries(&mut self, published: &Mutex<BTreeMap<String, BoardSummary>>) {
        if self.dirty_summaries.is_empty() {
            return;
        }
        let mut target = published.lock().unwrap();
        for board_id in std::mem::take(&mut self.dirty_summaries) {
            if let Some(summary) = self.summaries.get(&board_id) {
                target.insert(board_id, summary.clone());
            } else {
                target.remove(&board_id);
            }
        }
    }

    /// Handle one queued command. Returns true when the writer should stop.
    fn handle_command(
        &mut self,
        command: Command,
        dropped: &AtomicU64,
        published: &Arc<Mutex<BTreeMap<String, BoardSummary>>>,
    ) -> bool {
        match command {
            Command::Resolve { request, reply } => {
                let _ = reply.send(self.resolve(request));
            }
            Command::Output(record) => {
                if dropped.load(Ordering::Relaxed) > 0 {
                    if let Some(board) = self.boards.get_mut(&record.board_id) {
                        *board.gaps.entry(record.session_id.clone()).or_default() +=
                            dropped.swap(0, Ordering::Relaxed);
                    }
                }
                self.output(record);
                self.maybe_maintain();
            }
            Command::Input(record) => {
                self.input(record);
                self.maybe_maintain();
            }
            Command::Lifecycle(record) => {
                self.lifecycle(record);
                self.maybe_maintain();
            }
            Command::SetBoard { profile, reply } => {
                let result = self.set_board(profile);
                self.publish_summaries(published);
                let _ = reply.send(result);
            }
            Command::SetEnabled {
                board_id,
                enabled,
                reply,
            } => {
                let _ = reply.send(self.set_enabled(&board_id, enabled));
            }
            Command::Clear { board_id, reply } => {
                let result = self.clear(&board_id);
                self.publish_summaries(published);
                let _ = reply.send(result);
            }
            Command::FlushSession { session_id, reply } => {
                let result = self
                    .flush_session(&session_id)
                    .and_then(|_| self.flush_daily());
                self.publish_summaries(published);
                let _ = reply.send(result);
            }
            Command::Flush { reply } => {
                let result = self.flush_daily();
                self.write_index();
                self.publish_summaries(published);
                let _ = reply.send(result);
            }
            Command::Shutdown => return true,
        }
        false
    }

    fn maybe_maintain(&mut self) {
        let ready = self
            .boards
            .values()
            .any(|board| board.writes_since_maintenance >= 512);
        if !ready {
            return;
        }
        for board in self.boards.values_mut() {
            board.writes_since_maintenance = 0;
        }
        self.maintain_all();
    }
}

struct SearchMatcher {
    plain: String,
    regex: Option<Regex>,
    case_sensitive: bool,
}

impl SearchMatcher {
    fn new(query: &str, is_regex: bool, case_sensitive: bool) -> Result<Self, ProbeXError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(ProbeXError::bad_request("query must not be empty"));
        }
        let pattern = if is_regex {
            if case_sensitive {
                query.to_string()
            } else {
                format!("(?i:{query})")
            }
        } else {
            query.to_string()
        };
        let regex = is_regex.then(|| {
            Regex::new(&pattern).map_err(|error| {
                ProbeXError::new(
                    ErrorCode::BadRequest,
                    format!("query is not a valid regular expression: {error}"),
                )
            })
        });
        Ok(Self {
            plain: if case_sensitive {
                query.to_string()
            } else {
                query.to_lowercase()
            },
            regex: regex.transpose()?,
            case_sensitive,
        })
    }

    fn matches(&self, text: &str) -> bool {
        if let Some(regex) = &self.regex {
            regex.is_match(text)
        } else if self.case_sensitive {
            text.contains(&self.plain)
        } else {
            text.to_lowercase().contains(&self.plain)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn lifecycle_event(
    board_id: &str,
    session_id: &str,
    channel: &str,
    endpoint: &str,
    source: &str,
    kind: &str,
    actor: Option<&str>,
    text: String,
    flags: Vec<String>,
) -> WorkMemoryEvent {
    WorkMemoryEvent {
        v: 1,
        seq: 0,
        event_id: String::new(),
        ts: String::new(),
        board_id: board_id.to_string(),
        session_id: (!session_id.is_empty()).then(|| session_id.to_string()),
        channel: channel.to_string(),
        endpoint: endpoint.to_string(),
        source: source.to_string(),
        kind: kind.to_string(),
        actor: actor.map(str::to_string),
        text,
        capture_id: None,
        raw_offset: None,
        flags,
    }
}

fn private_open(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|e| e.to_string())
}

fn private_create(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|e| e.to_string())
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Best effort for pre-existing directories created by older builds.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        rand::random::<u32>()
    ));
    let result = (|| -> std::result::Result<(), String> {
        let mut file = private_create(&tmp)?;
        file.write_all(contents).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(std::io::Error::other)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_ts(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn compact_local_time(value: &str) -> Option<String> {
    parse_ts(value).map(|ts| {
        ts.with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
}

fn local_date(ts: &str) -> Option<String> {
    parse_ts(ts).map(|value| value.with_timezone(&Local).date_naive().to_string())
}

fn date_in_range(ts: &str, from: Option<&str>, to: Option<&str>) -> bool {
    let fallback = &ts[..ts.len().min(10)];
    let date = local_date(ts).unwrap_or_else(|| fallback.to_string());
    from.is_none_or(|from| date.as_str() >= from) && to.is_none_or(|to| date.as_str() <= to)
}

fn day_in_range(day: &str, from: Option<&str>, to: Option<&str>) -> bool {
    from.is_none_or(|from| day >= from) && to.is_none_or(|to| day <= to)
}

fn is_valid_board_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn deterministic_board_id(endpoint: &str, kind: &str) -> String {
    let digest = Sha256::digest(format!("{kind}\0{endpoint}").as_bytes());
    format!("board_{}", hex::encode(&digest[..10]))
}

fn endpoint_matches(fingerprint: &BoardFingerprint, endpoint: &str, kind: &str) -> bool {
    if endpoint.is_empty() {
        return false;
    }
    fingerprint.endpoint.as_deref().is_some_and(|value| {
        value.eq_ignore_ascii_case(endpoint)
            && fingerprint.kind.as_deref().is_none_or(|item| item == kind)
    })
}

fn nonempty(value: String) -> Option<String> {
    let value = value.trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn nonempty_string(value: Option<String>) -> Option<String> {
    value.and_then(nonempty)
}

fn normalize_hex_id(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let clean = value
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X")
            .to_ascii_lowercase();
        (!clean.is_empty()).then_some(clean)
    })
}

/// Remove terminal escape sequences, NULs and other control bytes while
/// preserving tabs, printable text and ordinary CJK/UTF-8 content.
pub fn normalize_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                i += 1;
                match bytes.get(i).copied() {
                    Some(b'[') => {
                        i += 1;
                        while i < bytes.len() {
                            let byte = bytes[i];
                            i += 1;
                            if (0x40..=0x7e).contains(&byte) {
                                break;
                            }
                        }
                    }
                    Some(b']') => {
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    Some(_) => {
                        i += 1;
                    }
                    None => {}
                }
            }
            b'\r' => {
                if bytes.get(i + 1) != Some(&b'\n') {
                    out.push(b'\n');
                }
                i += 1;
            }
            b'\n' | b'\t' => {
                out.push(bytes[i]);
                i += 1;
            }
            byte if byte >= 0x20 => {
                out.push(byte);
                i += 1;
            }
            _ => i += 1,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn password_prompt(tail: &str) -> bool {
    let tail = tail.trim_end().to_ascii_lowercase();
    tail.ends_with("password:")
        || tail.ends_with("password: ")
        || tail.ends_with("passwd:")
        || tail.ends_with("login password:")
}

fn is_shell_prompt(line: &str) -> bool {
    let line = line.trim();
    if matches!(line, "=>" | "U-Boot>") {
        return true;
    }
    let Some((user, rest)) = line.split_once('@') else {
        return false;
    };
    let Some((host, path)) = rest.split_once(':') else {
        return false;
    };
    !user.is_empty()
        && !host.is_empty()
        && !path.is_empty()
        && (path.ends_with('#') || path.ends_with('$') || path.ends_with('>'))
}

fn looks_like_hidden_input(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("passwd ")
        || lower.starts_with("password ")
        || lower.starts_with("su -")
        || lower.contains(" password ")
}

/// Redact common credential assignments while leaving ordinary commands intact.
pub fn redact_secrets(text: &str) -> (String, bool) {
    static ASSIGNMENT: once_cell::sync::Lazy<Regex> = once_cell::sync::Lazy::new(|| {
        Regex::new(r#"(?i)(password|passwd|token|api[_-]?key|secret)\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap()
    });
    static FLAG: once_cell::sync::Lazy<Regex> = once_cell::sync::Lazy::new(|| {
        Regex::new(r#"(?i)(--(?:password|passwd|token|api-key|secret))(?:\s+|=)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#).unwrap()
    });
    static AUTH: once_cell::sync::Lazy<Regex> = once_cell::sync::Lazy::new(|| {
        Regex::new(r#"(?i)(authorization:\s*(?:bearer|basic)\s+)[^\s]+"#).unwrap()
    });
    let mut out = text.to_string();
    let mut redacted = false;
    out = ASSIGNMENT
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            redacted = true;
            format!("{}=***", &caps[1])
        })
        .into_owned();
    out = FLAG
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            redacted = true;
            format!("{} ***", &caps[1])
        })
        .into_owned();
    out = AUTH
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            redacted = true;
            format!("{}***", &caps[1])
        })
        .into_owned();
    (out, redacted)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// One compact, grep-friendly line for a Work Memory event.
///
/// The JSONL file remains the structured source of truth; this rendering is
/// also written to the sibling `.log` day file so a local Agent can grep it
/// without loading or decoding JSON.
pub fn render_event_line(event: &WorkMemoryEvent) -> String {
    let source = match (event.source.as_str(), event.kind.as_str()) {
        ("device", "output") => "[dev]".to_string(),
        ("human", "input") => "[you]".to_string(),
        ("agent", "input") => format!(
            "[agent:{}]",
            event
                .actor
                .as_deref()
                .filter(|actor| !actor.trim().is_empty())
                .unwrap_or("agent")
        ),
        ("app", _) | ("capture", _) => format!("[event:{}]", event.kind),
        (source, kind) => format!("[{source}/{kind}]"),
    };
    let text = event.text.replace('\r', "").replace('\n', "\\n");
    format!("{} {} #{} {}", event.ts, source, event.seq, text)
}

fn day_of_file_name(name: &str) -> Option<&str> {
    name.strip_suffix(".jsonl.gz")
        .or_else(|| name.strip_suffix(".jsonl"))
        .or_else(|| name.strip_suffix(".log.gz"))
        .or_else(|| name.strip_suffix(".log"))
}

fn load_day_jsonl(dir: &Path, date: &str) -> Result<Vec<WorkMemoryEvent>, ProbeXError> {
    let plain = dir.join(format!("{date}.jsonl"));
    let gz = dir.join(format!("{date}.jsonl.gz"));
    let path = if plain.is_file() {
        plain
    } else if gz.is_file() {
        gz
    } else {
        return Ok(Vec::new());
    };
    load_jsonl_path(&path)
}

fn load_jsonl_path(path: &Path) -> Result<Vec<WorkMemoryEvent>, ProbeXError> {
    let reader: Box<dyn BufRead> =
        if path.extension().and_then(|value| value.to_str()) == Some("gz") {
            Box::new(BufReader::new(GzDecoder::new(
                File::open(path).map_err(|error| ProbeXError::app(error.to_string()))?,
            )))
        } else {
            Box::new(BufReader::new(
                File::open(path).map_err(|error| ProbeXError::app(error.to_string()))?,
            ))
        };
    let mut events = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        if let Ok(event) = serde_json::from_str::<WorkMemoryEvent>(&line) {
            events.push(event);
        }
    }
    Ok(events)
}

/// One JSONL archive per local day. If an interrupted compaction left both the
/// plain and `.gz` copies behind, prefer the plain file instead of loading the
/// same events twice.
fn event_paths_by_day(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut paths: BTreeMap<String, (bool, PathBuf)> = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(day) = name.strip_suffix(".jsonl") {
                paths.insert(day.to_string(), (true, entry.path()));
            } else if let Some(day) = name.strip_suffix(".jsonl.gz") {
                paths
                    .entry(day.to_string())
                    .or_insert((false, entry.path()));
            }
        }
    }
    paths
        .into_iter()
        .map(|(day, (_, path))| (day, path))
        .collect()
}

fn load_events(root: &Path, board_id: &str) -> Result<Vec<WorkMemoryEvent>, ProbeXError> {
    let dir = root.join(BOARDS_DIR).join(board_id);
    if !dir.exists() {
        return Err(ProbeXError::not_found(format!("Unknown board: {board_id}")));
    }
    let mut events = Vec::new();
    for (_, path) in event_paths_by_day(&dir) {
        events.extend(load_jsonl_path(&path)?);
    }
    events.sort_by_key(|event| (event.ts.clone(), event.seq));
    Ok(events)
}

fn parse_event_id(value: &str) -> Option<(&str, u64)> {
    let (board, seq) = value.rsplit_once(':')?;
    if !is_valid_board_id(board) {
        return None;
    }
    Some((board, seq.parse().ok()?))
}

fn list_days_in(dir: &Path) -> Vec<String> {
    let mut days = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let day = day_of_file_name(&name).unwrap_or_default();
            if NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok() && !days.contains(&day.into()) {
                days.push(day.into());
            }
        }
    }
    days.sort();
    days
}

fn board_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| entry.metadata().map(|meta| meta.len()).unwrap_or(0))
        .sum()
}

fn compact_closed_days(dir: &Path) -> std::io::Result<()> {
    let today = Local::now().date_naive().to_string();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let (day, ext) = if let Some(day) = name.strip_suffix(".jsonl") {
            (day, "jsonl")
        } else if let Some(day) = name.strip_suffix(".log") {
            (day, "log")
        } else {
            continue;
        };
        if day >= today.as_str() {
            continue;
        }
        let path = entry.path();
        let target = dir.join(format!("{day}.{ext}.gz"));
        if target.exists() {
            // A crash after rename can leave both copies. Keep the plain file:
            // readers prefer it, and deleting it could drop a later line if the
            // local clock moved back to a day that had already been archived.
            continue;
        }
        let temp = dir.join(format!("{day}.{ext}.gz.tmp"));
        let source = File::open(&path)?;
        let output = private_create(&temp).map_err(std::io::Error::other)?;
        let mut encoder = GzEncoder::new(BufWriter::new(output), Compression::default());
        let mut reader = BufReader::new(source);
        std::io::copy(&mut reader, &mut encoder)?;
        encoder.finish()?.flush()?;
        std::fs::rename(&temp, &target)?;
        std::fs::remove_file(&path)?;
        let manifest = json!({
            "v": 1,
            "day": day,
            "file": target.file_name().and_then(|name| name.to_str()),
            "bytes": target.metadata()?.len(),
            "createdAt": now_iso(),
        });
        let manifest_name = if ext == "jsonl" {
            format!("{day}.manifest.json")
        } else {
            format!("{day}.log.manifest.json")
        };
        write_private_atomic(
            &dir.join(manifest_name),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&manifest).unwrap_or_default()
            )
            .as_bytes(),
        )?;
    }
    Ok(())
}

fn prune_retention(dir: &Path, retention_days: u32) -> std::io::Result<bool> {
    let cutoff = Local::now().date_naive() - ChronoDuration::days(retention_days as i64);
    let today = Local::now().date_naive().to_string();
    let mut removed = Vec::new();
    for (day, _bytes, paths) in archived_day_bundles(dir, &today) {
        let Ok(date) = NaiveDate::parse_from_str(&day, "%Y-%m-%d") else {
            continue;
        };
        if date < cutoff && remove_paths(&paths) > 0 {
            removed.push(day);
        }
    }
    if !removed.is_empty() {
        record_deletion(dir, "retention", &PathBuf::from(removed.join(",")));
    }
    Ok(!removed.is_empty())
}

fn enforce_board_quota(dir: &Path, quota: u64) -> std::io::Result<bool> {
    let today = Local::now().date_naive().to_string();
    let mut total = board_bytes(dir);
    if total <= quota {
        return Ok(false);
    }
    let mut removed = false;
    for (day, _bytes, paths) in archived_day_bundles(dir, &today) {
        if total <= quota {
            break;
        }
        let freed = remove_paths(&paths);
        if freed > 0 {
            total = total.saturating_sub(freed);
            record_deletion(dir, "quota", Path::new(&day));
            removed = true;
        }
    }
    Ok(removed)
}

fn archived_day_bundles(dir: &Path, today: &str) -> Vec<(String, u64, Vec<PathBuf>)> {
    let mut bundles: BTreeMap<String, (u64, Vec<PathBuf>)> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(day) = day_prefix(&name) else {
            continue;
        };
        if day >= today || NaiveDate::parse_from_str(day, "%Y-%m-%d").is_err() {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        let slot = bundles.entry(day.to_string()).or_default();
        slot.0 = slot.0.saturating_add(size);
        slot.1.push(path);
    }
    bundles
        .into_iter()
        .map(|(day, (bytes, paths))| (day, bytes, paths))
        .collect()
}

fn day_prefix(name: &str) -> Option<&str> {
    if name.len() > 11 && name.as_bytes().get(10) == Some(&b'.') {
        Some(&name[..10])
    } else {
        None
    }
}

fn remove_paths(paths: &[PathBuf]) -> u64 {
    let mut freed = 0u64;
    for path in paths {
        let bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        if std::fs::remove_file(path).is_ok() {
            freed = freed.saturating_add(bytes);
        }
    }
    freed
}

fn record_deletion(dir: &Path, reason: &str, path: &Path) {
    let marker = json!({
        "v": 1,
        "ts": now_iso(),
        "reason": reason,
        "path": path.display().to_string(),
    });
    let _ = private_open(&dir.join("deletions.jsonl"))
        .and_then(|mut file| writeln!(file, "{}", marker).map_err(|error| error.to_string()));
}

fn read_board(root: &Path, board_id: &str) -> Option<BoardProfile> {
    read_board_path(&root.join(BOARDS_DIR).join(board_id).join(BOARD_FILE))
}

fn read_board_path(path: &Path) -> Option<BoardProfile> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn memory_error(message: String) -> ProbeXError {
    ProbeXError::new(ErrorCode::AppError, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> (WorkMemory, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let memory = WorkMemory::open_with_capacity(dir.path(), 1024).unwrap();
        (memory, dir)
    }

    fn board(memory: &WorkMemory, endpoint: &str) -> BoardProfile {
        memory.resolve_board(BoardRequest {
            kind: "serial".into(),
            endpoint: endpoint.into(),
            ..Default::default()
        })
    }

    fn stored_event(board_id: &str, seq: u64, ts: &str, text: &str) -> WorkMemoryEvent {
        WorkMemoryEvent {
            v: 1,
            seq,
            event_id: format!("{board_id}:{seq}"),
            ts: ts.into(),
            board_id: board_id.into(),
            session_id: Some("s1".into()),
            channel: "serial".into(),
            endpoint: "COM1".into(),
            source: "device".into(),
            kind: "output".into(),
            actor: None,
            text: text.into(),
            capture_id: None,
            raw_offset: None,
            flags: vec![],
        }
    }

    #[test]
    fn output_is_grouped_by_lines_and_can_be_searched_with_context() {
        let (memory, _dir) = memory();
        let board = board(&memory, "/dev/ttyUSB0");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "/dev/ttyUSB0".into(),
            text: "\x1b[31mboot start\x1b[0m\r\nkernel panic - not syncing\r\nstill pending".into(),
            ..Default::default()
        });
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "/dev/ttyUSB0".into(),
            source: "human".into(),
            text: "reboot\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        let hits = memory
            .search(SearchQuery {
                board_id: board.id.clone(),
                query: "panic".into(),
                context: 1,
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].event.text, "kernel panic - not syncing");
        assert_eq!(hits[0].before[0].text, "boot start");
        assert_eq!(hits[0].after[0].text, "reboot");
        assert!(
            memory.context(&hits[0].event.event_id, 1, 1).unwrap()["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["text"] == "reboot")
        );
    }

    #[test]
    fn streaming_search_preserves_context_and_limit() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM17");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM17".into(),
            text: "one\r\nhit-a\r\nafter-a\r\nhit-b\r\nafter-b\r\n".into(),
            ..Default::default()
        });
        memory.flush().unwrap();

        let one = memory
            .search(SearchQuery {
                board_id: board.id.clone(),
                query: "hit".into(),
                context: 1,
                limit: 1,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].event.text, "hit-a");
        assert_eq!(one[0].before[0].text, "one");
        assert_eq!(one[0].after[0].text, "after-a");

        let both = memory
            .search(SearchQuery {
                board_id: board.id.clone(),
                query: "hit".into(),
                context: 1,
                limit: 2,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[1].event.text, "hit-b");
        assert_eq!(both[1].before[0].text, "after-a");
        assert_eq!(both[1].after[0].text, "after-b");
    }

    #[test]
    fn timeline_pages_backwards_without_losing_order() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM7");
        for index in 0..5 {
            memory.record_lifecycle(LifecycleRecord {
                board_id: board.id.clone(),
                session_id: format!("s{index}"),
                channel: "serial".into(),
                endpoint: "COM7".into(),
                source: "app".into(),
                kind: "connect".into(),
                text: format!("event {index}"),
                ..Default::default()
            });
        }
        memory.flush().unwrap();
        let latest = memory.events(&board.id, None, None, 2).unwrap();
        assert_eq!(
            latest
                .iter()
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>(),
            vec!["event 3", "event 4"]
        );
        let older = memory
            .events_before(&board.id, latest[0].seq, None, None, 2)
            .unwrap();
        assert_eq!(
            older
                .iter()
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>(),
            vec!["event 1", "event 2"]
        );
    }

    #[test]
    fn per_key_input_is_coalesced_into_one_command() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM8");
        for key in ["i", "f", "c", "o", "n", "f", "i", "g"] {
            memory.record_input(InputRecord {
                board_id: board.id.clone(),
                session_id: "s1".into(),
                channel: "serial".into(),
                endpoint: "COM8".into(),
                source: "human".into(),
                text: key.into(),
                ..Default::default()
            });
        }
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM8".into(),
            source: "human".into(),
            text: "\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();

        let events = memory.events(&board.id, None, None, 20).unwrap();
        let input = events
            .iter()
            .filter(|event| event.kind == "input")
            .collect::<Vec<_>>();
        assert_eq!(input.len(), 1);
        assert_eq!(input[0].text, "ifconfig");
        assert_eq!(input[0].session_id.as_deref(), Some("s1"));
    }

    #[test]
    fn repeated_prompts_and_blank_lines_are_not_stored() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM9");
        for text in [
            "root@UniHALO:/#\r",
            " \r",
            "root@UniHALO:/#\r",
            "root@UniHALO:/#\r",
        ] {
            memory.record_output(OutputRecord {
                board_id: board.id.clone(),
                session_id: "s1".into(),
                channel: "serial".into(),
                endpoint: "COM9".into(),
                text: text.into(),
                ..Default::default()
            });
        }
        memory.flush().unwrap();

        let events = memory.events(&board.id, None, None, 20).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, "root@UniHALO:/#");
    }

    #[test]
    fn an_unfinished_input_line_is_flushed_as_partial_on_disconnect() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM10");
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM10".into(),
            source: "human".into(),
            text: "ifcon".into(),
            ..Default::default()
        });
        memory.flush_session("s1").unwrap();

        let events = memory.events(&board.id, None, None, 20).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, "ifcon");
        assert!(events[0].flags.contains(&"partial".to_string()));
    }

    #[test]
    fn password_prompt_and_common_credentials_are_redacted() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM7");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM7".into(),
            text: "Password: ".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM7".into(),
            source: "human".into(),
            text: "hunter2\r".into(),
            ..Default::default()
        });
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM7".into(),
            source: "agent".into(),
            text: "curl -H 'Authorization: Bearer abc123' password=secret\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        let events = memory.events(&board.id, None, None, 10).unwrap();
        let hidden = events.iter().find(|event| event.text == "***").unwrap();
        assert!(hidden.flags.contains(&"hidden_input".to_string()));
        let agent = events.iter().find(|event| event.source == "agent").unwrap();
        assert!(!agent.text.contains("abc123"));
        assert!(!agent.text.contains("secret"));
        assert!(agent.flags.contains(&"secret_redacted".to_string()));
    }

    #[test]
    fn stable_identity_reuses_a_board_and_explicit_ids_are_safe() {
        let (memory, _dir) = memory();
        let first = board(&memory, "COM7");
        let second = board(&memory, "COM7");
        assert_eq!(first.id, second.id);
        let explicit = memory.resolve_board(BoardRequest {
            explicit_id: Some("bench A".into()),
            kind: "serial".into(),
            endpoint: "COM9".into(),
            ..Default::default()
        });
        assert_ne!(explicit.id, "bench A");
        assert_ne!(explicit.id, first.id);
        let configured = memory
            .set_board(json!({
                "id": "bench_a",
                "name": "EC200A bench A",
                "fingerprints": [{"kind": "serial", "endpoint": "COM9"}],
            }))
            .unwrap();
        assert_eq!(configured.name, "EC200A bench A");
        let map = memory.resolve_board(BoardRequest {
            explicit_id: Some("bench_a".into()),
            kind: "serial".into(),
            endpoint: "COM9".into(),
            ..Default::default()
        });
        assert_eq!(map.id, "bench_a");
    }

    #[test]
    fn disabled_boards_ignore_new_events_until_resumed() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM3");
        memory.set_enabled(&board.id, false).unwrap();
        memory.record_lifecycle(LifecycleRecord {
            board_id: board.id.clone(),
            session_id: "s".into(),
            channel: "serial".into(),
            endpoint: "COM3".into(),
            source: "app".into(),
            kind: "connect".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        assert!(memory.events(&board.id, None, None, 10).unwrap().is_empty());
        memory.set_enabled(&board.id, true).unwrap();
    }

    #[test]
    fn queue_pressure_turns_into_a_gap_event() {
        let dir = tempfile::tempdir().unwrap();
        let memory = WorkMemory::open_with_capacity(dir.path(), 1).unwrap();
        let board = board(&memory, "COM1");
        for index in 0..128 {
            memory.record_output(OutputRecord {
                board_id: board.id.clone(),
                session_id: "s".into(),
                channel: "serial".into(),
                endpoint: "COM1".into(),
                text: format!("line {index}\n"),
                ..Default::default()
            });
        }
        for _ in 0..20 {
            memory.flush().unwrap();
        }
        let events = memory.events(&board.id, None, None, 500).unwrap();
        assert!(
            events.iter().any(|event| event.kind == "gap"),
            "a saturated non-blocking queue must be visible in the timeline"
        );
    }

    #[test]
    fn day_text_is_materialised_and_grep_friendly() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM11");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM11".into(),
            text: "booting linux\r\nkernel panic - not syncing\r\n".into(),
            ..Default::default()
        });
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM11".into(),
            source: "human".into(),
            text: "reboot\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        let text_path = memory.day_file_path(&board.id, &today);
        let text = std::fs::read_to_string(&text_path).unwrap();
        assert!(text.contains("[dev]"), "{text}");
        assert!(text.contains("[you]"), "{text}");
        assert!(text.contains("reboot"), "{text}");
        assert!(text.contains("kernel panic - not syncing"), "{text}");
        assert!(text.contains("#2"), "{text}");

        let day = memory.day_text(&board.id, Some(&today), 1).unwrap();
        assert_eq!(day["date"], today);
        assert_eq!(day["truncated"], true);
        assert_eq!(day["returned"], 1);
        assert!(day["text"].as_str().unwrap().contains("reboot"));
    }

    #[test]
    fn date_filters_use_the_local_calendar_day() {
        let ts = "2026-12-21T16:30:00.000Z";
        let local_day = parse_ts(ts)
            .unwrap()
            .with_timezone(&Local)
            .date_naive()
            .to_string();
        assert!(date_in_range(ts, Some(&local_day), Some(&local_day)));
        let other = parse_ts(ts)
            .unwrap()
            .with_timezone(&Local)
            .date_naive()
            .pred_opt()
            .unwrap()
            .to_string();
        assert!(!date_in_range(ts, Some(&other), Some(&other)));
    }

    #[test]
    fn closed_log_days_are_compressed_without_losing_day_text() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM12");
        memory.flush().unwrap();
        let dir = memory.root().join(BOARDS_DIR).join(&board.id);
        let event = WorkMemoryEvent {
            v: 1,
            seq: 1,
            event_id: format!("{}:1", board.id),
            ts: "2020-01-01T00:00:00.000Z".into(),
            board_id: board.id.clone(),
            session_id: Some("s1".into()),
            channel: "serial".into(),
            endpoint: "COM12".into(),
            source: "device".into(),
            kind: "output".into(),
            actor: None,
            text: "legacy drive line".into(),
            capture_id: None,
            raw_offset: None,
            flags: vec![],
        };
        std::fs::write(
            dir.join("2020-01-01.jsonl"),
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
        std::fs::write(
            dir.join("2020-01-01.log"),
            "2020-01-01T00:00:00.000Z [dev] #1 legacy drive line\n",
        )
        .unwrap();

        compact_closed_days(&dir).unwrap();
        assert!(dir.join("2020-01-01.jsonl.gz").is_file());
        assert!(dir.join("2020-01-01.log.gz").is_file());
        assert!(!dir.join("2020-01-01.log").exists());
        assert!(list_days_in(&dir).contains(&"2020-01-01".to_string()));

        let day = memory.day_text(&board.id, Some("2020-01-01"), 0).unwrap();
        assert!(day["text"].as_str().unwrap().contains("legacy drive line"));
    }

    #[test]
    fn clear_removes_events_but_keeps_the_board_identity() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM2");
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s".into(),
            channel: "serial".into(),
            endpoint: "COM2".into(),
            source: "human".into(),
            text: "AT\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        memory.clear(&board.id).unwrap();
        assert!(memory.events(&board.id, None, None, 10).unwrap().is_empty());
        assert_eq!(memory.info(&board.id).unwrap()["events"], 0);
        memory.record_input(InputRecord {
            board_id: board.id.clone(),
            session_id: "s".into(),
            channel: "serial".into(),
            endpoint: "COM2".into(),
            source: "human".into(),
            text: "AT\r".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        assert_eq!(memory.info(&board.id).unwrap()["events"], 1);
        assert_eq!(memory.board(&board.id).unwrap().id, board.id);
    }

    #[test]
    fn grep_pointer_is_short_and_names_today_file() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM13");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM13".into(),
            text: "booting\r\nkernel panic\r\n".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        let mut info = memory.info(&board.id).unwrap();
        let pointer = memory.attach_grep_pointer(&board.id, &mut info);
        assert!(pointer.chars().count() <= 400, "{pointer}");
        assert!(pointer.contains(".log"), "{pointer}");
        assert!(pointer.contains("never read whole"), "{pointer}");
        assert!(pointer.contains("resets/crashes 24h"), "{pointer}");
        assert!(info["grepHint"].as_str().unwrap().contains("grep"));
        let today_file = info["todayFile"].as_str().unwrap();
        let text = std::fs::read_to_string(today_file).unwrap();
        assert!(
            text.contains("[dev]") && text.contains("kernel panic"),
            "{text}"
        );
    }

    #[test]
    fn reset_and_failure_counts_ignore_ordinary_boot_text() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM19");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM19".into(),
            text: "boot stage 1\r\nperipheral boot check ok\r\nU-Boot 2024.04\r\nkernel panic - not syncing\r\n"
                .into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        let info = memory.info(&board.id).unwrap();
        assert_eq!(info["resets24h"], 1, "{info}");
        assert_eq!(info["crashes24h"], 1, "{info}");
    }

    #[test]
    fn timeline_pages_read_newest_days_first_and_ignore_duplicate_archives() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM14");
        memory.flush().unwrap();
        let dir = memory.root().join(BOARDS_DIR).join(&board.id);
        let first_day = [
            stored_event(&board.id, 1, "2020-01-01T00:00:01.000Z", "one"),
            stored_event(&board.id, 2, "2020-01-01T00:00:02.000Z", "two"),
            stored_event(&board.id, 3, "2020-01-01T00:00:03.000Z", "three"),
        ];
        let second_day = [
            stored_event(&board.id, 4, "2020-01-02T00:00:01.000Z", "four"),
            stored_event(&board.id, 5, "2020-01-02T00:00:02.000Z", "five"),
            stored_event(&board.id, 6, "2020-01-02T00:00:03.000Z", "six"),
        ];
        for (day, events) in [("2020-01-01", first_day), ("2020-01-02", second_day)] {
            let body = events
                .iter()
                .map(|event| serde_json::to_string(event).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            std::fs::write(dir.join(format!("{day}.jsonl")), &body).unwrap();
            std::fs::write(dir.join(format!("{day}.jsonl.gz")), b"duplicate archive").unwrap();
        }

        let latest = memory.events(&board.id, None, None, 2).unwrap();
        assert_eq!(
            latest.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![5, 6]
        );
        let older = memory.events_before(&board.id, 5, None, None, 2).unwrap();
        assert_eq!(
            older.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![3, 4]
        );
        let first = memory
            .events(&board.id, Some("2020-01-01"), Some("2020-01-01"), 10)
            .unwrap();
        assert_eq!(
            first.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        // Direct fixture writes bypass the writer's cache; reopening verifies
        // that startup summary construction ignores the stray .gz duplicate.
        memory.close();
        drop(memory);
        let memory = WorkMemory::open_with_capacity(_dir.path(), 1024).unwrap();
        let info = memory.info(&board.id).unwrap();
        assert_eq!(
            info["events"], 6,
            "a stray .gz beside .jsonl must not double-count"
        );
    }

    #[test]
    fn context_window_crosses_day_files_in_chunks() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM18");
        memory.flush().unwrap();
        let dir = memory.root().join(BOARDS_DIR).join(&board.id);
        let days = [
            ("2020-01-01", [1u64, 2, 3]),
            ("2020-01-02", [4, 5, 6]),
            ("2020-01-03", [7, 8, 9]),
        ];
        for (day, seqs) in days {
            let body = seqs
                .into_iter()
                .map(|seq| {
                    serde_json::to_string(&stored_event(
                        &board.id,
                        seq,
                        &format!("{day}T00:00:0{seq}.000Z"),
                        &format!("event {seq}"),
                    ))
                    .unwrap()
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            std::fs::write(dir.join(format!("{day}.jsonl")), body).unwrap();
        }

        let context = memory.context(&format!("{}:5", board.id), 2, 2).unwrap();
        let seqs = context["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["seq"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(seqs, vec![3, 4, 5, 6, 7]);
        assert_eq!(context["before"], 2);
        assert_eq!(context["after"], 2);

        let exported = memory.export(&board.id).unwrap();
        let lines = exported.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 9);
        assert!(lines[0].contains("\"seq\":1"));
        assert!(lines[8].contains("\"seq\":9"));
    }

    #[cfg(unix)]
    #[test]
    fn work_memory_files_and_archives_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (memory, _dir) = memory();
        let board = board(&memory, "COM15");
        memory.record_output(OutputRecord {
            board_id: board.id.clone(),
            session_id: "s1".into(),
            channel: "serial".into(),
            endpoint: "COM15".into(),
            text: "secret-containing output\r\n".into(),
            ..Default::default()
        });
        memory.flush().unwrap();
        let dir = memory.root().join(BOARDS_DIR).join(&board.id);
        let today = Local::now().format("%Y-%m-%d").to_string();
        for name in [format!("{today}.jsonl"), format!("{today}.log")] {
            let mode = std::fs::metadata(dir.join(&name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }

        let event = stored_event(&board.id, 1, "2020-01-01T00:00:00.000Z", "old line");
        std::fs::write(
            dir.join("2020-01-01.jsonl"),
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
        std::fs::write(dir.join("2020-01-01.log"), "old line\n").unwrap();
        compact_closed_days(&dir).unwrap();
        for name in [
            "2020-01-01.jsonl.gz",
            "2020-01-01.log.gz",
            "2020-01-01.manifest.json",
            "2020-01-01.log.manifest.json",
        ] {
            let mode = std::fs::metadata(dir.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name}");
        }
    }

    #[test]
    fn quota_removes_complete_closed_day_bundles() {
        let (memory, _dir) = memory();
        let board = board(&memory, "COM16");
        memory.flush().unwrap();
        let dir = memory.root().join(BOARDS_DIR).join(&board.id);
        let today = Local::now().format("%Y-%m-%d").to_string();
        for name in [
            "2020-01-01.jsonl.gz".to_string(),
            "2020-01-01.log.gz".to_string(),
            "2020-01-01.manifest.json".to_string(),
            "2020-01-01.log.manifest.json".to_string(),
        ] {
            std::fs::write(dir.join(name), b"old").unwrap();
        }
        std::fs::write(dir.join(format!("{today}.log")), b"today").unwrap();
        enforce_board_quota(&dir, 1).unwrap();
        for name in [
            "2020-01-01.jsonl.gz",
            "2020-01-01.log.gz",
            "2020-01-01.manifest.json",
            "2020-01-01.log.manifest.json",
        ] {
            assert!(
                !dir.join(name).exists(),
                "{name} must be removed as one bundle"
            );
        }
        assert!(dir.join(format!("{today}.log")).exists());
    }
}
