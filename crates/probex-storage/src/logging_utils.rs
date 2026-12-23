//! Append-only session log files (`<prefix>_<YYYYmmdd_HHMMSS>[.N].log`),
//! ported from `src/logging_utils.py`.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use probex_domain::Result;

use crate::provenance::iso_ms;

/// One decoded serial log line with its collection timestamp (`models.LogRecord`).
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub timestamp: chrono::NaiveDateTime,
    pub text: String,
    pub raw: Vec<u8>,
}

impl LogRecord {
    pub fn new(timestamp: chrono::NaiveDateTime, text: impl Into<String>) -> Self {
        Self {
            timestamp,
            text: text.into(),
            raw: Vec::new(),
        }
    }

    /// `[2026-01-02T03:04:05.123] text`, or the bare text.
    pub fn format(&self, with_timestamp: bool) -> String {
        if with_timestamp {
            format!("[{}] {}", iso_ms(&self.timestamp), self.text)
        } else {
            self.text.clone()
        }
    }
}

/// `<prefix>_<stamp>.log`, then `<prefix>_<stamp>.1.log`, ...
pub fn session_log_file_name(prefix: &str, stamp: &str, index: usize) -> String {
    if index == 0 {
        format!("{prefix}_{stamp}.log")
    } else {
        format!("{prefix}_{stamp}.{index}.log")
    }
}

/// Session logger with optional size-based rotation (`max_bytes == 0`: none).
#[derive(Debug)]
pub struct SessionLogger {
    log_dir: PathBuf,
    prefix: String,
    stamp: String,
    index: usize,
    max_bytes: u64,
    size: u64,
    paths: Vec<PathBuf>,
    file: Option<BufWriter<fs::File>>,
}

impl SessionLogger {
    pub fn new(log_dir: &Path, prefix: &str, max_bytes: u64) -> Result<Self> {
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
        Self::with_stamp(log_dir, prefix, max_bytes, &stamp)
    }

    pub fn with_stamp(log_dir: &Path, prefix: &str, max_bytes: u64, stamp: &str) -> Result<Self> {
        fs::create_dir_all(log_dir)?;
        let mut logger = Self {
            log_dir: log_dir.to_path_buf(),
            prefix: prefix.to_string(),
            stamp: stamp.to_string(),
            index: 0,
            max_bytes,
            size: 0,
            paths: Vec::new(),
            file: None,
        };
        logger.open_current()?;
        Ok(logger)
    }

    fn open_current(&mut self) -> Result<()> {
        let path = self
            .log_dir
            .join(session_log_file_name(&self.prefix, &self.stamp, self.index));
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        self.size = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.file = Some(BufWriter::new(file));
        self.paths.push(path);
        Ok(())
    }

    /// The file currently written to.
    pub fn path(&self) -> &Path {
        self.paths
            .last()
            .map(PathBuf::as_path)
            .unwrap_or(Path::new(""))
    }

    /// Every file this logger has written, oldest first.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// `[ts] [RX] text` (or `[RX] text` without a timestamp).
    pub fn write(
        &mut self,
        record: &LogRecord,
        with_timestamp: bool,
        direction: &str,
    ) -> Result<()> {
        let formatted = record.format(with_timestamp);
        let line = formatted.trim_end_matches(['\r', '\n']);
        let line = if with_timestamp {
            line.replacen("] ", &format!("] [{direction}] "), 1)
        } else {
            format!("[{direction}] {line}")
        };
        self.write_line(&line)
    }

    /// Write one line (line-buffered: flushed immediately).
    pub fn write_line(&mut self, line: &str) -> Result<()> {
        self.rotate_if_needed(line.len() as u64 + 1)?;
        let text = format!("{}\n", line.trim_end_matches(['\r', '\n']));
        if let Some(file) = self.file.as_mut() {
            file.write_all(text.as_bytes())?;
            file.flush()?;
        }
        self.size += text.len() as u64;
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        Ok(())
    }

    fn rotate_if_needed(&mut self, incoming: u64) -> Result<()> {
        if self.max_bytes == 0 || self.size + incoming <= self.max_bytes {
            return Ok(());
        }
        self.close()?;
        self.index += 1;
        self.open_current()
    }
}

impl Drop for SessionLogger {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;

    #[test]
    fn session_logger_writes_direction_and_rotates() {
        let dir = test_dir();
        let mut logger =
            SessionLogger::with_stamp(dir.path(), "test", 80, "20260102_030405").unwrap();
        let ts = chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_milli_opt(3, 4, 5, 6)
            .unwrap();
        logger
            .write(&LogRecord::new(ts, "hello"), true, "RX")
            .unwrap();
        logger.write_line(&"x".repeat(100)).unwrap();
        logger.close().unwrap();

        assert!(logger.paths().len() >= 2);
        assert_eq!(
            logger.paths()[0],
            dir.path().join("test_20260102_030405.log")
        );
        assert_eq!(
            logger.paths()[1],
            dir.path().join("test_20260102_030405.1.log")
        );
        assert_eq!(
            fs::read_to_string(&logger.paths()[0]).unwrap(),
            "[2026-01-02T03:04:05.006] [RX] hello\n"
        );
    }

    #[test]
    fn without_timestamp_direction_is_a_prefix() {
        let dir = test_dir();
        let mut logger = SessionLogger::with_stamp(dir.path(), "s", 0, "x").unwrap();
        let ts = chrono::NaiveDateTime::default();
        logger
            .write(&LogRecord::new(ts, "OK\r\n"), false, "TX")
            .unwrap();
        drop(logger);
        assert_eq!(
            fs::read_to_string(dir.path().join("s_x.log")).unwrap(),
            "[TX] OK\n"
        );
    }
}
