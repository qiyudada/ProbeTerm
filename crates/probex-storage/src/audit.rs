//! Append-only JSONL audit log for [`AuditEvent`]s, size-capped with rotation.
//!
//! Every event's arguments go through [`redact_args`] before they reach disk,
//! whether or not the caller already redacted them. When the active file
//! would exceed `max_bytes`, it is renamed to `<name>.1` (older files shift to
//! `.2` ... `.<max_files>`, the oldest is dropped) and a fresh file is started.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use probex_domain::{redact_args, AuditEvent, Result};

pub const DEFAULT_AUDIT_MAX_BYTES: u64 = 5 * 1024 * 1024;
pub const DEFAULT_AUDIT_MAX_FILES: usize = 5;

#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    max_bytes: u64,
    max_files: usize,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_limits(path, DEFAULT_AUDIT_MAX_BYTES, DEFAULT_AUDIT_MAX_FILES)
    }

    /// `max_files` rotated files are kept besides the active one.
    pub fn with_limits(path: impl Into<PathBuf>, max_bytes: u64, max_files: usize) -> Self {
        Self {
            path: path.into(),
            max_bytes: max_bytes.max(1),
            max_files,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rotated_path(&self, index: usize) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".{index}"));
        PathBuf::from(name)
    }

    /// Append one event (redacted) as a JSON line.
    pub fn append(&self, event: &AuditEvent) -> Result<()> {
        let mut redacted = event.clone();
        redacted.redacted_args = redact_args(&event.redacted_args);
        let mut line = serde_json::to_string(&redacted)?;
        line.push('\n');

        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let current = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if current > 0 && current + line.len() as u64 > self.max_bytes {
            self.rotate()?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }

    fn rotate(&self) -> Result<()> {
        if self.max_files == 0 {
            fs::remove_file(&self.path)?;
            return Ok(());
        }
        let oldest = self.rotated_path(self.max_files);
        if oldest.exists() {
            fs::remove_file(&oldest)?;
        }
        for index in (1..self.max_files).rev() {
            let from = self.rotated_path(index);
            if from.exists() {
                fs::rename(&from, self.rotated_path(index + 1))?;
            }
        }
        fs::rename(&self.path, self.rotated_path(1))?;
        Ok(())
    }

    /// Events in the active file, oldest first (unparsable lines skipped).
    pub fn read_events(&self) -> Result<Vec<AuditEvent>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        Ok(BufReader::new(file)
            .lines()
            .map_while(std::result::Result::ok)
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;
    use serde_json::json;

    fn event(n: usize) -> AuditEvent {
        AuditEvent {
            actor: "agent:claude".into(),
            action: "serial.write".into(),
            session_id: Some("s1".into()),
            redacted_args: json!({ "data": format!("AT+{n}"), "password": "hunter2", "nested": { "apiToken": "t" } }),
            result: "ok".into(),
            timestamp: chrono::Utc::now(),
        }
    }

    #[test]
    fn appends_redacted_events() {
        let dir = test_dir();
        let log = AuditLog::new(dir.path().join("audit").join("audit.jsonl"));
        log.append(&event(1)).unwrap();
        log.append(&event(2)).unwrap();
        let events = log.read_events().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].redacted_args["data"], "AT+2");
        assert_eq!(events[0].redacted_args["password"], "***");
        assert_eq!(events[0].redacted_args["nested"]["apiToken"], "***");
        let text = fs::read_to_string(log.path()).unwrap();
        assert!(!text.contains("hunter2"));
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn rotates_at_the_size_cap() {
        let dir = test_dir();
        let line_len = serde_json::to_string(&{
            let mut e = event(1);
            e.redacted_args = redact_args(&e.redacted_args);
            e
        })
        .unwrap()
        .len() as u64
            + 1;
        let log = AuditLog::with_limits(dir.path().join("audit.jsonl"), line_len * 2, 2);
        for n in 1..=7 {
            log.append(&event(n)).unwrap();
        }
        // 7 events, 2 per file: active has 1, .1 and .2 have 2 each, the rest dropped.
        assert_eq!(log.read_events().unwrap().len(), 1);
        assert_eq!(
            fs::read_to_string(log.rotated_path(1))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert_eq!(
            fs::read_to_string(log.rotated_path(2))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert!(!log.rotated_path(3).exists());
        assert!(fs::read_to_string(log.rotated_path(2))
            .unwrap()
            .contains("AT+3"));
        assert!(fs::metadata(log.path()).unwrap().len() <= line_len * 2);
    }
}
