//! SFTP routes, follow-terminal-folder and a real login shell against a local,
//! unprivileged OpenSSH `sshd` (public-key auth). Skipped when `sshd` is not
//! installed or cannot start.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use probex_device::protocols::common::{CancelFlag, TransferControl};
use probex_device::protocols::sftp::{self, SftpContext};
use probex_device::protocols::ssh::{self, HostKeyPolicy, SshConnectOptions, SshEvent, SshSession};
use probex_domain::ErrorCode;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::LineEnding;
use russh::keys::PrivateKey;
use serde_json::{json, Value};

struct Sshd {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
    client_key: PathBuf,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sshd_binary() -> Option<PathBuf> {
    ["/usr/sbin/sshd", "/usr/local/sbin/sshd", "/usr/bin/sshd"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
}

fn write_key(path: &Path, seed: u8) -> PrivateKey {
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    std::fs::write(path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    key
}

fn start_sshd() -> Option<Sshd> {
    let binary = sshd_binary()?;
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root).ok()?;
    let dir = tempfile::Builder::new()
        .prefix("probex-sshd-")
        .tempdir_in(root)
        .ok()?;
    let host_key = dir.path().join("host_key");
    write_key(&host_key, 11);
    let client_key = dir.path().join("client_key");
    let client = write_key(&client_key, 12);
    let authorized = dir.path().join("authorized_keys");
    std::fs::write(
        &authorized,
        client.public_key().to_openssh().unwrap() + "\n",
    )
    .ok()?;
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
        probe.local_addr().ok()?.port()
    };
    let config = dir.path().join("sshd_config");
    std::fs::write(
        &config,
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPidFile {}\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nSubsystem sftp internal-sftp\n",
            host_key.display(),
            authorized.display(),
            dir.path().join("sshd.pid").display()
        ),
    )
    .ok()?;
    let mut child = Command::new(binary)
        .args(["-D", "-e", "-f"])
        .arg(&config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(Sshd {
                child,
                port,
                dir,
                client_key,
            });
        }
        if let Ok(Some(_)) = child.try_wait() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    None
}

impl Sshd {
    fn known_hosts(&self) -> PathBuf {
        self.dir.path().join("known_hosts")
    }

    fn body(&self, extra: Value) -> Value {
        let mut body = json!({
            "host": "127.0.0.1",
            "port": self.port,
            "username": whoami(),
            "keyFile": self.client_key.display().to_string(),
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        body
    }

    fn ctx(&self) -> SftpContext {
        SftpContext {
            known_hosts_path: Some(self.known_hosts()),
            identity_files: Some(Vec::new()),
            use_agent: Some(false),
            ..Default::default()
        }
    }
}

fn whoami() -> String {
    std::env::var("USER").unwrap_or_else(|_| "root".into())
}

async fn open_shell(sshd: &Sshd) -> (SshSession, tokio::sync::mpsc::Receiver<SshEvent>) {
    let options = SshConnectOptions {
        host: "127.0.0.1".into(),
        port: sshd.port,
        username: whoami(),
        key_file: Some(sshd.client_key.clone()),
        timeout: Duration::from_secs(10),
        host_key_policy: HostKeyPolicy::AcceptNew,
        known_hosts_path: Some(sshd.known_hosts()),
        identity_files: Some(Vec::new()),
        use_agent: false,
        ..Default::default()
    };
    let (session, mut events) = ssh::connect(options).await.expect("ssh connect");
    loop {
        match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
            Ok(Some(SshEvent::Ready)) => break,
            Ok(Some(SshEvent::Closed { code, message })) => panic!("closed {code:?} {message}"),
            Ok(Some(_)) => {}
            other => panic!("no ready event: {other:?}"),
        }
    }
    (session, events)
}

#[tokio::test]
async fn required_live_session_does_not_fall_back_to_a_new_connection() {
    let err = sftp::sftp_list(
        &json!({
            "host": "127.0.0.1",
            "port": 1,
            "sshSessionId": "missing",
            "requireSshSession": true
        }),
        &SftpContext::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::SessionNotConnected);
}

#[tokio::test]
async fn real_shell_follow_folder_and_sftp_routes() {
    let Some(sshd) = start_sshd() else {
        eprintln!("sshd unavailable; skipping");
        return;
    };
    let (session, mut events) = open_shell(&sshd).await;

    let output = Arc::new(std::sync::Mutex::new(String::new()));
    let sink = output.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let SshEvent::Data(data) = event {
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&data));
            }
        }
    });

    // Follow-terminal-folder: the login shell's PID comes from the stripped marker.
    let work = sshd.dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let mut pid = None;
    for _ in 0..50 {
        pid = session.shell_pid();
        if pid.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(pid.is_some(), "shell PID marker not seen");
    session
        .write(format!("cd '{}'\r", work.display()).as_bytes())
        .unwrap();
    let mut cwd = String::new();
    for _ in 0..50 {
        cwd = session.cwd().await.unwrap();
        if cwd == work.display().to_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(cwd, work.display().to_string());
    assert!(
        !output.lock().unwrap().contains("probex-shell="),
        "marker leaked into the terminal"
    );

    let provider = {
        let session = session.clone();
        move |id: &str| (id == "ssh_live").then(|| session.clone())
    };
    let cwd_payload = sftp::ssh_cwd(&json!({"sshSessionId": "ssh_live"}), &provider)
        .await
        .unwrap();
    assert_eq!(
        cwd_payload,
        json!({"ok": true, "cwd": work.display().to_string()})
    );

    let mut ctx = sshd.ctx();
    ctx.sessions = Some(Arc::new(provider));
    let live = |extra: Value| {
        let mut body = extra;
        body["sshSessionId"] = json!("ssh_live");
        body["host"] = json!("127.0.0.1");
        body
    };
    let w = |name: &str| format!("{}/{name}", work.display());

    let bound = live(json!({
        "path": work.display().to_string(),
        "port": sshd.port,
        "username": whoami(),
        "requireSshSession": true
    }));
    assert!(sftp::sftp_list(&bound, &ctx).await.is_ok());
    for (field, wrong) in [
        ("host", json!("other-host")),
        ("port", json!(1)),
        ("username", json!("other-user")),
    ] {
        let mut mismatched = bound.clone();
        mismatched[field] = wrong;
        let err = sftp::sftp_list(&mismatched, &ctx).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
    }

    // write / read / list
    let written = sftp::sftp_write(
        &live(json!({"remotePath": w("a.txt"), "content": "héllo"})),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(written, json!({"ok": true, "path": w("a.txt"), "bytes": 6}));
    let read = sftp::sftp_read(&live(json!({"remotePath": w("a.txt")})), &ctx)
        .await
        .unwrap();
    assert_eq!(
        read,
        json!({"ok": true, "path": w("a.txt"), "content": "héllo"})
    );

    let made = sftp::sftp_mkdir(&live(json!({"remotePath": w("d1/d2")})), &ctx)
        .await
        .unwrap();
    assert_eq!(
        made,
        json!({"ok": true, "path": w("d1/d2"), "parents": true})
    );
    std::fs::write(work.join("d1/d2/inner.bin"), b"12345").unwrap();

    let listing = sftp::sftp_list(&live(json!({"path": work.display().to_string()})), &ctx)
        .await
        .unwrap();
    assert_eq!(listing["ok"], true);
    assert_eq!(listing["path"], work.display().to_string());
    let entries = listing["entries"].as_array().unwrap();
    assert_eq!(entries[0]["path"], w("d1"));
    assert_eq!(entries[0]["type"], "dir");
    assert_eq!(entries[0]["isDir"], true);
    assert_eq!(entries[1]["path"], w("a.txt"));
    assert_eq!(entries[1]["size"], 6);
    assert!(entries[1]["modifiedAt"].as_str().unwrap().len() == 19);
    let output_json: Value = serde_json::from_str(listing["output"].as_str().unwrap()).unwrap();
    assert_eq!(output_json["protocol"], "sftp");

    // rename / copy / move
    let renamed = sftp::sftp_rename(
        &live(json!({"remotePath": w("a.txt"), "newPath": w("b.txt")})),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        renamed,
        json!({"ok": true, "fromPath": w("a.txt"), "toPath": w("b.txt")})
    );
    sftp::sftp_copy(
        &live(json!({"remotePath": w("d1"), "newPath": w("d1copy"), "recursive": true})),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(work.join("d1copy/d2/inner.bin")).unwrap(),
        b"12345"
    );
    sftp::sftp_move(
        &live(json!({"remotePath": w("d1copy"), "newPath": w("d1moved"), "recursive": true})),
        &ctx,
    )
    .await
    .unwrap();
    assert!(work.join("d1moved/d2/inner.bin").exists() && !work.join("d1copy").exists());

    // Stateless (own connection, key file from the body) recursive upload/download.
    let local = sshd.dir.path().join("local_tree");
    std::fs::create_dir_all(local.join("sub")).unwrap();
    std::fs::write(local.join("top.txt"), b"top").unwrap();
    std::fs::write(local.join("sub/deep.txt"), vec![7u8; 200_000]).unwrap();
    let progress = Arc::new(AtomicU64::new(0));
    let seen = progress.clone();
    let mut stateless = sshd.ctx();
    stateless.control = TransferControl {
        progress: Some(Arc::new(move |p| {
            seen.store(p.bytes_done, Ordering::SeqCst)
        })),
        cancel: CancelFlag::new(),
    };
    let up = sftp::sftp_upload(
        &sshd.body(json!({"localPath": local.display().to_string(), "remotePath": w("up"), "recursive": true})),
        &stateless,
    )
    .await
    .unwrap();
    assert_eq!(
        up["output"],
        format!(
            "Uploaded {} -> sftp://127.0.0.1:{}/{}\n",
            local.display(),
            sshd.port,
            w("up")
        )
    );
    assert_eq!(progress.load(Ordering::SeqCst), 200_003);
    assert_eq!(
        std::fs::read(work.join("up/sub/deep.txt")).unwrap().len(),
        200_000
    );

    let back = sshd.dir.path().join("back");
    sftp::sftp_download(
        &sshd.body(json!({"remotePath": w("up"), "localPath": back.display().to_string(), "recursive": true})),
        &sshd.ctx(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(back.join("top.txt")).unwrap(), b"top");
    assert_eq!(
        std::fs::read(back.join("sub/deep.txt")).unwrap().len(),
        200_000
    );

    // Cancellation stops a transfer.
    let cancelled = sshd.ctx();
    cancelled.control.cancel.cancel();
    let err = sftp::sftp_upload(
        &sshd.body(json!({"localPath": local.join("top.txt").display().to_string(), "remotePath": w("never.txt")})),
        &cancelled,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);

    // Stage for drag-out, with duplicate basenames kept apart.
    let stage_root = sshd.dir.path().join("stages");
    let staged = sftp::sftp_stage(
        &live(json!({"items": [
            {"remotePath": w("b.txt")},
            {"remotePath": w("d1moved/d2"), "isDir": true},
            {"remotePath": w("up/sub/../top.txt")},
            {"remotePath": w("b.txt")}
        ]})),
        &ctx,
        Some(&stage_root),
    )
    .await
    .unwrap();
    let paths: Vec<PathBuf> = staged["localPaths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| PathBuf::from(p.as_str().unwrap()))
        .collect();
    let stage_dir = PathBuf::from(staged["stageDir"].as_str().unwrap());
    assert!(stage_dir.starts_with(&stage_root));
    assert_eq!(paths[0], stage_dir.join("b.txt"));
    assert_eq!(paths[3], stage_dir.join("2-b.txt"));
    assert_eq!(std::fs::read(paths[1].join("inner.bin")).unwrap(), b"12345");
    assert_eq!(std::fs::read_to_string(&paths[2]).unwrap(), "top");

    // Recursive delete and errors.
    let deleted = sftp::sftp_delete(
        &live(json!({"remotePath": w("up"), "recursive": true})),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        deleted["output"],
        format!("Deleted sftp://127.0.0.1:22/{}\n", w("up"))
    );
    assert!(!work.join("up").exists());
    let err = sftp::sftp_read(&live(json!({"remotePath": w("missing.txt")})), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);

    // No usable credentials on a fresh connection → AUTH_FAILED.
    let err = sftp::sftp_list(
        &json!({"host": "127.0.0.1", "port": sshd.port, "username": whoami()}),
        &sshd.ctx(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::AuthFailed);

    session.close().await;
}
