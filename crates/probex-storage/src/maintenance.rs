//! Runtime storage housekeeping and usage reporting.
//!
//! The desktop app writes a mixture of durable user data (profile, tokens,
//! downloads, exports, knowledge) and disposable runtime artifacts (logs,
//! captures, recordings, config backups, drag staging). Durable data is never
//! deleted here. Runtime artifacts are bounded by an age and a total-size cap
//! so a long-running machine does not accumulate an unbounded pile of old
//! captures and temporary files.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::paths::{
    AppPaths, BACKUPS_DIR_NAME, CAPTURES_DIR_NAME, COMMANDS_DIR_NAME, EXPORTS_DIR_NAME,
    KNOWLEDGE_DIR_NAME, LOGS_DIR_NAME, REPORTS_DIR_NAME, SESSIONS_DIR_NAME, TOOLS_DIR_NAME,
};

pub const DEFAULT_RETENTION_DAYS: u32 = 30;
/// Ceiling for disposable runtime artifacts (logs, sessions, reports, captures
/// and recordings). Configuration backups are rotated separately.
pub const DEFAULT_RUNTIME_MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_BACKUP_FILES: usize = 10;
pub const DEFAULT_TEMP_MAX_AGE_HOURS: u64 = 24;
pub const DEFAULT_WEBVIEW_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const LEGACY_STAGING_PREFIX: &str = "probex-staging-";
const MODELS_DIR_NAME: &str = "models";
const GGUF_DIR_NAME: &str = "gguf";
const WORK_MEMORY_DIR_NAME: &str = "work-memory";
const AUDIT_DIR_NAME: &str = "audit";
const MCP_DIR_NAME: &str = "mcp";
const WEBVIEW_CACHE_DIRS: &[&str] = &[
    "Cache",
    "CacheStorage",
    "WebKitCache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GrShaderCache",
    "ShaderCache",
];

/// Policy used by the startup housekeeping pass and the Settings page.
#[derive(Debug, Clone)]
pub struct MaintenancePolicy {
    /// Delete runtime artifacts whose newest file is older than this many days.
    /// Zero disables age-based pruning; the size cap still applies.
    pub retention_days: u32,
    /// Bound the size of disposable runtime artifacts. Zero disables the cap.
    pub runtime_max_bytes: u64,
    /// Keep at most this many configuration-import backups per backup folder.
    pub backup_files: usize,
    /// Remove temp/staging entries older than this duration.
    pub temp_max_age: Duration,
    /// Legacy OS temp directory, checked for abandoned `probex-staging-*`
    /// folders from older builds or crashes. Tests can set `None`.
    pub legacy_temp_root: Option<PathBuf>,
}

impl Default for MaintenancePolicy {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_RETENTION_DAYS,
            runtime_max_bytes: DEFAULT_RUNTIME_MAX_BYTES,
            backup_files: DEFAULT_BACKUP_FILES,
            temp_max_age: Duration::from_secs(DEFAULT_TEMP_MAX_AGE_HOURS * 3600),
            legacy_temp_root: Some(std::env::temp_dir()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategory {
    pub key: String,
    pub bytes: u64,
    pub files: u64,
    pub auto_managed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub total_bytes: u64,
    pub managed_bytes: u64,
    pub categories: Vec<StorageCategory>,
    pub retention_days: u32,
    pub runtime_max_bytes: u64,
    pub backup_files: usize,
    pub temp_max_age_hours: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceReport {
    pub removed_entries: u64,
    pub reclaimed_bytes: u64,
    pub storage: StorageReport,
}

#[derive(Debug, Clone)]
struct ManagedEntry {
    path: PathBuf,
    group: &'static str,
    bytes: u64,
    modified: Option<SystemTime>,
}

impl ManagedEntry {
    fn is_protected(&self, protected: &[PathBuf]) -> bool {
        path_is_protected(&self.path, protected)
    }
}

/// Count app data and produced artifacts by category. This is the data source
/// for the Settings storage summary; it never deletes anything.
pub fn storage_report(paths: &AppPaths) -> StorageReport {
    build_storage_report(paths, &MaintenancePolicy::default())
}

fn build_storage_report(paths: &AppPaths, policy: &MaintenancePolicy) -> StorageReport {
    let user = &paths.user_data_dir;
    let output = &paths.output_dir;

    let mut config = top_level_files(user);
    config.add_path(&user.join(AUDIT_DIR_NAME));
    config.add_path(&user.join(MCP_DIR_NAME));
    let backups =
        stats_for_unique_paths(&[user.join(BACKUPS_DIR_NAME), output.join(BACKUPS_DIR_NAME)]);
    let captures =
        stats_for_unique_paths(&[user.join(CAPTURES_DIR_NAME), output.join(CAPTURES_DIR_NAME)]);

    let mut categories = vec![
        category("config", config, false),
        category("webview", Stats::of(&paths.webview_data_dir()), false),
        category(
            "workMemory",
            Stats::of(&user.join(WORK_MEMORY_DIR_NAME)),
            false,
        ),
        category("models", Stats::of(&user.join(MODELS_DIR_NAME)), false),
        category(
            "knowledge",
            Stats::of(&user.join(KNOWLEDGE_DIR_NAME)),
            false,
        ),
        category("tools", Stats::of(&user.join(TOOLS_DIR_NAME)), false),
        category("commands", Stats::of(&user.join(COMMANDS_DIR_NAME)), false),
        category("backups", backups, true),
        category("captures", captures, true),
        category("exports", Stats::of(&user.join(EXPORTS_DIR_NAME)), false),
        category("logs", Stats::of(&output.join(LOGS_DIR_NAME)), true),
        category("sessions", Stats::of(&output.join(SESSIONS_DIR_NAME)), true),
        category("reports", Stats::of(&output.join(REPORTS_DIR_NAME)), true),
        category("temporary", Stats::of(&paths.temp_dir()), true),
    ];
    if let Some(legacy) = &paths.legacy_webview_data_dir {
        categories.push(category("legacyWebview", Stats::of(legacy), false));
    }

    let total_bytes = categories.iter().map(|c| c.bytes).sum();
    let managed_bytes = categories
        .iter()
        .filter(|c| c.auto_managed)
        .map(|c| c.bytes)
        .sum();
    StorageReport {
        total_bytes,
        managed_bytes,
        categories,
        retention_days: policy.retention_days,
        runtime_max_bytes: policy.runtime_max_bytes,
        backup_files: policy.backup_files,
        temp_max_age_hours: policy.temp_max_age.as_secs() / 3600,
    }
}

/// Apply retention, size caps, backup rotation and temporary-file cleanup.
/// `protected` contains paths that must not be removed (active captures and
/// recordings). Durable user data (exports, downloads, knowledge, profile,
/// tokens and Work Memory) is never touched here.
pub fn run_housekeeping(
    paths: &AppPaths,
    policy: &MaintenancePolicy,
    protected: &[PathBuf],
) -> MaintenanceReport {
    let now = SystemTime::now();
    let temp_cutoff = now.checked_sub(policy.temp_max_age);
    let retention_cutoff = (policy.retention_days > 0)
        .then(|| now.checked_sub(Duration::from_secs(policy.retention_days as u64 * 86_400)))
        .flatten();

    let mut removed_entries = 0u64;
    let mut reclaimed_bytes = 0u64;
    let mut remove = |path: &Path, bytes: u64| -> bool {
        if remove_entry(path) {
            removed_entries += 1;
            reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
            true
        } else {
            false
        }
    };

    if let Some(cutoff) = temp_cutoff {
        cleanup_children_older_than(&paths.temp_dir(), cutoff, protected, &mut remove);
        if let Some(root) = &policy.legacy_temp_root {
            cleanup_legacy_staging(root, cutoff, protected, &mut remove);
        }
        cleanup_partial_downloads(
            &paths
                .user_data_dir
                .join(MODELS_DIR_NAME)
                .join(GGUF_DIR_NAME),
            cutoff,
            protected,
            &mut remove,
        );
    }

    let backup_dirs = [
        paths.user_data_dir.join(BACKUPS_DIR_NAME),
        paths.output_dir.join(BACKUPS_DIR_NAME),
    ];
    let mut seen_backups = HashSet::new();
    for dir in backup_dirs {
        if !seen_backups.insert(dir.clone()) {
            continue;
        }
        prune_backups(&dir, policy.backup_files, protected, &mut remove);
    }

    // Once the pinned WebView profile exists, the old identifier-based profile
    // is obsolete. Boot migrates it first when needed; this catches the case
    // where both exist and the old copy would otherwise linger forever.
    if let Some(legacy) = &paths.legacy_webview_data_dir {
        if paths.webview_data_dir().is_dir()
            && legacy.is_dir()
            && !path_is_protected(legacy, protected)
        {
            let (bytes, _files, _modified) = path_stats(legacy);
            remove(legacy, bytes);
        }
    }

    if let Some(cutoff) = retention_cutoff {
        for entry in collect_runtime_entries(paths) {
            if entry.is_protected(protected) {
                continue;
            }
            if entry.modified.is_some_and(|mtime| mtime < cutoff) {
                remove(&entry.path, entry.bytes);
            }
        }
    }

    if policy.runtime_max_bytes > 0 {
        enforce_runtime_budget(paths, policy.runtime_max_bytes, protected, &mut remove);
    }

    MaintenanceReport {
        removed_entries,
        reclaimed_bytes,
        storage: build_storage_report(paths, policy),
    }
}

/// Trim WebView's disposable cache folders when the browser profile grows past
/// a soft ceiling. This runs only before the webview starts (it is called from
/// core boot, before the Tauri window is created), so no cache file is locked.
/// Chromium's `Local Storage` and `IndexedDB` folders are intentionally left
/// intact: the workspace-recovery snapshot and UI preferences live there.
pub fn prune_webview_cache(paths: &AppPaths, max_bytes: u64) -> (u64, u64) {
    let root = paths.webview_data_dir();
    let (total, _files, _modified) = path_stats(&root);
    if total <= max_bytes {
        return (0, 0);
    }

    let mut cache_dirs = Vec::new();
    collect_dirs_named(&root, WEBVIEW_CACHE_DIRS, &mut cache_dirs);
    // Remove parent cache directories first so nested matches are not counted
    // twice after the parent has already been deleted.
    cache_dirs.sort_by_key(|path| path.components().count());
    let mut removed_entries = 0u64;
    let mut reclaimed_bytes = 0u64;
    let mut removed_roots = Vec::<PathBuf>::new();
    for dir in cache_dirs {
        if removed_roots.iter().any(|parent| dir.starts_with(parent)) {
            continue;
        }
        let (bytes, _files, _modified) = path_stats(&dir);
        if remove_entry(&dir) {
            removed_entries += 1;
            reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
            removed_roots.push(dir);
        }
    }
    (removed_entries, reclaimed_bytes)
}

fn collect_dirs_named(root: &Path, names: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        if names.iter().any(|candidate| name == *candidate) {
            out.push(path);
        } else {
            collect_dirs_named(&path, names, out);
        }
    }
}

fn category(key: &str, stats: Stats, auto_managed: bool) -> StorageCategory {
    StorageCategory {
        key: key.to_string(),
        bytes: stats.bytes,
        files: stats.files,
        auto_managed,
    }
}

#[derive(Default, Clone, Copy)]
struct Stats {
    bytes: u64,
    files: u64,
}

impl Stats {
    fn of(path: &Path) -> Self {
        let (bytes, files, _) = path_stats(path);
        Self { bytes, files }
    }

    fn add_path(&mut self, path: &Path) {
        let stats = Self::of(path);
        self.bytes = self.bytes.saturating_add(stats.bytes);
        self.files = self.files.saturating_add(stats.files);
    }
}

fn top_level_files(dir: &Path) -> Stats {
    let mut stats = Stats::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return stats;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() || kind.is_symlink() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            stats.bytes = stats.bytes.saturating_add(meta.len());
            stats.files = stats.files.saturating_add(1);
        }
    }
    stats
}

fn stats_for_unique_paths(paths: &[PathBuf]) -> Stats {
    let mut stats = Stats::default();
    let mut seen = HashSet::new();
    for path in paths {
        if seen.insert(path) {
            stats.add_path(path);
        }
    }
    stats
}

fn path_stats(path: &Path) -> (u64, u64, Option<SystemTime>) {
    fn latest(left: Option<SystemTime>, right: Option<SystemTime>) -> Option<SystemTime> {
        match (left, right) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn visit(path: &Path) -> (u64, u64, Option<SystemTime>) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return (0, 0, None);
        };
        if meta.file_type().is_symlink() {
            return (0, 0, None);
        }
        if meta.is_file() {
            return (meta.len(), 1, meta.modified().ok());
        }
        if !meta.is_dir() {
            return (0, 0, meta.modified().ok());
        }

        let mut bytes = 0u64;
        let mut files = 0u64;
        let mut modified = None;
        let Ok(entries) = fs::read_dir(path) else {
            return (0, 0, meta.modified().ok());
        };
        for entry in entries.flatten() {
            let (child_bytes, child_files, child_modified) = visit(&entry.path());
            bytes = bytes.saturating_add(child_bytes);
            files = files.saturating_add(child_files);
            modified = latest(modified, child_modified);
        }
        // A bundle's newest file is its real activity timestamp. Directory
        // mtime is only a fallback for an empty directory.
        if modified.is_none() {
            modified = meta.modified().ok();
        }
        (bytes, files, modified)
    }

    visit(path)
}

fn collect_runtime_entries(paths: &AppPaths) -> Vec<ManagedEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut push_children = |dir: &Path, group: &'static str| {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !seen.insert(path.clone()) {
                continue;
            }
            let (bytes, _files, modified) = path_stats(&path);
            out.push(ManagedEntry {
                path,
                group,
                bytes,
                modified,
            });
        }
    };

    let output = &paths.output_dir;
    push_children(&output.join(LOGS_DIR_NAME), "output-logs");
    push_children(&output.join(SESSIONS_DIR_NAME), "output-sessions");
    push_children(&output.join(REPORTS_DIR_NAME), "output-reports");
    push_children(
        &paths.user_data_dir.join(CAPTURES_DIR_NAME),
        "user-captures",
    );

    let output_captures = output.join(CAPTURES_DIR_NAME);
    if let Ok(entries) = fs::read_dir(&output_captures) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_recordings = entry.file_name() == "recordings"
                && entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_recordings {
                // The `recordings` folder is a container; its children are the
                // actual recording bundles that should be aged or budgeted.
                if let Ok(children) = fs::read_dir(&path) {
                    for child in children.flatten() {
                        let child_path = child.path();
                        if !seen.insert(child_path.clone()) {
                            continue;
                        }
                        let (bytes, _files, modified) = path_stats(&child_path);
                        out.push(ManagedEntry {
                            path: child_path,
                            group: "output-captures",
                            bytes,
                            modified,
                        });
                    }
                }
            } else if seen.insert(path.clone()) {
                let (bytes, _files, modified) = path_stats(&path);
                out.push(ManagedEntry {
                    path,
                    group: "output-captures",
                    bytes,
                    modified,
                });
            }
        }
    }

    out
}

fn cleanup_children_older_than(
    dir: &Path,
    cutoff: SystemTime,
    protected: &[PathBuf],
    remove: &mut impl FnMut(&Path, u64) -> bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path_is_protected(&path, protected) {
            continue;
        }
        let (bytes, _files, modified) = path_stats(&path);
        if modified.is_some_and(|mtime| mtime < cutoff) {
            remove(&path, bytes);
        }
    }
}

fn cleanup_legacy_staging(
    temp_root: &Path,
    cutoff: SystemTime,
    protected: &[PathBuf],
    remove: &mut impl FnMut(&Path, u64) -> bool,
) {
    let Ok(entries) = fs::read_dir(temp_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(LEGACY_STAGING_PREFIX) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let path = entry.path();
        if path_is_protected(&path, protected) {
            continue;
        }
        let (bytes, _files, modified) = path_stats(&path);
        if modified.is_some_and(|mtime| mtime < cutoff) {
            remove(&path, bytes);
        }
    }
}

fn cleanup_partial_downloads(
    dir: &Path,
    cutoff: SystemTime,
    protected: &[PathBuf],
    remove: &mut impl FnMut(&Path, u64) -> bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.contains(".gguf.part-") {
            continue;
        }
        let path = entry.path();
        if path_is_protected(&path, protected) {
            continue;
        }
        let (bytes, _files, modified) = path_stats(&path);
        if modified.is_some_and(|mtime| mtime < cutoff) {
            remove(&path, bytes);
        }
    }
}

fn prune_backups(
    dir: &Path,
    keep: usize,
    protected: &[PathBuf],
    remove: &mut impl FnMut(&Path, u64) -> bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, Option<SystemTime>)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((path, meta.len(), meta.modified().ok()))
        })
        .collect();
    files.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
    for (index, (path, bytes, _)) in files.into_iter().enumerate() {
        if index < keep || path_is_protected(&path, protected) {
            continue;
        }
        remove(&path, bytes);
    }
}

fn enforce_runtime_budget(
    paths: &AppPaths,
    max_bytes: u64,
    protected: &[PathBuf],
    remove: &mut impl FnMut(&Path, u64) -> bool,
) {
    let mut entries: Vec<ManagedEntry> = collect_runtime_entries(paths)
        .into_iter()
        .filter(|entry| !entry.is_protected(protected))
        .collect();
    let mut total: u64 = entries.iter().map(|entry| entry.bytes).sum();
    if total <= max_bytes {
        return;
    }

    // Keep the newest item in every runtime collection even when it alone
    // exceeds the budget. A single active/latest capture should never be
    // silently discarded just because the user has not had time to export it.
    let mut newest: HashMap<&'static str, (PathBuf, Option<SystemTime>)> = HashMap::new();
    for entry in &entries {
        let replace = match newest.get(entry.group) {
            None => true,
            Some((_, current)) => entry.modified > *current,
        };
        if replace {
            newest.insert(entry.group, (entry.path.clone(), entry.modified));
        }
    }
    let keep: HashSet<PathBuf> = newest.into_values().map(|(path, _)| path).collect();

    entries.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    for entry in entries {
        if total <= max_bytes {
            break;
        }
        if keep.contains(&entry.path) || entry.modified.is_none() {
            continue;
        }
        if remove(&entry.path, entry.bytes) {
            total = total.saturating_sub(entry.bytes);
        }
    }
}

fn path_is_protected(path: &Path, protected: &[PathBuf]) -> bool {
    protected.iter().any(|candidate| {
        candidate == path || path.starts_with(candidate) || candidate.starts_with(path)
    })
}

fn remove_entry(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return fs::remove_file(path).is_ok() || fs::remove_dir(path).is_ok();
    }
    if meta.is_dir() {
        fs::remove_dir_all(path).is_ok()
    } else {
        fs::remove_file(path).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;

    fn paths_at(root: &Path) -> AppPaths {
        AppPaths::from_dirs(
            root.join("data"),
            root.join("workspace"),
            root.join("output"),
        )
    }

    fn write_at(path: &Path, bytes: &[u8], age: Duration) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
        let modified = SystemTime::now()
            .checked_sub(age)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    fn policy() -> MaintenancePolicy {
        MaintenancePolicy {
            retention_days: 30,
            runtime_max_bytes: 1024 * 1024,
            backup_files: 2,
            temp_max_age: Duration::from_secs(3600),
            legacy_temp_root: None,
        }
    }

    #[test]
    fn report_counts_runtime_and_user_categories() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        write_at(
            &paths.user_data_dir.join("desktop-profile.json"),
            b"{}",
            Duration::ZERO,
        );
        write_at(
            &paths.output_dir.join("logs").join("old.log"),
            b"123456",
            Duration::from_secs(60),
        );
        write_at(
            &paths.user_data_dir.join("exports").join("keep.log"),
            b"1234",
            Duration::ZERO,
        );

        let report = storage_report(&paths);
        assert!(report.total_bytes >= 12);
        assert!(report.managed_bytes >= 6);
        assert!(report
            .categories
            .iter()
            .any(|c| c.key == "logs" && c.bytes == 6));
        assert!(report
            .categories
            .iter()
            .any(|c| c.key == "exports" && c.bytes == 4));
    }

    #[test]
    fn old_runtime_files_are_pruned_but_exports_models_and_knowledge_survive() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        write_at(
            &paths.output_dir.join("logs").join("old.log"),
            b"old log",
            Duration::from_secs(31 * 86_400),
        );
        write_at(
            &paths.output_dir.join("logs").join("new.log"),
            b"new log",
            Duration::ZERO,
        );
        write_at(
            &paths.user_data_dir.join("captures").join("old.txt"),
            b"old capture",
            Duration::from_secs(31 * 86_400),
        );
        write_at(
            &paths.user_data_dir.join("exports").join("old-export.log"),
            b"keep export",
            Duration::from_secs(31 * 86_400),
        );
        write_at(
            &paths
                .user_data_dir
                .join("models")
                .join("gguf")
                .join("old.gguf"),
            b"keep model",
            Duration::from_secs(31 * 86_400),
        );
        write_at(
            &paths.user_data_dir.join("knowledge").join("old.md"),
            b"keep knowledge",
            Duration::from_secs(31 * 86_400),
        );

        let report = run_housekeeping(&paths, &policy(), &[]);
        assert!(report.removed_entries >= 2);
        assert!(!paths.output_dir.join("logs").join("old.log").exists());
        assert!(paths.output_dir.join("logs").join("new.log").is_file());
        assert!(!paths
            .user_data_dir
            .join("captures")
            .join("old.txt")
            .exists());
        assert!(paths
            .user_data_dir
            .join("exports")
            .join("old-export.log")
            .is_file());
        assert!(paths
            .user_data_dir
            .join("models")
            .join("gguf")
            .join("old.gguf")
            .is_file());
        assert!(paths
            .user_data_dir
            .join("knowledge")
            .join("old.md")
            .is_file());
    }

    #[test]
    fn runtime_budget_removes_oldest_and_keeps_newest() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let logs = paths.output_dir.join("logs");
        write_at(&logs.join("a.log"), b"aaaa", Duration::from_secs(3 * 3600));
        write_at(&logs.join("b.log"), b"bbbb", Duration::from_secs(2 * 3600));
        write_at(&logs.join("c.log"), b"cccc", Duration::from_secs(3600));
        let mut p = policy();
        p.retention_days = 0;
        p.runtime_max_bytes = 5;

        let report = run_housekeeping(&paths, &p, &[]);
        assert!(report.reclaimed_bytes >= 8);
        assert!(!logs.join("a.log").exists());
        assert!(!logs.join("b.log").exists());
        assert!(logs.join("c.log").is_file());
    }

    #[test]
    fn backups_temp_and_partial_downloads_are_cleaned() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let backups = paths.user_data_dir.join("backups");
        for (name, age) in [("one.json", 4), ("two.json", 3), ("three.json", 2)] {
            write_at(&backups.join(name), b"{}", Duration::from_secs(age * 60));
        }
        write_at(
            &paths.temp_dir().join("staging-old").join("file.bin"),
            b"tmp",
            Duration::from_secs(2 * 3600),
        );
        let gguf = paths.user_data_dir.join("models").join("gguf");
        write_at(
            &gguf.join("model.gguf.part-1"),
            b"partial",
            Duration::from_secs(2 * 3600),
        );
        write_at(&gguf.join("model.gguf.part-2"), b"partial", Duration::ZERO);

        let report = run_housekeeping(&paths, &policy(), &[]);
        assert!(report.removed_entries >= 3);
        assert!(!backups.join("one.json").exists());
        assert!(backups.join("two.json").is_file());
        assert!(backups.join("three.json").is_file());
        assert!(!paths.temp_dir().join("staging-old").exists());
        assert!(!gguf.join("model.gguf.part-1").exists());
        assert!(gguf.join("model.gguf.part-2").is_file());
    }

    #[test]
    fn active_capture_bundle_is_protected() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let bundle = paths.output_dir.join("captures").join("capture-active");
        write_at(
            &bundle.join("raw.bin"),
            b"active",
            Duration::from_secs(31 * 86_400),
        );
        let report = run_housekeeping(&paths, &policy(), std::slice::from_ref(&bundle));
        assert_eq!(report.removed_entries, 0);
        assert!(bundle.join("raw.bin").is_file());
    }

    #[test]
    fn budget_keeps_the_newest_item_in_each_runtime_collection() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let recordings = paths.output_dir.join("captures").join("recordings");
        let old = recordings.join("old-recording");
        let newest = recordings.join("new-recording");
        write_at(&old.join("raw.bin"), b"1234", Duration::from_secs(4 * 3600));
        write_at(
            &newest.join("raw.bin"),
            b"12345678",
            Duration::from_secs(2 * 3600),
        );
        let session_capture = paths.user_data_dir.join("captures").join("new.txt");
        write_at(&session_capture, b"x", Duration::from_secs(3600));

        let mut p = policy();
        p.retention_days = 0;
        p.runtime_max_bytes = 4;
        let report = run_housekeeping(&paths, &p, &[]);

        assert!(report.reclaimed_bytes >= 4);
        assert!(!old.exists());
        assert!(newest.join("raw.bin").is_file());
        assert!(session_capture.is_file());
    }

    #[test]
    fn oversized_webview_cache_is_pruned_without_touching_local_storage() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let default = paths.webview_data_dir().join("EBWebView").join("Default");
        write_at(
            &default.join("Cache").join("Cache_Data").join("entry"),
            &vec![b'x'; 300],
            Duration::ZERO,
        );
        let local_storage = default.join("Local Storage").join("leveldb");
        write_at(
            &local_storage.join("workspace-recovery"),
            b"keep me",
            Duration::ZERO,
        );

        let (removed, reclaimed) = prune_webview_cache(&paths, 100);
        assert_eq!(removed, 1);
        assert!(reclaimed >= 300);
        assert!(!default.join("Cache").exists());
        assert!(local_storage.join("workspace-recovery").is_file());
    }

    #[test]
    fn linux_webkit_cache_is_pruned_without_touching_local_storage() {
        let tmp = test_dir();
        let paths = paths_at(tmp.path());
        let root = paths.webview_data_dir();
        let cache = root.join("WebKitCache").join("Version 17").join("Blobs");
        write_at(&cache.join("cached-blob"), &vec![b'x'; 300], Duration::ZERO);
        write_at(
            &root.join("CacheStorage").join("entry"),
            b"cache",
            Duration::ZERO,
        );
        let local_storage = root.join("localstorage");
        write_at(
            &local_storage.join("tauri_localhost_0.localstorage"),
            b"keep me",
            Duration::ZERO,
        );

        let (removed, reclaimed) = prune_webview_cache(&paths, 100);
        assert_eq!(removed, 2);
        assert!(reclaimed >= 300);
        assert!(!root.join("WebKitCache").exists());
        assert!(!root.join("CacheStorage").exists());
        assert!(local_storage
            .join("tauri_localhost_0.localstorage")
            .is_file());
    }

    #[test]
    fn obsolete_legacy_webview_profile_is_removed_after_migration() {
        let tmp = test_dir();
        let mut paths = paths_at(tmp.path());
        let current = paths
            .webview_data_dir()
            .join("EBWebView")
            .join("Default")
            .join("Local Storage");
        write_at(
            &current.join("workspace-recovery"),
            b"keep me",
            Duration::ZERO,
        );
        let legacy = tmp.path().join("com.saikia.probex");
        write_at(
            &legacy
                .join("EBWebView")
                .join("Default")
                .join("Cache")
                .join("old"),
            b"old cache",
            Duration::ZERO,
        );
        paths.legacy_webview_data_dir = Some(legacy.clone());

        let report = run_housekeeping(&paths, &policy(), &[]);
        assert!(report.removed_entries >= 1);
        assert!(!legacy.exists());
        assert!(current.join("workspace-recovery").is_file());
    }
}
