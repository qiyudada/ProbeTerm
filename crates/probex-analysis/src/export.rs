//! AI prompt / evidence export (`src/ai_export.py`). No model hosting.

use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use once_cell::sync::Lazy;
use regex::Regex;

use crate::context::ContextPacker;
use crate::models::{FailureEvent, ObserveReport, SessionMetadata};
use crate::patterns::FailureMatcher;
use crate::util::{py_isoformat_s, py_splitlines, py_suffix, universal_newlines};

pub const MAX_LOG_CHARS: usize = 80_000;
pub const LARGE_LOG_LINE_WARNING: usize = 10_000;

/// Metadata lifted from a tracking report used as the "log".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackingMeta {
    pub keyword: String,
    pub hit_count: u64,
    pub window_size: u64,
    pub duration: String,
}

static TRACKING_HEADER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^# Serial Log Tracking Report$").expect("re"));
static TRACKING_KEYWORD: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\*\*Keyword\*\*: `(.+?)`").expect("re"));
static TRACKING_HITS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\*\*Total hits\*\*: (\d+)").expect("re"));
static TRACKING_WINDOW: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\*\*Window size\*\*: \+/-(\d+)").expect("re"));
static TRACKING_DURATION: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\*\*Duration\*\*: (.+)$").expect("re"));

/// Detect a tracking report and extract its metadata.
///
/// The field regexes are anchored at `**`, while the report renders `- **...`,
/// so upstream only ever recovers defaults here; that is preserved.
pub fn extract_tracking_meta(log_content: &str) -> Option<TrackingMeta> {
    let first_line = log_content.split('\n').next().unwrap_or("").trim();
    if !TRACKING_HEADER.is_match(first_line) {
        return None;
    }
    let mut meta = TrackingMeta::default();
    for line in py_splitlines(log_content) {
        if let Some(caps) = TRACKING_KEYWORD.captures(&line) {
            meta.keyword = caps[1].to_string();
        } else if let Some(caps) = TRACKING_HITS.captures(&line) {
            meta.hit_count = caps[1].parse().unwrap_or(0);
        } else if let Some(caps) = TRACKING_WINDOW.captures(&line) {
            meta.window_size = caps[1].parse().unwrap_or(0);
        } else if let Some(caps) = TRACKING_DURATION.captures(&line) {
            meta.duration = caps[1].to_string();
        }
    }
    Some(meta)
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiPromptPackage {
    pub prompt: String,
    pub events: Vec<FailureEvent>,
    pub line_count: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

/// Inputs for [`build_ai_prompt_from_text`].
#[derive(Debug, Clone)]
pub struct PromptOptions {
    pub metadata: SessionMetadata,
    pub workspace_paths: Vec<PathBuf>,
    pub matcher: FailureMatcher,
    pub max_log_chars: usize,
    /// The `Exported:` timestamp; `None` means now (local time).
    pub exported_at: Option<NaiveDateTime>,
}

impl Default for PromptOptions {
    fn default() -> Self {
        Self {
            metadata: SessionMetadata::default(),
            workspace_paths: Vec::new(),
            matcher: FailureMatcher::default(),
            max_log_chars: MAX_LOG_CHARS,
            exported_at: None,
        }
    }
}

/// Read `log_file` (invalid UTF-8 replaced, universal newlines) and build the
/// prompt. An empty `workspace_paths` falls back to the current directory.
pub fn build_ai_prompt_from_log(
    log_file: &Path,
    options: &PromptOptions,
) -> std::io::Result<AiPromptPackage> {
    let bytes = std::fs::read(log_file)?;
    let content = universal_newlines(&String::from_utf8_lossy(&bytes));
    Ok(build_ai_prompt_from_text(&content, Some(log_file), options))
}

/// Build the prompt package from log text that was (or would be) read from `log_file`.
pub fn build_ai_prompt_from_text(
    log_content: &str,
    log_file: Option<&Path>,
    options: &PromptOptions,
) -> AiPromptPackage {
    let tracking_meta = extract_tracking_meta(log_content);
    let packer = ContextPacker::new(Some(options.matcher.clone()), 20);
    let package = packer.build_from_text(
        log_content,
        log_file.map(Path::to_path_buf),
        Some(options.metadata.clone()),
    );
    let workspace_paths = if options.workspace_paths.is_empty() {
        vec![std::env::current_dir().unwrap_or_default()]
    } else {
        options.workspace_paths.clone()
    };
    let exported_at = options
        .exported_at
        .unwrap_or_else(|| chrono::Local::now().naive_local());
    let (prompt, truncated) = build_ai_prompt(
        log_content,
        log_file,
        &package.metadata,
        &workspace_paths,
        &package.events,
        options.max_log_chars,
        tracking_meta.as_ref(),
        &exported_at,
    );
    let mut warnings = Vec::new();
    if package.full_log_line_count > LARGE_LOG_LINE_WARNING {
        warnings.push(format!(
            "Input log has {} lines; prompt includes the tail portion if size exceeds {} chars.",
            package.full_log_line_count, options.max_log_chars
        ));
    }
    AiPromptPackage {
        prompt,
        events: package.events,
        line_count: package.full_log_line_count,
        truncated,
        warnings,
    }
}

fn truncate_log(content: &str, max_log_chars: usize) -> (&str, bool) {
    if content.chars().count() <= max_log_chars {
        (content, false)
    } else {
        (py_suffix(content, max_log_chars), true)
    }
}

/// Render the prompt Markdown; returns it with the truncation flag.
#[allow(clippy::too_many_arguments)]
pub fn build_ai_prompt(
    log_content: &str,
    log_file: Option<&Path>,
    metadata: &SessionMetadata,
    workspace_paths: &[PathBuf],
    events: &[FailureEvent],
    max_log_chars: usize,
    tracking_meta: Option<&TrackingMeta>,
    exported_at: &NaiveDateTime,
) -> (String, bool) {
    let (log_text, truncated) = truncate_log(log_content, max_log_chars);
    let provided = |value: &Option<String>| {
        value
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or("Not provided")
            .to_string()
    };
    let mut lines = vec![
        "## Module Log Analysis Request".to_string(),
        String::new(),
        "Please analyze the serial/module log below together with the workspace SDK source paths. Identify the likely root cause, relevant source areas to inspect, and concrete fix or next-debug steps.".to_string(),
        String::new(),
        "### Environment".to_string(),
        format!("- Module: {}", provided(&metadata.module)),
        format!("- SDK version: {}", provided(&metadata.sdk_version)),
        format!("- Firmware: {}", provided(&metadata.firmware)),
        format!(
            "- Port: {}{}",
            provided(&metadata.port),
            metadata
                .baudrate
                .filter(|b| *b != 0)
                .map(|b| format!(" @ {b}"))
                .unwrap_or_default()
        ),
        format!(
            "- Log file: {}",
            log_file
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Not saved to file".to_string())
        ),
        format!("- Exported: {}", py_isoformat_s(exported_at)),
    ];

    if let Some(meta) = tracking_meta {
        lines.extend([
            String::new(),
            "### Tracking Session Info".to_string(),
            format!("- Tracked keyword: `{}`", meta.keyword),
            format!("- Total keyword hits: {}", meta.hit_count),
            format!("- Context window: +/-{} lines", meta.window_size),
            format!("- Session duration: {}", meta.duration),
        ]);
    }

    lines.extend([String::new(), "### Workspace SDK Source Paths".to_string()]);
    if workspace_paths.is_empty() {
        lines.push("- Not provided".to_string());
    } else {
        lines.extend(workspace_paths.iter().map(|p| format!("- {}", p.display())));
    }

    lines.extend([String::new(), "### Detected Failure Signals".to_string()]);
    if events.is_empty() {
        lines.push("- No built-in failure pattern matched. Please still inspect timing, repeated errors, and command responses.".to_string());
    } else {
        for event in events.iter().take(50) {
            lines.push(format!(
                "- [{}] {} at line {}: {}",
                event.severity, event.name, event.line_number, event.hint
            ));
            lines.push(format!("  - {}", event.line));
        }
        if events.len() > 50 {
            lines.push(format!(
                "- {} additional matching events omitted from this summary.",
                events.len() - 50
            ));
        }
    }

    lines.extend([
        String::new(),
        "### Log Content".to_string(),
        if truncated {
            format!("The log was truncated to the last {max_log_chars} characters to fit AI chat context.")
        } else {
            "Full exported log content is included below.".to_string()
        },
        String::new(),
        "```text".to_string(),
        log_text.trim_end().to_string(),
        "```".to_string(),
        String::new(),
        "### Requested Output".to_string(),
        "- Summarize the failure symptoms and timeline.".to_string(),
        "- Point to likely SDK/source areas to inspect based on the workspace paths.".to_string(),
        "- Explain the most likely root cause and confidence level.".to_string(),
        "- Provide concrete next commands, AT checks, patches, or instrumentation steps.".to_string(),
    ]);
    (lines.join("\n") + "\n", truncated)
}

/// Concise AI prompt summarising an observe report.
pub fn build_ai_prompt_from_observe_report(report: &ObserveReport) -> String {
    let mut lines = vec![
        "## Observe Session Results".to_string(),
        String::new(),
        format!("**Session:** {}", report.session_name),
        format!(
            "**Overall:** {}",
            if report.passed() { "PASS" } else { "FAIL" }
        ),
        format!("**Port:** {} @ {}", report.port, report.baudrate),
        format!("**Lines captured:** {}", report.total_lines),
        String::new(),
        "### Assertion Summary".to_string(),
    ];
    if !report.expect_results.is_empty() {
        lines.push("| Pattern | Result | Hint |".to_string());
        lines.push("|---------|--------|------|".to_string());
        for result in &report.expect_results {
            let status = if result.passed { "PASS" } else { "FAIL" };
            lines.push(format!(
                "| `{}` | {} | {} |",
                result.pattern, status, result.hint
            ));
        }
    }
    if !report.absence_results.is_empty() {
        lines.extend([String::new(), "### Absence Checks".to_string()]);
        lines.push("| Pattern | Result | Hint |".to_string());
        lines.push("|---------|--------|------|".to_string());
        for result in &report.absence_results {
            let status = if result.passed { "PASS" } else { "FAIL" };
            lines.push(format!(
                "| `{}` | {} | {} |",
                result.pattern, status, result.hint
            ));
            if !result.passed && !result.evidence.is_empty() {
                lines.push(String::new());
                lines.push(format!("Evidence for FAIL `{}`:", result.pattern));
                lines.push("```text".to_string());
                lines.extend(result.evidence.iter().take(5).cloned());
                lines.push("```".to_string());
            }
        }
    }
    if let Some(verify) = &report.verify_result {
        let status = if verify.passed {
            "PASS".to_string()
        } else {
            format!("FAIL (exit {})", verify.exit_code)
        };
        lines.extend([
            String::new(),
            "### Verify Script".to_string(),
            format!("**{}** — {}", verify.script_path, status),
        ]);
        if !verify.stdout.is_empty() {
            lines.extend([
                String::new(),
                "```text".to_string(),
                verify.stdout.clone(),
                "```".to_string(),
            ]);
        }
    }
    lines.extend([
        String::new(),
        "### Requested Actions".to_string(),
        "- If any assertion failed, analyze the evidence above and the connected log".to_string(),
        "- Propose code changes or configuration adjustments".to_string(),
        "- Produce an updated observe.yaml for the next verification round".to_string(),
    ]);
    lines.join("\n") + "\n"
}
