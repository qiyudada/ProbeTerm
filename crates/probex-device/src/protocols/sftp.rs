//! Stateless `/api/sftp/*` and `/api/ssh/cwd` route functions. Each accepts the
//! old request body and returns the old JSON. When the body names a live SSH
//! session (`sshSessionId`, or `sessionId`) the operation runs over that
//! session's connection; otherwise a short-lived connection is opened with the
//! body's credentials (falling back to the named session's key/password, as
//! `addSftpArgs` did).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::{json, Value};

use super::common::{
    body_is_false, body_number, body_text, body_truthy, list_response, optional_string,
    required_string, transfer_timeout, with_timeout, TransferControl, CLI_DEFAULT_TIMEOUT,
};
use super::ssh::{connect_client, HostKeyPolicy, SshConnectOptions, SshSession};

/// Lets the runtime hand over the live SSH session for a session id.
pub trait SshSessionProvider: Send + Sync {
    fn ssh_session(&self, session_id: &str) -> Option<SshSession>;
}

impl<F> SshSessionProvider for F
where
    F: Fn(&str) -> Option<SshSession> + Send + Sync,
{
    fn ssh_session(&self, session_id: &str) -> Option<SshSession> {
        self(session_id)
    }
}

/// Per-call context: session lookup, progress/cancellation and connection
/// overrides (known_hosts/identities, mainly for tests and the CLI).
#[derive(Clone, Default)]
pub struct SftpContext {
    pub sessions: Option<Arc<dyn SshSessionProvider>>,
    pub control: TransferControl,
    pub known_hosts_path: Option<PathBuf>,
    pub identity_files: Option<Vec<PathBuf>>,
    /// `None` = use ssh-agent when available.
    pub use_agent: Option<bool>,
}

impl std::fmt::Debug for SftpContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SftpContext")
            .field("sessions", &self.sessions.is_some())
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl SftpContext {
    fn named_session(&self, body: &Value) -> Option<SshSession> {
        let id =
            optional_string(body, "sshSessionId").or_else(|| optional_string(body, "sessionId"))?;
        self.sessions.as_ref()?.ssh_session(&id)
    }
}

/// A connection for one route call; owned ones are closed afterwards.
struct Lease {
    session: SshSession,
    owned: bool,
}

impl Lease {
    async fn release(self) {
        if self.owned {
            self.session.close().await;
        }
    }
}

/// `sftp://host:port` label used in the human-readable `output` strings.
fn target_label(body: &Value, session: &SshSession) -> String {
    let host = optional_string(body, "host").unwrap_or_else(|| session.host().to_string());
    let port = body_number(body, "port")
        .filter(|p| *p >= 1.0)
        .map(|p| p as u16)
        .unwrap_or(22);
    format!("sftp://{host}:{port}")
}

/// Connection options for a session-less call (CLI defaults: timeout 10 s).
pub fn sftp_connect_options(
    body: &Value,
    fallback: Option<&SshSession>,
    ctx: &SftpContext,
) -> Result<SshConnectOptions> {
    let host = required_string(body, "host")?;
    let mut password = Some(body_text(body, "password")).filter(|p| !p.is_empty());
    let mut key_file = optional_string(body, "keyFile").map(PathBuf::from);
    if password.is_none() && key_file.is_none() {
        if let Some(session) = fallback {
            key_file = session.key_file().map(Path::to_path_buf);
            if key_file.is_none() {
                password = session.password();
            }
        }
    }
    let port = body_number(body, "port")
        .filter(|p| p.fract() == 0.0 && (1.0..=65535.0).contains(p))
        .map(|p| p as u16)
        .unwrap_or(22);
    let timeout = body_number(body, "timeout")
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or(10.0)
        .max(1.0);
    let mut options = SshConnectOptions {
        host,
        port,
        username: body_text(body, "username").trim().to_string(),
        password,
        key_file,
        command: String::new(),
        host_key_policy: if body_is_false(body, "strictHostKeyChecking") {
            HostKeyPolicy::Off
        } else {
            HostKeyPolicy::AcceptNew
        },
        timeout: Duration::from_secs_f64(timeout),
        interactive_password_prompt: false,
        known_hosts_path: ctx.known_hosts_path.clone(),
        identity_files: ctx.identity_files.clone(),
        ..SshConnectOptions::default()
    };
    if let Some(use_agent) = ctx.use_agent {
        options.use_agent = use_agent;
    }
    Ok(options)
}

async fn lease(body: &Value, ctx: &SftpContext) -> Result<Lease> {
    let named = ctx.named_session(body);
    if body_truthy(body, "requireSshSession") {
        let session = named.filter(|s| s.is_connected()).ok_or_else(|| {
            ProbeXError::new(
                ErrorCode::SessionNotConnected,
                "The selected SSH session is not available for file transfer.",
            )
        })?;
        let host_matches = optional_string(body, "host").is_none_or(|host| host == session.host());
        let port_matches =
            body_number(body, "port").is_none_or(|port| port == f64::from(session.port()));
        let user_matches =
            optional_string(body, "username").is_none_or(|user| user == session.username());
        if !host_matches || !port_matches || !user_matches {
            return Err(ProbeXError::bad_request(
                "The selected SSH session does not match the requested target.",
            ));
        }
        return Ok(Lease {
            session,
            owned: false,
        });
    }
    if let Some(session) = named.as_ref().filter(|s| s.is_connected()) {
        return Ok(Lease {
            session: session.clone(),
            owned: false,
        });
    }
    let options = sftp_connect_options(body, named.as_ref(), ctx)?;
    Ok(Lease {
        session: connect_client(options).await?,
        owned: true,
    })
}

/// Runs `op` on a leased connection under `limit`, releasing it afterwards.
async fn with_lease<T>(
    body: &Value,
    ctx: &SftpContext,
    limit: Duration,
    what: &str,
    op: impl AsyncFnOnce(&SshSession) -> Result<T>,
) -> Result<(T, SshSession)> {
    with_timeout(limit, what, async {
        let lease = lease(body, ctx).await?;
        let result = op(&lease.session).await;
        let session = lease.session.clone();
        lease.release().await;
        result.map(|value| (value, session))
    })
    .await
}

fn path_or_dot(body: &Value) -> String {
    let path = body_text(body, "path");
    if path.is_empty() {
        ".".into()
    } else {
        path
    }
}

/// `POST /api/sftp/list` → `{ ok, output, entries, path }`.
pub async fn sftp_list(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let path = path_or_dot(body);
    let (entries, _) = with_lease(body, ctx, CLI_DEFAULT_TIMEOUT, "SFTP list", async |s| {
        s.sftp_list(&path).await
    })
    .await?;
    Ok(list_response("sftp", &path, &entries))
}

/// `POST /api/sftp/upload` → `{ ok, output }`.
pub async fn sftp_upload(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let local_path = required_string(body, "localPath")?;
    let remote_path = required_string(body, "remotePath")?;
    let recursive = body_truthy(body, "recursive");
    let (_, session) = with_lease(
        body,
        ctx,
        transfer_timeout(body),
        "SFTP upload",
        async |s| {
            s.sftp_upload(
                Path::new(&local_path),
                &remote_path,
                recursive,
                &ctx.control,
            )
            .await
        },
    )
    .await?;
    Ok(json!({
        "ok": true,
        "output": format!("Uploaded {local_path} -> {}/{remote_path}\n", target_label(body, &session)),
    }))
}

/// `POST /api/sftp/download` → `{ ok, output }`.
pub async fn sftp_download(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let local_path = required_string(body, "localPath")?;
    let recursive = body_truthy(body, "recursive");
    let (_, session) = with_lease(
        body,
        ctx,
        transfer_timeout(body),
        "SFTP download",
        async |s| {
            s.sftp_download(
                &remote_path,
                Path::new(&local_path),
                recursive,
                &ctx.control,
            )
            .await
        },
    )
    .await?;
    Ok(json!({
        "ok": true,
        "output": format!("Downloaded {}/{remote_path} -> {local_path}\n", target_label(body, &session)),
    }))
}

/// `POST /api/sftp/delete` → `{ ok, output }`.
pub async fn sftp_delete(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let recursive = body_truthy(body, "recursive");
    let (_, session) = with_lease(
        body,
        ctx,
        transfer_timeout(body),
        "SFTP delete",
        async |s| s.sftp_delete(&remote_path, recursive).await,
    )
    .await?;
    Ok(json!({
        "ok": true,
        "output": format!("Deleted {}/{remote_path}\n", target_label(body, &session)),
    }))
}

/// `POST /api/sftp/mkdir` → `{ ok, path, parents }` (`parents` unless `false`).
pub async fn sftp_mkdir(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let parents = !matches!(body.get("parents"), Some(Value::Bool(false)));
    with_lease(body, ctx, transfer_timeout(body), "SFTP mkdir", async |s| {
        s.sftp_mkdir(&remote_path, parents).await
    })
    .await?;
    Ok(json!({ "ok": true, "path": remote_path, "parents": parents }))
}

#[derive(Clone, Copy)]
enum EntryOp {
    Rename,
    Move,
    Copy,
}

async fn entry_op(op: EntryOp, body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let new_path = required_string(body, "newPath")?;
    let recursive = body_truthy(body, "recursive");
    with_lease(
        body,
        ctx,
        transfer_timeout(body),
        "SFTP operation",
        async |s| match op {
            EntryOp::Rename => s.sftp_rename(&remote_path, &new_path).await,
            EntryOp::Move => s.sftp_move(&remote_path, &new_path, recursive).await,
            EntryOp::Copy => s.sftp_copy(&remote_path, &new_path, recursive).await,
        },
    )
    .await?;
    Ok(json!({ "ok": true, "fromPath": remote_path, "toPath": new_path }))
}

/// `POST /api/sftp/rename` → `{ ok, fromPath, toPath }`.
pub async fn sftp_rename(body: &Value, ctx: &SftpContext) -> Result<Value> {
    entry_op(EntryOp::Rename, body, ctx).await
}

/// `POST /api/sftp/move` → `{ ok, fromPath, toPath }`.
pub async fn sftp_move(body: &Value, ctx: &SftpContext) -> Result<Value> {
    entry_op(EntryOp::Move, body, ctx).await
}

/// `POST /api/sftp/copy` → `{ ok, fromPath, toPath }`.
pub async fn sftp_copy(body: &Value, ctx: &SftpContext) -> Result<Value> {
    entry_op(EntryOp::Copy, body, ctx).await
}

/// `POST /api/sftp/read` → `{ ok, path, content }`.
pub async fn sftp_read(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let (content, _) = with_lease(body, ctx, transfer_timeout(body), "SFTP read", async |s| {
        s.sftp_read_text(&remote_path).await
    })
    .await?;
    Ok(json!({ "ok": true, "path": remote_path, "content": content }))
}

/// `POST /api/sftp/write` → `{ ok, path, bytes }`.
pub async fn sftp_write(body: &Value, ctx: &SftpContext) -> Result<Value> {
    let remote_path = required_string(body, "remotePath")?;
    let content = match body.get("content") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    with_lease(body, ctx, transfer_timeout(body), "SFTP write", async |s| {
        s.sftp_write(&remote_path, content.as_bytes()).await
    })
    .await?;
    Ok(json!({ "ok": true, "path": remote_path, "bytes": content.len() }))
}

/// Root of drag-out stages (`<tmp>/probex-drag`).
pub fn drag_stage_root() -> PathBuf {
    std::env::temp_dir().join("probex-drag")
}

const DRAG_STAGE_TTL: Duration = Duration::from_secs(60 * 60);

/// Removes stage directories older than an hour.
pub fn prune_drag_stages(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let cutoff = SystemTime::now()
        .checked_sub(DRAG_STAGE_TTL)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = entry
            .metadata()
            .ok()
            .filter(|m| m.is_dir())
            .and_then(|m| m.modified().ok())
            .is_some_and(|modified| modified < cutoff);
        if stale {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// `POST /api/sftp/stage` → `{ ok, stageDir, localPaths }`. `stage_root`
/// defaults to [`drag_stage_root`].
pub async fn sftp_stage(
    body: &Value,
    ctx: &SftpContext,
    stage_root: Option<&Path>,
) -> Result<Value> {
    let items = match body.get("items") {
        Some(Value::Array(items)) if !items.is_empty() => items.clone(),
        _ => return Err(ProbeXError::bad_request("items is required")),
    };
    let root = stage_root
        .map(Path::to_path_buf)
        .unwrap_or_else(drag_stage_root);
    prune_drag_stages(&root);
    std::fs::create_dir_all(&root)?;
    let stage_dir = tempfile_dir(&root)?;
    let mut plan: Vec<(String, PathBuf, bool)> = Vec::new();
    for item in &items {
        let remote_path = required_string(item, "remotePath")?;
        let name = super::common::remote_basename(&remote_path);
        let name = if name.is_empty() {
            "item".to_string()
        } else {
            name
        };
        let mut local = stage_dir.join(&name);
        let mut suffix = 2;
        while plan.iter().any(|(_, existing, _)| existing == &local) {
            local = stage_dir.join(format!("{suffix}-{name}"));
            suffix += 1;
        }
        let is_dir = matches!(item.get("isDir"), Some(Value::Bool(true)));
        plan.push((remote_path, local, is_dir));
    }
    with_lease(body, ctx, transfer_timeout(body), "SFTP stage", async |s| {
        for (remote, local, is_dir) in &plan {
            s.sftp_download(remote, local, *is_dir, &ctx.control)
                .await?;
        }
        Ok(())
    })
    .await?;
    let local_paths: Vec<String> = plan
        .iter()
        .map(|(_, local, _)| local.display().to_string())
        .collect();
    Ok(json!({
        "ok": true,
        "stageDir": stage_dir.display().to_string(),
        "localPaths": local_paths,
    }))
}

fn tempfile_dir(root: &Path) -> Result<PathBuf> {
    for _ in 0..16 {
        let candidate = root.join(format!("stage-{:06x}", rand::random::<u32>() & 0xFF_FFFF));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(ProbeXError::new(
        ErrorCode::Io,
        "cannot create a stage directory",
    ))
}

/// `POST /api/ssh/cwd` → `{ ok, cwd }`.
pub async fn ssh_cwd(body: &Value, sessions: &dyn SshSessionProvider) -> Result<Value> {
    let session_id = required_string(body, "sshSessionId")?;
    let session = sessions.ssh_session(&session_id).ok_or_else(|| {
        ProbeXError::new(
            ErrorCode::SessionNotFound,
            format!("Session not found: {session_id}"),
        )
    })?;
    let cwd = session.cwd().await?;
    Ok(json!({ "ok": true, "cwd": cwd }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_options_follow_cli_defaults() {
        let ctx = SftpContext::default();
        let o = sftp_connect_options(&json!({"host": "h", "username": "u"}), None, &ctx).unwrap();
        assert_eq!(o.port, 22);
        assert_eq!(o.timeout, Duration::from_secs(10));
        assert_eq!(o.host_key_policy, HostKeyPolicy::AcceptNew);
        assert!(!o.interactive_password_prompt);
        let o = sftp_connect_options(
            &json!({"host": "h", "strictHostKeyChecking": false, "keyFile": "/k", "port": 2200}),
            None,
            &ctx,
        )
        .unwrap();
        assert_eq!(o.host_key_policy, HostKeyPolicy::Off);
        assert_eq!(o.port, 2200);
        assert_eq!(o.key_file, Some(PathBuf::from("/k")));
        assert!(sftp_connect_options(&json!({}), None, &ctx).is_err());
    }

    #[tokio::test]
    async fn stage_requires_items_and_cwd_requires_session() {
        let ctx = SftpContext::default();
        let err = sftp_stage(&json!({"items": []}), &ctx, Some(Path::new("unused")))
            .await
            .unwrap_err();
        assert_eq!(err.message, "items is required");
        let provider = |_: &str| -> Option<SshSession> { None };
        let err = ssh_cwd(&json!({}), &provider).await.unwrap_err();
        assert_eq!(err.message, "Missing required field: sshSessionId");
        let err = ssh_cwd(&json!({"sshSessionId": "ssh_x"}), &provider)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::SessionNotFound);
        assert_eq!(err.message, "Session not found: ssh_x");
    }
}
