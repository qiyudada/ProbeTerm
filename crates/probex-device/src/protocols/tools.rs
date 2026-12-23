//! External-program manifests (port of `src/tools.py`).
//!
//! Manifests are TOML files searched in two layers: `<workspace>/tools/<name>.toml`
//! (user overrides) and the manifests shipped in `assets/tools/` (embedded here).
//! A workspace file with the same stem replaces the shipped one; a malformed file
//! is skipped and does not claim the name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::{json, Value};

const BUILTIN_MANIFESTS: &[(&str, &str)] = &[
    (
        "powershell",
        include_str!("../../../../assets/tools/powershell.toml"),
    ),
    ("rdp", include_str!("../../../../assets/tools/rdp.toml")),
    ("sftp", include_str!("../../../../assets/tools/sftp.toml")),
    ("ssh", include_str!("../../../../assets/tools/ssh.toml")),
    (
        "sshpass",
        include_str!("../../../../assets/tools/sshpass.toml"),
    ),
    ("sz", include_str!("../../../../assets/tools/sz.toml")),
];

/// Pseudo-root reported for the embedded manifests.
pub const BUILTIN_ROOT: &str = "<builtin>/assets/tools";

/// Where a tool's program name comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCommand {
    Single(String),
    PerPlatform(BTreeMap<String, String>),
}

/// One external program, as declared by a manifest file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolManifest {
    pub name: String,
    pub provides: Vec<String>,
    pub description: String,
    pub feature: String,
    pub command: Option<ToolCommand>,
    pub path: Option<String>,
    pub platforms: Vec<String>,
    pub install_hint: String,
    pub manifest_path: String,
}

impl ToolManifest {
    /// An empty `platforms` list means every platform.
    pub fn applies_to(&self, system: &str) -> bool {
        self.platforms.is_empty() || self.platforms.iter().any(|p| p == system)
    }

    pub fn command_for(&self, system: &str) -> Option<String> {
        match self.command.as_ref()? {
            ToolCommand::Single(command) => Some(command.clone()),
            ToolCommand::PerPlatform(table) => table
                .get(system)
                .or_else(|| table.get("default"))
                .filter(|value| !value.is_empty())
                .cloned(),
        }
    }
}

/// A manifest paired with what was found on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTool {
    pub manifest: ToolManifest,
    pub executable: Option<PathBuf>,
}

impl ResolvedTool {
    pub fn available(&self) -> bool {
        self.executable.is_some()
    }

    pub fn missing_reason(&self, system: &str) -> String {
        if let Some(path) = &self.manifest.path {
            return format!("configured path does not exist: {path}");
        }
        match self.manifest.command_for(system) {
            Some(command) => format!("`{command}` was not found in PATH"),
            None => "no command is declared for this platform".to_string(),
        }
    }
}

/// `platform.system().lower()` for the running OS.
pub fn current_system() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// The workspace directory: `$PROBEX_WORKSPACE_DIR`, else `~/.probeX`.
pub fn default_workspace_dir() -> Option<PathBuf> {
    if let Ok(value) = std::env::var("PROBEX_WORKSPACE_DIR") {
        if !value.trim().is_empty() {
            return Some(expand_home(value.trim()));
        }
    }
    dirs::home_dir().map(|home| home.join(".probeX"))
}

/// Manifest roots in priority order (workspace first, then the shipped set).
pub fn tool_manifest_roots(workspace_dir: Option<&Path>) -> Vec<String> {
    let mut roots = Vec::new();
    let workspace = workspace_dir
        .map(Path::to_path_buf)
        .or_else(default_workspace_dir);
    if let Some(workspace) = workspace {
        roots.push(workspace.join("tools").display().to_string());
    }
    roots.push(BUILTIN_ROOT.to_string());
    roots
}

/// Usable manifests sorted by name, plus the files that failed to parse.
pub fn load_tool_manifests(workspace_dir: Option<&Path>) -> (Vec<ToolManifest>, Vec<String>) {
    let mut by_name: BTreeMap<String, ToolManifest> = BTreeMap::new();
    let mut skipped = Vec::new();
    let workspace = workspace_dir
        .map(Path::to_path_buf)
        .or_else(default_workspace_dir);
    if let Some(tools_dir) = workspace.map(|dir| dir.join("tools")) {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&tools_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        files.sort();
        for file in files {
            let stem = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if by_name.contains_key(&stem) {
                continue;
            }
            let parsed = std::fs::read_to_string(&file)
                .ok()
                .and_then(|text| parse_manifest(&text, &stem, &file.display().to_string()));
            match parsed {
                Some(manifest) => {
                    by_name.insert(stem, manifest);
                }
                None => skipped.push(file.display().to_string()),
            }
        }
    }
    for (stem, text) in BUILTIN_MANIFESTS {
        if by_name.contains_key(*stem) {
            continue;
        }
        let origin = format!("{BUILTIN_ROOT}/{stem}.toml");
        match parse_manifest(text, stem, &origin) {
            Some(manifest) => {
                by_name.insert((*stem).to_string(), manifest);
            }
            None => skipped.push(origin),
        }
    }
    (by_name.into_values().collect(), skipped)
}

/// Parses one manifest; `None` when it is not a TOML table.
pub fn parse_manifest(text: &str, stem: &str, manifest_path: &str) -> Option<ToolManifest> {
    let raw: toml::Table = text.parse().ok()?;
    let string = |key: &str| -> String {
        match raw.get(key) {
            Some(toml::Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        }
    };
    let list = |key: &str| -> Vec<String> {
        match raw.get(key) {
            None => Vec::new(),
            Some(toml::Value::String(text)) => vec![text.clone()],
            Some(toml::Value::Array(items)) => items
                .iter()
                .map(|item| match item {
                    toml::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect(),
            Some(other) => vec![other.to_string()],
        }
    };
    let command = match raw.get("command") {
        Some(toml::Value::String(text)) => Some(ToolCommand::Single(text.clone())),
        Some(toml::Value::Table(table)) => Some(ToolCommand::PerPlatform(
            table
                .iter()
                .map(|(key, value)| {
                    let value = match value {
                        toml::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    (key.clone(), value)
                })
                .collect(),
        )),
        _ => None,
    };
    let name = string("name");
    let path = string("path");
    Some(ToolManifest {
        name: if name.is_empty() {
            stem.to_string()
        } else {
            name
        },
        provides: list("provides"),
        description: string("description"),
        feature: string("feature"),
        command,
        path: (!path.is_empty()).then_some(path),
        platforms: list("platforms")
            .into_iter()
            .map(|p| p.to_lowercase())
            .collect(),
        install_hint: string("install_hint"),
        manifest_path: manifest_path.to_string(),
    })
}

fn expand_home(value: &str) -> PathBuf {
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if value == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(value)
}

/// An explicit `path` is authoritative (missing means missing); otherwise PATH.
fn locate(manifest: &ToolManifest, system: &str) -> Option<PathBuf> {
    if let Some(path) = &manifest.path {
        let candidate = expand_home(path);
        return candidate.exists().then_some(candidate);
    }
    let command = manifest.command_for(system)?;
    find_executable(&command, &[])
}

fn find_manifest(
    capability: &str,
    workspace_dir: Option<&Path>,
    system: &str,
) -> Option<ToolManifest> {
    load_tool_manifests(workspace_dir)
        .0
        .into_iter()
        .find(|manifest| {
            manifest.provides.iter().any(|p| p == capability) && manifest.applies_to(system)
        })
}

/// The program providing `capability`, or `None` when unusable.
pub fn resolve_tool(capability: &str, workspace_dir: Option<&Path>) -> Option<ResolvedTool> {
    let system = current_system();
    let manifest = find_manifest(capability, workspace_dir, system)?;
    let executable = locate(&manifest, system)?;
    Some(ResolvedTool {
        manifest,
        executable: Some(executable),
    })
}

/// The program providing `capability`, or `TOOL_MISSING` with the install hint.
pub fn require_tool(capability: &str, workspace_dir: Option<&Path>) -> Result<PathBuf> {
    let system = current_system();
    let Some(manifest) = find_manifest(capability, workspace_dir, system) else {
        return Err(tool_missing(
            capability,
            &format!("no tool manifest declares `{capability}` on this platform"),
            "",
        ));
    };
    if let Some(executable) = locate(&manifest, system) {
        return Ok(executable);
    }
    let resolved = ResolvedTool {
        manifest: manifest.clone(),
        executable: None,
    };
    Err(tool_missing(
        &manifest.name,
        &resolved.missing_reason(system),
        &manifest.install_hint,
    ))
}

/// `ToolNotFoundError(name, reason, install_hint)` as a structured error.
pub fn tool_missing(name: &str, reason: &str, install_hint: &str) -> ProbeXError {
    let hint = if install_hint.is_empty() {
        String::new()
    } else {
        format!(" {install_hint}")
    };
    ProbeXError::new(ErrorCode::ToolMissing, format!("{name}: {reason}.{hint}")).with_details(
        json!({
            "name": name,
            "reason": reason,
            "installHint": install_hint,
        }),
    )
}

/// Every manifest that applies to this platform, with its resolution.
pub fn tool_report(workspace_dir: Option<&Path>) -> Vec<ResolvedTool> {
    let system = current_system();
    load_tool_manifests(workspace_dir)
        .0
        .into_iter()
        .filter(|manifest| manifest.applies_to(system))
        .map(|manifest| {
            let executable = locate(&manifest, system);
            ResolvedTool {
                manifest,
                executable,
            }
        })
        .collect()
}

/// The `probex tools --json` payload.
pub fn tools_status(workspace_dir: Option<&Path>) -> Value {
    let system = current_system();
    let (_, skipped) = load_tool_manifests(workspace_dir);
    let tools: Vec<Value> = tool_report(workspace_dir)
        .into_iter()
        .map(|item| {
            json!({
                "name": item.manifest.name,
                "provides": item.manifest.provides,
                "description": item.manifest.description,
                "feature": item.manifest.feature,
                "available": item.available(),
                "executable": item.executable.as_ref().map(|p| p.display().to_string()),
                "missing_reason": if item.available() { Value::Null } else { Value::String(item.missing_reason(system)) },
                "install_hint": item.manifest.install_hint,
                "manifest_path": item.manifest.manifest_path,
            })
        })
        .collect();
    json!({
        "roots": tool_manifest_roots(workspace_dir),
        "tools": tools,
        "skipped_manifests": skipped,
    })
}

/// Extra Windows install locations checked after PATH (`WINDOWS_EXTRA_BIN_DIRS`).
pub fn windows_extra_bin_dirs() -> Vec<PathBuf> {
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".to_string());
    let program_files_x86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| "C:\\Program Files (x86)".to_string());
    vec![
        PathBuf::from(program_files).join("iperf3"),
        PathBuf::from(program_files_x86).join("iperf3"),
        PathBuf::from("C:\\tools\\iperf3"),
        PathBuf::from("C:\\iperf3"),
        PathBuf::from("C:\\iperf"),
    ]
}

/// `findExecutable(name, extraDirs)`: PATH then `extra_dirs`; on Windows also
/// tries `.exe/.cmd/.bat`. An absolute/relative path with a separator is
/// checked directly.
pub fn find_executable(name: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let candidates: Vec<String> = if cfg!(windows) {
        let lower = name.to_ascii_lowercase();
        let mut list = vec![name.to_string()];
        if !(lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat")) {
            list.extend(
                [".exe", ".cmd", ".bat"]
                    .iter()
                    .map(|ext| format!("{name}{ext}")),
            );
        }
        list
    } else {
        vec![name.to_string()]
    };
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        return candidates
            .iter()
            .map(PathBuf::from)
            .find(|candidate| is_executable_path(candidate));
    }
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    for dir in path_dirs.iter().chain(extra_dirs.iter()) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate in &candidates {
            let full = dir.join(candidate);
            if is_executable_path(&full) {
                return Some(full);
            }
        }
    }
    None
}

/// `isExecutablePath`: exists, and on Unix has an execute bit and is a file.
pub fn is_executable_path(candidate: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(candidate) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix("probex-tools-")
            .tempdir_in(root)
            .unwrap()
    }

    #[test]
    fn shipped_manifests_are_valid() {
        let empty = scratch();
        let (manifests, skipped) = load_tool_manifests(Some(empty.path()));
        assert!(skipped.is_empty());
        let names: Vec<_> = manifests.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["powershell", "rdp", "sftp", "ssh", "sshpass", "sz"]);
        for manifest in &manifests {
            assert!(!manifest.provides.is_empty(), "{}", manifest.name);
            assert!(!manifest.install_hint.is_empty(), "{}", manifest.name);
        }
    }

    #[test]
    fn platform_specific_manifest_and_rdp_command() {
        let empty = scratch();
        let (manifests, _) = load_tool_manifests(Some(empty.path()));
        let powershell = manifests.iter().find(|m| m.name == "powershell").unwrap();
        assert!(powershell.applies_to("windows"));
        assert!(!powershell.applies_to("linux"));
        let rdp = manifests.iter().find(|m| m.name == "rdp").unwrap();
        assert_eq!(rdp.command_for("windows").as_deref(), Some("mstsc"));
        assert_eq!(rdp.command_for("linux").as_deref(), Some("xfreerdp"));
        assert_eq!(rdp.command_for("freebsd"), None);
    }

    #[test]
    fn workspace_overrides_and_bad_manifests() {
        let workspace = scratch();
        let tools = workspace.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let fake = workspace.path().join("my-sz");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(
            tools.join("sz.toml"),
            format!(
                "name = \"sz\"\nprovides = [\"zmodem.send\"]\npath = {:?}\n",
                fake.display().to_string()
            ),
        )
        .unwrap();
        std::fs::write(tools.join("ssh.toml"), "this is = = not toml").unwrap();
        std::fs::write(
            tools.join("extra.toml"),
            "provides = \"x.cap\"\npath = \"/definitely/missing/bin\"\ninstall_hint = \"get it\"\n",
        )
        .unwrap();

        let (manifests, skipped) = load_tool_manifests(Some(workspace.path()));
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].ends_with("ssh.toml"));
        let ssh = manifests.iter().find(|m| m.name == "ssh").unwrap();
        assert!(ssh.manifest_path.starts_with(BUILTIN_ROOT));
        assert_eq!(
            require_tool("zmodem.send", Some(workspace.path())).unwrap(),
            fake
        );

        let err = require_tool("x.cap", Some(workspace.path())).unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolMissing);
        assert!(err.message.contains("configured path does not exist"));
        assert!(err.message.ends_with("get it"));
        assert!(resolve_tool("x.cap", Some(workspace.path())).is_none());

        let err = require_tool("nope.cap", Some(workspace.path())).unwrap_err();
        assert!(err.message.contains("no tool manifest declares `nope.cap`"));

        let status = tools_status(Some(workspace.path()));
        assert_eq!(status["roots"].as_array().unwrap().len(), 2);
        assert_eq!(status["skipped_manifests"].as_array().unwrap().len(), 1);
        let extra = status["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "extra")
            .unwrap();
        assert_eq!(extra["available"], false);
        assert!(extra["missing_reason"]
            .as_str()
            .unwrap()
            .contains("configured path"));
    }

    #[cfg(unix)]
    #[test]
    fn find_executable_uses_path() {
        assert!(find_executable("sh", &[]).is_some());
        assert!(find_executable("definitely-not-a-real-binary-xyz", &[]).is_none());
        assert!(find_executable("/bin/sh", &[]).is_some());
    }
}
