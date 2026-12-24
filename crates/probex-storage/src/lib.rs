//! probeX storage: workspace/user-data paths, the desktop profile, recent
//! sessions, the API token, capture bundles, the audit log and session logs.
//!
//! Ported from `src/workspace_paths.py`, `src/settings.py`,
//! `src/capture_store.py`, `src/provenance.py`, `src/logging_utils.py` and the
//! persistence helpers of `app/desktop/app-server.js`. On-disk formats are kept
//! compatible so files written by the Python/Electron app load unchanged.

// `ProbeXError` is the shared cross-boundary error type owned by probex-domain.
#![allow(clippy::result_large_err)]

pub mod ai_chat;
pub mod audit;
pub mod capture;
pub mod fsutil;
pub mod js;
pub mod logging_utils;
pub mod maintenance;
pub mod paths;
pub mod profile;
pub mod provenance;
pub mod recent;
pub mod settings;
pub mod token;
pub mod work_memory;

pub use audit::AuditLog;
pub use capture::{Capture, CaptureStore, CaptureWriter, RawLine};
pub use maintenance::{
    prune_webview_cache, run_housekeeping, storage_report, MaintenancePolicy, MaintenanceReport,
    StorageCategory, StorageReport,
};
pub use paths::{migrate_legacy_user_data, migrate_legacy_webview_data, AppPaths, PathEnv};
pub use provenance::{CaptureSource, DecodeStats, Gap, Provenance};
pub use work_memory::{
    BoardFingerprint, BoardProfile, BoardRequest, InputRecord, LifecycleRecord, OutputRecord,
    SearchQuery, WorkMemory, WorkMemoryEvent,
};

#[cfg(test)]
pub(crate) mod test_support {
    /// A scratch dir under the workspace `target/`, never the system temp dir.
    pub fn test_dir() -> tempfile::TempDir {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("probex-storage-tests");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new()
            .prefix("t")
            .tempdir_in(base)
            .unwrap()
    }
}
