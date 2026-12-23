//! RDP: build the native client command (mstsc / xfreerdp / remmina) and the
//! `/api/rdp/preview` payload. RDP is the one protocol that still launches the
//! OS client rather than being implemented in-process.

use std::path::{Path, PathBuf};

use probex_domain::{ProbeXError, Result};
use serde_json::{json, Value};

use super::common::{body_number, body_truthy, optional_string, required_string};
use super::tools::{current_system, find_executable, require_tool};

/// Target of one RDP launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpTarget {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub fullscreen: bool,
}

impl RdpTarget {
    /// Reads `{host, port?, username?, password?, fullscreen?}`.
    pub fn from_body(body: &Value) -> Result<Self> {
        let host = required_string(body, "host")?;
        let port = body_number(body, "port")
            .filter(|p| *p >= 1.0 && *p <= 65535.0)
            .map(|p| p as u16)
            .unwrap_or(3389);
        Ok(Self {
            host,
            port,
            username: optional_string(body, "username"),
            password: optional_string(body, "password"),
            fullscreen: body_truthy(body, "fullscreen"),
        })
    }
}

/// Which client family the binary is; the flags differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpClientKind {
    Mstsc,
    FreeRdp,
    Remmina,
}

impl RdpClientKind {
    pub fn detect(binary: &Path, system: &str) -> Self {
        let base = binary
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if base.contains("remmina") {
            Self::Remmina
        } else if system == "windows" || base.contains("mstsc") {
            Self::Mstsc
        } else {
            Self::FreeRdp
        }
    }
}

/// `RdpEngine.build_command` as argv (never a shell string).
pub fn build_command(target: &RdpTarget, binary: &Path, system: &str) -> Vec<String> {
    let binary_text = binary.display().to_string();
    let server = format!("/v:{}:{}", target.host, target.port);
    match RdpClientKind::detect(binary, system) {
        RdpClientKind::Mstsc => {
            let mut argv = vec![binary_text, server];
            if target.fullscreen {
                argv.push("/f".into());
            }
            argv
        }
        RdpClientKind::FreeRdp => {
            let mut argv = vec![binary_text, server];
            if let Some(user) = &target.username {
                argv.push(format!("/u:{user}"));
            }
            if let Some(password) = &target.password {
                argv.push(format!("/p:{password}"));
            }
            argv.push("/cert:ignore".into());
            if target.fullscreen {
                argv.push("/f".into());
            }
            argv
        }
        RdpClientKind::Remmina => {
            let user = target
                .username
                .as_ref()
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            vec![
                binary_text,
                "-c".into(),
                format!("rdp://{user}{}:{}", target.host, target.port),
            ]
        }
    }
}

/// The manifest's `rdp.launch` program, falling back to other Linux clients.
pub fn resolve_client(workspace_dir: Option<&Path>) -> Result<PathBuf> {
    match require_tool("rdp.launch", workspace_dir) {
        Ok(path) => Ok(path),
        Err(err) => {
            if current_system() != "windows" {
                for name in ["xfreerdp3", "xfreerdp", "wlfreerdp", "remmina"] {
                    if let Some(path) = find_executable(name, &[]) {
                        return Ok(path);
                    }
                }
            }
            Err(err)
        }
    }
}

/// `_format_subprocess_command`: `list2cmdline` on Windows, space-join elsewhere.
pub fn format_command(argv: &[String], system: &str) -> String {
    if system != "windows" {
        return argv.join(" ");
    }
    argv.iter()
        .map(|arg| list2cmdline_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn list2cmdline_arg(arg: &str) -> String {
    let needs_quote = arg.is_empty() || arg.contains(' ') || arg.contains('\t');
    let mut out = String::new();
    if needs_quote {
        out.push('"');
    }
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(if needs_quote {
        backslashes * 2
    } else {
        backslashes
    }));
    if needs_quote {
        out.push('"');
    }
    out
}

/// `/api/rdp/preview`: `{ clientCommand, host, port }`. The password is never
/// included in the preview, as before.
pub fn rdp_preview(body: &Value, workspace_dir: Option<&Path>) -> Result<Value> {
    let mut target = RdpTarget::from_body(body)?;
    target.password = None;
    let binary = resolve_client(workspace_dir)?;
    let system = current_system();
    let argv = build_command(&target, &binary, system);
    Ok(json!({
        "clientCommand": format_command(&argv, system),
        "host": target.host,
        "port": target.port,
    }))
}

/// Launches the client detached and returns its PID.
pub fn launch(target: &RdpTarget, workspace_dir: Option<&Path>) -> Result<u32> {
    let binary = resolve_client(workspace_dir)?;
    let argv = build_command(target, &binary, current_system());
    super::editor::spawn_detached(&argv[0], &argv[1..]).map_err(|err| {
        ProbeXError::app(format!(
            "No native RDP client could be launched: {}",
            err.message
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> RdpTarget {
        RdpTarget {
            host: "10.0.0.5".into(),
            port: 3390,
            username: Some("admin".into()),
            password: Some("pw".into()),
            fullscreen: true,
        }
    }

    #[test]
    fn windows_command_uses_mstsc_flags_only() {
        let argv = build_command(&target(), Path::new("mstsc"), "windows");
        assert_eq!(argv, ["mstsc", "/v:10.0.0.5:3390", "/f"]);
    }

    #[test]
    fn freerdp_command_carries_credentials() {
        let argv = build_command(&target(), Path::new("/usr/bin/xfreerdp"), "linux");
        assert_eq!(
            argv,
            [
                "/usr/bin/xfreerdp",
                "/v:10.0.0.5:3390",
                "/u:admin",
                "/p:pw",
                "/cert:ignore",
                "/f"
            ]
        );
        let remmina = build_command(&target(), Path::new("/usr/bin/remmina"), "linux");
        assert_eq!(
            remmina,
            ["/usr/bin/remmina", "-c", "rdp://admin@10.0.0.5:3390"]
        );
    }

    #[test]
    fn format_command_quotes_on_windows() {
        let argv = vec!["C:\\Program Files\\x.exe".to_string(), "/v:h:1".to_string()];
        assert_eq!(
            format_command(&argv, "windows"),
            "\"C:\\Program Files\\x.exe\" /v:h:1"
        );
        assert_eq!(
            format_command(&argv, "linux"),
            "C:\\Program Files\\x.exe /v:h:1"
        );
    }

    #[test]
    fn target_from_body_defaults_port() {
        let t = RdpTarget::from_body(&json!({"host": "h"})).unwrap();
        assert_eq!(t.port, 3389);
        assert!(!t.fullscreen);
        assert!(RdpTarget::from_body(&json!({})).is_err());
    }
}
