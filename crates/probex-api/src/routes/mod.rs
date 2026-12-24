//! Route table. Paths, methods and payloads match app-server.js.

pub mod agent;
pub mod ai;
pub mod analysis;
pub mod core;
pub mod devices;
pub mod iperf;
pub mod link;
pub mod local;
pub mod profile;
pub mod remote;
pub mod serial_file;
pub mod sessions;
pub mod storage;
pub mod work_memory;

use axum::extract::DefaultBodyLimit;
use axum::http::{Method, StatusCode, Uri};
use axum::middleware;
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use probex_domain::{ErrorCode, ProbeXError};

use crate::body::json_response;
use crate::{ApiState, MAX_BODY_BYTES};

pub fn build(state: ApiState) -> Router {
    Router::new()
        .route("/ws", get(crate::ws::upgrade))
        // agent links (attachment token in the path)
        .route("/agent/{token}", get(link::guide))
        .route(
            "/mcp/{token}",
            post(link::mcp_post)
                .get(link::mcp_other)
                .delete(link::mcp_other),
        )
        // core
        .route("/api/health", get(core::health))
        .route("/api/capabilities", get(core::capabilities))
        .route("/api/contexts", get(core::list_contexts))
        .route("/api/context/import", post(core::import_context))
        .route("/api/context/{kind}", post(core::import_context_kind))
        .route("/api/analysis/open-in-app", post(core::open_in_app))
        .route("/api/system/open-path", post(core::open_path))
        .route("/api/storage/status", get(storage::status))
        .route("/api/storage/cleanup", post(storage::cleanup))
        // profile / config / recent
        .route(
            "/api/profile",
            get(profile::get_profile).post(profile::save_profile),
        )
        .route("/api/config/export", get(profile::export_config))
        .route("/api/config/import", post(profile::import_config))
        .route(
            "/api/recent-sessions",
            get(profile::recent_list).delete(profile::recent_clear),
        )
        .route(
            "/api/recent-sessions/{key}",
            put(profile::recent_update).delete(profile::recent_delete),
        )
        .route("/api/tracker/report", post(profile::tracker_report))
        .route("/api/export/log", post(profile::export_log))
        .route("/api/log/save", post(profile::save_log))
        // devices
        .route("/api/serial/ports", get(devices::serial_ports))
        .route("/api/usb/signature", get(devices::usb_signature))
        .route("/api/usb/tree", get(devices::usb_tree))
        .route("/api/hwinfo", get(devices::hwinfo))
        // sessions
        .route("/api/sessions", get(sessions::list))
        .route(
            "/api/sessions/{id}",
            get(sessions::detail).delete(sessions::remove),
        )
        .route("/api/serial/connect", post(sessions::connect_serial))
        .route("/api/local/connect", post(local::connect))
        .route("/api/local/{id}/send-raw", post(local::send_raw))
        .route("/api/local/{id}/resize", post(local::resize))
        .route("/api/serial/transfer-file", post(sessions::transfer_file))
        .route("/api/serial/{id}/file/read", post(serial_file::read))
        .route("/api/serial/{id}/file/write", post(serial_file::write))
        .route("/api/serial/{id}/send-text", post(sessions::send_text))
        .route("/api/serial/{id}/send-hex", post(sessions::send_hex))
        .route("/api/serial/{id}/send-raw", post(sessions::send_raw))
        .route("/api/serial/{id}/send-script", post(sessions::send_script))
        .route("/api/serial/{id}/send-file", post(sessions::send_file))
        .route("/api/serial/{id}/capture", post(sessions::capture))
        .route("/api/serial/{id}/disconnect", post(sessions::disconnect))
        .route("/api/serial/{id}/screen", post(sessions::update_screen))
        .route("/api/serial/{id}/modem", post(sessions::modem_lines))
        .route(
            "/api/recordings",
            get(sessions::recordings).post(sessions::start_recording),
        )
        .route("/api/recordings/{id}/stop", post(sessions::stop_recording))
        .route("/api/serial/{id}/agent-exec", post(agent::exec))
        .route("/api/serial/{id}/agent-capture", post(agent::capture))
        .route("/api/serial/{id}/agent-session", post(agent::session_info))
        .route("/api/serial/{id}/reset", post(agent::reset))
        .route("/api/serial/{id}/terminal-act", post(agent::terminal_act))
        .route("/api/serial/{id}/agent-send-file", post(agent::send_file))
        .route("/api/serial/{id}/agent-screen", post(agent::screen))
        .route("/api/agent/sessions", post(agent::sessions))
        // agents and MCP
        .route("/api/agent/launch", post(agent::launch))
        .route("/api/agent/runs", get(agent::runs))
        .route("/api/agent/runs/{id}/stop", post(agent::stop_run))
        .route("/api/agent/run", post(agent::run))
        .route("/api/agent/{id}/stop", post(agent::stop))
        .route("/api/agent/{id}/confirm", post(agent::confirm))
        .route("/api/mcp/info", get(agent::mcp_info))
        .route("/api/mcp/config", post(agent::mcp_config))
        .route("/api/mcp/attachments", get(agent::attachments))
        .route("/api/mcp/activity", get(agent::activity))
        .route("/api/work-memory/boards", get(work_memory::boards))
        .route(
            "/api/work-memory/boards/{id}",
            put(work_memory::update_board),
        )
        .route(
            "/api/work-memory/boards/{id}/pause",
            post(work_memory::pause_board),
        )
        .route(
            "/api/work-memory/boards/{id}/resume",
            post(work_memory::resume_board),
        )
        .route(
            "/api/work-memory/boards/{id}/clear",
            post(work_memory::clear_board),
        )
        .route(
            "/api/work-memory/boards/{id}/events",
            get(work_memory::timeline),
        )
        .route(
            "/api/work-memory/boards/{id}/export",
            get(work_memory::export),
        )
        .route("/api/work-memory/info", post(work_memory::info))
        .route("/api/work-memory/search", post(work_memory::search))
        .route("/api/work-memory/context", post(work_memory::context))
        .route("/api/work-memory/day-text", post(work_memory::day_text))
        .route(
            "/api/work-memory/boards/{id}/days/{date}/text",
            get(work_memory::day_text_get),
        )
        .route("/api/mcp/clients", get(agent::mcp_clients))
        .route("/api/mcp/attach", post(agent::attach))
        .route(
            "/api/mcp/attach/{id}/client-setup",
            post(agent::client_setup),
        )
        .route("/api/mcp/attach/{id}/handover", get(agent::attach_handover))
        .route("/api/mcp/attach/{id}/config", get(agent::attach_config))
        .route(
            "/api/mcp/attach/{id}",
            delete(agent::detach).patch(agent::update_attachment),
        )
        // analysis
        .route("/api/analysis/scan-log", post(analysis::scan_log))
        .route("/api/observe/run", post(analysis::observe_run))
        .route("/api/sms/encode", post(analysis::sms_encode))
        .route("/api/sms/decode", post(analysis::sms_decode))
        // AI assistant
        .route("/api/ai/status", get(ai::status))
        .route("/api/ai/local/status", get(ai::local_status))
        .route("/api/ai/local/pull", post(ai::local_pull))
        .route("/api/ai/local/models", delete(ai::local_delete))
        .route(
            "/api/ai/local/gguf/models",
            get(ai::gguf_models).delete(ai::gguf_delete),
        )
        .route("/api/ai/local/gguf/import", post(ai::gguf_import))
        .route("/api/ai/local/gguf/download", post(ai::gguf_download))
        .route("/api/ai/local/knowledge", get(ai::knowledge_list))
        .route("/api/ai/local/knowledge/import", post(ai::knowledge_import))
        .route("/api/ai/local/knowledge/search", post(ai::knowledge_search))
        .route("/api/ai/local/knowledge/delete", post(ai::knowledge_delete))
        .route("/api/ai/ask", post(ai::ask))
        .route("/api/ai/chats", get(ai::chats_list))
        .route("/api/ai/chats/active", post(ai::chat_activate))
        .route(
            "/api/ai/chats/{id}",
            get(ai::chat_get).put(ai::chat_save).delete(ai::chat_delete),
        )
        // iperf
        .route("/api/iperf/status", get(iperf::status))
        .route("/api/iperf/run", post(iperf::run))
        .route("/api/iperf/stream", post(iperf::stream))
        .route("/api/iperf/probe", post(iperf::probe))
        .route("/api/iperf/stop", post(iperf::stop))
        .route("/api/iperf/monitor/sample", post(iperf::monitor_sample))
        .route("/api/iperf/adb-devices", get(iperf::adb_devices))
        .route(
            "/api/iperf/install",
            get(iperf::install_status).post(iperf::install),
        )
        .route("/api/iperf/report", post(iperf::report))
        .route("/api/iperf/save-report", post(iperf::save_report))
        // remote protocols and editor
        .route("/api/adb/devices", get(remote::adb_devices))
        .route("/api/adb/connect", post(remote::adb_connect))
        .route("/api/adb/{id}/send-text", post(remote::adb_send_text))
        .route("/api/adb/{id}/resize", post(remote::resize))
        .route("/api/adb/{id}/disconnect", post(remote::adb_disconnect))
        .route("/api/ssh/connect", post(remote::ssh_connect))
        .route("/api/ssh/cwd", post(remote::ssh_cwd))
        .route("/api/ssh/{id}/send-text", post(remote::ssh_send_text))
        .route("/api/ssh/{id}/resize", post(remote::resize))
        .route("/api/ssh/{id}/disconnect", post(remote::ssh_disconnect))
        .route("/api/telnet/connect", post(remote::telnet_connect))
        .route("/api/telnet/{id}/send-text", post(remote::telnet_send_text))
        .route(
            "/api/telnet/{id}/disconnect",
            post(remote::telnet_disconnect),
        )
        .route("/api/rdp/preview", post(remote::rdp_preview))
        .route("/api/rdp/launch", post(remote::rdp_launch))
        .route("/api/rdp/connect", post(remote::rdp_connect))
        .route("/api/rdp/{id}/input", post(remote::rdp_input))
        .route("/api/rdp/{id}/redraw", post(remote::rdp_redraw))
        .route("/api/rdp/{id}/disconnect", post(remote::rdp_disconnect))
        .route("/api/ftp/{op}", post(remote::ftp_op))
        .route("/api/sftp/{op}", post(remote::sftp_op))
        .route("/api/editor/detect", get(remote::editor_detect))
        .route("/api/editor/test", post(remote::editor_test))
        .route("/api/editor/open", post(remote::editor_open))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::auth::gate,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

async fn not_found(method: Method, uri: Uri) -> Response {
    json_response(
        StatusCode::NOT_FOUND,
        &ProbeXError::new(
            ErrorCode::NotFound,
            format!("No route for {method} {}", uri.path()),
        )
        .to_payload(),
    )
}
