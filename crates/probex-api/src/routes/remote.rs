//! ADB / SSH / Telnet sessions, SFTP / FTP file operations, RDP, external
//! editors and protocol file transfers over serial.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::Response;
use bytes::Bytes;
use probex_device::protocols::adb::{self, AdbConnectOptions, AdbSession};
use probex_device::protocols::common::{
    CancelFlag, SessionEvent, TransferControl, TransferProgress,
};
use probex_device::protocols::ssh::{self, SshConnectOptions, SshSession};
use probex_device::protocols::telnet::{self, TelnetConnectOptions, TelnetSession};
use probex_device::protocols::transfer::{self, TransferIo, TransferOptions, TransferProtocol};
use probex_device::protocols::{editor, ftp, rdp, sftp};
use probex_domain::{Actor, ErrorCode, ProbeXError};
use probex_runtime::session::BoxFuture;
use probex_runtime::{ids, RemoteTransport, Session, SessionInfo, Transport};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, watch};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

// ── Transports ───────────────────────────────────────────────────────────

pub struct AdbTransport(pub AdbSession);

impl RemoteTransport for AdbTransport {
    fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>> {
        Box::pin(async move { self.0.write(&bytes).await })
    }
    fn close(&self) {
        self.0.close();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct SshTransport(pub SshSession);

impl RemoteTransport for SshTransport {
    fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>> {
        Box::pin(async move { self.0.write(&bytes).map(|_| bytes.len()) })
    }
    fn resize(&self, cols: u16, rows: u16) {
        let _ = self.0.resize(cols as u32, rows as u32);
    }
    fn close(&self) {
        let ssh = self.0.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move { ssh.close().await });
            }
            Err(_) => {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(ssh.close());
                }
            }
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct TelnetTransport(pub TelnetSession);

impl RemoteTransport for TelnetTransport {
    fn write<'a>(&'a self, bytes: Vec<u8>) -> BoxFuture<'a, Result<usize, ProbeXError>> {
        Box::pin(async move { self.0.write(&bytes).map(|_| bytes.len()) })
    }
    fn close(&self) {
        self.0.close();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) fn ssh_of(session: &Session) -> Option<SshSession> {
    match session.transport()? {
        Transport::Remote(remote) => remote
            .as_any()
            .downcast_ref::<SshTransport>()
            .map(|t| t.0.clone()),
        Transport::Serial(_) | Transport::Local(_) | Transport::Rdp(_) => None,
    }
}

pub(crate) fn rdp_of(session: &Session) -> Option<Arc<rdp::RdpClientHandle>> {
    match session.transport()? {
        Transport::Rdp(handle) => Some(handle),
        _ => None,
    }
}

fn sftp_context(state: &ApiState, control: TransferControl) -> sftp::SftpContext {
    let service = state.service.clone();
    let provider = move |id: &str| service.session(id).and_then(|s| ssh_of(&s));
    sftp::SftpContext {
        sessions: Some(Arc::new(provider)),
        control,
        ..Default::default()
    }
}

/// Forward protocol events into the session, as the bridge child did.
fn pump(state: &ApiState, session: Arc<Session>, mut events: mpsc::Receiver<SessionEvent>) {
    let bus = state.service.bus().clone();
    let service = state.service.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::Data(bytes) => session.ingest(&bytes),
                SessionEvent::Stderr(message) => session.notice(&message),
                SessionEvent::Ready => {
                    let first = session.info().file_transfer_ready != Some(true);
                    if session.kind() == "ssh" {
                        session.update_info(|i| i.file_transfer_ready = Some(true));
                    }
                    session.set_state("connected", None);
                    if first && session.kind() == "ssh" {
                        bus.publish(json!({ "type": "ssh.ready", "session": session.public() }));
                    }
                }
                SessionEvent::Closed { code, message } => {
                    if !message.is_empty() {
                        session.record_error(&message);
                    }
                    let code = code.unwrap_or(0);
                    let state = if code == 0 { "closed" } else { "failed" };
                    let mut extra = Map::new();
                    extra.insert("code".into(), json!(code));
                    if !message.is_empty() {
                        extra.insert("message".into(), json!(message));
                    }
                    session.set_state(state, Some(extra));
                    // Reverse tunnels died with the connection; their links are dead.
                    service.release_tunnels_of(&session.id);
                    break;
                }
            }
        }
    });
}

/// Forward IronRDP connection state and dirty regions into ProbeTerm's event
/// bus. Session removal still runs through the regular `disconnect` path.
fn pump_rdp(state: &ApiState, session: Arc<Session>, mut events: mpsc::Receiver<rdp::RdpEvent>) {
    let bus = state.service.bus().clone();
    let service = state.service.clone();
    tokio::spawn(async move {
        let mut recent_saved = false;
        while let Some(event) = events.recv().await {
            match event {
                rdp::RdpEvent::Connected => {
                    if service.session(&session.id).is_some() {
                        session.set_state("connected", None);
                        if !recent_saved {
                            let info = session.info();
                            service.recent_add(&json!({
                                "type": "rdp",
                                "host": info.host.unwrap_or_default(),
                                "rdpPort": info.remote_port.unwrap_or(3389),
                                "username": info.username.unwrap_or_default(),
                                "lastSessionId": session.id,
                            }));
                            recent_saved = true;
                        }
                    }
                }
                rdp::RdpEvent::Frame {
                    sequence,
                    width,
                    height,
                    x,
                    y,
                    patch_width,
                    patch_height,
                    rgba,
                } => {
                    bus.publish_rdp_frame(
                        &session.id,
                        sequence,
                        width,
                        height,
                        x,
                        y,
                        patch_width,
                        patch_height,
                        Bytes::from(rgba),
                    );
                }
                rdp::RdpEvent::Failed(message) => {
                    if service.session(&session.id).is_some() {
                        session.record_error(&message);
                        let mut extra = Map::new();
                        extra.insert("message".into(), json!(message));
                        session.set_state("failed", Some(extra));
                    }
                    break;
                }
                rdp::RdpEvent::Closed(reason) => {
                    if service.session(&session.id).is_some() {
                        let mut extra = Map::new();
                        extra.insert("message".into(), json!(reason));
                        session.set_state("closed", Some(extra));
                    }
                    break;
                }
            }
        }
        service.release_tunnels_of(&session.id);
    });
}

// ── ADB ──────────────────────────────────────────────────────────────────

pub async fn adb_devices() -> ApiResult {
    Ok(ok(adb::devices().await))
}

pub async fn adb_connect(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let options = AdbConnectOptions::from_body(&body)?;
    let serial = options.serial.clone();
    let command = options.command.clone();
    let (adb, events) = adb::connect(options).await?;
    let label = if serial.is_empty() {
        "default device"
    } else {
        &serial
    };
    let session = state.service.new_session_prefixed(
        "adb",
        SessionInfo {
            kind: "adb".into(),
            state: "connected".into(),
            port: Some(label.to_string()),
            host: Some(serial.clone()),
            command: Some(command.clone()),
            started_at: ids::now_iso(),
            ..Default::default()
        },
    );
    state.service.start_capture(
        &session,
        &json!({ "type": "adb", "serial": serial, "sessionId": session.id }),
    );
    session.set_transport(Transport::Remote(Arc::new(AdbTransport(adb))));
    state.service.register_session(session.clone());
    pump(&state, session.clone(), events);
    state.service.recent_add(&json!({
        "type": "adb",
        "serial": serial,
        "command": command,
        "lastSessionId": session.id,
    }));
    state.service.audit(
        &Actor::Ui,
        "session.open",
        Some(&session.id),
        json!({ "type": "adb", "serial": serial }),
        "ok",
    );
    Ok(ok(session.public()))
}

pub async fn adb_send_text(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = session_of_kind(&state, &id, "adb", "Session is not an ADB shell")?;
    session
        .write(&Actor::Ui, s(&body, "text").into_bytes())
        .await?;
    Ok(ok(json!({ "ok": true })))
}

pub async fn adb_disconnect(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    session_of_kind(&state, &id, "adb", "Session is not an ADB shell")?;
    state.service.disconnect(&id)?;
    Ok(ok(json!({ "ok": true })))
}

// ── SSH ──────────────────────────────────────────────────────────────────

pub const DEFAULT_SSH_COMMAND: &str = "exec \"${SHELL:-/bin/sh}\" -l";

pub async fn ssh_connect(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let options = SshConnectOptions::from_body(&body)?;
    let host = options.host.clone();
    let port = options.port;
    let command = {
        let c = s(&body, "command");
        if c.is_empty() {
            DEFAULT_SSH_COMMAND.to_string()
        } else {
            c
        }
    };
    let (ssh, events) = ssh::connect(options).await?;
    let session = state.service.new_session_prefixed(
        "ssh",
        SessionInfo {
            kind: "ssh".into(),
            state: "connecting".into(),
            port: Some(format!("{host}:{port}")),
            host: Some(host.clone()),
            remote_port: Some(port),
            username: Some(ssh.username()),
            command: Some(command.clone()),
            file_transfer_ready: Some(false),
            started_at: ids::now_iso(),
            ..Default::default()
        },
    );
    // Login and password prompts are output too; only `Ready` (an
    // authenticated shell) makes an SSH session connected.
    session.require_explicit_ready();
    if ssh.is_connected() {
        session.update_info(|i| i.state = "connected".into());
    }
    state
        .service
        .start_capture(&session, &json!({ "host": host, "sessionId": session.id }));
    session.set_transport(Transport::Remote(Arc::new(SshTransport(ssh.clone()))));
    state.service.register_session(session.clone());
    pump(&state, session.clone(), events);
    state.service.recent_add(&json!({
        "type": "ssh",
        "host": host,
        "sshPort": port,
        "username": ssh.username(),
        "command": command,
        "lastSessionId": session.id,
    }));
    state.service.audit(
        &Actor::Ui,
        "session.open",
        Some(&session.id),
        json!({ "type": "ssh", "host": host, "port": port }),
        "ok",
    );
    Ok(ok(session.public()))
}

fn session_of_kind(
    state: &ApiState,
    id: &str,
    kind: &str,
    wrong: &str,
) -> Result<Arc<Session>, ApiError> {
    let session = state.service.session_or_err(id)?;
    if session.kind() != kind {
        return Err(ApiError(ProbeXError::bad_request(wrong)));
    }
    Ok(session)
}

pub async fn ssh_send_text(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = session_of_kind(&state, &id, "ssh", "Session is not an SSH session")?;
    session
        .write(&Actor::Ui, s(&body, "text").into_bytes())
        .await?;
    Ok(ok(json!({ "ok": true })))
}

pub async fn ssh_disconnect(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    session_of_kind(&state, &id, "ssh", "Session is not an SSH session")?;
    state.service.disconnect(&id)?;
    Ok(ok(json!({ "ok": true })))
}

/// Terminal size for the remote PTY (`{ cols, rows }`).
pub async fn resize(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = state.service.session_or_err(&id)?;
    let dim = |k: &str| {
        body.get(k)
            .and_then(Value::as_u64)
            .filter(|v| (1..=1000).contains(v))
            .map(|v| v as u16)
    };
    let (Some(cols), Some(rows)) = (dim("cols"), dim("rows")) else {
        return Err(ApiError(ProbeXError::bad_request(
            "cols and rows must be integers in [1, 1000]",
        )));
    };
    session.resize(cols, rows);
    Ok(ok(json!({ "ok": true, "cols": cols, "rows": rows })))
}

pub async fn ssh_cwd(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let id = crate::body::required(&body, "sshSessionId")?;
    let session = state.service.session_or_err(&id)?;
    if session.kind() != "ssh" {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "NOT_SSH",
            "Session is not an SSH session",
        ));
    }
    let service = state.service.clone();
    let provider = move |sid: &str| service.session(sid).and_then(|s| ssh_of(&s));
    Ok(ok(sftp::ssh_cwd(&body, &provider).await?))
}

// ── Telnet ───────────────────────────────────────────────────────────────

pub async fn telnet_connect(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let options = TelnetConnectOptions::from_body(&body)?;
    let host = options.host.clone();
    let port = options.port;
    let username = options.username.clone().unwrap_or_default();
    let command = options.command.clone().unwrap_or_default();
    let (telnet, events) = telnet::connect(options).await?;
    let session = state.service.new_session_prefixed(
        "tel",
        SessionInfo {
            kind: "telnet".into(),
            state: "connected".into(),
            port: Some(format!("{host}:{port}")),
            host: Some(host.clone()),
            remote_port: Some(port),
            username: Some(username.clone()),
            command: Some(command.clone()),
            started_at: ids::now_iso(),
            ..Default::default()
        },
    );
    state
        .service
        .start_capture(&session, &json!({ "host": host, "sessionId": session.id }));
    session.set_transport(Transport::Remote(Arc::new(TelnetTransport(telnet))));
    state.service.register_session(session.clone());
    pump(&state, session.clone(), events);
    state.service.recent_add(&json!({
        "type": "telnet",
        "host": host,
        "telnetPort": port,
        "username": username,
        "command": command,
        "lastSessionId": session.id,
    }));
    Ok(ok(session.public()))
}

pub async fn telnet_send_text(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = session_of_kind(&state, &id, "telnet", "Session is not a Telnet session")?;
    session
        .write(&Actor::Ui, s(&body, "text").into_bytes())
        .await?;
    Ok(ok(json!({ "ok": true })))
}

pub async fn telnet_disconnect(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    session_of_kind(&state, &id, "telnet", "Not a Telnet session")?;
    state.service.disconnect(&id)?;
    Ok(ok(json!({ "ok": true })))
}

// ── RDP / FTP / SFTP ─────────────────────────────────────────────────────

pub async fn rdp_preview(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(rdp::rdp_preview(&body, Some(&state.ctx.workspace_dir))?))
}

pub async fn rdp_launch(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(rdp::rdp_launch(&body, Some(&state.ctx.workspace_dir))?))
}

pub async fn rdp_connect(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let _admission = state.service.admit_session()?;
    let options = rdp::RdpEmbeddedOptions::from_body(&body)?;
    let host = options.host.clone();
    let port = options.port;
    let username = options.username.clone();
    let connection = rdp::start_embedded(options)?;
    let session = state.service.new_session_prefixed(
        "rdp",
        SessionInfo {
            kind: "rdp".into(),
            state: "connecting".into(),
            port: Some(format!("{host}:{port}")),
            host: Some(host.clone()),
            remote_port: Some(port),
            username: Some(username.clone()),
            started_at: ids::now_iso(),
            ..Default::default()
        },
    );
    session.set_transport(Transport::Rdp(connection.handle));
    state.service.register_session(session.clone());
    pump_rdp(&state, session.clone(), connection.events);
    state.service.audit(
        &Actor::Ui,
        "session.open",
        Some(&session.id),
        json!({ "type": "rdp", "host": host, "port": port, "username": username }),
        "ok",
    );
    Ok(ok(session.public()))
}

pub async fn rdp_input(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = session_of_kind(&state, &id, "rdp", "Session is not an RDP session")?;
    let handle = rdp_of(&session).ok_or_else(|| {
        ApiError(ProbeXError::new(
            ErrorCode::SessionNotConnected,
            "RDP session is not connected",
        ))
    })?;
    handle.send_input(&body)?;
    Ok(ok(json!({ "ok": true })))
}

pub async fn rdp_redraw(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    let session = session_of_kind(&state, &id, "rdp", "Session is not an RDP session")?;
    let handle = rdp_of(&session).ok_or_else(|| {
        ApiError(ProbeXError::new(
            ErrorCode::SessionNotConnected,
            "RDP session is not connected",
        ))
    })?;
    handle.redraw()?;
    Ok(ok(json!({ "ok": true })))
}

pub async fn rdp_disconnect(State(state): State<ApiState>, Path(id): Path<String>) -> ApiResult {
    let session = session_of_kind(&state, &id, "rdp", "Not an RDP session")?;
    let handle = rdp_of(&session);
    state.service.disconnect(&id)?;
    let closed = match handle {
        Some(handle) => {
            tokio::task::spawn_blocking(move || handle.close_and_wait(Duration::from_secs(2)))
                .await
                .unwrap_or(false)
        }
        None => true,
    };
    Ok(ok(json!({ "ok": true, "closed": closed })))
}

pub async fn ftp_op(Path(op): Path<String>, JsonBody(body): JsonBody) -> ApiResult {
    if matches!(op.as_str(), "upload-stream" | "download-stream") {
        return Ok(file_transfer_stream(
            FileTransferProtocol::Ftp,
            op == "upload-stream",
            body,
        ));
    }
    let control = TransferControl::default();
    let result = match op.as_str() {
        "list" => ftp::ftp_list(&body).await?,
        "upload" => ftp::ftp_upload(&body, control).await?,
        "download" => ftp::ftp_download(&body, control).await?,
        "delete" => ftp::ftp_delete(&body).await?,
        other => {
            return Err(ApiError(ProbeXError::not_found(format!(
                "No route for POST /api/ftp/{other}"
            ))))
        }
    };
    Ok(ok(result))
}

pub async fn sftp_op(
    State(state): State<ApiState>,
    Path(op): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    if matches!(op.as_str(), "upload-stream" | "download-stream") {
        return Ok(file_transfer_stream(
            FileTransferProtocol::Sftp(state),
            op == "upload-stream",
            body,
        ));
    }
    let ctx = sftp_context(&state, TransferControl::default());
    let result = match op.as_str() {
        "list" => sftp::sftp_list(&body, &ctx).await?,
        "upload" => sftp::sftp_upload(&body, &ctx).await?,
        "download" => sftp::sftp_download(&body, &ctx).await?,
        "delete" => sftp::sftp_delete(&body, &ctx).await?,
        "read" => sftp::sftp_read(&body, &ctx).await?,
        "write" => sftp::sftp_write(&body, &ctx).await?,
        "mkdir" => sftp::sftp_mkdir(&body, &ctx).await?,
        "rename" => sftp::sftp_rename(&body, &ctx).await?,
        "move" => sftp::sftp_move(&body, &ctx).await?,
        "copy" => sftp::sftp_copy(&body, &ctx).await?,
        "stage" => sftp::sftp_stage(&body, &ctx, None).await?,
        other => {
            return Err(ApiError(ProbeXError::not_found(format!(
                "No route for POST /api/sftp/{other}"
            ))))
        }
    };
    Ok(ok(result))
}

enum FileTransferProtocol {
    Ftp,
    Sftp(ApiState),
}

fn file_transfer_stream(protocol: FileTransferProtocol, upload: bool, body: Value) -> Response {
    let (emit, response) = crate::sse::channel();
    let (progress_tx, mut progress_rx) = watch::channel::<Option<TransferProgress>>(None);
    let cancel = CancelFlag::new();
    let control = TransferControl {
        progress: Some(Arc::new(move |progress| {
            progress_tx.send_replace(Some(progress.clone()));
        })),
        cancel: cancel.clone(),
    };

    tokio::spawn(async move {
        let operation = async {
            match protocol {
                FileTransferProtocol::Ftp => {
                    if upload {
                        ftp::ftp_upload(&body, control).await
                    } else {
                        ftp::ftp_download(&body, control).await
                    }
                }
                FileTransferProtocol::Sftp(state) => {
                    let ctx = sftp_context(&state, control);
                    if upload {
                        sftp::sftp_upload(&body, &ctx).await
                    } else {
                        sftp::sftp_download(&body, &ctx).await
                    }
                }
            }
        };
        tokio::pin!(operation);
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_progress = None;
        loop {
            tokio::select! {
                result = &mut operation => {
                    let progress = progress_rx.borrow_and_update().clone();
                    emit_transfer_progress(&emit, progress, &mut last_progress).await;
                    match result {
                        Ok(result) => { emit.emit("done", result).await; }
                        Err(err) if err.code == ErrorCode::Cancelled => {
                            emit.emit("cancelled", json!({ "message": err.message })).await;
                        }
                        Err(err) => {
                            emit.emit("error", json!({ "message": err.message, "code": err.code.as_str() })).await;
                        }
                    }
                    break;
                }
                _ = tick.tick() => {
                    if emit.is_closed() {
                        cancel.cancel();
                        let _ = operation.await;
                        break;
                    }
                    let progress = progress_rx.borrow_and_update().clone();
                    emit_transfer_progress(&emit, progress, &mut last_progress).await;
                }
            }
        }
    });
    response
}

async fn emit_transfer_progress(
    emit: &crate::sse::Emitter,
    progress: Option<TransferProgress>,
    last: &mut Option<TransferProgress>,
) {
    if progress == *last {
        return;
    }
    if let Some(progress) = &progress {
        emit.emit(
            "progress",
            json!({
                "bytesDone": progress.bytes_done,
                "bytesTotal": progress.bytes_total,
                "current": progress.current,
            }),
        )
        .await;
    }
    *last = progress;
}

// ── Editor ───────────────────────────────────────────────────────────────

pub async fn editor_detect() -> Response {
    ok(editor::editor_detect_payload())
}

pub async fn editor_test(JsonBody(body): JsonBody) -> ApiResult {
    Ok(ok(editor::editor_test(&body)?))
}

pub async fn editor_open(State(state): State<ApiState>, JsonBody(body): JsonBody) -> ApiResult {
    let profile = probex_storage::profile::read_profile(&state.ctx.user_data_dir);
    let prefs = profile.get("editor").cloned().unwrap_or_else(|| json!({}));
    let ctx = sftp_context(&state, TransferControl::default());
    let result = editor::editor_open(&body, &prefs, &ctx).await?;
    if let Some(name) = result.get("editor").and_then(Value::as_str) {
        let _ = probex_storage::profile::record_editor_usage(&state.ctx.user_data_dir, name);
    }
    Ok(ok(result))
}

// ── Protocol file transfer over serial ───────────────────────────────────

/// Reads arrive from a session tap or a private port reader; writes go
/// straight to the port. The caller holds the session's write lock, so no
/// other writer can interleave with protocol frames.
struct SerialTransferIo {
    link: Arc<probex_device::serial::SerialLink>,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl TransferIo for SerialTransferIo {
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv_timeout(timeout) {
                Ok(chunk) => self.pending = chunk,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Ok(0),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "serial port closed",
                    ))
                }
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
    fn write_all_bytes(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.link
            .write_all(data)
            .map(|_| ())
            .map_err(|e| std::io::Error::other(e.message))
    }
    fn flush_bytes(&mut self) -> std::io::Result<()> {
        self.link
            .flush()
            .map_err(|e| std::io::Error::other(e.message))
    }
}

pub(crate) fn transfer_options(body: &Value) -> Result<TransferOptions, ProbeXError> {
    let mut options = TransferOptions::default();
    let protocol = {
        let p = s(body, "protocol");
        if p.is_empty() {
            "raw".to_string()
        } else {
            p.to_ascii_lowercase()
        }
    };
    options.protocol = match protocol.as_str() {
        "raw" => TransferProtocol::Raw,
        "xmodem" => TransferProtocol::Xmodem,
        "ymodem" => TransferProtocol::Ymodem,
        "zmodem" => TransferProtocol::Zmodem,
        other => {
            return Err(ProbeXError::bad_request(format!(
                "Unsupported transfer protocol: {other}"
            )))
        }
    };
    let num = |k: &str| body.get(k).and_then(probex_runtime::agent::value_f64);
    if let Some(v) = num("chunkSize").filter(|v| *v >= 1.0) {
        options.chunk_size = v as usize;
    }
    if let Some(v) = num("interChunkDelay").filter(|v| *v >= 0.0) {
        options.inter_chunk_delay = Duration::from_secs_f64(v);
    }
    if let Some(v) = num("packetSize") {
        if v != 128.0 && v != 1024.0 {
            return Err(ProbeXError::bad_request("packet size must be 128 or 1024"));
        }
        options.packet_size = v as usize;
    }
    if let Some(v) = num("handshakeTimeout").filter(|v| *v > 0.0) {
        options.handshake_timeout = Duration::from_secs_f64(v);
    }
    if let Some(v) = num("retryLimit").filter(|v| *v >= 1.0) {
        options.retry_limit = v as u32;
    }
    Ok(options)
}

/// `POST /api/serial/transfer-file` — raw/XMODEM/YMODEM/ZMODEM as SSE. If a
/// live session holds the port the transfer runs inside it (under its write
/// lock); otherwise the port is opened for the duration of the transfer.
pub async fn serial_transfer(state: ApiState, actor: Actor, body: Value) -> ApiResult {
    let path = PathBuf::from(s(&body, "path"));
    let path = std::path::absolute(&path).unwrap_or(path);
    if !path.is_file() {
        return Err(crate::error::legacy(
            ErrorCode::BadRequest,
            "FILE_NOT_FOUND",
            format!("Cannot read file: {}", path.display()),
        ));
    }
    let port = crate::body::required(&body, "port")?;
    let mut options = transfer_options(&body)?;
    let cancel = CancelFlag::default();
    options.cancel = cancel.clone();

    let (emit, response) = crate::sse::channel();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<(u64, u64, String)>();
    options.progress = Some(Arc::new(move |sent, total, stage: &str| {
        let _ = progress_tx.send((sent, total, stage.to_string()));
    }));

    let held = state.service.sessions().into_iter().find(|session| {
        session.kind() == "serial"
            && session.info().port.as_deref() == Some(port.as_str())
            && matches!(session.transport(), Some(Transport::Serial(_)))
    });
    state.service.audit(&actor, "serial.transfer", held.as_ref().map(|s| s.id.as_str()), json!({ "port": port, "path": path.display().to_string(), "protocol": options.protocol.as_str() }), "started");

    tokio::spawn(async move {
        let emitter = emit.clone();
        let forward = tokio::spawn(async move {
            let mut last_stage = String::new();
            while let Some((sent, total, stage)) = progress_rx.recv().await {
                if stage != last_stage && !stage.is_empty() {
                    emitter.emit("log", json!({ "message": stage })).await;
                    last_stage = stage;
                }
                let percent = (sent * 100).checked_div(total).unwrap_or(0).min(100);
                emitter
                    .emit(
                        "progress",
                        json!({ "sent": sent, "total": total, "percent": percent }),
                    )
                    .await;
            }
        });

        let watcher_emit = emit.clone();
        let watcher_cancel = cancel.clone();
        let watcher = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if watcher_emit.is_closed() {
                    watcher_cancel.cancel();
                    break;
                }
            }
        });

        let result = match held {
            Some(session) => run_in_session(session, path, options).await,
            None => run_with_own_port(&body, path, options).await,
        };
        watcher.abort();
        let _ = forward.await;
        match result {
            Ok(_) => {
                emit.emit("done", json!({ "code": 0 })).await;
            }
            Err(err) if err.code == ErrorCode::Cancelled || cancel.is_cancelled() => {
                emit.emit("cancelled", json!({})).await;
            }
            Err(err) => {
                emit.emit("error", json!({ "message": err.message, "code": 1 }))
                    .await;
            }
        }
    });
    Ok(response)
}

pub(crate) async fn run_in_session(
    session: Arc<Session>,
    path: PathBuf,
    options: TransferOptions,
) -> Result<transfer::TransferResult, ProbeXError> {
    let Some(Transport::Serial(link)) = session.transport() else {
        return Err(ProbeXError::new(
            ErrorCode::SessionNotConnected,
            "Session is not connected",
        ));
    };
    let _guard = session.lock_writes().await;
    let (tap_id, mut tap) = session.tap();
    let (tx, rx) = std::sync::mpsc::channel();
    let bridge = tokio::spawn(async move {
        while let Some(chunk) = tap.recv().await {
            if tx.send(chunk.to_vec()).is_err() {
                break;
            }
        }
    });
    let result = tokio::task::spawn_blocking(move || {
        let mut io = SerialTransferIo {
            link,
            rx,
            pending: Vec::new(),
        };
        transfer::send_file(&mut io, &path, &options)
    })
    .await
    .map_err(|e| ProbeXError::app(e.to_string()))?;
    session.untap(tap_id);
    bridge.abort();
    result
}

pub(crate) async fn agent_send_file(
    session: Arc<Session>,
    actor: Actor,
    body: &Value,
) -> Result<Value, ProbeXError> {
    let path =
        std::path::absolute(s(body, "path")).unwrap_or_else(|_| PathBuf::from(s(body, "path")));
    let metadata = std::fs::metadata(&path).map_err(|error| {
        ProbeXError::bad_request(format!("Cannot read {}: {error}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(ProbeXError::bad_request(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let max_bytes = body
        .get("maxBytes")
        .and_then(Value::as_u64)
        .unwrap_or(16 * 1024 * 1024)
        .clamp(1024, 64 * 1024 * 1024);
    if metadata.len() > max_bytes {
        return Err(ProbeXError::bad_request(format!(
            "File is {} bytes; this Agent transfer is limited to {} bytes",
            metadata.len(),
            max_bytes
        )));
    }
    let options = transfer_options(body)?;
    let timeout = body
        .get("timeoutS")
        .and_then(Value::as_f64)
        .unwrap_or(120.0)
        .clamp(1.0, 3600.0);
    let protocol = options.protocol.as_str().to_string();
    session.audit(
        &actor,
        "agent.send_file",
        json!({
            "path": path.display().to_string(),
            "bytes": metadata.len(),
            "protocol": protocol,
        }),
        "started",
    );
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs_f64(timeout),
        run_in_session(session.clone(), path.clone(), options),
    )
    .await
    .map_err(|_| {
        ProbeXError::new(
            ErrorCode::Timeout,
            format!("File transfer did not finish within {timeout:.0}s"),
        )
    })??;
    session.audit(
        &actor,
        "agent.send_file",
        json!({ "path": path.display().to_string(), "bytes": metadata.len() }),
        "ok",
    );
    Ok(json!({
        "ok": true,
        "path": path.display().to_string(),
        "file": path.file_name().and_then(|name| name.to_str()).unwrap_or("file"),
        "protocol": result.protocol.as_str(),
        "bytesSent": result.bytes_sent,
        "totalBytes": result.total_bytes,
        "elapsedMs": started.elapsed().as_millis() as u64,
    }))
}

async fn run_with_own_port(
    body: &Value,
    path: PathBuf,
    options: TransferOptions,
) -> Result<transfer::TransferResult, ProbeXError> {
    let serial = probex_device::serial::SerialOptions {
        port: s(body, "port"),
        baudrate: probex_runtime::number_or(body.get("baudrate"), 115_200.0) as u32,
        bytesize: probex_runtime::number_or(body.get("bytesize"), 8.0) as u8,
        parity: {
            let p = s(body, "parity");
            if p.is_empty() {
                "N".into()
            } else {
                p
            }
        },
        stopbits: probex_runtime::number_or(body.get("stopbits"), 1.0) as f32,
        xonxoff: body.get("xonxoff") == Some(&json!(true)),
        rtscts: body.get("rtscts") == Some(&json!(true)),
        dsrdtr: body.get("dsrdtr") == Some(&json!(true)),
        dtr: body.get("dtr").and_then(Value::as_bool),
        rts: body.get("rts").and_then(Value::as_bool),
    };
    tokio::task::spawn_blocking(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let link = probex_device::serial::SerialLink::open(
            serial,
            Box::new(move |event| {
                if let probex_device::serial::SerialEvent::Data(bytes) = event {
                    let _ = tx.send(bytes);
                }
            }),
        )?;
        let mut io = SerialTransferIo {
            link: link.clone(),
            rx,
            pending: Vec::new(),
        };
        let result = transfer::send_file(&mut io, &path, &options);
        link.close();
        result
    })
    .await
    .map_err(|e| ProbeXError::app(e.to_string()))?
}
