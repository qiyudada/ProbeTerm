//! SFTP operations over an [`SshSession`]'s connection (port of
//! `sftp_engine.py`). Operations that need shell semantics (recursive delete,
//! cross-device move, copy, `mkdir -p`) run one command on an exec channel,
//! as the old engine did over the ControlMaster socket, and fall back to pure
//! SFTP when the server refuses exec (e.g. an SFTP-only account).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use probex_domain::{ErrorCode, ProbeXError, Result};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{is_exec_rejected, SshSession};
use crate::protocols::common::{
    directory_chain, join_remote_path, local_naive_from_unix, remote_basename, shell_quote,
    split_remote, RemoteEntry, TransferControl,
};

const CHUNK: usize = 64 * 1024;

fn sftp_error(op: &str, err: SftpError) -> ProbeXError {
    let code = match &err {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => ErrorCode::NotFound,
            StatusCode::PermissionDenied => ErrorCode::PermissionDenied,
            StatusCode::OpUnsupported => ErrorCode::Unsupported,
            _ => ErrorCode::AppError,
        },
        SftpError::Timeout => ErrorCode::Timeout,
        _ => ErrorCode::Io,
    };
    let detail = match &err {
        SftpError::Status(status) if !status.error_message.is_empty() => {
            status.error_message.clone()
        }
        _ => err.to_string(),
    };
    ProbeXError::new(code, format!("sftp {op} failed: {detail}"))
}

fn local_error(op: &str, path: &Path, err: std::io::Error) -> ProbeXError {
    let mut mapped = ProbeXError::from(err);
    mapped.message = format!("sftp {op} failed: {}: {}", path.display(), mapped.message);
    mapped
}

/// Sort like the paramiko listing: directories first, then by lower-cased path.
pub fn sort_entries(entries: &mut [RemoteEntry]) {
    entries.sort_by(|a, b| {
        (!a.is_dir, a.path.to_lowercase()).cmp(&(!b.is_dir, b.path.to_lowercase()))
    });
}

impl SshSession {
    /// The session's SFTP subsystem channel, opened on first use.
    pub async fn sftp(&self) -> Result<Arc<SftpSession>> {
        let mut slot = self.inner.sftp.lock().await;
        if let Some(existing) = slot.as_ref() {
            return Ok(existing.clone());
        }
        let handle = self.client().await?;
        let channel = handle.channel_open_session().await.map_err(|err| {
            ProbeXError::new(ErrorCode::Io, format!("sftp: cannot open channel: {err}"))
        })?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|err| {
                ProbeXError::new(
                    ErrorCode::Unsupported,
                    format!("sftp subsystem request failed: {err}"),
                )
            })?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|err| sftp_error("init", err))?;
        sftp.set_timeout(self.inner.timeout.as_secs().max(10));
        let sftp = Arc::new(sftp);
        *slot = Some(sftp.clone());
        Ok(sftp)
    }

    async fn sftp_call<T>(
        &self,
        op: &str,
        call: impl AsyncFnOnce(&SftpSession) -> std::result::Result<T, SftpError>,
    ) -> Result<T> {
        let sftp = self.sftp().await?;
        let result = call(&sftp).await;
        if let Err(SftpError::UnexpectedBehavior(_) | SftpError::IO(_)) = &result {
            self.inner.sftp.lock().await.take();
        }
        result.map_err(|err| sftp_error(op, err))
    }

    /// Lists a directory (`.`/`..` dropped, directories first).
    pub async fn sftp_list(&self, remote_path: &str) -> Result<Vec<RemoteEntry>> {
        let path = if remote_path.is_empty() {
            "."
        } else {
            remote_path
        };
        let read = self
            .sftp_call("ls", async |sftp| sftp.read_dir(path.to_string()).await)
            .await?;
        let mut entries: Vec<RemoteEntry> = read
            .filter_map(|entry| {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    return None;
                }
                let meta = entry.metadata();
                Some(RemoteEntry {
                    path: join_remote_path(remote_path, &name),
                    is_dir: meta.is_dir(),
                    size: meta.size,
                    modified_at: meta.mtime.and_then(|t| local_naive_from_unix(t as i64)),
                })
            })
            .collect();
        sort_entries(&mut entries);
        Ok(entries)
    }

    async fn is_remote_dir(&self, remote_path: &str) -> Result<bool> {
        let meta = self
            .sftp_call("stat", async |sftp| {
                sftp.metadata(remote_path.to_string()).await
            })
            .await?;
        Ok(meta.is_dir())
    }

    async fn remote_exists(&self, remote_path: &str) -> Result<bool> {
        self.sftp_call("stat", async |sftp| {
            sftp.try_exists(remote_path.to_string()).await
        })
        .await
    }

    /// Reads a whole remote file.
    pub async fn sftp_read(&self, remote_path: &str) -> Result<Vec<u8>> {
        let mut file = self
            .sftp_call("read", async |sftp| {
                sftp.open(remote_path.to_string()).await
            })
            .await?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)
            .await
            .map_err(|err| ProbeXError::new(ErrorCode::Io, format!("sftp read failed: {err}")))?;
        Ok(data)
    }

    /// Reads a remote text file (lossy UTF-8, like `errors="replace"`).
    pub async fn sftp_read_text(&self, remote_path: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.sftp_read(remote_path).await?).into_owned())
    }

    /// Creates/truncates `remote_path` with `data`.
    pub async fn sftp_write(&self, remote_path: &str, data: &[u8]) -> Result<()> {
        let mut file = self
            .sftp_call("write", async |sftp| {
                sftp.open_with_flags(
                    remote_path.to_string(),
                    OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                )
                .await
            })
            .await?;
        let io = |err: std::io::Error| {
            ProbeXError::new(ErrorCode::Io, format!("sftp write failed: {err}"))
        };
        file.write_all(data).await.map_err(io)?;
        file.shutdown().await.map_err(io)?;
        Ok(())
    }

    async fn put_file(
        &self,
        local: &Path,
        remote: &str,
        control: &TransferControl,
        done: &mut u64,
        total: u64,
    ) -> Result<()> {
        let mut source = tokio::fs::File::open(local)
            .await
            .map_err(|err| local_error("upload", local, err))?;
        let mut target = self
            .sftp_call("upload", async |sftp| {
                sftp.open_with_flags(
                    remote.to_string(),
                    OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                )
                .await
            })
            .await?;
        let io = |err: std::io::Error| {
            ProbeXError::new(ErrorCode::Io, format!("sftp upload failed: {err}"))
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            control.cancel.check()?;
            let n = source.read(&mut buf).await.map_err(io)?;
            if n == 0 {
                break;
            }
            target.write_all(&buf[..n]).await.map_err(io)?;
            *done += n as u64;
            control.report(*done, total, remote);
        }
        target.shutdown().await.map_err(io)?;
        Ok(())
    }

    async fn get_file(
        &self,
        remote: &str,
        local: &Path,
        control: &TransferControl,
        done: &mut u64,
        total: u64,
    ) -> Result<()> {
        if let Some(parent) = local.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|err| local_error("download", parent, err))?;
        }
        let mut source = self
            .sftp_call("download", async |sftp| sftp.open(remote.to_string()).await)
            .await?;
        let mut target = tokio::fs::File::create(local)
            .await
            .map_err(|err| local_error("download", local, err))?;
        let io = |err: std::io::Error| {
            ProbeXError::new(ErrorCode::Io, format!("sftp download failed: {err}"))
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            if let Err(err) = control.cancel.check() {
                drop(target);
                let _ = tokio::fs::remove_file(local).await;
                return Err(err);
            }
            let n = source.read(&mut buf).await.map_err(io)?;
            if n == 0 {
                break;
            }
            target.write_all(&buf[..n]).await.map_err(io)?;
            *done += n as u64;
            control.report(*done, total, remote);
        }
        target.flush().await.map_err(io)?;
        Ok(())
    }

    /// Uploads a file, or with `recursive` a directory's contents into
    /// `remote_path` (created as needed).
    pub async fn sftp_upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        recursive: bool,
        control: &TransferControl,
    ) -> Result<()> {
        let mut done = 0u64;
        if recursive && local_path.is_dir() {
            let (dirs, files) = walk_local(local_path, remote_path)?;
            let total = files.iter().map(|(_, _, size)| *size).sum();
            self.create_remote_dirs(&dirs).await?;
            for (local, remote, _) in files {
                self.put_file(&local, &remote, control, &mut done, total)
                    .await?;
            }
            return Ok(());
        }
        let total = std::fs::metadata(local_path).map(|m| m.len()).unwrap_or(0);
        self.put_file(local_path, remote_path, control, &mut done, total)
            .await
    }

    /// Downloads a file, or with `recursive` a remote directory's contents
    /// into `local_path`.
    pub async fn sftp_download(
        &self,
        remote_path: &str,
        local_path: &Path,
        recursive: bool,
        control: &TransferControl,
    ) -> Result<()> {
        let mut done = 0u64;
        if recursive && self.is_remote_dir(remote_path).await? {
            let mut directories = vec![local_path.to_path_buf()];
            let mut files = Vec::new();
            let mut stack = vec![remote_path.to_string()];
            while let Some(current) = stack.pop() {
                for entry in self.sftp_list(&current).await? {
                    let target = local_mirror_path(local_path, remote_path, &entry.path);
                    if entry.is_dir {
                        stack.push(entry.path.clone());
                        directories.push(target);
                    } else {
                        files.push((entry.path.clone(), target, entry.size.unwrap_or(0)));
                    }
                }
            }
            for directory in &directories {
                std::fs::create_dir_all(directory)
                    .map_err(|err| local_error("download", directory, err))?;
            }
            let total = files.iter().map(|(_, _, size)| *size).sum();
            for (remote, local, _) in files {
                self.get_file(&remote, &local, control, &mut done, total)
                    .await?;
            }
            return Ok(());
        }
        let total = self
            .sftp_call("stat", async |sftp| {
                sftp.metadata(remote_path.to_string()).await
            })
            .await
            .ok()
            .and_then(|m| m.size)
            .unwrap_or(0);
        self.get_file(remote_path, local_path, control, &mut done, total)
            .await
    }

    /// Runs a shell command; `Ok(false)` when exec is not available.
    async fn shell_op(&self, command: &str, op: &str) -> Result<bool> {
        match self.exec(command).await {
            Ok(output) if output.success() => Ok(true),
            Ok(output) => {
                let stderr = output.stderr_text().trim().to_string();
                let stdout = output.stdout_text().trim().to_string();
                let message = if !stderr.is_empty() {
                    stderr
                } else if !stdout.is_empty() {
                    stdout
                } else {
                    format!("sftp {op} failed")
                };
                Err(ProbeXError::app(message))
            }
            Err(err) if is_exec_rejected(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Deletes a file, or with `recursive` a whole tree (`rm -rf`).
    pub async fn sftp_delete(&self, remote_path: &str, recursive: bool) -> Result<()> {
        if recursive {
            if self
                .shell_op(&format!("rm -rf -- {}", shell_quote(remote_path)), "delete")
                .await?
            {
                return Ok(());
            }
            return self.delete_tree(remote_path).await;
        }
        self.sftp_call("delete", async |sftp| {
            sftp.remove_file(remote_path.to_string()).await
        })
        .await
    }

    async fn delete_tree(&self, remote_root: &str) -> Result<()> {
        if !self.is_remote_dir(remote_root).await? {
            return self
                .sftp_call("delete", async |sftp| {
                    sftp.remove_file(remote_root.to_string()).await
                })
                .await;
        }
        let mut directories = vec![remote_root.to_string()];
        let mut stack = vec![remote_root.to_string()];
        while let Some(current) = stack.pop() {
            for entry in self.sftp_list(&current).await? {
                if entry.is_dir {
                    stack.push(entry.path.clone());
                    directories.push(entry.path);
                } else {
                    self.sftp_call("delete", async |sftp| {
                        sftp.remove_file(entry.path.clone()).await
                    })
                    .await?;
                }
            }
        }
        for directory in directories.iter().rev() {
            self.sftp_call("delete", async |sftp| {
                sftp.remove_dir(directory.clone()).await
            })
            .await?;
        }
        Ok(())
    }

    /// Creates a directory; `parents` behaves like `mkdir -p`.
    pub async fn sftp_mkdir(&self, remote_path: &str, parents: bool) -> Result<()> {
        let flag = if parents { "-p " } else { "" };
        if self
            .shell_op(
                &format!("mkdir {flag}-- {}", shell_quote(remote_path)),
                "mkdir",
            )
            .await?
        {
            return Ok(());
        }
        if !parents {
            return self
                .sftp_call("mkdir", async |sftp| {
                    sftp.create_dir(remote_path.to_string()).await
                })
                .await;
        }
        self.create_remote_dirs(&directory_chain(remote_path)).await
    }

    async fn create_remote_dirs(&self, dirs: &[String]) -> Result<()> {
        for dir in dirs {
            if split_remote(dir).1.is_empty() {
                continue;
            }
            if self.remote_exists(dir).await.unwrap_or(false) {
                continue;
            }
            self.sftp_call("mkdir", async |sftp| sftp.create_dir(dir.clone()).await)
                .await?;
        }
        Ok(())
    }

    /// SFTP rename (same filesystem).
    pub async fn sftp_rename(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.sftp_call("rename", async |sftp| {
            sftp.rename(old_path.to_string(), new_path.to_string())
                .await
        })
        .await
    }

    /// Move, including across filesystems (`mv -f`), falling back to rename,
    /// then copy + delete.
    pub async fn sftp_move(&self, old_path: &str, new_path: &str, recursive: bool) -> Result<()> {
        let command = format!(
            "mv -f -- {} {}",
            shell_quote(old_path),
            shell_quote(new_path)
        );
        if self.shell_op(&command, "move").await? {
            return Ok(());
        }
        let rename_error = match self.sftp_rename(old_path, new_path).await {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        let fallback = async {
            self.sftp_copy(old_path, new_path, recursive).await?;
            self.sftp_delete(old_path, recursive).await
        };
        fallback.await.map_err(|copy_error| {
            ProbeXError::app(format!(
                "sftp move failed: {} (and rename failed: {})",
                copy_error.message, rename_error.message
            ))
        })
    }

    /// Copies a remote entry to `dst_path` (the destination itself).
    pub async fn sftp_copy(&self, src_path: &str, dst_path: &str, recursive: bool) -> Result<()> {
        let flag = if recursive { "-r " } else { "" };
        let command = format!(
            "cp {flag}-- {} {}",
            shell_quote(src_path),
            shell_quote(dst_path)
        );
        if self.shell_op(&command, "copy").await? {
            return Ok(());
        }
        let stage = std::env::temp_dir().join(format!("probex_copy_{:08x}", rand::random::<u32>()));
        let name = remote_basename(src_path);
        let staged = stage.join(if name.is_empty() { "item".into() } else { name });
        let control = TransferControl::default();
        let result = async {
            self.sftp_download(src_path, &staged, recursive, &control)
                .await?;
            self.sftp_upload(&staged, dst_path, recursive, &control)
                .await
        }
        .await;
        let _ = std::fs::remove_dir_all(&stage);
        result
    }
}

/// Local directories and files under `local_root`, mapped under `remote_root`.
type LocalWalk = (Vec<String>, Vec<(PathBuf, String, u64)>);

fn walk_local(local_root: &Path, remote_root: &str) -> Result<LocalWalk> {
    let mut dirs = vec![remote_root.to_string()];
    let mut files = Vec::new();
    let mut stack = vec![(local_root.to_path_buf(), remote_root.to_string())];
    while let Some((local_dir, remote_dir)) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&local_dir)
            .map_err(|err| local_error("upload", &local_dir, err))?
            .flatten()
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let remote = join_remote_path(&remote_dir, &name);
            let path = entry.path();
            if path.is_dir() {
                dirs.push(remote.clone());
                stack.push((path, remote));
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push((path, remote, size));
            }
        }
    }
    Ok((dirs, files))
}

/// `_local_mirror_path`: where `remote_path` lands under `local_root`.
pub fn local_mirror_path(local_root: &Path, remote_root: &str, remote_path: &str) -> PathBuf {
    let root = remote_root.trim_end_matches('/');
    let relative = remote_path
        .strip_prefix(root)
        .map(|rest| rest.trim_start_matches('/'))
        .unwrap_or(remote_path);
    if relative.is_empty() || relative == "." {
        return local_root.to_path_buf();
    }
    relative
        .split('/')
        .filter(|part| !part.is_empty())
        .fold(local_root.to_path_buf(), |acc, part| acc.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_paths_and_sorting() {
        let root = Path::new("/l");
        assert_eq!(
            local_mirror_path(root, "/r", "/r/a/b.txt"),
            Path::new("/l/a/b.txt")
        );
        assert_eq!(local_mirror_path(root, "/r/", "/r"), Path::new("/l"));
        assert_eq!(local_mirror_path(root, "rel", "rel/x"), Path::new("/l/x"));
        let mut entries = vec![
            RemoteEntry {
                path: "b".into(),
                is_dir: false,
                size: None,
                modified_at: None,
            },
            RemoteEntry {
                path: "Z".into(),
                is_dir: true,
                size: None,
                modified_at: None,
            },
            RemoteEntry {
                path: "a".into(),
                is_dir: false,
                size: None,
                modified_at: None,
            },
        ];
        sort_entries(&mut entries);
        let names: Vec<_> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, ["Z", "a", "b"]);
    }
}
