//! Per-module interface layouts (port of `src/usb/compositions.py`).
//!
//! The **last resort** in role identification. Nothing ships as a built-in claim: a
//! user who knows their hardware drops `usb-compositions.json` into
//! `.probeX/knowledge/` and gets their layout labelled everywhere, with their own
//! `source` string carried into every `basis` line that used it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::pyutil::{py_str, py_strip};

/// Relative path of the user-extensible table, resolved against the knowledge corpus.
pub const COMPOSITIONS_FILE: &str = "usb-compositions.json";

/// What one interface of a known module is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceComposition {
    pub role: String,
    pub label: String,
    pub note: String,
}

impl InterfaceComposition {
    pub fn new(role: impl Into<String>, label: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            label: label.into(),
            note: note.into(),
        }
    }
}

/// One `VID:PID` and the layout of its interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleComposition {
    pub vid_pid: String,
    pub name: String,
    pub interfaces: BTreeMap<i64, InterfaceComposition>,
    /// Where this layout came from; every label derived from it repeats it.
    pub source: String,
}

pub type CompositionTable = BTreeMap<String, ModuleComposition>;

/// Built-in module layouts. Deliberately empty -- see the module docs.
pub fn builtin_compositions() -> Map<String, Value> {
    Map::new()
}

pub fn format_vid_pid(vid: i64, pid: i64) -> String {
    format!("{vid:04x}:{pid:04x}")
}

/// The layout for a `VID:PID`, or `None` when nothing is known about it. `table`
/// defaults to the shipped table layered under the workspace file.
pub fn lookup_composition(
    vid: i64,
    pid: i64,
    table: Option<&CompositionTable>,
) -> Option<ModuleComposition> {
    let key = format_vid_pid(vid, pid);
    match table {
        Some(table) => table.get(&key).cloned(),
        None => load_compositions(None, None).remove(&key),
    }
}

/// Merge the built-in table with the user's, key by key. Both arguments exist for
/// tests; production callers pass neither.
pub fn load_compositions(
    builtin: Option<&Map<String, Value>>,
    override_path: Option<&Path>,
) -> CompositionTable {
    let mut merged = CompositionTable::new();
    let shipped = builtin_compositions();
    for (key, entry) in builtin.unwrap_or(&shipped) {
        if let Some(parsed) = parse_entry(key, entry) {
            merged.insert(parsed.vid_pid.clone(), parsed);
        }
    }

    let path = match override_path {
        Some(path) => Some(path.to_path_buf()),
        None => resolve_corpus_file(Path::new(COMPOSITIONS_FILE)),
    };
    if let Some(path) = path.filter(|path| path.is_file()) {
        for (key, entry) in read_override_file(&path) {
            if let Some(parsed) = parse_entry(&key, &entry) {
                merged.insert(parsed.vid_pid.clone(), parsed);
            }
        }
    }
    merged
}

/// The user's table, or nothing at all if it will not parse: a malformed override must
/// not take down a device-tree listing.
fn read_override_file(path: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Map::new();
    };
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    if let Some(Value::Object(nested)) = raw.get("modules") {
        return nested.clone();
    }
    raw
}

fn get_str(entry: &Map<String, Value>, key: &str) -> String {
    py_strip(&entry.get(key).map(py_str).unwrap_or_default()).to_string()
}

fn parse_entry(key: &str, entry: &Value) -> Option<ModuleComposition> {
    let vid_pid = normalise_vid_pid(key)?;
    let Value::Object(entry) = entry else {
        return None;
    };
    let name = Some(get_str(entry, "name"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| vid_pid.clone());
    let source = get_str(entry, "source");

    // Both the documented shape (interfaces under their own key) and the shorthand
    // with interface numbers at the top level.
    let raw_interfaces: Map<String, Value> = match entry.get("interfaces") {
        Some(Value::Object(map)) => map.clone(),
        _ => entry
            .iter()
            .filter(|(name_key, value)| value.is_object() && interface_number(name_key).is_some())
            .map(|(name_key, value)| (name_key.clone(), value.clone()))
            .collect(),
    };

    let mut interfaces = BTreeMap::new();
    for (number_key, value) in &raw_interfaces {
        let (Some(number), Value::Object(value)) = (interface_number(number_key), value) else {
            continue;
        };
        let role = get_str(value, "role");
        if role.is_empty() {
            continue;
        }
        let label = Some(get_str(value, "label"))
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| role.clone());
        interfaces.insert(
            number,
            InterfaceComposition {
                role,
                label,
                note: get_str(value, "note"),
            },
        );
    }

    if interfaces.is_empty() {
        return None;
    }
    Some(ModuleComposition {
        vid_pid,
        name,
        interfaces,
        source,
    })
}

fn interface_number(key: &str) -> Option<i64> {
    let text = py_strip(key);
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Accept `2c7c:6005`, `0x2c7c:0x6005`, `2C7C:6005` or `2c7c-6005`.
fn normalise_vid_pid(key: &str) -> Option<String> {
    let text = py_strip(key)
        .to_lowercase()
        .replace("0x", "")
        .replace('-', ":");
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let vid = super::pyutil::py_int(parts[0], 16)?;
    let pid = super::pyutil::py_int(parts[1], 16)?;
    if !(0..=0xFFFF).contains(&vid) || !(0..=0xFFFF).contains(&pid) {
        return None;
    }
    Some(format_vid_pid(vid, pid))
}

// ── workspace corpus (port of the parts of `workspace_paths.py` this needs) ──

pub const WORKSPACE_DIR_NAME: &str = ".probeX";
pub const WORKSPACE_DIR_ENV: &str = "PROBEX_WORKSPACE_DIR";

fn expand_user(text: &str) -> PathBuf {
    if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        if let Some(home) = dirs::home_dir() {
            return home.join(text[1..].trim_start_matches(['/', '\\']));
        }
    }
    PathBuf::from(text)
}

/// The enclosing probeX source tree (marked by `src/cli.py`), if any.
fn resolve_project_root() -> Option<PathBuf> {
    let current = std::env::current_dir().ok()?;
    let current = current.canonicalize().unwrap_or(current);
    current
        .ancestors()
        .find(|candidate| candidate.join("src").join("cli.py").exists())
        .map(Path::to_path_buf)
}

/// `PROBEX_WORKSPACE_DIR`, else `<project>/.probeX`, else `~/.probeX`.
pub fn resolve_workspace_dir() -> PathBuf {
    if let Ok(value) = std::env::var(WORKSPACE_DIR_ENV) {
        let value = py_strip(&value);
        if !value.is_empty() {
            return expand_user(value);
        }
    }
    if let Some(root) = resolve_project_root() {
        return root.join(WORKSPACE_DIR_NAME);
    }
    dirs::home_dir()
        .unwrap_or_default()
        .join(WORKSPACE_DIR_NAME)
}

/// One reference file, preferring the workspace `knowledge/` copy, then `commands/`.
pub fn resolve_corpus_file(relative: &Path) -> Option<PathBuf> {
    let workspace = resolve_workspace_dir();
    [workspace.join("knowledge"), workspace.join("commands")]
        .into_iter()
        .map(|root| root.join(relative))
        .find(|candidate| candidate.is_file())
}
