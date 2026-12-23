//! Observe sessions: `observe.yaml` parsing (`src/observe_config.py`) and the
//! matching engine plus report rendering (`src/observe.py`).
//!
//! The engine never spawns processes: running a `verify_script` is delegated
//! to a caller-supplied [`VerifyRunner`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use probex_domain::{ErrorCode, ProbeXError};
use regex::Regex;
use serde_json::{json, Value};
use serde_yaml::Value as Yaml;

use crate::models::{AssertionResult, LogRecord, ObserveReport, ObservedHit, VerifyScriptResult};
use crate::util::{py_isoformat_ms, py_round, py_splitlines, py_str_json};

fn config_error(message: impl Into<String>) -> ProbeXError {
    ProbeXError::new(ErrorCode::BadConfig, message)
}

fn compile_ignore_case(pattern: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!("(?i){pattern}"))
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// A single watch pattern.
#[derive(Debug, Clone)]
pub struct WatchItem {
    pub name: String,
    pub pattern: String,
    pub is_regex: bool,
    pub context_lines: usize,
    pub group: String,
    pub severity: String,
    compiled: Option<Regex>,
}

impl PartialEq for WatchItem {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.pattern == other.pattern
            && self.is_regex == other.is_regex
            && self.context_lines == other.context_lines
            && self.group == other.group
            && self.severity == other.severity
    }
}

impl WatchItem {
    /// A watch item with the Python defaults (`context_lines=5`, group
    /// `default`, severity `info`). Fails when `is_regex` and the pattern does
    /// not compile.
    pub fn new(name: &str, pattern: &str, is_regex: bool) -> Result<Self, regex::Error> {
        Self::with(name, pattern, is_regex, 5, "default", "info")
    }

    pub fn with(
        name: &str,
        pattern: &str,
        is_regex: bool,
        context_lines: usize,
        group: &str,
        severity: &str,
    ) -> Result<Self, regex::Error> {
        let compiled = if is_regex {
            Some(compile_ignore_case(pattern)?)
        } else {
            None
        };
        Ok(Self {
            name: name.to_string(),
            pattern: pattern.to_string(),
            is_regex,
            context_lines,
            group: group.to_string(),
            severity: severity.to_string(),
            compiled,
        })
    }

    pub fn matches(&self, text: &str) -> bool {
        match &self.compiled {
            Some(regex) if self.is_regex => regex.is_match(text),
            _ => text.contains(&self.pattern),
        }
    }
}

/// A single expect or absence assertion.
#[derive(Debug, Clone)]
pub struct AssertionItem {
    pub pattern: String,
    pub is_regex: bool,
    pub hint: String,
    compiled: Option<Regex>,
}

impl PartialEq for AssertionItem {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern && self.is_regex == other.is_regex && self.hint == other.hint
    }
}

impl AssertionItem {
    pub fn new(pattern: &str, is_regex: bool, hint: &str) -> Result<Self, regex::Error> {
        let compiled = if is_regex {
            Some(compile_ignore_case(pattern)?)
        } else {
            None
        };
        Ok(Self {
            pattern: pattern.to_string(),
            is_regex,
            hint: hint.to_string(),
            compiled,
        })
    }

    pub fn matches(&self, text: &str) -> bool {
        match &self.compiled {
            Some(regex) if self.is_regex => regex.is_match(text),
            _ => text.contains(&self.pattern),
        }
    }
}

/// Parsed `observe.yaml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ObserveConfig {
    pub session: String,
    pub port: String,
    pub baudrate: i64,
    pub capture_duration: i64,
    pub full_log: String,
    pub watch: Vec<WatchItem>,
    pub expect: Vec<AssertionItem>,
    pub absence: Vec<AssertionItem>,
    pub verify_script: String,
    pub config_dir: PathBuf,
}

impl ObserveConfig {
    /// A config with the dataclass defaults; `config_dir` is the process cwd.
    pub fn new(session: &str, port: &str) -> Self {
        Self {
            session: session.to_string(),
            port: port.to_string(),
            baudrate: 115_200,
            capture_duration: 0,
            full_log: String::new(),
            watch: Vec::new(),
            expect: Vec::new(),
            absence: Vec::new(),
            verify_script: String::new(),
            config_dir: std::env::current_dir().unwrap_or_default(),
        }
    }
}

fn yaml_to_json(value: &Yaml) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Python `str()` of a YAML value.
fn py_str_yaml(value: &Yaml) -> String {
    py_str_json(&yaml_to_json(value))
}

/// Python truthiness of a YAML value.
fn py_truthy_yaml(value: &Yaml) -> bool {
    crate::util::py_truthy(&yaml_to_json(value))
}

/// `isinstance(value, int)` (which includes `bool`) and its integer value.
fn as_py_int(value: &Yaml) -> Option<i64> {
    match value {
        Yaml::Bool(flag) => Some(i64::from(*flag)),
        Yaml::Number(number) if number.is_i64() || number.is_u64() => number.as_i64(),
        Yaml::Tagged(tagged) => as_py_int(&tagged.value),
        _ => None,
    }
}

fn py_type_name(value: &Yaml) -> &'static str {
    match value {
        Yaml::Null => "NoneType",
        Yaml::Bool(_) => "bool",
        Yaml::Number(number) if number.is_f64() => "float",
        Yaml::Number(_) => "int",
        Yaml::String(_) => "str",
        Yaml::Sequence(_) => "list",
        Yaml::Mapping(_) => "dict",
        Yaml::Tagged(tagged) => py_type_name(&tagged.value),
    }
}

/// What iterating a value yields in Python, as YAML values.
fn py_iter(value: &Yaml) -> Result<Vec<Yaml>, ProbeXError> {
    match value {
        Yaml::Sequence(items) => Ok(items.clone()),
        Yaml::String(text) => Ok(text.chars().map(|c| Yaml::String(c.to_string())).collect()),
        Yaml::Mapping(map) => Ok(map.keys().cloned().collect()),
        other => Err(config_error(format!(
            "'{}' object is not iterable",
            py_type_name(other)
        ))),
    }
}

fn get<'a>(map: &'a serde_yaml::Mapping, key: &str) -> Option<&'a Yaml> {
    map.get(Yaml::String(key.to_string()))
}

/// Load and validate an `observe.yaml` file.
pub fn parse_observe_config(path: &Path) -> Result<ObserveConfig, ProbeXError> {
    if !path.exists() {
        return Err(config_error(format!(
            "Config file not found: {}",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| config_error(format!("Invalid YAML in {}: {e}", path.display())))?;
    let config_dir = std::fs::canonicalize(path)
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| path.parent().map(Path::to_path_buf).unwrap_or_default());
    parse_observe_yaml_str(&text, &path.display().to_string(), config_dir)
}

/// Parse YAML text that would have lived at `display_path`.
pub fn parse_observe_yaml_str(
    text: &str,
    display_path: &str,
    config_dir: PathBuf,
) -> Result<ObserveConfig, ProbeXError> {
    let raw: Yaml = if text.trim().is_empty() {
        Yaml::Null
    } else {
        serde_yaml::from_str(text)
            .map_err(|exc| config_error(format!("Invalid YAML in {display_path}: {exc}")))?
    };
    match raw {
        Yaml::Mapping(map) => parse_mapping(&map, config_dir),
        _ => Err(config_error(
            "observe.yaml must be a YAML mapping at the top level",
        )),
    }
}

/// Parse an observe spec that never lived in a file (`parse_observe_dict`).
pub fn parse_observe_value(
    raw: &Value,
    config_dir: Option<PathBuf>,
) -> Result<ObserveConfig, ProbeXError> {
    let yaml: Yaml = serde_yaml::to_value(raw).map_err(|e| config_error(e.to_string()))?;
    match yaml {
        Yaml::Mapping(map) => parse_mapping(
            &map,
            config_dir.unwrap_or_else(|| std::env::current_dir().unwrap_or_default()),
        ),
        _ => Err(config_error(
            "observe spec must be a mapping at the top level",
        )),
    }
}

fn check_required(map: &serde_yaml::Mapping, field: &str) -> Result<(), ProbeXError> {
    match get(map, field) {
        None | Some(Yaml::Null) => Err(config_error(format!(
            "'{field}' is required in observe.yaml"
        ))),
        Some(value) if py_str_yaml(value).trim().is_empty() => Err(config_error(format!(
            "'{field}' is required in observe.yaml"
        ))),
        _ => Ok(()),
    }
}

fn parse_mapping(
    map: &serde_yaml::Mapping,
    config_dir: PathBuf,
) -> Result<ObserveConfig, ProbeXError> {
    check_required(map, "session")?;
    check_required(map, "port")?;

    let empty = Yaml::Sequence(Vec::new());
    let watch_raw = get(map, "watch").unwrap_or(&empty);
    let Yaml::Sequence(watch_items_raw) = watch_raw else {
        return Err(config_error("'watch' must be a list"));
    };
    let mut watch = Vec::new();
    for (index, item) in watch_items_raw.iter().enumerate() {
        let Yaml::Mapping(item) = item else {
            return Err(config_error(format!("watch[{index}] must be a mapping")));
        };
        watch.push(parse_watch_item(item, index)?);
    }
    let expect = parse_assertions(get(map, "expect").unwrap_or(&empty), "expect")?;
    let absence = parse_assertions(get(map, "absence").unwrap_or(&empty), "absence")?;
    if watch.is_empty() && expect.is_empty() && absence.is_empty() {
        return Err(config_error(
            "At least one of 'watch', 'expect', or 'absence' must be present",
        ));
    }

    let empty_str = Yaml::String(String::new());
    let verify_script = get(map, "verify_script").unwrap_or(&empty_str);
    if py_truthy_yaml(verify_script) && !matches!(verify_script, Yaml::String(_)) {
        return Err(config_error("'verify_script' must be a string path"));
    }
    let full_log = get(map, "full_log").unwrap_or(&empty_str);
    if py_truthy_yaml(full_log) && !matches!(full_log, Yaml::String(_)) {
        return Err(config_error("'full_log' must be a string path"));
    }
    let capture_duration = match get(map, "capture_duration") {
        None => 0,
        Some(value) => match as_py_int(value) {
            Some(v) if v >= 0 => v,
            _ => {
                return Err(config_error(
                    "'capture_duration' must be a non-negative integer",
                ))
            }
        },
    };
    let baudrate = match get(map, "baudrate") {
        None => 115_200,
        Some(value) => match as_py_int(value) {
            Some(v) if v > 0 => v,
            _ => return Err(config_error("'baudrate' must be a positive integer")),
        },
    };

    Ok(ObserveConfig {
        session: py_str_yaml(get(map, "session").expect("checked")),
        port: py_str_yaml(get(map, "port").expect("checked")),
        baudrate,
        capture_duration,
        full_log: py_str_yaml(full_log),
        watch,
        expect,
        absence,
        verify_script: py_str_yaml(verify_script),
        config_dir,
    })
}

fn parse_watch_item(raw: &serde_yaml::Mapping, index: usize) -> Result<WatchItem, ProbeXError> {
    let name = match get(raw, "name") {
        Some(Yaml::String(name)) if !name.trim().is_empty() => name.trim().to_string(),
        _ => return Err(config_error(format!("watch[{index}].name is required"))),
    };
    let pattern = match get(raw, "pattern") {
        Some(Yaml::String(pattern)) if !pattern.trim().is_empty() => pattern.trim().to_string(),
        _ => return Err(config_error(format!("watch[{index}].pattern is required"))),
    };
    let context_lines = match get(raw, "context_lines") {
        None => 5,
        Some(value) => match as_py_int(value) {
            Some(v) if v >= 0 => v as usize,
            _ => {
                return Err(config_error(format!(
                    "watch[{index}].context_lines must be a non-negative integer"
                )))
            }
        },
    };
    let is_regex = match get(raw, "is_regex") {
        None => false,
        Some(Yaml::Bool(flag)) => *flag,
        Some(_) => {
            return Err(config_error(format!(
                "watch[{index}].is_regex must be a boolean"
            )))
        }
    };
    let group = match get(raw, "group") {
        None => "default".to_string(),
        Some(Yaml::String(group)) => group.trim().to_string(),
        Some(_) => {
            return Err(config_error(format!(
                "watch[{index}].group must be a string"
            )))
        }
    };
    let severity = match get(raw, "severity") {
        None => "info".to_string(),
        Some(Yaml::String(severity)) => severity.trim().to_string(),
        Some(_) => {
            return Err(config_error(format!(
                "watch[{index}].severity must be a string"
            )))
        }
    };
    WatchItem::with(&name, &pattern, is_regex, context_lines, &group, &severity).map_err(|exc| {
        config_error(format!(
            "watch[{index}] pattern '{pattern}' is not a valid regex: {exc}"
        ))
    })
}

fn parse_assertions(raw: &Yaml, section: &str) -> Result<Vec<AssertionItem>, ProbeXError> {
    let mut items = Vec::new();
    for (index, item) in py_iter(raw)?.iter().enumerate() {
        let Yaml::Mapping(item) = item else {
            return Err(config_error(format!(
                "{section}[{index}] must be a mapping"
            )));
        };
        let pattern = match get(item, "pattern") {
            Some(Yaml::String(pattern)) if !pattern.trim().is_empty() => pattern.trim().to_string(),
            _ => {
                return Err(config_error(format!(
                    "{section}[{index}].pattern is required"
                )))
            }
        };
        let is_regex = match get(item, "is_regex") {
            None => false,
            Some(Yaml::Bool(flag)) => *flag,
            Some(_) => {
                return Err(config_error(format!(
                    "{section}[{index}].is_regex must be a boolean"
                )))
            }
        };
        let hint = match get(item, "hint") {
            None => String::new(),
            Some(Yaml::String(hint)) => hint.trim().to_string(),
            Some(_) => {
                return Err(config_error(format!(
                    "{section}[{index}].hint must be a string"
                )))
            }
        };
        items.push(
            AssertionItem::new(&pattern, is_regex, &hint).map_err(|exc| {
                config_error(format!(
                    "{section}[{index}] pattern '{pattern}' is not a valid regex: {exc}"
                ))
            })?,
        );
    }
    Ok(items)
}

/// Human-readable summary of a parsed config (`--dry-run`).
pub fn dry_run_summary(config: &ObserveConfig) -> String {
    let mut lines = vec![
        "=== observe.yaml dry-run ===".to_string(),
        String::new(),
        format!("Session:     {}", config.session),
        format!("Port:        {}", config.port),
        format!("Baudrate:    {}", config.baudrate),
        format!(
            "Duration:    {}",
            if config.capture_duration == 0 {
                "manual (Ctrl+C)".to_string()
            } else {
                format!("{}s", config.capture_duration)
            }
        ),
        format!(
            "Full log:    {}",
            if config.full_log.is_empty() {
                "(not saved)"
            } else {
                &config.full_log
            }
        ),
        format!(
            "Verify:      {}",
            if config.verify_script.is_empty() {
                "(none)"
            } else {
                &config.verify_script
            }
        ),
        format!("Config dir:  {}", config.config_dir.display()),
        String::new(),
        format!("Watch items: {}", config.watch.len()),
    ];
    for item in &config.watch {
        let kind = if item.is_regex { "regex" } else { "text" };
        lines.push(format!(
            "  - [{}] {}  ({}, window=±{}, severity={})",
            item.group, item.name, kind, item.context_lines, item.severity
        ));
        lines.push(format!("    pattern: {}", item.pattern));
    }
    lines.extend([
        String::new(),
        format!("Expect assertions: {}", config.expect.len()),
    ]);
    for item in &config.expect {
        let kind = if item.is_regex { "regex" } else { "text" };
        lines.push(format!("  - [{kind}] {}  ({})", item.pattern, item.hint));
    }
    lines.extend([
        String::new(),
        format!("Absence assertions: {}", config.absence.len()),
    ]);
    for item in &config.absence {
        let kind = if item.is_regex { "regex" } else { "text" };
        lines.push(format!("  - [{kind}] {}  ({})", item.pattern, item.hint));
    }
    lines.join("\n") + "\n"
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// What a [`VerifyRunner`] is asked to execute: `python <script_path>` in
/// `cwd` with `env` added to the environment, killed after `timeout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyRequest {
    pub script_path: PathBuf,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

/// Executes verify scripts on behalf of the engine (the runtime crate owns
/// process spawning). Implementations fill `passed`, `exit_code`, the
/// stripped `stdout`/`stderr` and `timeout`.
pub trait VerifyRunner {
    fn run(&self, request: &VerifyRequest) -> VerifyScriptResult;
}

pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(60);

/// `_resolve_full_log_path`: relative paths hang off `config_dir`; an empty
/// path resolves to `.` like `Path()`.
pub fn resolve_full_log_path(config: &ObserveConfig) -> PathBuf {
    if config.full_log.is_empty() {
        return PathBuf::from(".");
    }
    let path = PathBuf::from(&config.full_log);
    if path.is_absolute() {
        path
    } else {
        config.config_dir.join(path)
    }
}

/// Matches log lines against an [`ObserveConfig`] in real time.
pub struct ObserveEngine {
    config: ObserveConfig,
    buffer_of: Vec<usize>,
    buffers: Vec<(usize, VecDeque<(usize, LogRecord)>)>,
    hits: Vec<ObservedHit>,
    line_count: usize,
    start: Option<Instant>,
    running: bool,
    all_lines: Vec<String>,
    pending: Vec<(usize, usize)>,
    write_full_log: bool,
    full_log: Option<BufWriter<File>>,
    full_log_error: Option<String>,
}

impl ObserveEngine {
    pub fn new(config: ObserveConfig) -> Self {
        // Python keys buffers by watch name: duplicate names share one deque
        // (sized by the last item with that name).
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut buffers: Vec<(usize, VecDeque<(usize, LogRecord)>)> = Vec::new();
        let mut buffer_of = Vec::new();
        for item in &config.watch {
            let size = item.context_lines * 2 + 1;
            let index = match by_name.get(&item.name) {
                Some(&index) => {
                    buffers[index] = (size, VecDeque::new());
                    index
                }
                None => {
                    buffers.push((size, VecDeque::new()));
                    by_name.insert(item.name.clone(), buffers.len() - 1);
                    buffers.len() - 1
                }
            };
            buffer_of.push(index);
        }
        Self {
            config,
            buffer_of,
            buffers,
            hits: Vec::new(),
            line_count: 0,
            start: None,
            running: false,
            all_lines: Vec::new(),
            pending: Vec::new(),
            write_full_log: true,
            full_log: None,
            full_log_error: None,
        }
    }

    /// Disable streaming lines to `config.full_log` (offline replays whose
    /// input already *is* the full log).
    pub fn without_full_log_writer(mut self) -> Self {
        self.write_full_log = false;
        self
    }

    pub fn config(&self) -> &ObserveConfig {
        &self.config
    }

    pub fn hits(&self) -> &[ObservedHit] {
        &self.hits
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn hit_count(&self) -> usize {
        self.hits.len()
    }

    pub fn hit_count_for(&self, watch_name: &str) -> usize {
        self.hits
            .iter()
            .filter(|hit| hit.watch_name == watch_name)
            .count()
    }

    pub fn elapsed_seconds(&self) -> f64 {
        self.start
            .map(|start| start.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    /// First error raised while writing the full log, if any.
    pub fn full_log_error(&self) -> Option<&str> {
        self.full_log_error.as_deref()
    }

    /// Begin (or reset) an observation session.
    pub fn start(&mut self) {
        self.hits.clear();
        self.all_lines.clear();
        self.pending.clear();
        self.line_count = 0;
        self.start = Some(Instant::now());
        self.running = true;
        for (_, buffer) in &mut self.buffers {
            buffer.clear();
        }
    }

    pub fn stop(&mut self) {
        self.running = false;
        if let Some(mut writer) = self.full_log.take() {
            let _ = writer.flush();
        }
    }

    /// Feed one decoded line. Returns true if any watch matched.
    pub fn on_line(&mut self, record: LogRecord) -> bool {
        if !self.running {
            return false;
        }
        self.line_count += 1;
        self.all_lines.push(record.text.clone());
        self.write_full_log(&record);
        self.append_pending_context(&record);

        let mut any = false;
        for index in 0..self.config.watch.len() {
            let buffer_index = self.buffer_of[index];
            {
                let (size, buffer) = &mut self.buffers[buffer_index];
                buffer.push_back((self.line_count, record.clone()));
                while buffer.len() > *size {
                    buffer.pop_front();
                }
            }
            let item = &self.config.watch[index];
            if item.matches(&record.text) {
                let context = self.buffers[buffer_index]
                    .1
                    .iter()
                    .map(|(line_no, rec)| (*line_no, rec.text.clone()))
                    .collect();
                self.hits.push(ObservedHit {
                    watch_name: item.name.clone(),
                    group: item.group.clone(),
                    line_number: self.line_count,
                    timestamp: record.timestamp,
                    match_line: record.text.clone(),
                    context_lines: context,
                });
                if item.context_lines > 0 {
                    self.pending.push((self.hits.len() - 1, item.context_lines));
                }
                any = true;
            }
        }
        any
    }

    fn append_pending_context(&mut self, record: &LogRecord) {
        if self.pending.is_empty() {
            return;
        }
        let mut next = Vec::new();
        for (hit, remaining) in std::mem::take(&mut self.pending) {
            if remaining == 0 {
                continue;
            }
            self.hits[hit]
                .context_lines
                .push((self.line_count, record.text.clone()));
            if remaining > 1 {
                next.push((hit, remaining - 1));
            }
        }
        self.pending = next;
    }

    fn write_full_log(&mut self, record: &LogRecord) {
        if !self.write_full_log || self.config.full_log.is_empty() || self.full_log_error.is_some()
        {
            return;
        }
        if self.full_log.is_none() {
            let path = resolve_full_log_path(&self.config);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match File::create(&path) {
                Ok(file) => self.full_log = Some(BufWriter::new(file)),
                Err(err) => {
                    self.full_log_error = Some(err.to_string());
                    return;
                }
            }
        }
        if let Some(writer) = &mut self.full_log {
            if let Err(err) = writeln!(writer, "{}", record.format(true)) {
                self.full_log_error = Some(err.to_string());
            }
        }
    }

    fn read_full_log_lines(&self) -> Vec<String> {
        if self.config.full_log.is_empty() {
            return Vec::new();
        }
        match std::fs::read_to_string(resolve_full_log_path(&self.config)) {
            Ok(text) => py_splitlines(&text),
            Err(_) => Vec::new(),
        }
    }

    /// Evaluate expect/absence assertions against `all_lines`, or the
    /// collected lines (falling back to the full-log file when none).
    pub fn evaluate_assertions(
        &self,
        all_lines: Option<&[String]>,
    ) -> (Vec<AssertionResult>, Vec<AssertionResult>) {
        let owned;
        let lines: &[String] = match all_lines {
            Some(lines) => lines,
            None => {
                if self.all_lines.is_empty() && !self.config.full_log.is_empty() {
                    owned = self.read_full_log_lines();
                    &owned
                } else {
                    &self.all_lines
                }
            }
        };
        let expect = self
            .config
            .expect
            .iter()
            .map(|item| AssertionResult {
                pattern: item.pattern.clone(),
                hint: item.hint.clone(),
                passed: lines.iter().any(|line| item.matches(line)),
                evidence: Vec::new(),
            })
            .collect();
        let absence = self
            .config
            .absence
            .iter()
            .map(|item| {
                let mut evidence = Vec::new();
                for line in lines {
                    if item.matches(line) {
                        evidence.push(line.trim_end().to_string());
                        if evidence.len() >= 3 {
                            break;
                        }
                    }
                }
                AssertionResult {
                    pattern: item.pattern.clone(),
                    hint: item.hint.clone(),
                    passed: evidence.is_empty(),
                    evidence,
                }
            })
            .collect();
        (expect, absence)
    }

    /// Build the report. A configured verify script is run through `runner`;
    /// without one the result records that execution was unavailable.
    pub fn generate_report(&self, runner: Option<&dyn VerifyRunner>) -> ObserveReport {
        let mut watch_hits: IndexMap<String, Vec<ObservedHit>> = IndexMap::new();
        for hit in &self.hits {
            watch_hits
                .entry(hit.group.clone())
                .or_default()
                .push(hit.clone());
        }
        let (expect_results, absence_results) = self.evaluate_assertions(None);
        let verify_result = if self.config.verify_script.is_empty() {
            None
        } else {
            Some(self.run_verify_script(runner))
        };
        ObserveReport {
            session_name: self.config.session.clone(),
            port: self.config.port.clone(),
            baudrate: self.config.baudrate,
            duration_seconds: self.elapsed_seconds(),
            total_lines: self.line_count,
            watch_hits,
            expect_results,
            absence_results,
            verify_result,
            full_log_path: self.config.full_log.clone(),
            config_path: self.config.config_dir.display().to_string(),
        }
    }

    fn run_verify_script(&self, runner: Option<&dyn VerifyRunner>) -> VerifyScriptResult {
        let script_path = self.config.config_dir.join(&self.config.verify_script);
        let display = script_path.display().to_string();
        if !script_path.exists() {
            return VerifyScriptResult {
                script_path: display,
                passed: false,
                exit_code: -1,
                not_found: true,
                ..VerifyScriptResult::default()
            };
        }
        let request = VerifyRequest {
            script_path: script_path.clone(),
            cwd: self.config.config_dir.clone(),
            env: vec![
                (
                    "PROBEX_LOG_PATH".into(),
                    resolve_full_log_path(&self.config).display().to_string(),
                ),
                (
                    "PROBEX_CONFIG".into(),
                    self.config
                        .config_dir
                        .join("observe.yaml")
                        .display()
                        .to_string(),
                ),
                ("PROBEX_SESSION".into(), self.config.session.clone()),
                ("PROBEX_PORT".into(), self.config.port.clone()),
                ("PROBEX_BAUDRATE".into(), self.config.baudrate.to_string()),
            ],
            timeout: VERIFY_TIMEOUT,
        };
        match runner {
            Some(runner) => {
                let mut result = runner.run(&request);
                result.script_path = display;
                result
            }
            None => VerifyScriptResult {
                script_path: display,
                passed: false,
                exit_code: -1,
                stderr: "verify script execution is not available in this context".into(),
                ..VerifyScriptResult::default()
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Report rendering
// ---------------------------------------------------------------------------

/// Serialise a report for machine consumers (`report_to_dict`).
pub fn report_to_dict(report: &ObserveReport) -> Value {
    let watch_hits: serde_json::Map<String, Value> = report
        .watch_hits
        .iter()
        .map(|(group, hits)| {
            (
                group.clone(),
                Value::Array(
                    hits.iter()
                        .map(|hit| {
                            json!({
                                "watch": hit.watch_name,
                                "group": hit.group,
                                "line": hit.line_number,
                                "timestamp": py_isoformat_ms(&hit.timestamp),
                                "match": hit.match_line,
                            })
                        })
                        .collect(),
                ),
            )
        })
        .collect();
    let mut payload = json!({
        "session": report.session_name,
        "passed": report.passed(),
        "port": report.port,
        "baudrate": report.baudrate,
        "duration_s": py_round(report.duration_seconds, 3),
        "total_lines": report.total_lines,
        "full_log_path": report.full_log_path,
        "config_path": report.config_path,
        "watch_hits": Value::Object(watch_hits),
        "expect": report.expect_results.iter().map(|item| json!({
            "pattern": item.pattern, "hint": item.hint, "passed": item.passed,
        })).collect::<Vec<_>>(),
        "absence": report.absence_results.iter().map(|item| json!({
            "pattern": item.pattern, "hint": item.hint, "passed": item.passed,
            "evidence": item.evidence,
        })).collect::<Vec<_>>(),
    });
    if let Some(verify) = &report.verify_result {
        payload["verify"] = json!({
            "script_path": verify.script_path,
            "passed": verify.passed,
            "exit_code": verify.exit_code,
            "stdout": verify.stdout,
            "stderr": verify.stderr,
            "timeout": verify.timeout,
            "not_found": verify.not_found,
        });
    }
    payload
}

fn fmt_duration(seconds: f64) -> String {
    let secs = seconds.max(0.0).trunc() as u64;
    let (hours, rem) = (secs / 3600, secs % 3600);
    let (minutes, secs) = (rem / 60, rem % 60);
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

fn fmt_assertion_table(results: &[AssertionResult]) -> Vec<String> {
    let mut rows = vec![
        "| Pattern | Result | Hint |".to_string(),
        "|---------|--------|------|".to_string(),
    ];
    for result in results {
        let status = if result.passed { "PASS" } else { "FAIL" };
        rows.push(format!(
            "| `{}` | {} | {} |",
            result.pattern, status, result.hint
        ));
    }
    rows
}

fn render_watch_hits(lines: &mut Vec<String>, hits: &[ObservedHit]) {
    let mut by_watch: BTreeMap<&str, Vec<&ObservedHit>> = BTreeMap::new();
    for hit in hits {
        by_watch
            .entry(hit.watch_name.as_str())
            .or_default()
            .push(hit);
    }
    for (watch_name, watch_hits) in by_watch {
        lines.push(format!(
            "#### Watch: {watch_name} ({} hits)",
            watch_hits.len()
        ));
        for hit in watch_hits.iter().take(50) {
            lines.extend([
                String::new(),
                format!(
                    "- Line {} @ {}",
                    hit.line_number,
                    py_isoformat_ms(&hit.timestamp)
                ),
                "  ```text".to_string(),
            ]);
            for (line_no, text) in &hit.context_lines {
                let marker = if *line_no == hit.line_number {
                    ">>>"
                } else {
                    "   "
                };
                lines.push(format!("  {marker} [{line_no:6}] {text}"));
            }
            lines.push("  ```".to_string());
        }
        if watch_hits.len() > 50 {
            lines.push(format!("  - {} more hits omitted.", watch_hits.len() - 50));
        }
    }
}

fn resolve_full_log_path_str(report: &ObserveReport) -> String {
    if report.full_log_path.is_empty() {
        return String::new();
    }
    let path = PathBuf::from(&report.full_log_path);
    if path.is_absolute() {
        return path.display().to_string();
    }
    let base = if report.config_path.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        PathBuf::from(&report.config_path)
    };
    base.join(path).display().to_string()
}

/// Render a report as Markdown (`format_report_markdown`). Reads the full log
/// file, when it exists, only to count its lines.
pub fn format_report_markdown(report: &ObserveReport) -> String {
    let mut lines = vec![
        format!("# Observe Report: {}", report.session_name),
        String::new(),
        "## Session Info".to_string(),
        format!("- Port: {} @ {}", report.port, report.baudrate),
        format!("- Duration: {}", fmt_duration(report.duration_seconds)),
        format!("- Total lines captured: {}", report.total_lines),
    ];
    let overall = if report.passed() { "PASS" } else { "FAIL" };
    lines.extend([
        String::new(),
        format!("**Overall result: {overall}**"),
        String::new(),
        "## Watch Results".to_string(),
    ]);

    if report.watch_hits.is_empty() {
        lines.extend([
            String::new(),
            "No watch items configured.".to_string(),
            String::new(),
        ]);
    } else {
        let sorted: BTreeMap<&String, &Vec<ObservedHit>> = report.watch_hits.iter().collect();
        for (group, hits) in sorted {
            lines.extend([String::new(), format!("### group: {group}")]);
            render_watch_hits(&mut lines, hits);
        }
    }

    lines.extend([
        String::new(),
        "## Expect Assertions".to_string(),
        String::new(),
    ]);
    if report.expect_results.is_empty() {
        lines.push("None configured.".to_string());
    } else {
        lines.extend(fmt_assertion_table(&report.expect_results));
    }

    lines.extend([
        String::new(),
        "## Absence Assertions".to_string(),
        String::new(),
    ]);
    if report.absence_results.is_empty() {
        lines.push("None configured.".to_string());
    } else {
        lines.extend(fmt_assertion_table(&report.absence_results));
        for result in &report.absence_results {
            if !result.passed && !result.evidence.is_empty() {
                lines.push(format!("- **FAIL** `{}` — matched:", result.pattern));
                for evidence in &result.evidence {
                    lines.push(format!("  ```text\n  {evidence}\n  ```"));
                }
            }
        }
    }

    if let Some(verify) = &report.verify_result {
        lines.extend([String::new(), "## Verify Script".to_string()]);
        if verify.not_found {
            lines.extend([
                String::new(),
                format!("**Script not found:** {}", verify.script_path),
            ]);
        } else if verify.timeout {
            lines.extend([
                String::new(),
                format!("### {} — TIMEOUT", verify.script_path),
            ]);
        } else {
            let status = if verify.passed {
                "PASS".to_string()
            } else {
                format!("FAIL (exit code: {})", verify.exit_code)
            };
            lines.extend([
                String::new(),
                format!("### {} — {}", verify.script_path, status),
            ]);
        }
        if !verify.stdout.is_empty() {
            lines.extend([
                String::new(),
                "```text".to_string(),
                verify.stdout.clone(),
                "```".to_string(),
            ]);
        }
        if !verify.stderr.is_empty() {
            lines.extend([
                String::new(),
                "### Stderr".to_string(),
                String::new(),
                "```text".to_string(),
                verify.stderr.clone(),
                "```".to_string(),
            ]);
        }
    }

    lines.extend([String::new(), "## Full Log".to_string()]);
    if report.full_log_path.is_empty() {
        lines.push("- Full log not saved".to_string());
    } else {
        let path = resolve_full_log_path_str(report);
        if !path.is_empty() && Path::new(&path).exists() {
            let count = std::fs::read_to_string(&path)
                .map(|text| py_splitlines(&text).len())
                .unwrap_or(0);
            lines.push(format!("- {path} ({count} lines)"));
        } else {
            lines.push(format!("- {}", report.full_log_path));
        }
    }
    lines.join("\n") + "\n"
}
