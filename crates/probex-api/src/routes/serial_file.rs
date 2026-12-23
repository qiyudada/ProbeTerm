//! Conflict-checked text editing over a live serial shell.
//!
//! The device side is deliberately plain POSIX/BusyBox shell. A transaction
//! frames its response with random markers, carries the file's byte length and
//! SHA-256, and writes through a temporary file in the target directory. A
//! changed source file is rejected instead of silently overwritten.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::Extension;
use base64::Engine;
use probex_domain::{Actor, ErrorCode, ProbeXError};
use probex_runtime::{ids, Caller, Session};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::body::{ok, s, JsonBody};
use crate::error::{ApiError, ApiResult};
use crate::ApiState;

pub const MAX_SERIAL_EDITOR_FILE_BYTES: usize = 128 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(90);
const READ_CAPTURE_LIMIT: usize = MAX_SERIAL_EDITOR_FILE_BYTES + 1024 * 1024;
const WRITE_CAPTURE_LIMIT: usize = 4 * 1024 * 1024;
const WRITE_CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone)]
struct Markers {
    prefix: String,
    begin: String,
    meta: String,
    end: String,
}

impl Markers {
    fn new() -> Self {
        let prefix = format!("__PROBEX_{}", ids::new_id("sx"));
        Self {
            begin: format!("{prefix}_BEGIN__"),
            meta: format!("{prefix}_META__"),
            end: format!("{prefix}_END__"),
            prefix,
        }
    }
}

fn serial_session(state: &ApiState, id: &str) -> Result<Arc<Session>, ApiError> {
    let session = state.service.session_or_err(id)?;
    if session.kind() != "serial" {
        return Err(ApiError(ProbeXError::bad_request(
            "Session is not a serial session",
        )));
    }
    Ok(session)
}

fn validate_path(value: &str) -> Result<String, ApiError> {
    let path = value.trim();
    if path.is_empty() {
        return Err(ApiError(ProbeXError::bad_request("File path is required")));
    }
    if path.len() > 4096 {
        return Err(ApiError(ProbeXError::bad_request("File path is too long")));
    }
    if !path.starts_with('/') {
        return Err(ApiError(ProbeXError::bad_request(
            "Serial editor paths must be absolute",
        )));
    }
    if path.ends_with('/') || path.contains('\0') || path.contains('\r') || path.contains('\n') {
        return Err(ApiError(ProbeXError::bad_request("Invalid file path")));
    }
    Ok(path.to_string())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn temp_path(path: &str, prefix: &str) -> Result<String, ApiError> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    if name.is_empty() {
        return Err(ApiError(ProbeXError::bad_request("Invalid file path")));
    }
    let parent = if parent.is_empty() { "/" } else { parent };
    Ok(format!("{parent}/.{name}.{prefix}.tmp"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn read_script(path: &str, markers: &Markers) -> String {
    let p = shell_quote(&markers.prefix);
    let file = shell_quote(path);
    format!(
        "P={p}\n\
printf '\\n%s_BEGIN__\\n' \"$P\"\n\
if [ -L {file} ]; then\n\
 printf 'ERROR SYMLINK\\n'\n\
elif [ ! -f {file} ]; then\n\
 printf 'ERROR MISSING\\n'\n\
elif [ ! -r {file} ]; then\n\
 printf 'ERROR UNREADABLE\\n'\n\
else\n\
 S=$(wc -c < {file} 2>/dev/null)\n\
 if [ -z \"$S\" ]; then\n\
  printf 'ERROR SIZE\\n'\n\
 elif [ \"$S\" -gt {max} ]; then\n\
  printf 'ERROR TOO_LARGE %s\\n' \"$S\"\n\
 else\n\
  H=$(sha256sum < {file} 2>/dev/null)\n\
  H=${{H%% *}}\n\
  if [ -z \"$H\" ]; then\n\
   printf 'ERROR NO_SHA256\\n'\n\
  else\n\
   printf 'META %s %s\\n' \"$H\" \"$S\"\n\
   printf '%s_META__\\n' \"$P\"\n\
   cat {file}\n\
  fi\n\
 fi\n\
fi\n\
printf '\\n%s_END__\\n' \"$P\"",
        max = MAX_SERIAL_EDITOR_FILE_BYTES
    )
}

fn write_script(
    path: &str,
    temp: &str,
    expected_hash: &str,
    expected_size: u64,
    new_hash: &str,
    content: &[u8],
    markers: &Markers,
) -> String {
    let p = shell_quote(&markers.prefix);
    let file = shell_quote(path);
    let tmp = shell_quote(temp);
    let expected_hash = shell_quote(expected_hash);
    let new_hash = shell_quote(new_hash);
    let mut chunks = String::new();
    for chunk in content.chunks(WRITE_CHUNK_BYTES) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(chunk);
        chunks.push_str(&format!(
            "printf '%s' {} | base64 -d >> \"$T\" || W=1\n",
            shell_quote(&encoded)
        ));
    }
    format!(
        "P={p}\n\
printf '\\n%s_BEGIN__\\n' \"$P\"\n\
T={tmp}\n\
if [ -L {file} ]; then\n\
 printf 'ERROR SYMLINK\\n'\n\
elif [ ! -f {file} ]; then\n\
 printf 'ERROR MISSING\\n'\n\
elif [ ! -w {file} ]; then\n\
 printf 'ERROR UNWRITABLE\\n'\n\
else\n\
 C=$(sha256sum < {file} 2>/dev/null)\n\
 C=${{C%% *}}\n\
 CS=$(wc -c < {file} 2>/dev/null)\n\
 if [ -z \"$C\" ]; then\n\
  printf 'ERROR NO_SHA256\\n'\n\
 elif [ \"$C\" != {expected_hash} ] || [ \"$CS\" != {expected_size} ]; then\n\
  printf 'CONFLICT %s %s\\n' \"$C\" \"$CS\"\n\
 elif cp -p {file} \"$T\" 2>/dev/null || cp {file} \"$T\" 2>/dev/null; then\n\
  : > \"$T\"\n\
  if printf cHJvYmV4 | base64 -d >/dev/null 2>&1; then\n\
   W=0\n\
{chunks}   N=$(sha256sum < \"$T\" 2>/dev/null)\n\
   N=${{N%% *}}\n\
   NS=$(wc -c < \"$T\" 2>/dev/null)\n\
   if [ \"$W\" -ne 0 ]; then\n\
    rm -f \"$T\" 2>/dev/null\n\
    printf 'ERROR BASE64\\n'\n\
   elif [ \"$N\" != {new_hash} ] || [ \"$NS\" != {content_len} ]; then\n\
    rm -f \"$T\" 2>/dev/null\n\
    printf 'ERROR TEMP_HASH %s %s\\n' \"$N\" \"$NS\"\n\
   elif mv -f \"$T\" {file}; then\n\
    sync\n\
    F=$(sha256sum < {file} 2>/dev/null)\n\
    F=${{F%% *}}\n\
    FS=$(wc -c < {file} 2>/dev/null)\n\
    printf 'OK %s %s\\n' \"$F\" \"$FS\"\n\
   else\n\
    rm -f \"$T\" 2>/dev/null\n\
    printf 'ERROR RENAME\\n'\n\
   fi\n\
  else\n\
   rm -f \"$T\" 2>/dev/null\n\
   printf 'ERROR NO_BASE64\\n'\n\
  fi\n\
 else\n\
  printf 'ERROR TEMP\\n'\n\
 fi\n\
fi\n\
printf '\\n%s_END__\\n' \"$P\"",
        expected_size = expected_size,
        content_len = content.len()
    )
}

async fn run_shell(
    session: &Arc<Session>,
    script: String,
    markers: &Markers,
    timeout: Duration,
    capture_limit: usize,
) -> Result<Vec<u8>, ProbeXError> {
    let _write_guard = session.lock_writes().await;
    let (tap, mut rx) = session.tap();
    let outcome = async {
        let mut wire = script.replace('\n', "\r").into_bytes();
        wire.push(b'\r');
        session.write_locked(&Actor::Ui, wire).await?;
        let deadline = Instant::now() + timeout;
        let mut captured = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ProbeXError::new(
                    ErrorCode::Timeout,
                    "Serial file operation timed out",
                ));
            }
            let chunk = tokio::time::timeout(remaining, rx.recv())
                .await
                .map_err(|_| {
                    ProbeXError::new(ErrorCode::Timeout, "Serial file operation timed out")
                })?
                .ok_or_else(|| {
                    ProbeXError::new(
                        ErrorCode::SessionNotConnected,
                        "Serial session closed during file operation",
                    )
                })?;
            captured.extend_from_slice(&chunk);
            if captured.len() > capture_limit {
                return Err(serial_error(
                    "SERIAL_FILE_TOO_LARGE",
                    "Serial file response exceeded the capture limit",
                    413,
                ));
            }
            if find_bytes(&captured, markers.end.as_bytes()).is_some() {
                return Ok(captured);
            }
        }
    }
    .await;
    session.untap(tap);
    outcome
}

fn serial_error(code: &str, message: impl Into<String>, status: u16) -> ProbeXError {
    ProbeXError::new(ErrorCode::BadRequest, message)
        .with_details(json!({ "code": code, "httpStatus": status }))
}

fn retryable_serial_error(code: &str, message: impl Into<String>) -> ProbeXError {
    let mut error = serial_error(code, message, 502);
    error.retryable = true;
    error
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn skip_line_ending(bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(b"\r\n") {
        &bytes[2..]
    } else if bytes.starts_with(b"\n") || bytes.starts_with(b"\r") {
        &bytes[1..]
    } else {
        bytes
    }
}

fn transaction_body<'a>(output: &'a [u8], markers: &Markers) -> Result<&'a [u8], ProbeXError> {
    let begin = find_bytes(output, markers.begin.as_bytes()).ok_or_else(|| {
        retryable_serial_error(
            "SERIAL_FILE_NO_BEGIN",
            "Serial shell did not acknowledge the file operation",
        )
    })?;
    let body = &output[begin + markers.begin.len()..];
    let body = skip_line_ending(body);
    let end = find_bytes(body, markers.end.as_bytes()).ok_or_else(|| {
        retryable_serial_error(
            "SERIAL_FILE_NO_END",
            "Serial file operation ended before its response marker",
        )
    })?;
    Ok(&body[..end])
}

fn shell_error(line: &str) -> Option<ProbeXError> {
    let rest = line.strip_prefix("ERROR ")?;
    let (code, detail) = rest.split_once(' ').unwrap_or((rest, ""));
    let message = match code {
        "SYMLINK" => "Serial editor refuses to replace a symbolic link".to_string(),
        "MISSING" => "File does not exist on the device".to_string(),
        "UNREADABLE" => "File is not readable on the device".to_string(),
        "UNWRITABLE" => "File is not writable on the device".to_string(),
        "TOO_LARGE" => format!(
            "File is larger than the {} KiB serial editor limit{}",
            MAX_SERIAL_EDITOR_FILE_BYTES / 1024,
            if detail.is_empty() { String::new() } else { format!(" ({detail} bytes)") }
        ),
        "NO_SHA256" => "Device does not provide sha256sum; serial file editing is unavailable".to_string(),
        "NO_BASE64" => "Device does not provide BusyBox-compatible base64 decoding; serial file editing is unavailable".to_string(),
        "TEMP" => "Could not create a temporary file beside the target".to_string(),
        "TEMP_HASH" => "Temporary file hash did not match the edited content".to_string(),
        "BASE64" => "Device could not decode the uploaded file content".to_string(),
        "RENAME" => "Temporary file was written but could not replace the target".to_string(),
        other => format!("Serial file operation failed: {other}"),
    };
    Some(serial_error(
        &format!("SERIAL_FILE_{code}"),
        message,
        if code == "MISSING" { 404 } else { 400 },
    ))
}

fn parse_read_response(
    output: &[u8],
    markers: &Markers,
) -> Result<(String, String, u64), ProbeXError> {
    let body = transaction_body(output, markers)?;
    let meta_at = find_bytes(body, markers.meta.as_bytes()).ok_or_else(|| {
        retryable_serial_error(
            "SERIAL_FILE_NO_META",
            "Serial file response had no metadata marker",
        )
    })?;
    let metadata = String::from_utf8_lossy(&body[..meta_at]);
    let mut meta_line = None;
    for line in metadata.lines() {
        let line = line.trim();
        if line.starts_with("ERROR ") {
            return Err(shell_error(line).unwrap());
        }
        if line.starts_with("META ") {
            meta_line = Some(line);
        }
    }
    let meta_line = meta_line.ok_or_else(|| {
        retryable_serial_error(
            "SERIAL_FILE_NO_METADATA",
            "Serial file response had no hash and size",
        )
    })?;
    let mut parts = meta_line.split_whitespace();
    let _ = parts.next();
    let expected_hash = parts.next().unwrap_or("").to_string();
    let size = parts
        .next()
        .and_then(|value| value.parse::<usize>().ok())
        .ok_or_else(|| {
            retryable_serial_error(
                "SERIAL_FILE_BAD_SIZE",
                "Serial file response had an invalid size",
            )
        })?;
    if expected_hash.len() != 64 || !expected_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(retryable_serial_error(
            "SERIAL_FILE_BAD_HASH",
            "Serial file response had an invalid SHA-256 value",
        ));
    }
    if size > MAX_SERIAL_EDITOR_FILE_BYTES {
        return Err(serial_error(
            "SERIAL_FILE_TOO_LARGE",
            format!(
                "File is larger than the {} KiB serial editor limit",
                MAX_SERIAL_EDITOR_FILE_BYTES / 1024
            ),
            413,
        ));
    }
    let content_start = skip_line_ending(&body[meta_at + markers.meta.len()..]);
    if content_start.len() < size {
        return Err(retryable_serial_error(
            "SERIAL_FILE_TRUNCATED",
            "Serial file response ended before the complete file arrived",
        ));
    }
    let content = &content_start[..size];
    let actual_hash = sha256_hex(content);
    if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
        return Err(retryable_serial_error(
            "SERIAL_FILE_CORRUPTED",
            "Serial file content changed or log output interrupted the transfer",
        ));
    }
    let text = std::str::from_utf8(content).map_err(|_| {
        serial_error(
            "SERIAL_FILE_NOT_UTF8",
            "Serial file is not valid UTF-8 text",
            415,
        )
    })?;
    if text.as_bytes().contains(&0) {
        return Err(serial_error(
            "SERIAL_FILE_BINARY",
            "Serial file contains NUL bytes and is not text",
            415,
        ));
    }
    Ok((text.to_string(), expected_hash, size as u64))
}

fn parse_write_response(output: &[u8], markers: &Markers) -> Result<(String, u64), ProbeXError> {
    let body = transaction_body(output, markers)?;
    for line in String::from_utf8_lossy(body).lines() {
        let line = line.trim();
        if line.starts_with("ERROR ") {
            return Err(shell_error(line).unwrap());
        }
        if let Some(rest) = line.strip_prefix("CONFLICT ") {
            let mut parts = rest.split_whitespace();
            let hash = parts.next().unwrap_or("");
            let size = parts
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let error = ProbeXError::new(
                ErrorCode::SessionBusy,
                "File changed on the device since it was opened; reload before saving",
            )
            .with_details(json!({
                "code": "SERIAL_FILE_CONFLICT",
                "httpStatus": 409,
                "hash": hash,
                "size": size,
            }));
            return Err(error);
        }
        if let Some(rest) = line.strip_prefix("OK ") {
            let mut parts = rest.split_whitespace();
            let hash = parts.next().unwrap_or("").to_string();
            let size = parts
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(|| {
                    retryable_serial_error(
                        "SERIAL_FILE_BAD_WRITE_RESULT",
                        "Serial write returned an invalid size",
                    )
                })?;
            return Ok((hash, size));
        }
    }
    Err(retryable_serial_error(
        "SERIAL_FILE_NO_WRITE_RESULT",
        "Serial write finished without a result",
    ))
}

async fn read_once(
    session: &Arc<Session>,
    path: &str,
) -> Result<(String, String, u64), ProbeXError> {
    let markers = Markers::new();
    let script = read_script(path, &markers);
    let output = run_shell(session, script, &markers, READ_TIMEOUT, READ_CAPTURE_LIMIT).await?;
    parse_read_response(&output, &markers)
}

pub async fn read(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = serial_session(&state, &id)?;
    if !matches!(caller, Caller::Master) {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::Forbidden,
            "Serial file editing is available only in the desktop app",
        )));
    }
    let path = validate_path(&s(&body, "path"))?;
    let mut last_error = None;
    for _ in 0..3 {
        match read_once(&session, &path).await {
            Ok((content, hash, size)) => {
                session.audit(
                    &Actor::Ui,
                    "serial_file.read",
                    json!({ "path": path, "bytes": size, "sha256": hash }),
                    "ok",
                );
                return Ok(ok(json!({
                    "ok": true,
                    "path": path,
                    "content": content,
                    "hash": hash,
                    "size": size,
                    "algorithm": "sha256",
                })));
            }
            Err(error) if error.retryable => last_error = Some(error),
            Err(error) => return Err(ApiError(error)),
        }
    }
    Err(ApiError(last_error.unwrap_or_else(|| {
        retryable_serial_error("SERIAL_FILE_RETRY_FAILED", "Serial file read failed")
    })))
}

pub async fn write(
    State(state): State<ApiState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> ApiResult {
    let session = serial_session(&state, &id)?;
    if !matches!(caller, Caller::Master) {
        return Err(ApiError(ProbeXError::new(
            ErrorCode::Forbidden,
            "Serial file editing is available only in the desktop app",
        )));
    }
    let path = validate_path(&s(&body, "path"))?;
    let content = body
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError(ProbeXError::bad_request("File content is required")))?;
    if content.len() > MAX_SERIAL_EDITOR_FILE_BYTES {
        return Err(ApiError(serial_error(
            "SERIAL_FILE_TOO_LARGE",
            format!(
                "Edited file is larger than the {} KiB serial editor limit",
                MAX_SERIAL_EDITOR_FILE_BYTES / 1024
            ),
            413,
        )));
    }
    let expected_hash = s(&body, "hash");
    if expected_hash.len() != 64 || !expected_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError(ProbeXError::bad_request(
            "A valid SHA-256 hash is required for conflict checking",
        )));
    }
    let expected_size = body
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| ApiError(ProbeXError::bad_request("Original file size is required")))?;
    let content_bytes = content.as_bytes();
    let new_hash = sha256_hex(content_bytes);
    let markers = Markers::new();
    let temp = temp_path(&path, &markers.prefix)?;
    let script = write_script(
        &path,
        &temp,
        &expected_hash,
        expected_size,
        &new_hash,
        content_bytes,
        &markers,
    );
    let output = run_shell(
        &session,
        script,
        &markers,
        WRITE_TIMEOUT,
        WRITE_CAPTURE_LIMIT,
    )
    .await?;
    let (hash, size) = parse_write_response(&output, &markers)?;
    session.audit(
        &Actor::Ui,
        "serial_file.write",
        json!({ "path": path, "bytes": size, "sha256": hash }),
        "ok",
    );
    Ok(ok(json!({
        "ok": true,
        "path": path,
        "hash": hash,
        "size": size,
        "algorithm": "sha256",
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_handles_config_paths() {
        assert_eq!(
            shell_quote("/etc/config/wireless"),
            "'/etc/config/wireless'"
        );
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn markers_are_not_literal_in_the_command_prefix_use() {
        let markers = Markers::new();
        let script = read_script("/etc/config/wireless", &markers);
        assert!(script.contains("P='__PROBEX_sx_"));
        assert!(!script.contains(&markers.begin));
        assert!(!script.contains(&markers.meta));
        assert!(!script.contains(&markers.end));
    }

    #[test]
    fn parse_read_uses_the_declared_length_and_hash() {
        let markers = Markers::new();
        let content = b"config wifi-device 'radio0'\r\n";
        let hash = sha256_hex(content);
        let mut output = b"echoed command\r\n".to_vec();
        output.extend_from_slice(format!("\r\n{}\r\n", markers.begin).as_bytes());
        output.extend_from_slice(format!("META {hash} {}\r\n", content.len()).as_bytes());
        output.extend_from_slice(format!("{}\r\n", markers.meta).as_bytes());
        output.extend_from_slice(content);
        output.extend_from_slice(format!("\r\n{}\r\n", markers.end).as_bytes());
        let (text, parsed_hash, size) = parse_read_response(&output, &markers).unwrap();
        assert_eq!(text.as_bytes(), content);
        assert_eq!(parsed_hash, hash);
        assert_eq!(size, content.len() as u64);
    }

    #[test]
    fn interleaved_log_output_fails_hash_validation_for_retry() {
        let markers = Markers::new();
        let content = b"config wifi-device 'radio0'\r\n";
        let hash = sha256_hex(content);
        let mut output = format!("\r\n{}\r\n", markers.begin).into_bytes();
        output.extend_from_slice(format!("META {hash} {}\r\n", content.len()).as_bytes());
        output.extend_from_slice(format!("{}\r\n", markers.meta).as_bytes());
        output.extend_from_slice(b"[  12.3] driver log\r\n");
        output.extend_from_slice(content);
        output.extend_from_slice(format!("\r\n{}\r\n", markers.end).as_bytes());
        let error = parse_read_response(&output, &markers).unwrap_err();
        assert_eq!(error.wire_code(), "SERIAL_FILE_CORRUPTED");
        assert!(error.retryable);
    }

    #[test]
    fn conflict_is_a_409_with_device_hash_and_size() {
        let markers = Markers::new();
        let mut output = format!("\r\n{}\r\n", markers.begin).into_bytes();
        output.extend_from_slice(b"CONFLICT abcdef 42\r\n");
        output.extend_from_slice(format!("\r\n{}\r\n", markers.end).as_bytes());
        let error = parse_write_response(&output, &markers).unwrap_err();
        assert_eq!(error.wire_code(), "SERIAL_FILE_CONFLICT");
        assert_eq!(error.code.http_status(), 409);
        assert_eq!(error.details.as_ref().unwrap()["size"], 42);
    }

    #[test]
    fn write_script_uses_atomic_same_directory_temp() {
        let markers = Markers::new();
        let temp = temp_path("/etc/config/wireless", &markers.prefix).unwrap();
        assert_eq!(
            temp,
            format!("/etc/config/.wireless.{}.tmp", markers.prefix)
        );
        let script = write_script(
            "/etc/config/wireless",
            &temp,
            &"0".repeat(64),
            10,
            &"1".repeat(64),
            b"abc",
            &markers,
        );
        assert!(script.contains("cp -p '/etc/config/wireless'"));
        assert!(script.contains("mv -f \"$T\" '/etc/config/wireless'"));
        assert!(script.contains("base64 -d"));
    }
}
