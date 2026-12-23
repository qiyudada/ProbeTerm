//! Serial transfer framing against the real lrzsz receivers (`rz`, `rb`,
//! `rx`) over pipes. Each case is skipped when the receiver is not installed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use probex_device::protocols::transfer::{
    send_file, TransferIo, TransferOptions, TransferProtocol,
};

struct PipeIo {
    stdin: ChildStdin,
    rx: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl TransferIo for PipeIo {
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        if self.pending.is_empty() {
            match self.rx.recv_timeout(timeout) {
                Ok(data) => self.pending = data,
                Err(_) => return Ok(0),
            }
        }
        let n = self.pending.len().min(buf.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
    fn write_all_bytes(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.stdin.write_all(data)
    }
    fn flush_bytes(&mut self) -> std::io::Result<()> {
        self.stdin.flush()
    }
}

fn receiver(program: &str, args: &[&str], cwd: &Path) -> Option<(Child, PipeIo)> {
    let binary = ["/usr/bin", "/usr/local/bin", "/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(program))
        .find(|p| p.exists())?;
    let mut child = Command::new(binary)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let stdin = child.stdin.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    Some((
        child,
        PipeIo {
            stdin,
            rx,
            pending: Vec::new(),
        },
    ))
}

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("probex-xfer-")
        .tempdir_in(root)
        .unwrap()
}

fn payload() -> Vec<u8> {
    // Every byte value, including ZDLE/XON/XOFF and "@\r", plus a partial block.
    let mut data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    data.extend_from_slice(b"@\r@\r\x18\x18\x11\x13 end");
    data
}

fn options(protocol: TransferProtocol) -> TransferOptions {
    TransferOptions {
        protocol,
        handshake_timeout: Duration::from_secs(10),
        ack_timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

fn wait(mut child: Child) -> bool {
    for _ in 0..100 {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    false
}

#[test]
fn zmodem_sender_interoperates_with_lrzsz_rz() {
    let dir = scratch();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let Some((child, mut io)) = receiver("rz", &["-b"], &out) else {
        eprintln!("rz unavailable; skipping");
        return;
    };
    let source = dir.path().join("zfile.bin");
    std::fs::write(&source, payload()).unwrap();
    let result = send_file(&mut io, &source, &options(TransferProtocol::Zmodem)).unwrap();
    assert_eq!(result.bytes_sent, payload().len() as u64);
    drop(io);
    assert!(wait(child), "rz failed");
    assert_eq!(std::fs::read(out.join("zfile.bin")).unwrap(), payload());
}

#[test]
fn ymodem_sender_interoperates_with_lrzsz_rb() {
    let dir = scratch();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let Some((child, mut io)) = receiver("rb", &["-b"], &out) else {
        eprintln!("rb unavailable; skipping");
        return;
    };
    let source = dir.path().join("yfile.bin");
    std::fs::write(&source, payload()).unwrap();
    send_file(&mut io, &source, &options(TransferProtocol::Ymodem)).unwrap();
    drop(io);
    assert!(wait(child), "rb failed");
    assert_eq!(std::fs::read(out.join("yfile.bin")).unwrap(), payload());
}

#[test]
fn xmodem_sender_interoperates_with_lrzsz_rx() {
    let dir = scratch();
    let target = dir.path().join("xfile.bin");
    let Some((child, mut io)) = receiver("rx", &["-c", "-b", target.to_str().unwrap()], dir.path())
    else {
        eprintln!("rx unavailable; skipping");
        return;
    };
    let source = dir.path().join("source.bin");
    std::fs::write(&source, payload()).unwrap();
    send_file(&mut io, &source, &options(TransferProtocol::Xmodem)).unwrap();
    drop(io);
    assert!(wait(child), "rx failed");
    let received = std::fs::read(&target).unwrap();
    assert!(received.starts_with(&payload()));
    assert!(received[payload().len()..].iter().all(|b| *b == 0x1a));
}
