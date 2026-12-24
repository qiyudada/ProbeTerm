//! Composition root: resolves directories, migrates legacy data, and wires
//! storage/analysis into the runtime. Desktop, `probex serve` and tests all
//! boot through here, so there is one way the core is assembled.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use probex_domain::ProbeXError;
use probex_runtime::{AuditSink, CaptureBackend, CoreConfig, Hooks, ProbeXService};
use probex_storage::capture::{CaptureOptions, CaptureStore, CaptureWriter, FinishOptions};
use probex_storage::{AppPaths, AuditLog, CaptureSource};
use serde_json::Value;

use crate::{ApiState, OpenPathFn};

pub struct BootOptions {
    /// Directories; `None` resolves from the environment (portable mode,
    /// `PROBEX_DATA_DIR`, project root detection, ...).
    pub paths: Option<AppPaths>,
    pub explicit_token: Option<String>,
    /// Copy profile/recent/token from the Electron build on first start.
    pub migrate_legacy: bool,
    /// Keep a lossless on-disk capture of every session. The desktop keeps
    /// this off: the user-facing Start Capture control is the explicit opt-in,
    /// so merely opening a port does not leave capture bundles behind.
    pub capture_sessions: bool,
    pub open_path: Option<OpenPathFn>,
}

impl BootOptions {
    pub fn desktop() -> Self {
        Self {
            paths: None,
            explicit_token: None,
            migrate_legacy: true,
            capture_sessions: false,
            open_path: None,
        }
    }

    pub fn headless() -> Self {
        Self {
            capture_sessions: true,
            ..Self::desktop()
        }
    }

    /// Everything under one directory; nothing migrated or opened.
    pub fn isolated(root: &std::path::Path, token: &str) -> Self {
        Self {
            paths: Some(AppPaths::from_dirs(
                root.join("data"),
                root.join("workspace"),
                root.join("output"),
            )),
            explicit_token: Some(token.to_string()),
            migrate_legacy: false,
            capture_sessions: true,
            open_path: Some(Arc::new(|_| Ok(()))),
        }
    }
}

/// Adapts the storage crate's streaming capture writer to the runtime's
/// capture queue.
struct StorageCapture {
    writer: Option<CaptureWriter>,
}

impl CaptureBackend for StorageCapture {
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self.writer.as_mut() {
            Some(w) => w.write(bytes).map_err(to_io),
            None => Ok(()),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self.writer.as_mut() {
            Some(w) => w.flush().map_err(to_io),
            None => Ok(()),
        }
    }
    fn finish(mut self: Box<Self>) -> std::io::Result<()> {
        match self.writer.take() {
            Some(w) => w
                .finish(FinishOptions::default())
                .map(|_| ())
                .map_err(to_io),
            None => Ok(()),
        }
    }
}

fn to_io(err: ProbeXError) -> std::io::Error {
    std::io::Error::other(err.message)
}

fn capture_label<'a>(kind: &'a str, meta: &'a Value, session_id: &'a str) -> &'a str {
    ["port", "host", "serial"]
        .iter()
        .find_map(|key| meta.get(*key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .or_else(|| (!session_id.is_empty()).then_some(session_id))
        .unwrap_or(kind)
}

fn capture_id_for(kind: &str, meta: &Value, session_id: &str) -> String {
    format!(
        "{}-{}",
        probex_runtime::recording::file_token(capture_label(kind, meta, session_id)),
        probex_storage::provenance::new_capture_id()
    )
}

fn source_for(kind: &str, meta: &Value) -> CaptureSource {
    let port = meta
        .get("port")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            meta.get("host")
                .and_then(Value::as_str)
                .map(|h| format!("{kind}://{h}"))
        });
    CaptureSource {
        kind: Some("live".into()),
        port,
        baudrate: meta.get("baudrate").and_then(Value::as_i64),
        session_id: meta
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string),
        holder: Some("human".into()),
        ..CaptureSource::default()
    }
}

pub fn boot(options: BootOptions) -> Result<ApiState, ProbeXError> {
    let paths = options.paths.unwrap_or_else(AppPaths::resolve);
    paths.ensure_user_data_dir()?;
    if let Err(err) = probex_storage::migrate_legacy_webview_data(&paths) {
        tracing::warn!("legacy WebView data migration skipped: {}", err.message);
    }
    let (webview_entries, webview_bytes) = probex_storage::prune_webview_cache(
        &paths,
        probex_storage::maintenance::DEFAULT_WEBVIEW_CACHE_MAX_BYTES,
    );
    if webview_entries > 0 {
        tracing::info!(
            "webview cache housekeeping removed {} cache folders and reclaimed {} bytes",
            webview_entries,
            webview_bytes
        );
    }
    let housekeeping = probex_storage::run_housekeeping(
        &paths,
        &probex_storage::MaintenancePolicy::default(),
        &[],
    );
    if housekeeping.removed_entries > 0 {
        tracing::info!(
            "storage housekeeping removed {} entries and reclaimed {} bytes",
            housekeeping.removed_entries,
            housekeeping.reclaimed_bytes
        );
    }
    if options.migrate_legacy {
        if let Err(err) = probex_storage::migrate_legacy_user_data(&paths) {
            tracing::warn!("legacy data migration skipped: {}", err.message);
        }
    }
    let token = probex_storage::token::resolve_api_token(
        options.explicit_token.as_deref(),
        &paths.user_data_dir,
    )?;
    let project_dir = paths
        .project_root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| paths.user_data_dir.clone()));

    let managed_iperf_root = paths.user_data_dir.join("tools");
    probex_iperf::set_managed_iperf_dir(managed_iperf_root.join("iperf3"));
    if let Err(err) = probex_iperf::prepare_managed_cygwin_runtime(&managed_iperf_root) {
        tracing::warn!("managed iperf3 Cygwin configuration skipped: {err}");
    }
    let user_data = paths.user_data_dir.clone();
    let user_data_remove = user_data.clone();
    let audit_log = Arc::new(Mutex::new(AuditLog::new(paths.audit_log_path())));
    let store = Arc::new(CaptureStore::new(paths.capture_dir.clone()));
    let capture_sessions = options.capture_sessions;

    let hooks = Hooks {
        recent_add: Some(Arc::new(move |entry: &Value| {
            if let Err(err) = probex_storage::recent::add_recent_session(&user_data, entry) {
                tracing::warn!("recent session not saved: {}", err.message);
            }
        })),
        recent_remove: Some(Arc::new(move |entry: &Value| {
            let _ = probex_storage::recent::remove_recent_session(&user_data_remove, entry);
        })),
        failure_matcher: Some(Arc::new(|| {
            let mut detector = probex_analysis::api::LiveFailureDetector::new();
            Box::new(move |session_id: &str, text: &str| detector.push(session_id, text))
        })),
        capture_factory: capture_sessions.then(|| {
            let store = store.clone();
            let factory: probex_runtime::CaptureFactory =
                Arc::new(move |session_id: &str, kind: &str, meta: &Value| {
                    let writer = store
                        .begin(CaptureOptions {
                            capture_id: Some(capture_id_for(kind, meta, session_id)),
                            source: source_for(kind, meta),
                            ..CaptureOptions::default()
                        })
                        .map_err(to_io)?;
                    let dir: PathBuf = writer.directory().to_path_buf();
                    let raw = dir.join(probex_storage::capture::RAW_NAME);
                    Ok((
                        dir,
                        raw,
                        Box::new(StorageCapture {
                            writer: Some(writer),
                        }) as Box<dyn CaptureBackend>,
                    ))
                });
            factory
        }),
        audit: Some(AuditSink::new(move |event| {
            if let Err(err) = audit_log.lock().unwrap().append(&event) {
                tracing::warn!("audit write failed: {}", err.message);
            }
        })),
        mcp_launcher: None,
    };

    let service = ProbeXService::new(
        CoreConfig {
            user_data_dir: paths.user_data_dir.clone(),
            project_dir,
            output_dir: paths.output_dir.clone(),
            api_token: token,
        },
        hooks,
    );
    let open_path = options.open_path.unwrap_or_else(|| {
        Arc::new(|path: &std::path::Path| {
            probex_device::protocols::editor::open_path_with_os(&path.display().to_string())
                .map(|_| ())
                .map_err(|e| e.message)
        })
    });
    Ok(ApiState::new(service, paths, open_path))
}

#[cfg(test)]
mod tests {
    use super::{capture_id_for, BootOptions};
    use serde_json::json;

    #[test]
    fn desktop_sessions_do_not_capture_until_the_user_starts_recording() {
        assert!(!BootOptions::desktop().capture_sessions);
        assert!(BootOptions::headless().capture_sessions);
        assert!(
            BootOptions::isolated(std::path::Path::new("/tmp/probex-test"), "test-token")
                .capture_sessions
        );
    }

    #[test]
    fn capture_ids_start_with_the_endpoint_name() {
        let serial = capture_id_for("serial", &json!({ "port": "/dev/ttyUSB0" }), "sess_1");
        assert!(serial.starts_with("ttyUSB0-"), "{serial}");

        let ssh = capture_id_for("ssh", &json!({ "host": "10.0.0.8" }), "sess_2");
        assert!(ssh.starts_with("10.0.0.8-"), "{ssh}");
    }
}
