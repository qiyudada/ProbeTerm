//! Telnet against an in-process TCP server speaking IAC, and FTP against a
//! minimal in-process FTP server (USER/PASS/TYPE/PASV/MLSD/STOR/RETR/SIZE/DELE).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use probex_device::protocols::common::{CancelFlag, TransferControl};
use probex_device::protocols::ftp;
use probex_device::protocols::telnet::{self, TelnetConnectOptions, DO, IAC, WILL, WONT};
use probex_device::protocols::SessionEvent;
use probex_domain::ErrorCode;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TTYPE: u8 = 24;
const ECHO: u8 = 1;

async fn read_line(stream: &mut tokio::net::TcpStream, seen: &mut Vec<u8>) -> String {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).await.unwrap();
        seen.push(byte[0]);
        if byte[0] == IAC {
            let mut rest = [0u8; 2];
            stream.read_exact(&mut rest).await.unwrap();
            seen.extend_from_slice(&rest);
            continue;
        }
        if byte[0] == b'\n' {
            return String::from_utf8_lossy(&line).into_owned();
        }
        line.push(byte[0]);
    }
}

async fn telnet_server() -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        stream
            .write_all(&[
                IAC, DO, TTYPE, IAC, WILL, ECHO, b'l', b'o', b'g', b'i', b'n', b':', b' ',
            ])
            .await
            .unwrap();
        assert_eq!(read_line(&mut stream, &mut seen).await, "root");
        stream.write_all(b"Password: ").await.unwrap();
        assert_eq!(read_line(&mut stream, &mut seen).await, "pw");
        stream.write_all(b"\r\nbox# ").await.unwrap();
        assert_eq!(read_line(&mut stream, &mut seen).await, "uname");
        stream.write_all(b"uname\r\nLinux\r\nbox# ").await.unwrap();
        // Echo whatever the user types until it closes.
        let mut buf = [0u8; 64];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    seen.extend_from_slice(&buf[..n]);
                    let mut reply = buf[..n].to_vec();
                    reply.extend_from_slice(&[IAC, IAC]);
                    let _ = stream.write_all(&reply).await;
                }
            }
        }
        seen
    });
    (port, task)
}

fn telnet_options(port: u16) -> TelnetConnectOptions {
    TelnetConnectOptions {
        host: "127.0.0.1".into(),
        port,
        username: Some("root".into()),
        password: Some("pw".into()),
        command: Some("uname".into()),
        timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

#[tokio::test]
async fn telnet_session_logs_in_negotiates_and_echoes() {
    let (port, server) = telnet_server().await;
    let (session, mut events) = telnet::connect(telnet_options(port)).await.unwrap();
    let mut text = Vec::new();
    while !String::from_utf8_lossy(&text).ends_with("Linux\r\nbox# ") {
        match tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            SessionEvent::Data(data) => text.extend(data),
            SessionEvent::Closed { message, .. } => panic!("closed: {message}"),
            _ => {}
        }
    }
    assert!(!text.contains(&IAC), "IAC must not reach the terminal");
    session.write(b"x\xff").unwrap();
    let mut echoed = Vec::new();
    while echoed.len() < 3 {
        if let SessionEvent::Data(data) = events.recv().await.unwrap() {
            echoed.extend(data);
        }
    }
    assert_eq!(echoed, b"x\xff\xff");
    session.close();
    loop {
        if let SessionEvent::Closed { code, .. } = events.recv().await.unwrap() {
            assert_eq!(code, Some(0));
            break;
        }
    }
    let seen = server.await.unwrap();
    let wont_ttype = [IAC, WONT, TTYPE];
    let do_echo = [IAC, DO, ECHO];
    assert!(seen.windows(3).any(|w| w == wont_ttype), "{seen:?}");
    assert!(seen.windows(3).any(|w| w == do_echo), "{seen:?}");
    assert!(
        seen.ends_with(&[b'x', IAC, IAC]),
        "outgoing IAC must be doubled"
    );
}

#[tokio::test]
async fn telnet_run_command_returns_cleaned_output() {
    let (port, _server) = telnet_server().await;
    let output = telnet::run_command(telnet_options(port)).await.unwrap();
    assert_eq!(output, "Linux\nbox\n");
}

#[tokio::test]
async fn telnet_connect_refused_is_reported() {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let err = telnet::connect(telnet_options(port)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Io);
    assert!(err
        .message
        .starts_with(&format!("Unable to connect to telnet://127.0.0.1:{port}")));
}

// ── Minimal FTP server ─────────────────────────────────────────────────

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

fn serve_ftp(stream: TcpStream, files: Files) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut send = move |line: &str| {
        let _ = writer.write_all(format!("{line}\r\n").as_bytes());
    };
    send("220 fake ftp ready");
    let mut data_listener: Option<TcpListener> = None;
    let mut user = String::new();
    let mut line = String::new();
    while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
        let command = line.trim_end().to_string();
        line.clear();
        let (verb, arg) = command.split_once(' ').unwrap_or((command.as_str(), ""));
        let accept =
            |listener: &mut Option<TcpListener>| listener.take().unwrap().accept().unwrap().0;
        match verb.to_ascii_uppercase().as_str() {
            "USER" => {
                user = arg.to_string();
                send("331 password please");
            }
            "PASS" if user == "bob" && arg == "pw" => send("230 logged in"),
            "PASS" => send("530 Login incorrect."),
            "TYPE" => send("200 type set"),
            "PASV" => {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                data_listener = Some(listener);
                send(&format!(
                    "227 Entering Passive Mode (127,0,0,1,{},{})",
                    port >> 8,
                    port & 0xff
                ));
            }
            "MLSD" => {
                send("150 listing");
                let mut data = accept(&mut data_listener);
                let listing = files
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(name, body)| {
                        format!(
                            "type=file;size={};modify=20240708123000; {name}\r\n",
                            body.len()
                        )
                    })
                    .collect::<String>();
                let _ = data.write_all(
                    format!("type=cdir; .\r\ntype=dir;modify=20240101000000; sub\r\n{listing}")
                        .as_bytes(),
                );
                drop(data);
                send("226 done");
            }
            "STOR" => {
                send("150 send it");
                let mut data = accept(&mut data_listener);
                let mut body = Vec::new();
                data.read_to_end(&mut body).unwrap();
                files.lock().unwrap().insert(arg.to_string(), body);
                send("226 stored");
            }
            "RETR" => match files.lock().unwrap().get(arg).cloned() {
                Some(body) => {
                    send("150 here it comes");
                    let mut data = accept(&mut data_listener);
                    data.write_all(&body).unwrap();
                    drop(data);
                    send("226 sent");
                }
                None => send("550 No such file."),
            },
            "SIZE" => match files.lock().unwrap().get(arg) {
                Some(body) => send(&format!("213 {}", body.len())),
                None => send("550 No such file."),
            },
            "DELE" => match files.lock().unwrap().remove(arg) {
                Some(_) => send("250 deleted"),
                None => send("550 No such file."),
            },
            "QUIT" => {
                send("221 bye");
                break;
            }
            _ => send("502 not implemented"),
        }
    }
}

fn ftp_server() -> (u16, Files) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let files: Files = Arc::new(Mutex::new(HashMap::new()));
    let shared = files.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let files = shared.clone();
            std::thread::spawn(move || serve_ftp(stream, files));
        }
    });
    (port, files)
}

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("probex-ftp-")
        .tempdir_in(root)
        .unwrap()
}

#[tokio::test]
async fn ftp_routes_round_trip() {
    let (port, files) = ftp_server();
    let dir = scratch();
    let base = json!({"host": "127.0.0.1", "port": port, "username": "bob", "password": "pw"});
    let with = |extra: serde_json::Value| {
        let mut body = base.clone();
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };

    let local = dir.path().join("up.bin");
    std::fs::write(&local, vec![3u8; 70_000]).unwrap();
    let local_text = local.display().to_string();
    let progressed = Arc::new(Mutex::new(0u64));
    let sink = progressed.clone();
    let control = TransferControl {
        progress: Some(Arc::new(move |p| *sink.lock().unwrap() = p.bytes_done)),
        cancel: CancelFlag::new(),
    };
    let up = ftp::ftp_upload(
        &with(json!({"localPath": local_text, "remotePath": "up.bin"})),
        control,
    )
    .await
    .unwrap();
    assert_eq!(
        up,
        json!({"ok": true, "output": format!("Uploaded {local_text} -> ftp://127.0.0.1:{port}/up.bin\n")})
    );
    assert_eq!(*progressed.lock().unwrap(), 70_000);
    assert_eq!(files.lock().unwrap()["up.bin"].len(), 70_000);

    let listing = ftp::ftp_list(&base).await.unwrap();
    assert_eq!(listing["path"], ".");
    let entries = listing["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "cdir is dropped: {entries:?}");
    assert_eq!(
        entries[0],
        json!({"path": "sub", "type": "dir", "isDir": true, "size": null, "modifiedAt": "2024-01-01T00:00:00"})
    );
    assert_eq!(entries[1]["path"], "up.bin");
    assert_eq!(entries[1]["size"], 70_000);

    let back = dir.path().join("nested/back.bin");
    let down = ftp::ftp_download(
        &with(json!({"remotePath": "up.bin", "localPath": back.display().to_string()})),
        TransferControl::default(),
    )
    .await
    .unwrap();
    assert!(down["output"]
        .as_str()
        .unwrap()
        .starts_with("Downloaded ftp://127.0.0.1:"));
    assert_eq!(std::fs::read(&back).unwrap(), vec![3u8; 70_000]);

    let deleted = ftp::ftp_delete(&with(json!({"remotePath": "up.bin"})))
        .await
        .unwrap();
    assert_eq!(
        deleted["output"],
        format!("Deleted ftp://127.0.0.1:{port}/up.bin\n")
    );
    let err = ftp::ftp_delete(&with(json!({"remotePath": "up.bin"})))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);

    let err = ftp::ftp_list(&with(json!({"password": "nope"})))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::AuthFailed);

    let cancel = CancelFlag::new();
    cancel.cancel();
    let err = ftp::ftp_upload(
        &with(json!({"localPath": local.display().to_string(), "remotePath": "never.bin"})),
        TransferControl {
            progress: None,
            cancel,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
}
