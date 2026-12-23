//! External editor detection/launch and "open in file manager", ported from
//! app-server.js (`detectAvailableEditors`, `detectTerminalEmulator`,
//! `terminalLaunchArgs`, `resolveEditorForOpen`, `openPathWithOs`,
//! `spawnDetached`, `/api/system/open-path`). Every launch uses an argv array.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use probex_domain::{ErrorCode, ProbeXError, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::common::{body_text, optional_string};
use super::tools::{find_executable, is_executable_path};

pub const EDITORS: &[&str] = &["nano", "vi", "vim", "emacs", "gedit", "kate", "code"];
pub const TERMINAL_EMULATORS: &[&str] = &[
    "x-terminal-emulator",
    "gnome-terminal",
    "konsole",
    "xfce4-terminal",
    "mate-terminal",
    "xterm",
    "lxterminal",
];
pub const DEFAULT_FALLBACK_CHAIN: &[&str] = &["vim", "nano", "gedit"];
const EDITOR_DETECT_CACHE: Duration = Duration::from_secs(60);

/// Legacy error code the editor routes answered with (kept in `details`).
pub const EDITOR_UNAVAILABLE: &str = "EDITOR_UNAVAILABLE";
pub const EDITOR_OPEN_FAILED: &str = "EDITOR_OPEN_FAILED";

/// `process.platform` spelling.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        other => other,
    }
}

fn editor_name_key(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    strip_exec_ext(&base).to_string()
}

fn strip_exec_ext(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if lower.ends_with(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// `editorKind`: `terminal` for console editors, `gui` otherwise.
pub fn editor_kind(name: &str) -> &'static str {
    match editor_name_key(name).as_str() {
        "nano" | "vi" | "vim" | "nvim" | "emacs" | "micro" | "mcedit" => "terminal",
        _ => "gui",
    }
}

/// `editorLabel`.
pub fn editor_label(name: &str) -> String {
    let label = match name.to_lowercase().as_str() {
        "nano" => "Nano",
        "vi" => "Vi",
        "vim" => "Vim",
        "nvim" => "Neovim",
        "emacs" => "Emacs",
        "micro" => "Micro",
        "mcedit" => "Midnight Commander",
        "gedit" => "Gedit",
        "gnome-text-editor" => "GNOME Text Editor",
        "kate" => "Kate",
        "code" => "VS Code",
        "code-insiders" => "VS Code Insiders",
        "subl" => "Sublime Text",
        "atom" => "Atom",
        _ => return name.to_string(),
    };
    label.to_string()
}

/// `baseNameOf`.
pub fn base_name_of(candidate: &str) -> String {
    let base = candidate
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(candidate)
        .to_string();
    let lower = base.to_lowercase();
    if lower == "code" || lower == "code.exe" || lower == "code.cmd" {
        return "code".into();
    }
    strip_exec_ext(&base).to_string()
}

/// `remoteBaseName`.
pub fn remote_base_name(value: &str) -> String {
    let text = value.trim_end_matches('/');
    if text.is_empty() {
        return "/".into();
    }
    text.rsplit('/').next().unwrap_or(text).to_string()
}

/// One row of `/api/editor/detect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditorInfo {
    pub name: String,
    pub label: String,
    pub path: String,
    pub available: bool,
    pub kind: String,
}

static DETECT_CACHE: Mutex<Option<(Instant, Vec<EditorInfo>)>> = Mutex::new(None);

/// `detectAvailableEditors` (cached for 60 s).
pub fn detect_available_editors() -> Vec<EditorInfo> {
    let mut cache = DETECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, editors)) = cache.as_ref() {
        if at.elapsed() < EDITOR_DETECT_CACHE {
            return editors.clone();
        }
    }
    let editors: Vec<EditorInfo> = EDITORS
        .iter()
        .map(|name| {
            let resolved = find_executable(name, &[])
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            EditorInfo {
                name: (*name).to_string(),
                label: editor_label(name),
                available: !resolved.is_empty(),
                path: resolved,
                kind: editor_kind(name).to_string(),
            }
        })
        .collect();
    *cache = Some((Instant::now(), editors.clone()));
    editors
}

/// `detectTerminalEmulator`: first emulator on PATH, or `""`.
pub fn detect_terminal_emulator() -> String {
    TERMINAL_EMULATORS
        .iter()
        .find_map(|name| find_executable(name, &[]))
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// `terminalLaunchArgs`, as argv (the editor and file are separate words).
pub fn terminal_launch_args(term_path: &str, editor_path: &str, file_path: &str) -> Vec<String> {
    let base = Path::new(term_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let flag = match base.as_str() {
        "gnome-terminal" => "--",
        "xfce4-terminal" | "mate-terminal" => "-x",
        _ => "-e",
    };
    vec![flag.into(), editor_path.into(), file_path.into()]
}

/// `GET /api/editor/detect`.
pub fn editor_detect_payload() -> Value {
    let detected_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    json!({
        "editors": detect_available_editors(),
        "terminalEmulator": detect_terminal_emulator(),
        "platform": node_platform(),
        "detectedAt": detected_at,
    })
}

/// `POST /api/editor/test`.
pub fn editor_test(body: &Value) -> Result<Value> {
    let candidate = body_text(body, "editorPath").trim().to_string();
    if candidate.is_empty() {
        return Err(ProbeXError::bad_request("Missing editorPath"));
    }
    Ok(json!({
        "ok": true,
        "valid": is_editor_path(&candidate),
        "path": candidate,
        "kind": editor_kind(&candidate),
    }))
}

/// `isExecutablePath`: on Windows existence is enough.
pub fn is_editor_path(candidate: &str) -> bool {
    let path = Path::new(candidate);
    if cfg!(windows) {
        return path.exists();
    }
    is_executable_path(path)
}

/// An editor chosen for one open request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedEditor {
    pub name: String,
    pub path: String,
    pub kind: String,
}

/// `EditorOpenError`: 422 `EDITOR_UNAVAILABLE` with `{editor, suggestions}`.
pub fn editor_unavailable(message: impl Into<String>, editor: &str) -> ProbeXError {
    let suggestions: Vec<String> = detect_available_editors()
        .into_iter()
        .filter(|item| item.available)
        .map(|item| item.name)
        .collect();
    ProbeXError::new(ErrorCode::ToolMissing, message).with_details(json!({
        "legacyCode": EDITOR_UNAVAILABLE,
        "httpStatus": 422,
        "editor": editor,
        "suggestions": suggestions,
    }))
}

/// `resolveEditorForOpen(prefs, requestedName, requestedPath)`. `prefs` is the
/// profile's `editor` object (`default`, `customPath`, `fallbackChain`).
pub fn resolve_editor_for_open(
    prefs: &Value,
    requested_name: Option<&str>,
    requested_path: Option<&str>,
) -> Result<ResolvedEditor> {
    let available = detect_available_editors();
    let lookup = |name: &str| -> Option<String> {
        available
            .iter()
            .find(|item| item.name == name && !item.path.is_empty())
            .map(|item| item.path.clone())
            .or_else(|| find_executable(name, &[]).map(|p| p.display().to_string()))
    };
    let from_path = |path: &str| ResolvedEditor {
        name: base_name_of(path),
        path: path.to_string(),
        kind: editor_kind(path).to_string(),
    };

    if let Some(requested) = requested_path.map(str::trim).filter(|p| !p.is_empty()) {
        if is_editor_path(requested) {
            return Ok(from_path(requested));
        }
        return Err(editor_unavailable("Requested editor not found.", requested));
    }
    if let Some(name) = requested_name.map(str::trim).filter(|n| !n.is_empty()) {
        if let Some(path) = lookup(name) {
            return Ok(ResolvedEditor {
                name: name.into(),
                path,
                kind: editor_kind(name).into(),
            });
        }
        return Err(editor_unavailable(
            format!("Editor \"{name}\" is not installed."),
            name,
        ));
    }

    let default = body_text(prefs, "default");
    let custom_path = body_text(prefs, "customPath").trim().to_string();
    if default == "__custom__" && !custom_path.is_empty() {
        if is_editor_path(&custom_path) {
            return Ok(from_path(&custom_path));
        }
    } else if !default.is_empty() {
        if let Some(path) = lookup(&default) {
            return Ok(ResolvedEditor {
                kind: editor_kind(&default).into(),
                name: default,
                path,
            });
        }
    }

    let chain: Vec<String> = match prefs.get("fallbackChain") {
        Some(Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => DEFAULT_FALLBACK_CHAIN
            .iter()
            .map(|s| s.to_string())
            .collect(),
    };
    for name in chain {
        if let Some(path) = lookup(&name) {
            return Ok(ResolvedEditor {
                kind: editor_kind(&name).into(),
                name,
                path,
            });
        }
    }

    let found: Vec<String> = available
        .iter()
        .filter(|item| item.available)
        .map(|item| item.name.clone())
        .collect();
    let suggestions = if found.is_empty() {
        "No supported editors were detected. Install one (e.g. vim, nano, gedit) or set a custom editor path.".to_string()
    } else {
        format!("Installed editors: {}.", found.join(", "))
    };
    Err(editor_unavailable(
        format!("No available editor to open the file. {suggestions}"),
        "",
    ))
}

/// The argv `launchEditorProcess` runs for `editor` and `file_path`.
pub fn editor_launch_argv(editor: &ResolvedEditor, file_path: &str, terminal: &str) -> Vec<String> {
    if editor.kind == "terminal" && !terminal.is_empty() {
        let mut argv = vec![terminal.to_string()];
        argv.extend(terminal_launch_args(terminal, &editor.path, file_path));
        return argv;
    }
    vec![editor.path.clone(), file_path.to_string()]
}

/// `openLocalFileInEditor`: `{ mode, pid }`.
pub fn open_local_file_in_editor(file_path: &str, editor: &ResolvedEditor) -> Result<Value> {
    let resolved = std::path::absolute(file_path).unwrap_or_else(|_| PathBuf::from(file_path));
    if !resolved.exists() {
        return Err(open_failed(format!(
            "File does not exist: {}",
            resolved.display()
        )));
    }
    let terminal = if editor.kind == "terminal" {
        detect_terminal_emulator()
    } else {
        String::new()
    };
    let argv = editor_launch_argv(editor, &resolved.display().to_string(), &terminal);
    let pid = spawn_detached(&argv[0], &argv[1..]).map_err(|err| open_failed(err.message))?;
    Ok(json!({
        "mode": if editor.kind == "terminal" { "terminal" } else { "detached" },
        "pid": pid,
    }))
}

fn open_failed(message: impl Into<String>) -> ProbeXError {
    ProbeXError::bad_request(message).with_details(json!({ "legacyCode": EDITOR_OPEN_FAILED }))
}

/// `POST /api/editor/open` for a local `filePath` (the runtime stages
/// `remotePath` first with [`super::sftp::sftp_read`] and [`stage_remote_text`]).
pub fn editor_open_local(
    body: &Value,
    prefs: &Value,
    file_path: &str,
    staged: bool,
) -> Result<Value> {
    if file_path.trim().is_empty() {
        return Err(ProbeXError::bad_request("Missing filePath or remotePath"));
    }
    let editor = resolve_editor_for_open(
        prefs,
        optional_string(body, "editorName").as_deref(),
        optional_string(body, "editorPath").as_deref(),
    )?;
    let launched = open_local_file_in_editor(file_path, &editor)?;
    Ok(json!({
        "ok": true,
        "editor": editor.name,
        "path": editor.path,
        "kind": editor.kind,
        "mode": launched["mode"],
        "pid": launched["pid"],
        "filePath": file_path,
        "staged": staged,
    }))
}

/// `POST /api/editor/open`: stages `remotePath` over SFTP when given, then
/// launches the resolved editor. `prefs` is the profile's `editor` object;
/// the caller persists [`record_editor_usage`] afterwards.
pub async fn editor_open(
    body: &Value,
    prefs: &Value,
    ctx: &super::sftp::SftpContext,
) -> Result<Value> {
    if let Some(remote_path) = optional_string(body, "remotePath") {
        let read = super::sftp::sftp_read(body, ctx).await?;
        let staged = stage_remote_text(&remote_path, read["content"].as_str().unwrap_or(""))?;
        return editor_open_local(body, prefs, &staged.display().to_string(), true);
    }
    let file_path = body_text(body, "filePath").trim().to_string();
    editor_open_local(body, prefs, &file_path, false)
}

/// Writes fetched remote text to `<tmp>/probex-open-<hex>-<name>` for editing.
pub fn stage_remote_text(remote_path: &str, content: &str) -> Result<PathBuf> {
    let name = remote_base_name(remote_path);
    let safe = if name.is_empty() || name == "/" {
        "remote-file.txt".to_string()
    } else {
        name
    };
    let token: u32 = rand::random();
    let path = std::env::temp_dir().join(format!("probex-open-{token:08x}-{safe}"));
    std::fs::write(&path, content)?;
    Ok(path)
}

/// `recordEditorUsage`: the updated `editor` profile object (MRU of 3).
pub fn record_editor_usage(editor_prefs: &Value, name: &str) -> Value {
    let mut prefs = match editor_prefs {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    if name.is_empty() {
        return Value::Object(prefs);
    }
    let mut next = vec![Value::String(name.to_string())];
    if let Some(Value::Array(items)) = prefs.get("lastUsed") {
        next.extend(
            items
                .iter()
                .filter(|item| item.as_str() != Some(name))
                .cloned(),
        );
    }
    next.truncate(3);
    prefs.insert("lastUsed".into(), Value::Array(next));
    Value::Object(prefs)
}

/// `spawnDetached`: no stdio, own process group, reaped in the background.
pub fn spawn_detached(command: &str, args: &[String]) -> Result<u32> {
    let mut cmd = Command::new(command);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| ProbeXError::from(err).with_source(format!("spawn {command}")))?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// `openPathWithOs` argv: explorer / open / xdg-open.
pub fn open_path_argv(target: &str) -> Vec<String> {
    let opener = match std::env::consts::OS {
        "windows" => "explorer",
        "macos" => "open",
        _ => "xdg-open",
    };
    vec![opener.to_string(), target.to_string()]
}

/// Opens a directory in the OS file manager.
pub fn open_path_with_os(target: &str) -> Result<u32> {
    let argv = open_path_argv(target);
    spawn_detached(&argv[0], &argv[1..])
}

/// The app directories `/api/system/open-path` may open, by role.
#[derive(Debug, Clone, Default)]
pub struct OpenPathRoots {
    pub user_data: PathBuf,
    pub repo_root: PathBuf,
    /// `settings.trackReportDir` from the profile (may be blank).
    pub report_dir: String,
    /// `exports.logDir` from the profile (may be blank).
    pub export_dir: String,
}

/// Resolves `kind` to a directory (`data|exports|backups|reports|project`).
pub fn resolve_open_path(kind: &str, roots: &OpenPathRoots) -> Result<PathBuf> {
    let target = match kind {
        "data" => roots.user_data.clone(),
        "exports" if !roots.export_dir.trim().is_empty() => PathBuf::from(roots.export_dir.trim()),
        "exports" => roots.user_data.join("exports"),
        "backups" => roots.user_data.join("backups"),
        "reports" if !roots.report_dir.trim().is_empty() => PathBuf::from(roots.report_dir.trim()),
        "reports" => roots.user_data.join("reports"),
        "project" => roots.repo_root.clone(),
        _ => {
            return Err(ProbeXError::bad_request(format!(
                "Unknown directory kind: {kind}"
            )))
        }
    };
    Ok(if target.is_absolute() {
        target
    } else {
        roots.repo_root.join(target)
    })
}

/// `POST /api/system/open-path` → `{ ok, kind, path }`.
pub fn system_open_path(body: &Value, roots: &OpenPathRoots) -> Result<Value> {
    let kind_text = body_text(body, "kind");
    let kind = if kind_text.trim().is_empty() {
        "data"
    } else {
        kind_text.trim()
    };
    let resolved = resolve_open_path(kind, roots)?;
    let open = || -> Result<()> {
        std::fs::create_dir_all(&resolved)?;
        open_path_with_os(&resolved.display().to_string())?;
        Ok(())
    };
    open().map_err(|err| {
        ProbeXError::app(err.message).with_details(json!({ "legacyCode": "OPEN_FAILED" }))
    })?;
    Ok(json!({ "ok": true, "kind": kind, "path": resolved.display().to_string() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_labels_and_names() {
        assert_eq!(editor_kind("/usr/bin/vim"), "terminal");
        assert_eq!(editor_kind("C:\\x\\Code.exe"), "gui");
        assert_eq!(editor_kind("nano.exe"), "terminal");
        assert_eq!(editor_label("code"), "VS Code");
        assert_eq!(editor_label("weird"), "weird");
        assert_eq!(base_name_of("C:\\bin\\Code.cmd"), "code");
        assert_eq!(base_name_of("/usr/bin/subl"), "subl");
        assert_eq!(remote_base_name("/a/b/"), "b");
        assert_eq!(remote_base_name("/"), "/");
    }

    #[test]
    fn terminal_args_are_argv_not_shell_strings() {
        assert_eq!(
            terminal_launch_args("/usr/bin/gnome-terminal", "/usr/bin/vim", "/x y"),
            ["--", "/usr/bin/vim", "/x y"]
        );
        assert_eq!(
            terminal_launch_args("/usr/bin/xfce4-terminal", "vim", "f"),
            ["-x", "vim", "f"]
        );
        assert_eq!(
            terminal_launch_args("/usr/bin/xterm", "vim", "it's"),
            ["-e", "vim", "it's"]
        );
        let editor = ResolvedEditor {
            name: "vim".into(),
            path: "/usr/bin/vim".into(),
            kind: "terminal".into(),
        };
        assert_eq!(
            editor_launch_argv(&editor, "/f", "/usr/bin/xterm"),
            ["/usr/bin/xterm", "-e", "/usr/bin/vim", "/f"]
        );
        assert_eq!(
            editor_launch_argv(&editor, "/f", ""),
            ["/usr/bin/vim", "/f"]
        );
    }

    #[test]
    fn resolve_editor_errors_carry_legacy_code() {
        let err = resolve_editor_for_open(&json!({}), None, Some("/no/such/editor")).unwrap_err();
        assert_eq!(err.message, "Requested editor not found.");
        assert_eq!(
            err.details.as_ref().unwrap()["legacyCode"],
            EDITOR_UNAVAILABLE
        );
        let err =
            resolve_editor_for_open(&json!({}), Some("no-such-editor-xyz"), None).unwrap_err();
        assert_eq!(
            err.message,
            "Editor \"no-such-editor-xyz\" is not installed."
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_editor_prefers_custom_path() {
        let prefs = json!({"default": "__custom__", "customPath": "/bin/sh"});
        let editor = resolve_editor_for_open(&prefs, None, None).unwrap();
        assert_eq!(editor.path, "/bin/sh");
        assert_eq!(editor.name, "sh");
    }

    #[test]
    fn record_usage_keeps_three_most_recent() {
        let prefs = json!({"default": "vim", "lastUsed": ["nano", "vim", "code"]});
        let next = record_editor_usage(&prefs, "vim");
        assert_eq!(next["lastUsed"], json!(["vim", "nano", "code"]));
        assert_eq!(next["default"], "vim");
        let next = record_editor_usage(&next, "kate");
        assert_eq!(next["lastUsed"], json!(["kate", "vim", "nano"]));
    }

    #[test]
    fn open_path_kinds() {
        let roots = OpenPathRoots {
            user_data: PathBuf::from("/data"),
            repo_root: PathBuf::from("/repo"),
            report_dir: "rel/reports".into(),
            export_dir: String::new(),
        };
        assert_eq!(
            resolve_open_path("exports", &roots).unwrap(),
            PathBuf::from("/data/exports")
        );
        assert_eq!(
            resolve_open_path("reports", &roots).unwrap(),
            PathBuf::from("/repo/rel/reports")
        );
        assert_eq!(
            resolve_open_path("project", &roots).unwrap(),
            PathBuf::from("/repo")
        );
        let err = resolve_open_path("etc", &roots).unwrap_err();
        assert_eq!(err.message, "Unknown directory kind: etc");
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    #[test]
    fn editor_test_validates_body() {
        assert!(editor_test(&json!({})).is_err());
        let payload = editor_test(&json!({"editorPath": "/no/such"})).unwrap();
        assert_eq!(payload["valid"], false);
        assert_eq!(payload["kind"], "gui");
    }
}
