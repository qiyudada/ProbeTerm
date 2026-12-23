//! `tool ssh|telnet|rdp|ftp|sftp`: one-shot remote operations on top of
//! `probex_device::protocols`.

use std::io::{Read, Write};
use std::time::Duration;

use probex_device::protocols::rdp::{self, RdpTarget};
use probex_device::protocols::ssh::{self, HostKeyPolicy, SshConnectOptions};
use probex_device::protocols::telnet::{self, TelnetConnectOptions};
use probex_device::protocols::tools::current_system;
use probex_device::protocols::{ftp, sftp, SftpContext, TransferControl};
use probex_domain::ProbeXError;
use probex_storage::logging_utils::SessionLogger;
use serde_json::{json, Value};

use crate::args::{
    tri, FtpArgs, FtpCommand, FtpConn, RdpArgs, RemoteLogArgs, SftpArgs, SftpCommand, SftpConn,
    SshArgs, TelnetArgs, ToolArgs, ToolCommand,
};
use crate::output::{cell, render_table, write_json, CliError, CmdResult, Io};
use crate::serial_cmds::EnvDefaults;

/// Transfers have no CLI deadline beyond this.
const TRANSFER_TIMEOUT_SECS: f64 = 3600.0;

pub fn tool(args: ToolArgs, io: &mut Io<'_>) -> CmdResult {
    match args.command {
        ToolCommand::Ssh(a) => tool_ssh(a, io),
        ToolCommand::Telnet(a) => tool_telnet(a, io),
        ToolCommand::Rdp(a) => tool_rdp(a, io),
        ToolCommand::Ftp(a) => tool_ftp(a, io),
        ToolCommand::Sftp(a) => tool_sftp(a, io),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, CliError> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| CliError::failed(format!("Cannot start the async runtime: {e}")))
}

fn block_on<T>(
    future: impl std::future::Future<Output = Result<T, ProbeXError>>,
) -> Result<T, CliError> {
    runtime()?.block_on(future).map_err(CliError::from)
}

// ── one-shot commands (ssh, telnet) ──────────────────────────────────────────

/// `RemoteCommandResult`.
struct RemoteResult {
    command: String,
    stdout: String,
    stderr: String,
    exit_code: i32,
}

pub(crate) fn sanitize_log_name(text: &str) -> String {
    let mut out = String::new();
    let mut last_was_sub = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            out.push(ch);
            last_was_sub = false;
        } else if !last_was_sub {
            out.push('_');
            last_was_sub = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "session".into()
    } else {
        trimmed.to_string()
    }
}

fn protocol_logger(log: &RemoteLogArgs, protocol: &str, host: &str) -> Option<SessionLogger> {
    let env = EnvDefaults::load();
    if !tri(log.log, log.no_log).unwrap_or(true) {
        return None;
    }
    let dir = env.log_dir(log.log_dir.as_deref());
    SessionLogger::new(&dir, &format!("{protocol}_{}", sanitize_log_name(host)), 0).ok()
}

fn write_result_log(
    logger: Option<SessionLogger>,
    protocol: &str,
    target: &str,
    result: &RemoteResult,
) {
    let Some(mut logger) = logger else { return };
    let _ = logger.write_line(&format!(
        "[META] protocol={protocol} target={target} exit_code={}",
        result.exit_code
    ));
    let _ = logger.write_line(&format!("[TX] {}", result.command));
    for line in result
        .stdout
        .trim_end_matches('\n')
        .lines()
        .filter(|_| !result.stdout.is_empty())
    {
        let _ = logger.write_line(&format!("[RX] {line}"));
    }
    for line in result
        .stderr
        .trim_end_matches('\n')
        .lines()
        .filter(|_| !result.stderr.is_empty())
    {
        let _ = logger.write_line(&format!("[ERR] {line}"));
    }
    let _ = logger.close();
}

fn print_result(result: &RemoteResult, io: &mut Io<'_>) -> CmdResult {
    for (text, sink) in [(&result.stdout, 0), (&result.stderr, 1)] {
        if text.is_empty() {
            continue;
        }
        let writer: &mut dyn Write = if sink == 0 {
            &mut *io.out
        } else {
            &mut *io.err
        };
        write!(writer, "{text}")?;
        if !text.ends_with('\n') {
            writeln!(writer)?;
        }
    }
    writeln!(
        io.out,
        "Command finished with exit code {}",
        result.exit_code
    )?;
    Ok(if result.exit_code == 0 {
        0
    } else {
        result.exit_code
    })
}

fn tool_ssh(args: SshArgs, io: &mut Io<'_>) -> CmdResult {
    let strict = tri(
        args.strict_host_key_checking,
        args.no_strict_host_key_checking,
    )
    .unwrap_or(false);
    ssh::validate_host(&args.host)?;
    let options = SshConnectOptions {
        host: args.host.clone(),
        port: args.port,
        username: args.user.clone().unwrap_or_default().trim().to_string(),
        password: args.password.clone().filter(|p| !p.is_empty()),
        key_file: args.key_file.clone(),
        command: args.command.clone(),
        get_pty: tri(args.get_pty, args.no_get_pty).unwrap_or(false),
        host_key_policy: if strict {
            HostKeyPolicy::Strict
        } else {
            HostKeyPolicy::Off
        },
        timeout: Duration::from_secs_f64(args.timeout.max(1.0)),
        interactive_password_prompt: false,
        ..SshConnectOptions::default()
    };
    let logger = protocol_logger(&args.log, "ssh", &args.host);
    let command = args.command.clone();
    let output = block_on(async move {
        let session = ssh::connect_client(options).await?;
        let output = session.exec(&command).await;
        session.close().await;
        output
    })?;
    let result = RemoteResult {
        command: args.command.clone(),
        stdout: output.stdout_text(),
        stderr: output.stderr_text(),
        exit_code: output.exit_code.map(|c| c as i32).unwrap_or(-1),
    };
    write_result_log(
        logger,
        "ssh",
        &format!("{}:{}", args.host, args.port),
        &result,
    );
    print_result(&result, io)
}

fn tool_telnet(args: TelnetArgs, io: &mut Io<'_>) -> CmdResult {
    let encoding = args.encoding.to_ascii_lowercase().replace('_', "-");
    if !matches!(encoding.as_str(), "utf-8" | "utf8") {
        writeln!(
            io.err,
            "Note: only UTF-8 decoding is supported; --encoding {} is ignored.",
            args.encoding
        )?;
    }
    let options = TelnetConnectOptions {
        host: args.host.clone(),
        port: args.port,
        username: args.user.clone().filter(|u| !u.is_empty()),
        password: args.password.clone().filter(|p| !p.is_empty()),
        command: Some(args.command.clone()),
        prompt: args.prompt.clone(),
        login_prompt: args.login_prompt.clone(),
        password_prompt: args.password_prompt.clone(),
        timeout: Duration::from_secs_f64(args.timeout.max(0.1)),
    };
    let logger = protocol_logger(&args.log, "telnet", &args.host);
    let stdout = block_on(telnet::run_command(options))?;
    let result = RemoteResult {
        command: args.command.clone(),
        stdout,
        stderr: String::new(),
        exit_code: 0,
    };
    write_result_log(
        logger,
        "telnet",
        &format!("{}:{}", args.host, args.port),
        &result,
    );
    print_result(&result, io)
}

fn tool_rdp(args: RdpArgs, io: &mut Io<'_>) -> CmdResult {
    let target = RdpTarget {
        host: args.host.clone(),
        port: args.port,
        username: args.user.clone().filter(|u| !u.is_empty()),
        password: args.password.clone().filter(|p| !p.is_empty()),
        fullscreen: args.fullscreen && !args.windowed,
    };
    let system = current_system();
    let workspace = probex_device::protocols::tools::default_workspace_dir();
    let resolved = rdp::resolve_client(workspace.as_deref());
    let binary = resolved.clone().unwrap_or_else(|_| {
        if system == "windows" {
            "mstsc".into()
        } else {
            "xfreerdp".into()
        }
    });
    // The password never reaches the terminal (or scrollback).
    let preview = RdpTarget {
        password: target.password.as_ref().map(|_| "***".to_string()),
        ..target.clone()
    };
    let command = rdp::format_command(&rdp::build_command(&preview, &binary, system), system);
    writeln!(io.out, "Native client: {command}")?;
    if args.print_command {
        return Ok(0);
    }
    if resolved.is_err() {
        return Err(CliError::failed(format!(
            "No native RDP client found. Expected command: {command}"
        )));
    }
    let pid = rdp::launch(&target, workspace.as_deref())?;
    writeln!(
        io.out,
        "RDP client launched for {}:{} (pid={pid})",
        args.host, args.port
    )?;
    Ok(0)
}

// ── ftp ──────────────────────────────────────────────────────────────────────

fn ftp_body(host: &str, conn: &FtpConn) -> Value {
    json!({
        "host": host,
        "port": conn.port,
        "username": conn.user.clone().unwrap_or_default(),
        "password": conn.password.clone().unwrap_or_default(),
        "timeout": conn.timeout,
        "passive": !conn.active || conn.passive,
        "transferTimeout": TRANSFER_TIMEOUT_SECS,
    })
}

fn with(mut body: Value, extra: Value) -> Value {
    if let (Value::Object(map), Value::Object(more)) = (&mut body, extra) {
        map.extend(more);
    }
    body
}

fn tool_ftp(args: FtpArgs, io: &mut Io<'_>) -> CmdResult {
    match args.command {
        FtpCommand::Ls {
            host,
            conn,
            path,
            json,
        } => {
            let result = block_on(ftp::ftp_list(&with(
                ftp_body(&host, &conn),
                json!({ "path": path }),
            )))?;
            print_listing(&result, "FTP", &path, json, io)
        }
        FtpCommand::Upload {
            host,
            local_path,
            remote_path,
            conn,
        } => {
            let body = with(
                ftp_body(&host, &conn),
                json!({ "localPath": local_path.display().to_string(), "remotePath": remote_path }),
            );
            let result = block_on(ftp::ftp_upload(&body, TransferControl::default()))?;
            write!(io.out, "{}", cell(result.get("output")))?;
            Ok(0)
        }
        FtpCommand::Download {
            host,
            remote_path,
            local_path,
            conn,
        } => {
            let body = with(
                ftp_body(&host, &conn),
                json!({ "localPath": local_path.display().to_string(), "remotePath": remote_path }),
            );
            let result = block_on(ftp::ftp_download(&body, TransferControl::default()))?;
            write!(io.out, "{}", cell(result.get("output")))?;
            Ok(0)
        }
        FtpCommand::Delete {
            host,
            remote_path,
            conn,
        } => {
            let body = with(ftp_body(&host, &conn), json!({ "remotePath": remote_path }));
            block_on(ftp::ftp_delete(&body))?;
            writeln!(io.out, "Deleted ftp://{host}:{}/{remote_path}", conn.port)?;
            Ok(0)
        }
    }
}

/// `{protocol, path, entries}` with `--json`, else a table.
fn print_listing(
    result: &Value,
    protocol: &str,
    path: &str,
    json: bool,
    io: &mut Io<'_>,
) -> CmdResult {
    let empty = Vec::new();
    let entries = result
        .get("entries")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    if json {
        write_json(
            io,
            &json!({ "protocol": protocol.to_ascii_lowercase(), "path": path, "entries": entries }),
        )?;
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            vec![
                cell(entry.get("type")),
                cell(entry.get("path")),
                cell(entry.get("size")),
                cell(entry.get("modifiedAt")),
            ]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(
            &format!("{protocol} Listing: {path}"),
            &["Type", "Path", "Size", "Modified"],
            &rows
        )
    )?;
    Ok(0)
}

// ── sftp ─────────────────────────────────────────────────────────────────────

fn sftp_body(host: &str, conn: &SftpConn) -> Value {
    let strict = tri(
        conn.strict_host_key_checking,
        conn.no_strict_host_key_checking,
    )
    .unwrap_or(false);
    json!({
        "host": host,
        "port": conn.port,
        "username": conn.user.clone().unwrap_or_default(),
        "password": conn.password.clone().unwrap_or_default(),
        "keyFile": conn.key_file.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        "timeout": conn.timeout,
        "strictHostKeyChecking": strict,
        "transferTimeout": TRANSFER_TIMEOUT_SECS,
    })
}

fn sftp_context() -> SftpContext {
    SftpContext {
        sessions: None,
        control: TransferControl::default(),
        known_hosts_path: None,
        identity_files: None,
        use_agent: None,
    }
}

fn url(host: &str, conn: &SftpConn, path: &str) -> String {
    format!("sftp://{host}:{}/{path}", conn.port)
}

fn done(io: &mut Io<'_>, json: bool, payload: Value, text: String) -> CmdResult {
    if json {
        write_json(io, &payload)?;
    } else {
        writeln!(io.out, "{text}")?;
    }
    Ok(0)
}

fn tool_sftp(args: SftpArgs, io: &mut Io<'_>) -> CmdResult {
    let ctx = sftp_context();
    match args.command {
        SftpCommand::Ls { host, conn, path } => {
            let result = block_on(sftp::sftp_list(
                &with(sftp_body(&host, &conn), json!({ "path": path })),
                &ctx,
            ))?;
            print_listing(&result, "SFTP", &path, conn.json, io)
        }
        SftpCommand::Upload {
            host,
            local_path,
            remote_path,
            conn,
            recursive,
        } => {
            let local = local_path.display().to_string();
            let body = with(
                sftp_body(&host, &conn),
                json!({ "localPath": local, "remotePath": remote_path, "recursive": recursive }),
            );
            block_on(sftp::sftp_upload(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "protocol": "sftp", "localPath": local, "remotePath": remote_path, "recursive": recursive}),
                format!("Uploaded {local} -> {}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Download {
            host,
            remote_path,
            local_path,
            conn,
            recursive,
        } => {
            let local = local_path.display().to_string();
            let body = with(
                sftp_body(&host, &conn),
                json!({ "localPath": local, "remotePath": remote_path, "recursive": recursive }),
            );
            block_on(sftp::sftp_download(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "protocol": "sftp", "remotePath": remote_path, "localPath": local, "recursive": recursive}),
                format!("Downloaded {} -> {local}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Delete {
            host,
            remote_path,
            conn,
            recursive,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "recursive": recursive }),
            );
            block_on(sftp::sftp_delete(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "remotePath": remote_path, "recursive": recursive}),
                format!("Deleted {}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Mkdir {
            host,
            remote_path,
            conn,
            parents,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "parents": parents }),
            );
            block_on(sftp::sftp_mkdir(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "path": remote_path, "parents": parents}),
                format!("Created {}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Rename {
            host,
            remote_path,
            new_path,
            conn,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "newPath": new_path }),
            );
            block_on(sftp::sftp_rename(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "fromPath": remote_path, "toPath": new_path}),
                format!("Renamed {} -> {new_path}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Move {
            host,
            remote_path,
            new_path,
            conn,
            recursive,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "newPath": new_path, "recursive": recursive }),
            );
            block_on(sftp::sftp_move(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "fromPath": remote_path, "toPath": new_path, "recursive": recursive}),
                format!("Moved {} -> {new_path}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Copy {
            host,
            remote_path,
            new_path,
            conn,
            recursive,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "newPath": new_path, "recursive": recursive }),
            );
            block_on(sftp::sftp_copy(&body, &ctx))?;
            done(
                io,
                conn.json,
                json!({"ok": true, "fromPath": remote_path, "toPath": new_path, "recursive": recursive}),
                format!("Copied {} -> {new_path}", url(&host, &conn, &remote_path)),
            )
        }
        SftpCommand::Cat {
            host,
            remote_path,
            conn,
        } => {
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path }),
            );
            let result = block_on(sftp::sftp_read(&body, &ctx))?;
            let content = cell(result.get("content"));
            if conn.json {
                let line =
                    serde_json::to_string(&json!({ "path": remote_path, "content": content }))
                        .unwrap_or_default();
                writeln!(io.out, "{line}")?;
            } else {
                write!(io.out, "{content}")?;
            }
            Ok(0)
        }
        SftpCommand::Write {
            host,
            remote_path,
            conn,
            content,
        } => {
            let content = match content {
                Some(content) => content,
                None => {
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                }
            };
            let body = with(
                sftp_body(&host, &conn),
                json!({ "remotePath": remote_path, "content": content }),
            );
            block_on(sftp::sftp_write(&body, &ctx))?;
            writeln!(
                io.out,
                "Wrote {} bytes -> {}",
                content.chars().count(),
                url(&host, &conn, &remote_path)
            )?;
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_names_are_sanitized_like_python() {
        assert_eq!(sanitize_log_name("10.0.0.1"), "10.0.0.1");
        assert_eq!(sanitize_log_name("host name/x"), "host_name_x");
        assert_eq!(sanitize_log_name("@@"), "session");
    }

    #[test]
    fn failing_remote_command_exits_with_its_code() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let result = RemoteResult {
            command: "false".into(),
            stdout: "partial".into(),
            stderr: "boom\n".into(),
            exit_code: 3,
        };
        let code = print_result(&result, &mut Io::new(&mut out, &mut err)).unwrap();
        assert_eq!(code, 3);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "partial\nCommand finished with exit code 3\n"
        );
        assert_eq!(String::from_utf8(err).unwrap(), "boom\n");
    }

    #[test]
    fn listing_json_has_the_python_shape() {
        let result = json!({"entries": [{"path": "a", "type": "file", "isDir": false, "size": 1, "modifiedAt": null}]});
        let mut out = Vec::new();
        let mut err = Vec::new();
        print_listing(
            &result,
            "SFTP",
            "/tmp",
            true,
            &mut Io::new(&mut out, &mut err),
        )
        .unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["protocol"], "sftp");
        assert_eq!(parsed["path"], "/tmp");
        assert_eq!(parsed["entries"][0]["isDir"], false);
    }
}
