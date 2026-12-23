//! FTP via `suppaftp` (plain FTP, pure Rust, no TLS backend), producing the
//! same JSON as the old `/api/ftp/{list,upload,download,delete}` routes.

use std::io::{Read, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDateTime;
use probex_domain::{ErrorCode, ProbeXError, Result};
use serde_json::{json, Value};
use suppaftp::types::FileType;
use suppaftp::{FtpError, FtpStream, Status};

use super::common::{
    body_is_false, body_port, body_text, body_timeout, join_ftp_path, list_response,
    required_string, transfer_timeout, with_timeout, RemoteEntry, TransferControl,
    CLI_DEFAULT_TIMEOUT,
};

/// Connection settings from an `/api/ftp/*` body.
#[derive(Debug, Clone, PartialEq)]
pub struct FtpTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub timeout: Duration,
    pub passive: bool,
}

impl FtpTarget {
    pub fn from_body(body: &Value) -> Result<Self> {
        let host = required_string(body, "host")?;
        let username = body_text(body, "username").trim().to_string();
        Ok(Self {
            host,
            port: body_port(body, "port", 21)?,
            username: if username.is_empty() {
                "anonymous".into()
            } else {
                username
            },
            password: body_text(body, "password"),
            timeout: body_timeout(body, 10.0),
            passive: !body_is_false(body, "passive"),
        })
    }

    fn url(&self, remote_path: &str) -> String {
        format!("ftp://{}:{}/{}", self.host, self.port, remote_path)
    }

    fn open(&self) -> Result<FtpStream> {
        let address = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|err| ftp_io(format!("Cannot resolve {}: {err}", self.host)))?
            .next()
            .ok_or_else(|| ftp_io(format!("Cannot resolve {}", self.host)))?;
        let mut ftp = FtpStream::connect_timeout(address, self.timeout).map_err(map_ftp_error)?;
        ftp.login(self.username.as_str(), self.password.as_str())
            .map_err(map_ftp_error)?;
        if !self.passive {
            ftp = ftp.active_mode(self.timeout);
        }
        ftp.transfer_type(FileType::Binary).map_err(map_ftp_error)?;
        Ok(ftp)
    }
}

fn ftp_io(message: String) -> ProbeXError {
    ProbeXError::new(ErrorCode::Io, message).retryable()
}

/// Maps suppaftp failures onto stable error codes.
pub fn map_ftp_error(err: FtpError) -> ProbeXError {
    match &err {
        FtpError::ConnectionError(io) => {
            let code = if io.kind() == std::io::ErrorKind::TimedOut {
                ErrorCode::Timeout
            } else {
                ErrorCode::Io
            };
            ProbeXError::new(code, format!("FTP connection failed: {io}")).retryable()
        }
        FtpError::UnexpectedResponse(response) => {
            let code = match response.status {
                Status::NotLoggedIn => ErrorCode::AuthFailed,
                Status::FileUnavailable => ErrorCode::NotFound,
                _ => ErrorCode::AppError,
            };
            let body = String::from_utf8_lossy(&response.body).trim().to_string();
            ProbeXError::new(code, format!("FTP error: {body}"))
        }
        _ => ProbeXError::app(format!("FTP error: {err}")),
    }
}

/// `_parse_ftp_modify_timestamp`: `YYYYMMDDHHMMSS[.fff]`.
pub fn parse_modify_timestamp(value: &str) -> Option<NaiveDateTime> {
    let main = value.split('.').next()?;
    NaiveDateTime::parse_from_str(main, "%Y%m%d%H%M%S").ok()
}

/// Parses one MLSD line (`fact=value;...; name`). `.`/`..` entries are dropped.
pub fn parse_mlsd_line(line: &str, base: &str) -> Option<RemoteEntry> {
    let (facts, name) = line.split_once(' ')?;
    let name = name.trim_end_matches(['\r', '\n']);
    if name.is_empty() {
        return None;
    }
    let mut kind = "";
    let mut size = None;
    let mut modify = None;
    for fact in facts.split(';').filter(|f| !f.is_empty()) {
        let Some((key, value)) = fact.split_once('=') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "type" => kind = value,
            "size" => size = value.parse::<u64>().ok(),
            "modify" => modify = parse_modify_timestamp(value),
            _ => {}
        }
    }
    let kind = kind.to_ascii_lowercase();
    if kind == "cdir" || kind == "pdir" {
        return None;
    }
    Some(RemoteEntry {
        path: join_ftp_path(base, name),
        is_dir: kind == "dir",
        size,
        modified_at: modify,
    })
}

fn list_blocking(target: &FtpTarget, remote_path: &str) -> Result<Vec<RemoteEntry>> {
    let mut ftp = target.open()?;
    let arg = (!remote_path.is_empty() && remote_path != ".").then_some(remote_path);
    let entries = match ftp.mlsd(arg) {
        Ok(lines) => lines
            .iter()
            .filter_map(|line| parse_mlsd_line(line, remote_path))
            .collect(),
        Err(FtpError::UnexpectedResponse(response))
            if matches!(
                response.status,
                Status::CommandNotImplemented | Status::BadCommand | Status::NotImplemented
            ) =>
        {
            ftp.nlst(arg)
                .map_err(map_ftp_error)?
                .into_iter()
                .map(|name| RemoteEntry {
                    path: join_ftp_path(remote_path, name.rsplit('/').next().unwrap_or(&name)),
                    is_dir: false,
                    size: None,
                    modified_at: None,
                })
                .collect()
        }
        Err(err) => return Err(map_ftp_error(err)),
    };
    let _ = ftp.quit();
    Ok(entries)
}

fn upload_blocking(
    target: &FtpTarget,
    local_path: &Path,
    remote_path: &str,
    control: &TransferControl,
) -> Result<u64> {
    control.cancel.check()?;
    let mut file = std::fs::File::open(local_path)?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut ftp = target.open()?;
    let mut stream = ftp.put_with_stream(remote_path).map_err(map_ftp_error)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        if let Err(err) = control.cancel.check() {
            let _ = ftp.abort(stream);
            return Err(err);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        done += n as u64;
        control.report(done, total, remote_path);
    }
    stream.finish().map_err(map_ftp_error)?;
    let _ = ftp.quit();
    Ok(done)
}

fn download_blocking(
    target: &FtpTarget,
    remote_path: &str,
    local_path: &Path,
    control: &TransferControl,
) -> Result<u64> {
    control.cancel.check()?;
    if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut ftp = target.open()?;
    let total = ftp.size(remote_path).map(|s| s as u64).unwrap_or(0);
    let mut file = std::fs::File::create(local_path)?;
    let mut stream = ftp.retr_as_stream(remote_path).map_err(map_ftp_error)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        if let Err(err) = control.cancel.check() {
            let _ = ftp.abort(stream);
            return Err(err);
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        control.report(done, total, remote_path);
    }
    stream.finish().map_err(map_ftp_error)?;
    let _ = ftp.quit();
    Ok(done)
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|err| ProbeXError::app(format!("FTP worker failed: {err}")))?
}

/// `POST /api/ftp/list` → `{ ok, output, entries, path }`.
pub async fn ftp_list(body: &Value) -> Result<Value> {
    let target = FtpTarget::from_body(body)?;
    let path = {
        let text = body_text(body, "path");
        if text.is_empty() {
            ".".to_string()
        } else {
            text
        }
    };
    let job_path = path.clone();
    let entries = with_timeout(
        CLI_DEFAULT_TIMEOUT.max(target.timeout),
        "FTP list",
        blocking(move || list_blocking(&target, &job_path)),
    )
    .await?;
    Ok(list_response("ftp", &path, &entries))
}

/// `POST /api/ftp/upload` → `{ ok, output }`.
pub async fn ftp_upload(body: &Value, control: TransferControl) -> Result<Value> {
    let target = FtpTarget::from_body(body)?;
    let local_path = required_string(body, "localPath")?;
    let remote_path = required_string(body, "remotePath")?;
    let output = format!("Uploaded {local_path} -> {}\n", target.url(&remote_path));
    let limit = transfer_timeout(body);
    let local = PathBuf::from(&local_path);
    with_timeout(
        limit,
        "FTP upload",
        blocking(move || upload_blocking(&target, &local, &remote_path, &control)),
    )
    .await?;
    Ok(json!({ "ok": true, "output": output }))
}

/// `POST /api/ftp/download` → `{ ok, output }`.
pub async fn ftp_download(body: &Value, control: TransferControl) -> Result<Value> {
    let target = FtpTarget::from_body(body)?;
    let remote_path = required_string(body, "remotePath")?;
    let local_path = required_string(body, "localPath")?;
    let output = format!("Downloaded {} -> {local_path}\n", target.url(&remote_path));
    let limit = transfer_timeout(body);
    let local = PathBuf::from(&local_path);
    with_timeout(
        limit,
        "FTP download",
        blocking(move || download_blocking(&target, &remote_path, &local, &control)),
    )
    .await?;
    Ok(json!({ "ok": true, "output": output }))
}

/// `POST /api/ftp/delete` → `{ ok, output }`.
pub async fn ftp_delete(body: &Value) -> Result<Value> {
    let target = FtpTarget::from_body(body)?;
    let remote_path = required_string(body, "remotePath")?;
    let output = format!("Deleted {}\n", target.url(&remote_path));
    let limit = CLI_DEFAULT_TIMEOUT.max(target.timeout);
    with_timeout(
        limit,
        "FTP delete",
        blocking(move || {
            let mut ftp = target.open()?;
            ftp.rm(remote_path.as_str()).map_err(map_ftp_error)?;
            let _ = ftp.quit();
            Ok(())
        }),
    )
    .await?;
    Ok(json!({ "ok": true, "output": output }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlsd_lines_parse_like_ftplib() {
        let entry =
            parse_mlsd_line("type=file;size=128;modify=20240708123000; diag.log", "logs").unwrap();
        assert_eq!(entry.path, "logs/diag.log");
        assert_eq!(entry.size, Some(128));
        assert!(!entry.is_dir);
        assert_eq!(
            entry.to_json()["modifiedAt"],
            serde_json::json!("2024-07-08T12:30:00")
        );
        let dir = parse_mlsd_line("Type=dir;Modify=20240101000000.123; sub dir", ".").unwrap();
        assert!(dir.is_dir);
        assert_eq!(dir.path, "sub dir");
        assert!(dir.modified_at.is_some());
        assert!(parse_mlsd_line("type=cdir; .", ".").is_none());
        assert!(parse_mlsd_line("type=pdir; ..", ".").is_none());
    }

    #[test]
    fn target_from_body_defaults() {
        let t = FtpTarget::from_body(&serde_json::json!({"host": "h"})).unwrap();
        assert_eq!(t.port, 21);
        assert_eq!(t.username, "anonymous");
        assert!(t.passive);
        assert_eq!(t.timeout, Duration::from_secs(10));
        let t = FtpTarget::from_body(
            &serde_json::json!({"host": "h", "passive": false, "port": "2121"}),
        )
        .unwrap();
        assert!(!t.passive);
        assert_eq!(t.port, 2121);
        assert_eq!(t.url("a/b"), "ftp://h:2121/a/b");
    }
}
