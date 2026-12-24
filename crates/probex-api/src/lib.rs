//! The ProbeTerm `/api/*` contract.
//!
//! One axum [`Router`] serves two transports:
//! * **in-process**: the Tauri shell feeds UI requests straight into the router
//!   (`tower::ServiceExt::oneshot`) — no socket, no port;
//! * **loopback HTTP/WS** on `127.0.0.1` for external callers (VS Code, MCP
//!   attachments, scripts), gated by the API token.
//!
//! Handlers are thin: stateful work goes to [`ProbeXService`], pure
//! transformations to the storage/analysis/device crates.

pub mod app;
pub mod auth;
pub mod body;
pub mod error;
pub mod routes;
pub mod sse;
pub mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use probex_runtime::ProbeXService;

pub use error::ApiError;

pub const DEFAULT_PORT: u16 = 38471;
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Everything handlers need besides the service.
#[derive(Clone)]
pub struct ApiState {
    pub service: ProbeXService,
    pub ctx: Arc<ApiContext>,
}

pub type OpenPathFn = Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;

pub struct ApiContext {
    pub user_data_dir: PathBuf,
    pub project_dir: PathBuf,
    pub output_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub webview_data_dir: PathBuf,
    pub portable: bool,
    pub paths: probex_storage::AppPaths,
    pub caches: routes::devices::DeviceCaches,
    /// Opens a directory/file with the OS handler. Injectable for tests.
    pub open_path: OpenPathFn,
}

impl ApiState {
    pub fn new(
        service: ProbeXService,
        paths: probex_storage::AppPaths,
        open_path: OpenPathFn,
    ) -> Self {
        let config = service.config().clone();
        let webview_data_dir = paths.webview_data_dir();
        let portable = paths.portable;
        let workspace_dir = paths.workspace_dir.clone();
        Self {
            service,
            ctx: Arc::new(ApiContext {
                user_data_dir: config.user_data_dir,
                project_dir: config.project_dir,
                output_dir: config.output_dir,
                workspace_dir,
                webview_data_dir,
                portable,
                paths,
                caches: Default::default(),
                open_path,
            }),
        }
    }
}

/// Node's `process.platform` vocabulary, which the renderer branches on.
pub fn node_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

pub fn router(state: ApiState) -> Router {
    routes::build(state)
}

/// Bind on loopback: the preferred port first, then any free port unless the
/// port was pinned with `PROBEX_APP_PORT`.
pub async fn bind(preferred: u16) -> std::io::Result<tokio::net::TcpListener> {
    let explicit = std::env::var("PROBEX_APP_PORT").is_ok();
    match tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], preferred))).await {
        Ok(listener) => Ok(listener),
        Err(err) if !explicit && err.kind() == std::io::ErrorKind::AddrInUse => {
            tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await
        }
        Err(err) => Err(err),
    }
}

/// Serve the router on an already-bound listener.
pub async fn serve(listener: tokio::net::TcpListener, state: ApiState) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    state
        .service
        .set_endpoint(format!("http://127.0.0.1:{port}"));
    axum::serve(listener, router(state)).await
}

pub fn preferred_port() -> u16 {
    std::env::var("PROBEX_APP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}
