//! Serial round-trip over a socat PTY pair. Skipped when socat is missing.
#![cfg(unix)]

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use probex_device::serial::{SerialEvent, SerialLink, SerialOptions};

struct PtyPair {
    child: Child,
    a: String,
    b: String,
    _dir: tempfile::TempDir,
}

impl Drop for PtyPair {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn socat_pair() -> Option<PtyPair> {
    if Command::new("socat")
        .arg("-V")
        .stdout(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("socat not installed; skipping");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a").display().to_string();
    let b = dir.path().join("b").display().to_string();
    let child = Command::new("socat")
        .args([
            format!("pty,raw,echo=0,link={a}"),
            format!("pty,raw,echo=0,link={b}"),
        ])
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(std::path::Path::new(&a).exists() && std::path::Path::new(&b).exists()) {
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(PtyPair {
        child,
        a,
        b,
        _dir: dir,
    })
}

#[test]
fn round_trip_and_release() {
    let Some(pair) = socat_pair() else { return };
    let (tx, rx) = mpsc::channel();
    let link = SerialLink::open(
        SerialOptions {
            port: pair.a.clone(),
            ..Default::default()
        },
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    )
    .expect("open pty");

    // Peer -> link
    let mut peer = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pair.b)
        .unwrap();
    peer.write_all(b"hello from device\r\n").unwrap();
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while got.len() < 19 && Instant::now() < deadline {
        if let Ok(SerialEvent::Data(bytes)) = rx.recv_timeout(Duration::from_millis(200)) {
            got.extend(bytes);
        }
    }
    assert_eq!(got, b"hello from device\r\n");

    // Link -> peer
    link.write_all(b"AT\r\n").unwrap();
    let mut buf = [0u8; 4];
    peer.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"AT\r\n");

    // Exclusive while held, free immediately after close.
    let second = SerialLink::open(
        SerialOptions {
            port: pair.a.clone(),
            ..Default::default()
        },
        Box::new(|_| {}),
    );
    assert!(second.is_err(), "second open of a held port must fail");
    let target = std::fs::canonicalize(&pair.a).unwrap();
    let held = || {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|e| std::fs::read_link(e.unwrap().path()).ok())
            .filter(|p| *p == target)
            .count()
    };
    assert!(held() >= 1);
    let lingering = link.clone();
    let started = Instant::now();
    link.close();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "close must be prompt"
    );
    assert_eq!(
        held(),
        0,
        "all handles to the port must be released after close, even while an Arc remains"
    );
    assert!(link.write_all(b"AT").is_err(), "closed link rejects writes");

    // The port must be immediately reusable without waiting for `lingering`.
    let reopened = SerialLink::open(
        SerialOptions {
            port: pair.a.clone(),
            ..Default::default()
        },
        Box::new(|_| {}),
    )
    .expect("port must reopen immediately after close");
    reopened.close();
    drop(lingering);
    drop(link);
}
