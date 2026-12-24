//! Where probeX keeps its data.
//!
//! Port of `src/workspace_paths.py` plus the app data-dir rules of the Rust
//! migration plan:
//!
//! ```text
//! <project>/.probeX/     configuration and reference material (commands/, knowledge/, tools/)
//! <project>/output/      runtime artifacts: logs/ sessions/ captures/ backups/ reports/
//! <user data>/           desktop-profile.json, recent-sessions.json, api-token, ...
//! ```
//!
//! The workspace and output roots resolve as in Python: env override
//! (`PROBEX_WORKSPACE_DIR` / `PROBEX_OUTPUT_DIR`), then the project root
//! (detected by the `src/cli.py` marker), then `~/.probeX`.
//!
//! The user data dir is `%LOCALAPPDATA%\probeX` on Windows and `~/.probeX`
//! elsewhere, overridable with `PROBEX_DATA_DIR`. In portable mode (a
//! `ProbeTerm.portable` (or the legacy `probeX.portable`) file next to the executable, in a writable directory) it
//! is `<exe-dir>/data`, and the per-user workspace fallback moves there too so
//! nothing is written outside the portable folder.
//!
//! Every resolver works off a [`PathEnv`] snapshot so tests (and callers that
//! want to) never depend on process-global environment variables.

use std::fs;
use std::path::{Path, PathBuf};

use probex_domain::Result;

pub const WORKSPACE_DIR_NAME: &str = ".probeX";
pub const OUTPUT_DIR_NAME: &str = "output";
pub const GLOBAL_WORKSPACE_DIR_NAME: &str = ".probeX";
pub const WORKSPACE_DIR_ENV: &str = "PROBEX_WORKSPACE_DIR";
pub const OUTPUT_DIR_ENV: &str = "PROBEX_OUTPUT_DIR";
pub const DATA_DIR_ENV: &str = "PROBEX_DATA_DIR";
pub const CAPTURE_DIR_ENV: &str = "PROBEX_CAPTURE_DIR";
pub const PORTABLE_MARKER: &str = "ProbeTerm.portable";
pub const LEGACY_PORTABLE_MARKER: &str = "probeX.portable";
pub const PORTABLE_DATA_DIR_NAME: &str = "data";
pub const APP_DIR_NAME: &str = "probeX";
pub const WEBVIEW_DATA_DIR_NAME: &str = "webview";
pub const TEMP_DIR_NAME: &str = "tmp";
/// Tauri uses the bundle identifier as its default app-local data directory.
/// Keep this in sync with `app/desktop-tauri/src-tauri/tauri.conf.json`.
pub const TAURI_APP_IDENTIFIER: &str = "com.saikia.probex";

/// Per-user workspace directories used before the rename (migration sources only).
pub const LEGACY_GLOBAL_WORKSPACE_DIR_NAMES: &[&str] = &[".ai-serial-debug-tool"];

pub const COMMANDS_DIR_NAME: &str = "commands";
pub const KNOWLEDGE_DIR_NAME: &str = "knowledge";
pub const TOOLS_DIR_NAME: &str = "tools";
pub const LOGS_DIR_NAME: &str = "logs";
pub const SESSIONS_DIR_NAME: &str = "sessions";
pub const CAPTURES_DIR_NAME: &str = "captures";
pub const BACKUPS_DIR_NAME: &str = "backups";
pub const REPORTS_DIR_NAME: &str = "reports";
pub const SKILLS_DIR_NAME: &str = "skills";
pub const EXPORTS_DIR_NAME: &str = "exports";
pub const AUDIT_DIR_NAME: &str = "audit";
pub const AUDIT_LOG_FILE: &str = "audit.jsonl";

/// Subdirectories of the output root, in creation order.
pub const OUTPUT_DIR_NAMES: &[&str] = &[
    LOGS_DIR_NAME,
    SESSIONS_DIR_NAME,
    CAPTURES_DIR_NAME,
    BACKUPS_DIR_NAME,
    REPORTS_DIR_NAME,
];

pub const DEFAULT_QUICK_COMMAND_FILE: &str = "quick-at.md";
pub const DEFAULT_ERROR_CODES_FILE: &str = "error-codes.md";

/// The CLI source marker that identifies a project root (`src/cli.py`).
pub const PROJECT_MARKER: &[&str] = &["src", "cli.py"];

/// (legacy relative path, destination path components under the workspace).
pub type LegacyEntry = (&'static str, &'static [&'static str]);

/// Files an older release kept in the project root.
pub const LEGACY_ROOT_ENTRIES: &[LegacyEntry] = &[
    (
        DEFAULT_QUICK_COMMAND_FILE,
        &[COMMANDS_DIR_NAME, DEFAULT_QUICK_COMMAND_FILE],
    ),
    (
        "quick-at.txt",
        &[COMMANDS_DIR_NAME, DEFAULT_QUICK_COMMAND_FILE],
    ),
    (
        DEFAULT_ERROR_CODES_FILE,
        &[KNOWLEDGE_DIR_NAME, DEFAULT_ERROR_CODES_FILE],
    ),
    (SKILLS_DIR_NAME, &[KNOWLEDGE_DIR_NAME, SKILLS_DIR_NAME]),
];

/// Layout of the workspace dir itself before it got subdirectories.
pub const LEGACY_WORKSPACE_ENTRIES: &[LegacyEntry] = &[
    (
        DEFAULT_QUICK_COMMAND_FILE,
        &[COMMANDS_DIR_NAME, DEFAULT_QUICK_COMMAND_FILE],
    ),
    (
        "quick-at.txt",
        &[COMMANDS_DIR_NAME, DEFAULT_QUICK_COMMAND_FILE],
    ),
];

/// Files the Electron app kept in its userData dir, migrated once.
pub const LEGACY_USER_DATA_FILES: &[&str] = &[
    crate::profile::PROFILE_FILE,
    crate::recent::RECENT_SESSIONS_FILE,
    crate::token::API_TOKEN_FILE,
];
pub const LEGACY_MIGRATION_MARKER: &str = "legacy-migration.json";

fn join_all(base: &Path, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |acc, p| acc.join(p))
}

/// Snapshot of everything path resolution depends on.
#[derive(Debug, Clone, Default)]
pub struct PathEnv {
    pub workspace_override: Option<String>,
    pub output_override: Option<String>,
    pub data_override: Option<String>,
    pub capture_override: Option<String>,
    pub home: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub exe_path: Option<PathBuf>,
    /// `%LOCALAPPDATA%`.
    pub local_app_data: Option<PathBuf>,
    /// Platform local data dir (`dirs::data_local_dir`); Tauri's default
    /// WebView data parent on Windows and Linux.
    pub local_data_dir: Option<PathBuf>,
    /// `%APPDATA%` (Electron's `appData` on Windows).
    pub app_data: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME` (Electron's `appData` on Linux).
    pub xdg_config_home: Option<PathBuf>,
    pub windows: bool,
    pub macos: bool,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl PathEnv {
    pub fn from_process() -> Self {
        Self {
            workspace_override: env_nonempty(WORKSPACE_DIR_ENV),
            output_override: env_nonempty(OUTPUT_DIR_ENV),
            data_override: env_nonempty(DATA_DIR_ENV),
            capture_override: env_nonempty(CAPTURE_DIR_ENV),
            home: dirs::home_dir(),
            cwd: std::env::current_dir().ok(),
            exe_path: std::env::current_exe().ok(),
            local_app_data: env_nonempty("LOCALAPPDATA").map(PathBuf::from),
            local_data_dir: dirs::data_local_dir(),
            app_data: env_nonempty("APPDATA").map(PathBuf::from),
            xdg_config_home: env_nonempty("XDG_CONFIG_HOME").map(PathBuf::from),
            windows: cfg!(windows),
            macos: cfg!(target_os = "macos"),
        }
    }

    pub fn home(&self) -> PathBuf {
        self.home.clone().unwrap_or_else(|| PathBuf::from("."))
    }

    /// `Path(value).expanduser()`.
    pub fn expand_user(&self, value: &str) -> PathBuf {
        if value == "~" {
            return self.home();
        }
        if let Some(rest) = value
            .strip_prefix("~/")
            .or_else(|| value.strip_prefix("~\\").filter(|_| self.windows))
        {
            return self.home().join(rest);
        }
        PathBuf::from(value)
    }

    /// Enclosing CLI source tree, or `None` outside it.
    pub fn resolve_project_root(&self, start: Option<&Path>) -> Option<PathBuf> {
        let start = start.map(Path::to_path_buf).or_else(|| self.cwd.clone())?;
        let current = fs::canonicalize(&start).unwrap_or(start);
        current
            .ancestors()
            .find(|candidate| join_all(candidate, PROJECT_MARKER).exists())
            .map(Path::to_path_buf)
    }

    /// Workspace used when there is no project root.
    pub fn resolve_global_workspace_dir(&self) -> PathBuf {
        self.home().join(GLOBAL_WORKSPACE_DIR_NAME)
    }

    fn root_or_detect(&self, project_root: Option<&Path>) -> Option<PathBuf> {
        match project_root {
            Some(root) => Some(root.to_path_buf()),
            None => self.resolve_project_root(None),
        }
    }

    pub fn resolve_workspace_dir(&self, project_root: Option<&Path>) -> PathBuf {
        if let Some(over) = &self.workspace_override {
            return self.expand_user(over);
        }
        match self.root_or_detect(project_root) {
            Some(root) => root.join(WORKSPACE_DIR_NAME),
            None => self.resolve_global_workspace_dir(),
        }
    }

    pub fn resolve_output_dir(&self, project_root: Option<&Path>) -> PathBuf {
        if let Some(over) = &self.output_override {
            return self.expand_user(over);
        }
        match self.root_or_detect(project_root) {
            Some(root) => root.join(OUTPUT_DIR_NAME),
            None => self.resolve_global_workspace_dir().join(OUTPUT_DIR_NAME),
        }
    }

    /// `<exe-dir>/data` when `ProbeTerm.portable` (or legacy `probeX.portable`) sits next to a writable exe dir.
    pub fn portable_data_dir(&self) -> Option<PathBuf> {
        let exe_dir = self.exe_path.as_ref()?.parent()?.to_path_buf();
        let marker = [PORTABLE_MARKER, LEGACY_PORTABLE_MARKER]
            .iter()
            .any(|name| exe_dir.join(name).is_file());
        if !marker || !dir_is_writable(&exe_dir) {
            return None;
        }
        Some(exe_dir.join(PORTABLE_DATA_DIR_NAME))
    }

    /// Default (non-portable) user data dir.
    pub fn default_user_data_dir(&self) -> PathBuf {
        if self.windows {
            let base = self
                .local_app_data
                .clone()
                .unwrap_or_else(|| self.home().join("AppData").join("Local"));
            base.join(APP_DIR_NAME)
        } else {
            self.home().join(GLOBAL_WORKSPACE_DIR_NAME)
        }
    }

    /// Where Tauri/WebView2 used to keep its browser profile before the
    /// desktop shell pinned the WebView data directory under the app's own
    /// data directory.
    pub fn tauri_webview_data_dir(&self) -> Option<PathBuf> {
        let base = if self.windows {
            self.local_app_data
                .clone()
                .or_else(|| self.local_data_dir.clone())
        } else {
            self.local_data_dir.clone()
        }?;
        Some(base.join(TAURI_APP_IDENTIFIER))
    }

    /// Where the Electron app (userData for productName "probeX") kept its files.
    pub fn legacy_electron_user_data_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut push = |p: PathBuf| {
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        };
        if self.windows {
            let base = self
                .app_data
                .clone()
                .unwrap_or_else(|| self.home().join("AppData").join("Roaming"));
            push(base.join("probeX"));
        } else if self.macos {
            let base = self.home().join("Library").join("Application Support");
            push(base.join("probeX"));
            push(base.join("probex"));
        } else {
            if let Some(xdg) = &self.xdg_config_home {
                push(xdg.join("probeX"));
                push(xdg.join("probex"));
            }
            let base = self.home().join(".config");
            push(base.join("probeX"));
            push(base.join("probex"));
        }
        dirs
    }

    /// Create the workspace and output layout, seeding it from older locations.
    /// Copies only when the destination is missing; safe to call repeatedly.
    pub fn ensure_workspace_layout(&self, project_root: Option<&Path>) -> Result<PathBuf> {
        let workspace = self.resolve_workspace_dir(project_root);
        let output = self.resolve_output_dir(project_root);

        for name in [COMMANDS_DIR_NAME, KNOWLEDGE_DIR_NAME, TOOLS_DIR_NAME] {
            fs::create_dir_all(workspace.join(name))?;
        }
        // Runtime output used to sit inside the workspace; move it out before
        // the destination directories exist, since migration never overwrites.
        if output != workspace {
            for name in OUTPUT_DIR_NAMES {
                migrate_entry(&workspace.join(name), &output.join(name), false);
            }
        }
        for name in OUTPUT_DIR_NAMES {
            fs::create_dir_all(output.join(name))?;
        }

        let mut sources: Vec<(PathBuf, &[LegacyEntry])> =
            vec![(workspace.clone(), LEGACY_WORKSPACE_ENTRIES)];
        if let Some(root) = self.root_or_detect(project_root) {
            if root != workspace {
                sources.push((root, LEGACY_ROOT_ENTRIES));
            }
        }
        let global_dir = self.resolve_global_workspace_dir();
        if global_dir != workspace {
            sources.push((global_dir, LEGACY_ROOT_ENTRIES));
        }
        for (source_root, entries) in &sources {
            for (legacy_name, destination) in entries.iter() {
                migrate_entry(
                    &source_root.join(legacy_name),
                    &join_all(&workspace, destination),
                    false,
                );
            }
        }

        // Lowest priority: the renamed per-user workspace holds user data.
        for legacy_name in LEGACY_GLOBAL_WORKSPACE_DIR_NAMES {
            let legacy_root = self.home().join(legacy_name);
            if legacy_root == workspace {
                continue;
            }
            for (legacy_entry, destination) in LEGACY_ROOT_ENTRIES {
                migrate_entry(
                    &legacy_root.join(legacy_entry),
                    &join_all(&workspace, destination),
                    false,
                );
            }
            for name in [COMMANDS_DIR_NAME, KNOWLEDGE_DIR_NAME, TOOLS_DIR_NAME] {
                migrate_entry(&legacy_root.join(name), &workspace.join(name), true);
            }
        }
        Ok(workspace)
    }
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(
        ".probeX-write-test-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Copy a legacy file or directory into place when it is still missing. With
/// `merge`, an existing destination directory is filled in entry by entry.
pub fn migrate_entry(source: &Path, destination: &Path, merge: bool) -> bool {
    if !source.exists() {
        return false;
    }
    if destination.exists() {
        if !(merge && source.is_dir() && destination.is_dir()) {
            return false;
        }
        let mut copied = false;
        if let Ok(entries) = fs::read_dir(source) {
            for entry in entries.flatten() {
                copied |= migrate_entry(&entry.path(), &destination.join(entry.file_name()), true);
            }
        }
        return copied;
    }
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        if source.is_dir() {
            copy_tree(source, destination)
        } else {
            copy_file_preserving_mtime(source, destination)
        }
    })();
    result.is_ok()
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            copy_file_preserving_mtime(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// `shutil.copy2`: contents, permissions and modification time.
pub(crate) fn copy_file_preserving_mtime(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::copy(source, destination)?;
    if let Ok(modified) = fs::metadata(source).and_then(|m| m.modified()) {
        if let Ok(file) = fs::OpenOptions::new().write(true).open(destination) {
            let _ = file.set_modified(modified);
        }
    }
    Ok(())
}

// ── Process-environment conveniences mirroring the Python module ─────────

pub fn resolve_project_root(start: Option<&Path>) -> Option<PathBuf> {
    PathEnv::from_process().resolve_project_root(start)
}

pub fn resolve_global_workspace_dir() -> PathBuf {
    PathEnv::from_process().resolve_global_workspace_dir()
}

pub fn resolve_workspace_dir(project_root: Option<&Path>) -> PathBuf {
    PathEnv::from_process().resolve_workspace_dir(project_root)
}

pub fn resolve_output_dir(project_root: Option<&Path>) -> PathBuf {
    PathEnv::from_process().resolve_output_dir(project_root)
}

pub fn ensure_workspace_layout(project_root: Option<&Path>) -> Result<PathBuf> {
    PathEnv::from_process().ensure_workspace_layout(project_root)
}

pub fn resolve_logs_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(LOGS_DIR_NAME)
}

pub fn resolve_sessions_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(SESSIONS_DIR_NAME)
}

pub fn resolve_captures_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(CAPTURES_DIR_NAME)
}

pub fn resolve_backups_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(BACKUPS_DIR_NAME)
}

pub fn resolve_reports_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(REPORTS_DIR_NAME)
}

pub fn resolve_commands_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join(COMMANDS_DIR_NAME)
}

pub fn resolve_knowledge_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join(KNOWLEDGE_DIR_NAME)
}

pub fn resolve_quick_command_file(workspace_dir: &Path) -> PathBuf {
    resolve_commands_dir(workspace_dir).join(DEFAULT_QUICK_COMMAND_FILE)
}

/// The workspace-local error-code reference (the place an override is written).
pub fn resolve_error_codes_file(workspace_dir: &Path) -> PathBuf {
    resolve_knowledge_dir(workspace_dir).join(DEFAULT_ERROR_CODES_FILE)
}

pub fn resolve_skills_dir(workspace_dir: &Path) -> PathBuf {
    resolve_knowledge_dir(workspace_dir).join(SKILLS_DIR_NAME)
}

pub fn resolve_tools_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join(TOOLS_DIR_NAME)
}

/// Knowledge corpus roots in priority order: workspace `knowledge/`, workspace
/// `commands/`, then the read-only built-in corpus (if the caller has one on
/// disk; the Rust build embeds it, see the migration plan).
pub fn knowledge_corpus_roots(workspace_dir: &Path, builtin_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![
        workspace_dir.join(KNOWLEDGE_DIR_NAME),
        workspace_dir.join(COMMANDS_DIR_NAME),
    ];
    roots.extend(builtin_dir.map(Path::to_path_buf));
    roots
}

/// Tool manifest roots, layered like the corpus.
pub fn tool_manifest_roots(workspace_dir: &Path, builtin_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![workspace_dir.join(TOOLS_DIR_NAME)];
    roots.extend(builtin_dir.map(Path::to_path_buf));
    roots
}

/// Find one reference file, preferring the workspace copy over the built-in one.
pub fn resolve_corpus_file(
    relative: &Path,
    workspace_dir: &Path,
    builtin_dir: Option<&Path>,
) -> Option<PathBuf> {
    knowledge_corpus_roots(workspace_dir, builtin_dir)
        .into_iter()
        .map(|root| root.join(relative))
        .find(|candidate| candidate.is_file())
}

/// Every directory the app reads or writes, resolved once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub user_data_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub output_dir: PathBuf,
    pub capture_dir: PathBuf,
    pub portable: bool,
    pub project_root: Option<PathBuf>,
    pub legacy_user_data_dirs: Vec<PathBuf>,
    pub legacy_webview_data_dir: Option<PathBuf>,
}

impl AppPaths {
    /// Resolve from the process environment.
    pub fn resolve() -> Self {
        Self::resolve_with(&PathEnv::from_process())
    }

    pub fn resolve_with(env: &PathEnv) -> Self {
        let project_root = env.resolve_project_root(None);
        let (user_data_dir, portable) = match &env.data_override {
            Some(over) => (env.expand_user(over), false),
            None => match env.portable_data_dir() {
                Some(dir) => (dir, true),
                None => (env.default_user_data_dir(), false),
            },
        };
        let (workspace_dir, output_dir) = if portable && project_root.is_none() {
            // Keep every write inside the portable folder.
            (
                env.workspace_override
                    .as_deref()
                    .map(|o| env.expand_user(o))
                    .unwrap_or_else(|| user_data_dir.clone()),
                env.output_override
                    .as_deref()
                    .map(|o| env.expand_user(o))
                    .unwrap_or_else(|| user_data_dir.join(OUTPUT_DIR_NAME)),
            )
        } else {
            (
                env.resolve_workspace_dir(project_root.as_deref()),
                env.resolve_output_dir(project_root.as_deref()),
            )
        };
        let capture_dir = env
            .capture_override
            .as_deref()
            .map(|o| env.expand_user(o))
            .unwrap_or_else(|| resolve_captures_dir(&output_dir));
        let legacy_webview_data_dir = (!portable)
            .then(|| env.tauri_webview_data_dir())
            .flatten()
            .filter(|legacy| legacy != &user_data_dir.join(WEBVIEW_DATA_DIR_NAME));
        Self {
            user_data_dir,
            workspace_dir,
            output_dir,
            capture_dir,
            portable,
            project_root,
            legacy_user_data_dirs: env.legacy_electron_user_data_dirs(),
            legacy_webview_data_dir,
        }
    }

    /// Fixed directories, for tests and embedders.
    pub fn from_dirs(user_data_dir: PathBuf, workspace_dir: PathBuf, output_dir: PathBuf) -> Self {
        let capture_dir = resolve_captures_dir(&output_dir);
        Self {
            user_data_dir,
            workspace_dir,
            output_dir,
            capture_dir,
            portable: false,
            project_root: None,
            legacy_user_data_dirs: Vec::new(),
            legacy_webview_data_dir: None,
        }
    }

    pub fn legacy_electron_user_data_dirs(&self) -> &[PathBuf] {
        &self.legacy_user_data_dirs
    }

    pub fn profile_path(&self) -> PathBuf {
        self.user_data_dir.join(crate::profile::PROFILE_FILE)
    }

    pub fn recent_sessions_path(&self) -> PathBuf {
        self.user_data_dir.join(crate::recent::RECENT_SESSIONS_FILE)
    }

    pub fn api_token_path(&self) -> PathBuf {
        self.user_data_dir.join(crate::token::API_TOKEN_FILE)
    }

    /// WebView2/WebKit data. Pinning this under the app's own data root makes
    /// portable mode self-contained and lets installed builds be cleaned up by
    /// removing one directory instead of hunting through the system profile.
    pub fn webview_data_dir(&self) -> PathBuf {
        self.user_data_dir.join(WEBVIEW_DATA_DIR_NAME)
    }

    /// App-owned temporary files (drag staging, abandoned downloads, etc.).
    pub fn temp_dir(&self) -> PathBuf {
        self.user_data_dir.join(TEMP_DIR_NAME)
    }

    /// `<user data>/backups` (pre-import profile backups).
    pub fn config_backups_dir(&self) -> PathBuf {
        self.user_data_dir.join(BACKUPS_DIR_NAME)
    }

    /// `<user data>/exports` (default log export dir).
    pub fn exports_dir(&self) -> PathBuf {
        self.user_data_dir.join(EXPORTS_DIR_NAME)
    }

    /// `<user data>/captures` (session capture text files from the desktop app).
    pub fn session_captures_dir(&self) -> PathBuf {
        self.user_data_dir.join(CAPTURES_DIR_NAME)
    }

    pub fn audit_log_path(&self) -> PathBuf {
        self.user_data_dir.join(AUDIT_DIR_NAME).join(AUDIT_LOG_FILE)
    }

    pub fn logs_dir(&self) -> PathBuf {
        resolve_logs_dir(&self.output_dir)
    }

    pub fn sessions_dir(&self) -> PathBuf {
        resolve_sessions_dir(&self.output_dir)
    }

    pub fn reports_dir(&self) -> PathBuf {
        resolve_reports_dir(&self.output_dir)
    }

    pub fn ensure_user_data_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.user_data_dir)?;
        Ok(())
    }
}

/// Copy `desktop-profile.json`, `recent-sessions.json` and `api-token` from the
/// old Electron userData dir(s) into the new user data dir, once. Files that
/// already exist in the new dir are never overwritten; the first legacy dir
/// that has a file wins. Returns the files copied.
pub fn migrate_legacy_user_data(paths: &AppPaths) -> Result<Vec<PathBuf>> {
    let marker = paths.user_data_dir.join(LEGACY_MIGRATION_MARKER);
    if marker.exists() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(&paths.user_data_dir)?;
    let mut copied = Vec::new();
    let mut sources = Vec::new();
    for name in LEGACY_USER_DATA_FILES {
        let destination = paths.user_data_dir.join(name);
        if destination.exists() {
            continue;
        }
        let source = paths
            .legacy_user_data_dirs
            .iter()
            .filter(|dir| **dir != paths.user_data_dir)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file());
        if let Some(source) = source {
            copy_file_preserving_mtime(&source, &destination)?;
            if *name == crate::token::API_TOKEN_FILE {
                crate::token::restrict_permissions(&destination)?;
            }
            sources.push(source.to_string_lossy().into_owned());
            copied.push(destination);
        }
    }
    let record = serde_json::json!({
        "migratedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "sources": sources,
        "files": copied.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    });
    crate::fsutil::write_atomic(&marker, crate::js::stringify_pretty(&record).as_bytes())?;
    Ok(copied)
}

/// Move Tauri's old WebView profile (`<local data>/com.saikia.probex`) into
/// `<user data>/webview` once. Renaming preserves localStorage (including the
/// workspace-recovery snapshot) and keeps the portable build self-contained.
/// Across filesystems it falls back to copying into a sibling staging folder
/// before publishing the destination atomically. If the destination already
/// exists, the old directory is left untouched.
pub fn migrate_legacy_webview_data(paths: &AppPaths) -> Result<Option<PathBuf>> {
    migrate_legacy_webview_data_impl(paths, false)
}

fn migrate_legacy_webview_data_impl(paths: &AppPaths, force_copy: bool) -> Result<Option<PathBuf>> {
    let Some(legacy) = paths.legacy_webview_data_dir.as_ref() else {
        return Ok(None);
    };
    let destination = paths.webview_data_dir();
    if !legacy.is_dir() || destination.exists() {
        return Ok(None);
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if !force_copy && fs::rename(legacy, &destination).is_ok() {
        return Ok(Some(destination));
    }

    // A rename can fail with EXDEV when the configured data directory lives on
    // another volume. Copy into a sibling first so a failed copy never creates
    // a partial `webview` directory that makes the next boot skip migration and
    // later housekeeping remove the untouched legacy profile.
    let parent = destination.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "webview path has no parent",
        )
    })?;
    let staging = parent.join(format!(
        ".webview-migrating-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    if let Err(error) = copy_tree(legacy, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&staging, &destination) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    let _ = fs::remove_dir_all(legacy);
    Ok(Some(destination))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;

    fn make_project(root: &Path) -> PathBuf {
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src").join("cli.py"), "").unwrap();
        fs::canonicalize(root).unwrap()
    }

    fn env_in(tmp: &Path) -> PathEnv {
        PathEnv {
            home: Some(tmp.join("home")),
            cwd: Some(tmp.to_path_buf()),
            ..PathEnv::default()
        }
    }

    #[test]
    fn workspace_dir_sits_under_the_project_root() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let env = env_in(tmp.path());
        assert_eq!(
            env.resolve_workspace_dir(Some(&project)),
            project.join(".probeX")
        );
    }

    #[test]
    fn project_root_is_discovered_by_walking_up() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let nested = project.join("app").join("vscode-extension");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            env_in(tmp.path()).resolve_project_root(Some(&nested)),
            Some(project)
        );
    }

    #[test]
    fn env_override_wins() {
        let tmp = test_dir();
        let override_dir = tmp.path().join("elsewhere");
        let env = PathEnv {
            workspace_override: Some(override_dir.to_string_lossy().into_owned()),
            ..env_in(tmp.path())
        };
        let project = make_project(&tmp.path().join("proj"));
        assert_eq!(env.resolve_workspace_dir(Some(&project)), override_dir);
    }

    #[test]
    fn falls_back_to_the_global_dir_without_a_project_root() {
        let tmp = test_dir();
        let env = env_in(tmp.path());
        assert_eq!(env.resolve_project_root(None), None);
        assert_eq!(
            env.resolve_workspace_dir(None),
            env.resolve_global_workspace_dir()
        );
        assert_eq!(
            env.resolve_output_dir(None),
            env.resolve_global_workspace_dir().join("output")
        );
    }

    #[test]
    fn subdirectory_helpers_share_one_root() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let workspace = env_in(tmp.path()).resolve_workspace_dir(Some(&project));
        assert_eq!(
            resolve_quick_command_file(&workspace),
            workspace.join("commands").join("quick-at.md")
        );
        assert_eq!(
            resolve_error_codes_file(&workspace),
            workspace.join("knowledge").join("error-codes.md")
        );
        assert_eq!(
            resolve_skills_dir(&workspace),
            workspace.join("knowledge").join("skills")
        );
        assert_eq!(resolve_tools_dir(&workspace), workspace.join("tools"));
    }

    #[test]
    fn corpus_roots_are_layered_with_builtin_last() {
        let workspace = PathBuf::from("/w");
        let builtin = PathBuf::from("/builtin/knowledge");
        let roots = knowledge_corpus_roots(&workspace, Some(&builtin));
        assert_eq!(
            roots,
            vec![
                workspace.join("knowledge"),
                workspace.join("commands"),
                builtin.clone()
            ]
        );
        assert_eq!(
            tool_manifest_roots(&workspace, Some(Path::new("/builtin/tools"))),
            vec![workspace.join("tools"), PathBuf::from("/builtin/tools")]
        );
        assert_eq!(knowledge_corpus_roots(&workspace, None).len(), 2);
    }

    #[test]
    fn resolve_corpus_file_prefers_the_workspace_copy() {
        let tmp = test_dir();
        let workspace = tmp.path().join("ws");
        let builtin = tmp.path().join("builtin");
        fs::create_dir_all(workspace.join("knowledge")).unwrap();
        fs::create_dir_all(&builtin).unwrap();
        fs::write(builtin.join(DEFAULT_ERROR_CODES_FILE), "builtin").unwrap();
        let rel = Path::new(DEFAULT_ERROR_CODES_FILE);
        assert_eq!(
            resolve_corpus_file(rel, &workspace, Some(&builtin)),
            Some(builtin.join(DEFAULT_ERROR_CODES_FILE))
        );
        fs::write(
            workspace.join("knowledge").join(DEFAULT_ERROR_CODES_FILE),
            "# mine\n",
        )
        .unwrap();
        assert_eq!(
            resolve_corpus_file(rel, &workspace, Some(&builtin)),
            Some(workspace.join("knowledge").join(DEFAULT_ERROR_CODES_FILE))
        );
        assert_eq!(
            resolve_corpus_file(Path::new("nope.md"), &workspace, Some(&builtin)),
            None
        );
    }

    #[test]
    fn output_dir_sits_beside_the_workspace_and_follows_override() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let env = env_in(tmp.path());
        let output = env.resolve_output_dir(Some(&project));
        assert_eq!(output, project.join("output"));
        assert_eq!(resolve_logs_dir(&output), output.join("logs"));
        assert_eq!(resolve_sessions_dir(&output), output.join("sessions"));
        assert_eq!(resolve_captures_dir(&output), output.join("captures"));
        assert_eq!(resolve_backups_dir(&output), output.join("backups"));
        assert_eq!(resolve_reports_dir(&output), output.join("reports"));

        let over = tmp.path().join("elsewhere");
        let env = PathEnv {
            output_override: Some(over.to_string_lossy().into_owned()),
            ..env
        };
        assert_eq!(env.resolve_output_dir(Some(&project)), over);
    }

    #[test]
    fn ensure_layout_creates_directories() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let env = env_in(tmp.path());
        let workspace = env.ensure_workspace_layout(Some(&project)).unwrap();
        let output = env.resolve_output_dir(Some(&project));
        for name in ["commands", "knowledge", "tools"] {
            assert!(workspace.join(name).is_dir());
        }
        for name in OUTPUT_DIR_NAMES {
            assert!(output.join(name).is_dir());
        }
    }

    #[test]
    fn ensure_layout_moves_runtime_dirs_out_of_the_workspace() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let env = env_in(tmp.path());
        let workspace = env.resolve_workspace_dir(Some(&project));
        fs::create_dir_all(workspace.join("logs")).unwrap();
        fs::write(workspace.join("logs").join("session_1.log"), "boot\n").unwrap();
        env.ensure_workspace_layout(Some(&project)).unwrap();
        let output = env.resolve_output_dir(Some(&project));
        assert_eq!(
            fs::read_to_string(output.join("logs").join("session_1.log")).unwrap(),
            "boot\n"
        );
        assert!(workspace.join("logs").join("session_1.log").is_file());
    }

    #[test]
    fn ensure_layout_migrates_files_from_the_project_root() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        fs::write(project.join("quick-at.md"), "csq=AT+CSQ\n").unwrap();
        fs::write(project.join("error-codes.md"), "| 1 | No connection |\n").unwrap();
        fs::create_dir_all(project.join("skills").join("sdk")).unwrap();
        fs::write(
            project.join("skills").join("sdk").join("api.md"),
            "# data_Open\n",
        )
        .unwrap();
        let workspace = env_in(tmp.path())
            .ensure_workspace_layout(Some(&project))
            .unwrap();
        assert_eq!(
            fs::read_to_string(workspace.join("commands").join("quick-at.md")).unwrap(),
            "csq=AT+CSQ\n"
        );
        assert!(workspace.join("knowledge").join("error-codes.md").is_file());
        assert!(workspace
            .join("knowledge")
            .join("skills")
            .join("sdk")
            .join("api.md")
            .is_file());
        assert!(project.join("quick-at.md").is_file());
    }

    #[test]
    fn ensure_layout_never_overwrites_an_existing_workspace() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        fs::write(project.join("quick-at.md"), "old=AT+OLD\n").unwrap();
        let env = env_in(tmp.path());
        let workspace = env.resolve_workspace_dir(Some(&project));
        fs::create_dir_all(workspace.join("commands")).unwrap();
        fs::write(
            workspace.join("commands").join("quick-at.md"),
            "current=AT+CURRENT\n",
        )
        .unwrap();
        env.ensure_workspace_layout(Some(&project)).unwrap();
        assert_eq!(
            fs::read_to_string(workspace.join("commands").join("quick-at.md")).unwrap(),
            "current=AT+CURRENT\n"
        );
    }

    #[test]
    fn ensure_layout_migrates_a_flat_workspace_file() {
        let tmp = test_dir();
        let project = make_project(&tmp.path().join("proj"));
        let env = env_in(tmp.path());
        let workspace = env.resolve_workspace_dir(Some(&project));
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("quick-at.md"), "csq=AT+CSQ\n").unwrap();
        env.ensure_workspace_layout(Some(&project)).unwrap();
        assert_eq!(
            fs::read_to_string(workspace.join("commands").join("quick-at.md")).unwrap(),
            "csq=AT+CSQ\n"
        );
    }

    #[test]
    fn ensure_layout_migrates_the_renamed_per_user_workspace() {
        let tmp = test_dir();
        let home = tmp.path().join("home");
        let legacy = home.join(LEGACY_GLOBAL_WORKSPACE_DIR_NAMES[0]);
        fs::create_dir_all(legacy.join("commands")).unwrap();
        fs::write(legacy.join("commands").join("mine.md"), "csq=AT+CSQ\n").unwrap();
        fs::write(legacy.join("quick-at.txt"), "flat=AT+FLAT\n").unwrap();
        let project = make_project(&tmp.path().join("proj"));
        let workspace = env_in(tmp.path())
            .ensure_workspace_layout(Some(&project))
            .unwrap();
        assert_eq!(
            fs::read_to_string(workspace.join("commands").join("mine.md")).unwrap(),
            "csq=AT+CSQ\n"
        );
        assert_eq!(
            fs::read_to_string(workspace.join("commands").join("quick-at.md")).unwrap(),
            "flat=AT+FLAT\n"
        );
        assert!(legacy.join("quick-at.txt").is_file());
    }

    #[test]
    fn default_user_data_dir_per_platform() {
        let linux = PathEnv {
            home: Some(PathBuf::from("/home/u")),
            ..PathEnv::default()
        };
        assert_eq!(
            linux.default_user_data_dir(),
            PathBuf::from("/home/u/.probeX")
        );
        let windows = PathEnv {
            home: Some(PathBuf::from("C:/Users/u")),
            local_app_data: Some(PathBuf::from("C:/Users/u/AppData/Local")),
            windows: true,
            ..PathEnv::default()
        };
        assert_eq!(
            windows.default_user_data_dir(),
            PathBuf::from("C:/Users/u/AppData/Local").join("probeX")
        );
    }

    #[test]
    fn data_dir_env_override_and_portable_mode() {
        let tmp = test_dir();
        let exe_dir = tmp.path().join("app");
        fs::create_dir_all(&exe_dir).unwrap();
        let base = PathEnv {
            exe_path: Some(exe_dir.join("probex.exe")),
            ..env_in(tmp.path())
        };

        let paths = AppPaths::resolve_with(&base);
        assert!(!paths.portable);
        assert_eq!(paths.user_data_dir, tmp.path().join("home").join(".probeX"));

        fs::write(exe_dir.join(PORTABLE_MARKER), "").unwrap();
        let paths = AppPaths::resolve_with(&base);
        assert!(paths.portable);
        assert_eq!(paths.user_data_dir, exe_dir.join("data"));
        assert_eq!(paths.workspace_dir, exe_dir.join("data"));
        assert_eq!(paths.output_dir, exe_dir.join("data").join("output"));
        assert_eq!(
            paths.capture_dir,
            exe_dir.join("data").join("output").join("captures")
        );

        let env = PathEnv {
            data_override: Some(tmp.path().join("custom").to_string_lossy().into_owned()),
            ..base
        };
        let paths = AppPaths::resolve_with(&env);
        assert!(!paths.portable);
        assert_eq!(paths.user_data_dir, tmp.path().join("custom"));
    }

    #[test]
    fn legacy_electron_dirs_per_platform() {
        let linux = PathEnv {
            home: Some(PathBuf::from("/home/u")),
            ..PathEnv::default()
        };
        assert_eq!(
            linux.legacy_electron_user_data_dirs(),
            vec![
                PathBuf::from("/home/u/.config/probeX"),
                PathBuf::from("/home/u/.config/probex")
            ]
        );
        let windows = PathEnv {
            app_data: Some(PathBuf::from("C:/Users/u/AppData/Roaming")),
            windows: true,
            ..PathEnv::default()
        };
        assert_eq!(
            windows.legacy_electron_user_data_dirs(),
            vec![PathBuf::from("C:/Users/u/AppData/Roaming").join("probeX")]
        );
    }

    #[test]
    fn migrates_legacy_user_data_once_without_overwriting() {
        let tmp = test_dir();
        let legacy_a = tmp.path().join("cfg").join("probeX");
        let legacy_b = tmp.path().join("cfg").join("probex");
        fs::create_dir_all(&legacy_a).unwrap();
        fs::create_dir_all(&legacy_b).unwrap();
        fs::write(legacy_a.join("desktop-profile.json"), "{\"a\":1}").unwrap();
        fs::write(legacy_b.join("desktop-profile.json"), "{\"b\":1}").unwrap();
        fs::write(legacy_b.join("api-token"), "tok\n").unwrap();
        let data = tmp.path().join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("recent-sessions.json"), "[]").unwrap();

        let mut paths =
            AppPaths::from_dirs(data.clone(), tmp.path().join("ws"), tmp.path().join("out"));
        paths.legacy_user_data_dirs = vec![legacy_a, legacy_b];
        let copied = migrate_legacy_user_data(&paths).unwrap();
        assert_eq!(
            copied,
            vec![data.join("desktop-profile.json"), data.join("api-token")]
        );
        assert_eq!(
            fs::read_to_string(data.join("desktop-profile.json")).unwrap(),
            "{\"a\":1}"
        );
        assert_eq!(
            fs::read_to_string(data.join("recent-sessions.json")).unwrap(),
            "[]"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(data.join("api-token"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        fs::remove_file(data.join("desktop-profile.json")).unwrap();
        assert!(migrate_legacy_user_data(&paths).unwrap().is_empty());
        assert!(!data.join("desktop-profile.json").exists());
    }

    #[test]
    fn webview_data_lives_under_user_data_for_portable_and_installed_builds() {
        let tmp = test_dir();
        let exe_dir = tmp.path().join("app");
        fs::create_dir_all(&exe_dir).unwrap();
        let env = PathEnv {
            exe_path: Some(exe_dir.join("ProbeTerm.exe")),
            windows: true,
            local_app_data: Some(tmp.path().join("local")),
            local_data_dir: Some(tmp.path().join("local")),
            ..env_in(tmp.path())
        };

        let installed = AppPaths::resolve_with(&env);
        assert_eq!(
            installed.webview_data_dir(),
            tmp.path().join("local").join("probeX").join("webview")
        );
        assert_eq!(
            installed.legacy_webview_data_dir,
            Some(tmp.path().join("local").join(TAURI_APP_IDENTIFIER))
        );

        fs::write(exe_dir.join(PORTABLE_MARKER), "").unwrap();
        let portable = AppPaths::resolve_with(&env);
        assert_eq!(
            portable.webview_data_dir(),
            exe_dir.join("data").join("webview")
        );
        assert_eq!(portable.legacy_webview_data_dir, None);
    }

    #[test]
    fn legacy_webview_profile_is_renamed_once() {
        let tmp = test_dir();
        let data = tmp.path().join("data");
        let legacy = tmp.path().join("com.saikia.probex");
        fs::create_dir_all(legacy.join("EBWebView").join("Default")).unwrap();
        fs::write(
            legacy.join("EBWebView").join("Default").join("Preferences"),
            "{}",
        )
        .unwrap();

        let mut paths = AppPaths::from_dirs(
            data.clone(),
            tmp.path().join("workspace"),
            tmp.path().join("output"),
        );
        paths.legacy_webview_data_dir = Some(legacy.clone());

        let moved = migrate_legacy_webview_data(&paths).unwrap();
        assert_eq!(moved, Some(data.join("webview")));
        assert!(!legacy.exists());
        assert!(data
            .join("webview")
            .join("EBWebView")
            .join("Default")
            .join("Preferences")
            .is_file());
        assert_eq!(migrate_legacy_webview_data(&paths).unwrap(), None);
    }

    #[test]
    fn legacy_webview_profile_falls_back_to_copy_across_volumes() {
        let tmp = test_dir();
        let data = tmp.path().join("data");
        let legacy = tmp.path().join("com.saikia.probex");
        fs::create_dir_all(legacy.join("EBWebView").join("Default").join("Cache")).unwrap();
        fs::write(
            legacy
                .join("EBWebView")
                .join("Default")
                .join("Cache")
                .join("blob"),
            b"profile bytes",
        )
        .unwrap();

        let mut paths = AppPaths::from_dirs(
            data.clone(),
            tmp.path().join("workspace"),
            tmp.path().join("output"),
        );
        paths.legacy_webview_data_dir = Some(legacy.clone());

        let moved = migrate_legacy_webview_data_impl(&paths, true).unwrap();
        assert_eq!(moved, Some(data.join("webview")));
        assert!(!legacy.exists());
        assert_eq!(
            fs::read(
                data.join("webview")
                    .join("EBWebView")
                    .join("Default")
                    .join("Cache")
                    .join("blob")
            )
            .unwrap(),
            b"profile bytes"
        );
        let siblings: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".webview-migrating-")
            })
            .collect();
        assert!(
            siblings.is_empty(),
            "staging directory must not be left behind"
        );
    }
}
