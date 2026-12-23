//! Failure pattern tables.
//!
//! Two tables exist upstream and they are **not** identical:
//!
//! * [`DEFAULT_PATTERNS`] -- `src/failure_patterns.py`, used by the CLI
//!   (`scan`, `pack-context`, `export-to-ai`) and by the purity pipeline.
//! * [`LIVE_FAILURE_PATTERNS`] -- `FAILURE_PATTERNS` in
//!   `app/desktop/analysis-model.js`, used by `/api/analysis/scan-log` and the
//!   live `failure.detected` detection in app-server.js.
//!
//! They differ for `ftp_permission_denied` (the JS table still carries the bare
//! `\b550\b`) and `rdp_connection_failed` (the Python table matches a bare
//! `credssp` or `required`, the JS one requires `credssp.*(failed|required|error)`).
//! The JS regexes are translated with JS semantics (`\d` and `\b` are ASCII).

use std::path::Path;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::models::FailureEvent;
use crate::util::py_splitlines;

/// One named failure signature.
#[derive(Debug, Clone)]
pub struct FailurePattern {
    pub id: String,
    pub name: String,
    pub severity: String,
    pub regex: Regex,
    pub hint: String,
}

impl FailurePattern {
    pub fn new(id: &str, name: &str, severity: &str, regex: &str, hint: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            severity: severity.to_string(),
            regex: Regex::new(regex).expect("built-in pattern compiles"),
            hint: hint.to_string(),
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }
}

/// `DEFAULT_PATTERNS` from `src/failure_patterns.py`.
pub static DEFAULT_PATTERNS: Lazy<Vec<FailurePattern>> = Lazy::new(|| {
    vec![
        FailurePattern::new(
            "kernel_panic",
            "Kernel Panic",
            "Critical",
            r"(?i)kernel panic|panic\s*:\s*|oops:",
            "保留 panic 前后日志、确认复现步骤，并提交完整串口日志。",
        ),
        FailurePattern::new(
            "reboot_loop",
            "Reboot Loop",
            "High",
            r"(?i)rebooting|resetting system|watchdog",
            "检查供电、看门狗、启动阶段重复位置，并截取连续两次重启日志。",
        ),
        FailurePattern::new(
            "out_of_memory",
            "Out Of Memory",
            "High",
            r"(?i)out of memory|oom-killer|allocation failed",
            "记录内存水位、进程列表和触发操作，必要时扩大问题时间窗。",
        ),
        FailurePattern::new(
            "modem_crash",
            "MODEM Crash",
            "Critical",
            r"(?i)modem crash|cp crash|subsys.*restart",
            "保留 crash 前后日志，确认 SIM/网络状态和最近 AT/API 操作。",
        ),
        FailurePattern::new(
            "registration_fail",
            "Network Registration Failure",
            "Medium",
            r"(?i)\+creg:\s*\d,\s*(0|2|3)|\+cgreg:\s*\d,\s*(0|2|3)",
            "检查 SIM、天线、信号强度、运营商和 APN 配置。",
        ),
        FailurePattern::new(
            "at_timeout",
            "AT Timeout",
            "Medium",
            r"(?i)at.*timeout|command timeout|no response",
            "确认命令发送换行、端口是否正确、模块是否忙或处于异常状态。",
        ),
        FailurePattern::new(
            "ssh_auth_failed",
            "SSH Authentication Failed",
            "High",
            r"(?i)authentication failed|permission denied \(publickey|password\)",
            "确认 SSH 用户名、密码/私钥、目标主机开放端口，以及主机指纹策略。",
        ),
        FailurePattern::new(
            "telnet_login_failed",
            "Telnet Login Failed",
            "High",
            r"(?i)login incorrect|authentication failed|telnet.*timeout",
            "确认 Telnet 账号密码、提示符配置以及服务端是否启用 Telnet 登录。",
        ),
        FailurePattern::new(
            "ftp_permission_denied",
            "FTP Permission Denied",
            "Medium",
            r"(?im)^\s*550[ -]|(?:ftp|sftp).*(?:permission denied|login incorrect)|(?:permission denied|login incorrect).*(?:ftp|sftp)",
            "确认 FTP/SFTP 账号目录权限、目标路径是否存在，以及服务端是否允许对应操作。",
        ),
        FailurePattern::new(
            "rdp_connection_failed",
            "RDP Connection Failed",
            "High",
            r"(?i)rdp.*failed|nla.*failed|credssp|required|mstsc.*error",
            "确认 RDP 端口连通性、NLA/CredSSP 配置、账号权限以及本地客户端是否已安装。",
        ),
    ]
});

/// `FAILURE_PATTERNS` from `app/desktop/analysis-model.js` (live detection and
/// `/api/analysis/scan-log`).
pub static LIVE_FAILURE_PATTERNS: Lazy<Vec<FailurePattern>> = Lazy::new(|| {
    DEFAULT_PATTERNS
        .iter()
        .map(|pattern| match pattern.id.as_str() {
            "registration_fail" => FailurePattern {
                regex: Regex::new(r"(?i)\+creg:\s*[0-9],\s*(0|2|3)|\+cgreg:\s*[0-9],\s*(0|2|3)")
                    .expect("compiles"),
                ..pattern.clone()
            },
            "ftp_permission_denied" => FailurePattern {
                regex: Regex::new(
                    r"(?i)(?-u:\b)550(?-u:\b)|(?:ftp|sftp).*(?:permission denied|login incorrect)|(?:permission denied|login incorrect).*(?:ftp|sftp)",
                )
                .expect("compiles"),
                ..pattern.clone()
            },
            "rdp_connection_failed" => FailurePattern {
                regex: Regex::new(
                    r"(?i)rdp.*failed|nla.*failed|credssp.*(?:failed|required|error)|mstsc.*error",
                )
                .expect("compiles"),
                ..pattern.clone()
            },
            _ => pattern.clone(),
        })
        .collect()
});

/// A generic log-level fallback (`LOG_LEVEL_PATTERNS` in analysis-model.js).
#[derive(Debug, Clone)]
pub struct LevelPattern {
    pub pattern_id: &'static str,
    pub name: &'static str,
    pub severity: &'static str,
    pub kind: &'static str,
    pub regex: Regex,
}

pub static LOG_LEVEL_PATTERNS: Lazy<Vec<LevelPattern>> = Lazy::new(|| {
    let entry = |pattern_id, name, severity, kind, regex: &str| LevelPattern {
        pattern_id,
        name,
        severity,
        kind,
        regex: Regex::new(regex).expect("compiles"),
    };
    vec![
        entry(
            "level_fatal",
            "Fatal",
            "Critical",
            "error",
            r"(?i)(?-u:\b)(?:fatal|segmentation fault|unable to handle kernel)(?-u:\b)|(?-u:\b)BUG:",
        ),
        entry(
            "level_error",
            "Error",
            "High",
            "error",
            r"(?i)(?-u:\b)(?:error|errors|failed|failure|exception|denied)(?-u:\b)",
        ),
        entry(
            "level_warning",
            "Warning",
            "Medium",
            "warning",
            r"(?i)(?-u:\b)(?:warn|warning|deprecated|not found)(?-u:\b)",
        ),
        entry(
            "level_timeout",
            "Timeout",
            "Medium",
            "warning",
            r"(?i)(?-u:\b)timed?\s?out(?-u:\b)|(?-u:\b)timeout(?-u:\b)",
        ),
    ]
});

/// A boot-stage marker (`MARKER_PATTERNS` in analysis-model.js).
#[derive(Debug, Clone)]
pub struct MarkerPattern {
    pub pattern_id: &'static str,
    pub name: &'static str,
    pub phase: &'static str,
    pub regex: Regex,
}

pub static MARKER_PATTERNS: Lazy<Vec<MarkerPattern>> = Lazy::new(|| {
    let entry = |pattern_id, name, phase, regex: &str| MarkerPattern {
        pattern_id,
        name,
        phase,
        regex: Regex::new(regex).expect("compiles"),
    };
    vec![
        entry("spl", "U-Boot SPL", "spl", r"(?i)U-Boot SPL"),
        entry(
            "uboot_banner",
            "U-Boot banner",
            "uboot",
            r"^U-Boot [0-9]{4}\.[0-9]{2}",
        ),
        entry("uboot_dram", "DRAM initialised", "uboot", r"^DRAM:\s*[0-9]"),
        entry(
            "uboot_autoboot",
            "Autoboot prompt",
            "uboot",
            r"(?i)Hit any key to stop autoboot",
        ),
        entry(
            "uboot_env",
            "Environment loaded",
            "uboot",
            r"(?i)Loading Environment from",
        ),
        entry(
            "uboot_kernel_image",
            "Kernel image loaded",
            "uboot",
            r"(?i)^## (?:Booting|Loading) kernel|Loading Kernel Image",
        ),
        entry(
            "uboot_fdt",
            "Device tree loaded",
            "uboot",
            r"(?i)Loading (?:Device Tree|fdt)",
        ),
        entry(
            "kernel_handoff",
            "Kernel handoff",
            "kernel",
            r"(?i)Starting kernel",
        ),
        entry(
            "kernel_decompress",
            "Kernel decompressed",
            "kernel",
            r"(?i)Uncompressing Linux",
        ),
        entry(
            "kernel_version",
            "Linux version",
            "kernel",
            r"Linux version [0-9]+\.[0-9]+",
        ),
        entry(
            "kernel_cmdline",
            "Kernel command line",
            "kernel",
            r"Kernel command line:",
        ),
        entry(
            "kernel_memory",
            "Memory layout",
            "kernel",
            r"Memory:\s*[0-9]+[A-Za-z0-9_]*/[0-9]+",
        ),
        entry(
            "kernel_freeing",
            "Freeing unused memory",
            "kernel",
            r"Freeing unused kernel memory",
        ),
        entry(
            "userspace_init",
            "init started",
            "userspace",
            r"Run /sbin/init as init process|^init: |systemd\[1\]:",
        ),
        entry(
            "userspace_login",
            "Login prompt",
            "userspace",
            r"^\S* login:\s*$",
        ),
    ]
});

/// `BOOT_PHASES` from analysis-model.js: `(id, label)` in display order.
pub const BOOT_PHASES: [(&str, &str); 4] = [
    ("spl", "SPL"),
    ("uboot", "U-Boot"),
    ("kernel", "Kernel"),
    ("userspace", "Userspace"),
];

pub const SEVERITY_ORDER: [&str; 4] = ["Critical", "High", "Medium", "Low"];

/// `phaseLabel` from analysis-model.js.
pub fn phase_label(phase_id: &str) -> String {
    BOOT_PHASES
        .iter()
        .find(|(id, _)| *id == phase_id)
        .map(|(_, label)| (*label).to_string())
        .unwrap_or_else(|| phase_id.to_string())
}

/// `matchProblems(text)` from analysis-model.js: named failures win; otherwise
/// the first matching log level is reported.
pub fn match_problems(text: &str) -> Vec<Value> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut problems: Vec<Value> = LIVE_FAILURE_PATTERNS
        .iter()
        .filter(|pattern| pattern.is_match(text))
        .map(|pattern| {
            let kind = if pattern.severity == "Critical" || pattern.severity == "High" {
                "error"
            } else {
                "warning"
            };
            json!({
                "patternId": pattern.id,
                "name": pattern.name,
                "severity": pattern.severity,
                "kind": kind,
                "hint": pattern.hint,
                "line": text,
            })
        })
        .collect();
    if !problems.is_empty() {
        return problems;
    }
    if let Some(pattern) = LOG_LEVEL_PATTERNS
        .iter()
        .find(|pattern| pattern.regex.is_match(text))
    {
        problems.push(json!({
            "patternId": pattern.pattern_id,
            "name": pattern.name,
            "severity": pattern.severity,
            "kind": pattern.kind,
            "hint": "",
            "line": text,
        }));
    }
    problems
}

/// `matchMarkers(text)` from analysis-model.js.
pub fn match_markers(text: &str) -> Vec<Value> {
    if text.is_empty() {
        return Vec::new();
    }
    MARKER_PATTERNS
        .iter()
        .filter(|pattern| pattern.regex.is_match(text))
        .map(|pattern| {
            json!({
                "patternId": pattern.pattern_id,
                "name": pattern.name,
                "phase": pattern.phase,
                "line": text,
            })
        })
        .collect()
}

/// Offline matcher for known serial failure patterns (`FailureMatcher`).
#[derive(Debug, Clone)]
pub struct FailureMatcher {
    pub patterns: Vec<FailurePattern>,
}

impl Default for FailureMatcher {
    fn default() -> Self {
        Self::new(DEFAULT_PATTERNS.clone())
    }
}

impl FailureMatcher {
    pub fn new(patterns: Vec<FailurePattern>) -> Self {
        Self { patterns }
    }

    pub fn scan_lines<S: AsRef<str>>(&self, lines: &[S]) -> Vec<FailureEvent> {
        let mut events = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let line = line.as_ref();
            for pattern in &self.patterns {
                if pattern.is_match(line) {
                    events.push(FailureEvent {
                        pattern_id: pattern.id.clone(),
                        name: pattern.name.clone(),
                        severity: pattern.severity.clone(),
                        line_number: index + 1,
                        line: line.trim_end_matches('\n').to_string(),
                        hint: pattern.hint.clone(),
                        timestamp: extract_timestamp(line),
                    });
                }
            }
        }
        events
    }

    /// Scan text split the way Python's `str.splitlines()` splits it.
    pub fn scan_text(&self, text: &str) -> Vec<FailureEvent> {
        self.scan_lines(&py_splitlines(text))
    }

    /// Read a file (invalid UTF-8 replaced) and scan it.
    pub fn scan_file(&self, path: &Path) -> std::io::Result<Vec<FailureEvent>> {
        let bytes = std::fs::read(path)?;
        Ok(self.scan_text(&String::from_utf8_lossy(&bytes)))
    }
}

static TIMESTAMP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\[([^\]]+)\]").expect("compiles"));

fn extract_timestamp(line: &str) -> Option<String> {
    TIMESTAMP_RE.captures(line).map(|caps| caps[1].to_string())
}
