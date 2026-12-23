//! Context packages for an AI agent or a ticket (`src/context_packer.py`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::models::{ContextPackage, FailureEvent, SessionMetadata};
use crate::patterns::FailureMatcher;
use crate::util::{py_isoformat_s, py_splitlines, py_str_json, py_truthy};

/// Builds structured Markdown context from logs and metadata.
#[derive(Debug, Clone)]
pub struct ContextPacker {
    pub matcher: FailureMatcher,
    pub window_radius: usize,
}

impl Default for ContextPacker {
    fn default() -> Self {
        Self {
            matcher: FailureMatcher::default(),
            window_radius: 20,
        }
    }
}

impl ContextPacker {
    pub fn new(matcher: Option<FailureMatcher>, window_radius: usize) -> Self {
        Self {
            matcher: matcher.unwrap_or_default(),
            window_radius,
        }
    }

    /// Read a log file (invalid UTF-8 replaced) and package it.
    pub fn build_from_log(
        &self,
        log_path: &Path,
        metadata: Option<SessionMetadata>,
    ) -> std::io::Result<ContextPackage> {
        let bytes = std::fs::read(log_path)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(self.build_from_text(&text, Some(log_path.to_path_buf()), metadata))
    }

    /// Package already-loaded log text; `log_path` is only reported.
    pub fn build_from_text(
        &self,
        text: &str,
        log_path: Option<PathBuf>,
        metadata: Option<SessionMetadata>,
    ) -> ContextPackage {
        let lines = py_splitlines(text);
        let events = self.matcher.scan_lines(&lines);
        let window_lines = collect_window(&lines, &events, self.window_radius);
        ContextPackage {
            metadata: metadata.unwrap_or_default(),
            log_path,
            events,
            window_lines,
            full_log_line_count: lines.len(),
        }
    }

    pub fn to_markdown(&self, package: &ContextPackage) -> String {
        let meta = &package.metadata;
        let or_missing = |value: &Option<String>| {
            value
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or("未填写")
                .to_string()
        };
        let extra = |key: &str| {
            meta.extra
                .get(key)
                .filter(|value| py_truthy(value))
                .map(py_str_json)
                .unwrap_or_else(|| "未填写".to_string())
        };
        let mut lines = vec![
            "## 环境信息".to_string(),
            format!("- 模组: {}", or_missing(&meta.module)),
            format!("- SDK: {}", or_missing(&meta.sdk_version)),
            format!("- 固件: {}", or_missing(&meta.firmware)),
            format!("- 协议: {}", extra("protocol")),
            format!("- 目标: {}", extra("target")),
            format!("- 端口: {}", or_missing(&meta.port)),
            format!(
                "- 波特率: {}",
                meta.baudrate
                    .filter(|b| *b != 0)
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| "未填写".to_string())
            ),
            format!("- 会话开始时间: {}", py_isoformat_s(&meta.started_at)),
            String::new(),
            "## 检测到的异常".to_string(),
        ];

        if package.events.is_empty() {
            lines.push("- 未命中已知失败模式".to_string());
        } else {
            for event in &package.events {
                let timestamp = event
                    .timestamp
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .map(|t| format!(" @ {t}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "- [{}] {}{} (line {}) — {}",
                    event.severity, event.name, timestamp, event.line_number, event.hint
                ));
            }
        }

        lines.extend([String::new(), "## 问题时间窗日志".to_string()]);
        if package.window_lines.is_empty() {
            lines.push("未生成问题时间窗；请补充关键日志片段。".to_string());
        } else {
            lines.push("```text".to_string());
            lines.extend(package.window_lines.iter().cloned());
            lines.push("```".to_string());
        }

        lines.extend([
            String::new(),
            "## 全量日志文件".to_string(),
            format!(
                "- 路径: {}",
                package
                    .log_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "未生成".to_string())
            ),
            format!("- 总行数: {}", package.full_log_line_count),
        ]);
        lines.join("\n") + "\n"
    }
}

fn collect_window(lines: &[String], events: &[FailureEvent], radius: usize) -> Vec<String> {
    if events.is_empty() {
        return lines[..lines.len().min(radius * 2)].to_vec();
    }
    let mut selected = BTreeSet::new();
    for event in events {
        let index = event.line_number.saturating_sub(1);
        let start = index.saturating_sub(radius);
        let end = (index + radius + 1).min(lines.len());
        selected.extend(start..end);
    }
    selected
        .into_iter()
        .map(|index| lines[index].clone())
        .collect()
}

/// Convenience for callers holding JSON metadata (`module`, `sdk_version`, ...).
pub fn metadata_from_json(value: &Value) -> SessionMetadata {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    SessionMetadata {
        module: text("module"),
        sdk_version: text("sdk_version").or_else(|| text("sdkVersion")),
        firmware: text("firmware"),
        port: text("port"),
        baudrate: value.get("baudrate").and_then(Value::as_i64),
        ..SessionMetadata::default()
    }
}
