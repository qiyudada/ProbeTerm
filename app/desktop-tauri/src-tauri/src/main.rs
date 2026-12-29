//! ProbeTerm desktop entry point.
//!
//! One executable, two faces: with a CLI subcommand (`ProbeTerm mcp ...`,
//! `ProbeTerm ports`, ...) it runs headless and exits — this is how external
//! agents launch the MCP server without any other runtime installed. Without
//! one it opens the workbench window.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod commands;
mod ipc;
mod update;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use probex_api::ApiState;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// Linux and Windows draw their own title bar so the app theme, the app menus
/// and the centred command box share one row with the window buttons (GNOME
/// sizes native decorations from the GTK theme; Windows paints them white).
/// macOS keeps its native frame and traffic lights.
pub const USE_CUSTOM_TITLE_BAR: bool = cfg!(any(target_os = "linux", target_os = "windows"));
const DEFAULT_WINDOW_FRACTION: f64 = 0.75;
const EXIT_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(10);
static EXIT_WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);

/// Last-resort bound on process teardown after the user asks the app to close.
/// Normal closes finish well before this; if Tauri, WebView2 or a driver stalls
/// the shutdown path, the executable must still disappear so Windows can
/// replace and unlock ProbeTerm.exe.
pub(crate) fn arm_exit_watchdog() {
    if EXIT_WATCHDOG_ARMED.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(EXIT_WATCHDOG_TIMEOUT);
        tracing::error!(
            "ProbeTerm did not exit within {}s after a close request; terminating now",
            EXIT_WATCHDOG_TIMEOUT.as_secs()
        );
        std::process::exit(0);
    });
}

pub struct Core {
    pub api: ApiState,
    pub router: axum::Router,
    pub requests: ipc::RequestRegistry,
    pub subscriptions: ipc::SubscriptionRegistry,
    pub staging_dir: std::path::PathBuf,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if probex_cli::is_cli_invocation(&args) {
        #[cfg(windows)]
        probex_cli::attach_parent_console();
        std::process::exit(probex_cli::run(args));
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PROBEX_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    run_desktop();
}

fn bridge_script(api: &ApiState, port: u16, webview_version: &str) -> String {
    let token = api.service.config().api_token.clone();
    let profile = probex_storage::profile::read_profile(&api.ctx.user_data_dir);
    let appearance = profile
        .pointer("/settings/appearance")
        .and_then(|v| v.as_str())
        .unwrap_or("dark")
        .to_string();
    let theme = profile
        .pointer("/settings/theme")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();
    let language = profile
        .pointer("/settings/language")
        .and_then(|v| v.as_str())
        .unwrap_or("en")
        .to_string();
    let base = format!("http://127.0.0.1:{port}");
    let config = serde_json::json!({
        "appVersion": probex_domain::APP_VERSION,
        "coreVersion": format!("Rust core {}", probex_domain::APP_VERSION),
        "webviewVersion": webview_version,
        "tauriVersion": tauri::VERSION,
        "initialAppearance": appearance,
        "initialTheme": theme,
        "initialLanguage": language,
        "platform": probex_api::node_platform(),
        "hasCustomTitleBar": USE_CUSTOM_TITLE_BAR,
        "apiBaseUrl": base,
        "apiToken": token,
        "wsUrl": format!("ws://127.0.0.1:{port}/ws?token={}", percent_encoding::utf8_percent_encode(&token, percent_encoding::NON_ALPHANUMERIC)),
        "wsUrlPrefix": format!("ws://127.0.0.1:{port}/ws"),
    });
    include_str!("bridge/probex-bridge.js").replace("__PROBEX_CONFIG__", &config.to_string())
}

fn run_desktop() {
    let builder = tauri::Builder::default();
    // A second copy would share the profile and token directory and keep a
    // second ProbeTerm.exe alive, which Windows then refuses to overwrite. It must
    // be the first plugin; the new launch just brings the running window forward.
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }));
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let api = probex_api::app::boot(probex_api::app::BootOptions::desktop())
                .map_err(|e| format!("ProbeTerm core failed to start: {}", e.message))?;
            let listener =
                tauri::async_runtime::block_on(probex_api::bind(probex_api::preferred_port()));
            let port = match listener {
                Ok(listener) => {
                    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
                    let server_state = api.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(err) = probex_api::serve(listener, server_state).await {
                            tracing::error!("local API stopped: {err}");
                        }
                    });
                    port
                }
                Err(err) => {
                    // The UI does not need the socket (it talks over IPC);
                    // only external callers lose access.
                    tracing::error!("local API could not bind: {err}");
                    0
                }
            };
            // Keep drag staging inside the app's own data root. Portable mode
            // then stays self-contained, and uninstall/portable-folder removal
            // cannot leave abandoned copies in the system temp directory.
            let temp_dir = api.ctx.paths.temp_dir();
            let _ = std::fs::create_dir_all(&temp_dir);
            let staging_dir = temp_dir.join(format!("staging-{}", std::process::id()));
            let webview_data_dir = api.ctx.webview_data_dir.clone();
            let core = Arc::new(Core {
                router: probex_api::router(api.clone()),
                api: api.clone(),
                requests: Default::default(),
                subscriptions: Default::default(),
                staging_dir,
            });
            app.manage(core.clone());
            // The boot pass handles old data immediately. A long-running
            // desktop session can still record for days, so enforce the same
            // age/size policy every half hour without waiting for a restart.
            let weak = Arc::downgrade(&core);
            tauri::async_runtime::spawn(async move {
                let mut interval =
                    tokio::time::interval(std::time::Duration::from_secs(30 * 60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let Some(core) = weak.upgrade() else {
                        break;
                    };
                    let protected = maintenance_protected_paths(&core);
                    let report = probex_storage::run_housekeeping(
                        &core.api.ctx.paths,
                        &probex_storage::MaintenancePolicy::default(),
                        &protected,
                    );
                    if report.removed_entries > 0 {
                        tracing::info!(
                            "periodic storage housekeeping removed {} entries and reclaimed {} bytes",
                            report.removed_entries,
                            report.reclaimed_bytes
                        );
                    }
                }
            });

            let webview_version = tauri::webview_version().unwrap_or_default();
            let (width, height) = app
                .primary_monitor()
                .ok()
                .flatten()
                .map(|m| {
                    let size = m.size().to_logical::<f64>(m.scale_factor());
                    (
                        size.width * DEFAULT_WINDOW_FRACTION,
                        size.height * DEFAULT_WINDOW_FRACTION,
                    )
                })
                .unwrap_or((1280.0, 800.0));
            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("ProbeTerm")
                    .inner_size(width, height)
                    .min_inner_size(780.0, 520.0)
                    .resizable(true)
                    .decorations(!USE_CUSTOM_TITLE_BAR)
                    // Tauri otherwise uses `%LOCALAPPDATA%\com.saikia.probex`
                    // (identifier-based), which would make portable mode leak
                    // outside the portable folder and split data across roots.
                    .data_directory(webview_data_dir)
                    .background_color(tauri::window::Color(7, 10, 13, 255))
                    // HTML5 drag-and-drop inside the page (explorer rows) needs the
                    // native file-drop handler off; dropped files are staged instead.
                    .disable_drag_drop_handler()
                    .initialization_script(bridge_script(&api, port, &webview_version))
                    .build()?;
            let handle = window.clone();
            window.on_window_event(move |event| match event {
                tauri::WindowEvent::Resized(_) => {
                    let maximized = handle.is_maximized().unwrap_or(false);
                    let _ = handle.emit(
                        "window:state",
                        serde_json::json!({ "maximized": maximized }),
                    );
                }
                tauri::WindowEvent::CloseRequested { .. } => arm_exit_watchdog(),
                _ => {}
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ipc::api_request,
            ipc::api_abort,
            ipc::events_subscribe,
            ipc::events_unsubscribe,
            ipc::session_input,
            commands::desktop_show_open_dialog,
            commands::desktop_show_save_dialog,
            commands::desktop_read_clipboard_files,
            commands::desktop_read_clipboard_text,
            commands::desktop_stat_paths,
            commands::desktop_open_device_properties,
            commands::desktop_open_external,
            commands::desktop_start_drag,
            commands::desktop_stage_file,
            commands::desktop_window,
            commands::desktop_quit,
            update::desktop_check_for_updates,
            update::desktop_check_for_app_update,
            update::desktop_install_app_update,
            update::desktop_open_release,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ProbeTerm");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(core) = handle.try_state::<Arc<Core>>() {
                shutdown_bounded(core.inner().clone());
                let _ = std::fs::remove_dir_all(&core.staging_dir);
            }
        }
    });
}

/// Release ports, stop agents and SSH sessions, revoke attachments and flush
/// captures before the process ends -- but never hold the process open for it.
/// A driver stuck on a vanished USB port must not leave `ProbeTerm.exe` running
/// (and locked) after its window is gone; the OS reclaims whatever is left.
fn shutdown_bounded(core: Arc<Core>) {
    const SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
    const AGENT_REAP_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = core.clone();
    std::thread::spawn(move || {
        worker.api.service.shutdown();
        let _ = done_tx.send(());
    });
    if done_rx.recv_timeout(SHUTDOWN_BUDGET).is_err() {
        tracing::error!("shutdown did not finish in {SHUTDOWN_BUDGET:?}; exiting anyway");
    }
    // An in-app agent task's CLI child is killed by its own task; give it the
    // moment it needs, or it (and the MCP bridge under it) outlives us.
    if !core.api.service.agents().wait_idle(AGENT_REAP_BUDGET) {
        tracing::error!("an agent task did not stop in {AGENT_REAP_BUDGET:?}");
    }
}

fn maintenance_protected_paths(core: &Core) -> Vec<std::path::PathBuf> {
    let mut out = vec![core.staging_dir.clone()];
    for session in core.api.service.sessions() {
        if let Some(path) = session.capture_path() {
            if let Some(parent) = path.parent() {
                out.push(parent.to_path_buf());
            }
        }
    }
    for recording in core.api.service.recordings() {
        if let Some(directory) = recording.get("directory").and_then(|v| v.as_str()) {
            if !directory.trim().is_empty() {
                out.push(std::path::PathBuf::from(directory));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}
