//! Quick-command presets (`src/quick_commands.py`).

use std::path::Path;

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;

use crate::util::py_splitlines;

/// The workspace default preset (`.probeX/commands/quick-at.md`).
pub const DEFAULT_QUICK_AT_MD: &str = include_str!("../../../.probeX/commands/quick-at.md");
pub const DEFAULT_QUICK_AT_FILE_NAME: &str = "quick-at.md";

/// Ordered `name -> command`; a repeated name keeps its first position and
/// takes the last value, like a Python dict.
pub type QuickCommands = IndexMap<String, String>;

static HEADING_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^#{1,6}\s").expect("re"));
static FENCE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:```|~~~)").expect("re"));
static LIST_MARKER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:[-*+]\s+|\d+[.)]\s+)").expect("re"));
static HTML_COMMENT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^<!--.*?-->\s*$").expect("re"));

/// Raised when a quick-command file cannot be loaded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct QuickCommandError(pub String);

/// Load quick commands from a Markdown document or a plain `key=value` file.
/// `None` yields an empty set.
pub fn load_quick_commands(path: Option<&Path>) -> Result<QuickCommands, QuickCommandError> {
    let Some(path) = path else {
        return Ok(QuickCommands::new());
    };
    if !path.exists() {
        return Err(QuickCommandError(format!(
            "Quick command file not found: {}. Create it first, or use the provided quick-at.md example.",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(QuickCommandError(format!(
            "Quick command path is not a file: {}",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path).map_err(|e| QuickCommandError(e.to_string()))?;
    let is_markdown = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase() == "md")
        .unwrap_or(false);
    parse_quick_commands(&text, is_markdown, &path.display().to_string())
}

/// Parse quick-command text; `source` is only used in error messages.
pub fn parse_quick_commands(
    text: &str,
    is_markdown: bool,
    source: &str,
) -> Result<QuickCommands, QuickCommandError> {
    let lines = py_splitlines(text);
    if is_markdown {
        let (commands, saw_structure) = parse_markdown(&lines);
        if commands.is_empty() && !saw_structure {
            return parse_plain(&lines, source);
        }
        return Ok(commands);
    }
    parse_plain(&lines, source)
}

/// The commands of the bundled default preset.
pub fn default_quick_commands() -> QuickCommands {
    parse_quick_commands(DEFAULT_QUICK_AT_MD, true, DEFAULT_QUICK_AT_FILE_NAME).unwrap_or_default()
}

fn parse_markdown(lines: &[String]) -> (QuickCommands, bool) {
    let mut commands = QuickCommands::new();
    let mut saw_structure = false;
    let mut in_fence = false;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if FENCE_RE.is_match(line) {
            in_fence = !in_fence;
            saw_structure = true;
            continue;
        }
        if in_fence {
            if let Some((name, command)) = split_inline_command(line) {
                commands.insert(name, command);
            }
            continue;
        }
        if HEADING_RE.is_match(line) || HTML_COMMENT_RE.is_match(line) {
            continue;
        }
        if LIST_MARKER_RE.is_match(line) {
            saw_structure = true;
            let rest = LIST_MARKER_RE.replace(line, "");
            if let Some((name, command)) = split_inline_command(rest.trim()) {
                commands.insert(name, command);
            }
        }
    }
    (commands, saw_structure)
}

fn parse_plain(lines: &[String], source: &str) -> Result<QuickCommands, QuickCommandError> {
    let mut commands = QuickCommands::new();
    for (index, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.contains('=') {
            return Err(QuickCommandError(format!(
                "Invalid quick command at {source}:{}; expected name=command",
                index + 1
            )));
        }
        let Some((name, command)) = split_inline_command(line) else {
            return Err(QuickCommandError(format!(
                "Invalid quick command at {source}:{}; empty name or command",
                index + 1
            )));
        };
        commands.insert(name, command);
    }
    Ok(commands)
}

/// `name=command` with a single-token name, or `None` for documentation.
fn split_inline_command(line: &str) -> Option<(String, String)> {
    let (name, command) = line.split_once('=')?;
    let name = name.trim();
    let command = command.trim();
    if name.is_empty() || command.is_empty() || name.chars().any(char::is_whitespace) {
        return None;
    }
    Some((name.to_string(), command.to_string()))
}
