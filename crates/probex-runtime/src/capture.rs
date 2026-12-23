//! Lossless capture pipeline.
//!
//! The reader thread never touches the disk: it hands each chunk to an
//! unbounded queue drained by a dedicated writer thread. A UI that falls
//! behind can only lose *display* frames; the evidence path has no drop point.
//! The writer delegates the on-disk format to `probex_storage::capture`.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use bytes::Bytes;

enum Msg {
    Data(Bytes),
    Flush(mpsc::Sender<()>),
    Finish,
}

/// Something that persists a byte stream. Implemented by the storage crate's
/// streaming capture writer; tests can use [`RawFileBackend`].
pub trait CaptureBackend: Send + 'static {
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    fn flush(&mut self) -> std::io::Result<()>;
    fn finish(self: Box<Self>) -> std::io::Result<()>;
}

/// Plain append-only file. Used when no richer backend is configured.
pub struct RawFileBackend {
    file: std::io::BufWriter<std::fs::File>,
}

impl RawFileBackend {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: std::io::BufWriter::with_capacity(256 * 1024, file),
        })
    }
}

impl CaptureBackend for RawFileBackend {
    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(&mut self.file, bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.file)?;
        self.file.get_ref().sync_data()
    }
    fn finish(mut self: Box<Self>) -> std::io::Result<()> {
        self.flush()
    }
}

/// Handle owned by the session.
pub struct CaptureHandle {
    tx: mpsc::Sender<Msg>,
    raw_path: PathBuf,
    dir: PathBuf,
    thread: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl CaptureHandle {
    pub fn start(
        dir: PathBuf,
        raw_path: PathBuf,
        mut backend: Box<dyn CaptureBackend>,
        on_error: impl Fn(String) + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Msg>();
        let thread = std::thread::Builder::new()
            .name("capture-writer".into())
            .spawn(move || {
                let mut failed = false;
                let mut since_flush = 0usize;
                let mut last_flush = std::time::Instant::now();
                loop {
                    let msg = match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                        Ok(msg) => Some(msg),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => Some(Msg::Finish),
                    };
                    match msg {
                        Some(Msg::Data(bytes)) => {
                            if !failed {
                                if let Err(err) = backend.append(&bytes) {
                                    failed = true;
                                    on_error(format!("Capture write failed: {err}"));
                                }
                                since_flush += bytes.len();
                            }
                        }
                        Some(Msg::Flush(ack)) => {
                            let _ = backend.flush();
                            since_flush = 0;
                            last_flush = std::time::Instant::now();
                            let _ = ack.send(());
                        }
                        Some(Msg::Finish) => {
                            if let Err(err) = backend.finish() {
                                on_error(format!("Capture finalize failed: {err}"));
                            }
                            return;
                        }
                        None => {}
                    }
                    if since_flush > 0
                        && (since_flush > 1 << 20 || last_flush.elapsed().as_secs() >= 1)
                    {
                        if let Err(err) = backend.flush() {
                            if !failed {
                                failed = true;
                                on_error(format!("Capture flush failed: {err}"));
                            }
                        }
                        since_flush = 0;
                        last_flush = std::time::Instant::now();
                    }
                }
            })
            .expect("spawn capture writer");
        Self {
            tx,
            raw_path,
            dir,
            thread: std::sync::Mutex::new(Some(thread)),
        }
    }

    pub fn write(&self, bytes: Bytes) {
        let _ = self.tx.send(Msg::Data(bytes));
    }

    /// Block until everything queued so far is on disk.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(Msg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(std::time::Duration::from_secs(5));
        }
    }

    /// Drain the queue, finalize metadata and wait for the writer.
    pub fn finish(&self) {
        let _ = self.tx.send(Msg::Finish);
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }

    pub fn raw_path(&self) -> PathBuf {
        self.raw_path.clone()
    }

    pub fn dir(&self) -> PathBuf {
        self.dir.clone()
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_byte_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.bin");
        let handle = CaptureHandle::start(
            dir.path().to_path_buf(),
            raw.clone(),
            Box::new(RawFileBackend::create(&raw).unwrap()),
            |_| {},
        );
        let mut expected = Vec::new();
        for i in 0..10_000u32 {
            let chunk = i.to_le_bytes().to_vec();
            expected.extend_from_slice(&chunk);
            handle.write(Bytes::from(chunk));
        }
        handle.flush();
        assert_eq!(std::fs::read(&raw).unwrap(), expected);
        handle.finish();
    }
}
