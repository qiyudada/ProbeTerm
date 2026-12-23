//! One-click remote access: probeX opens the reverse tunnel itself, over an
//! SSH session it already has to the agent's host. The "host" here is an
//! in-process SSH server that honours `tcpip-forward` like OpenSSH does.

#![cfg(unix)]

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, Msg, Session};
use russh::{Channel, ChannelId};
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "test-master-token";

/// Remote forwards live as long as the connection, as with OpenSSH.
#[derive(Default)]
struct Listeners(Mutex<HashMap<u32, JoinHandle<()>>>);

impl Drop for Listeners {
    fn drop(&mut self) {
        for (_, task) in self.0.lock().unwrap().drain() {
            task.abort();
        }
    }
}

#[derive(Default)]
struct AgentHost {
    listeners: Arc<Listeners>,
}

impl server::Handler for AgentHost {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "probe" && password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    /// The tunnel self-check really runs here (this host's `curl`); any other
    /// command is an idle terminal that stays open.
    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let command = String::from_utf8_lossy(data).into_owned();
        if command.contains("PROBEX_TUNNEL") {
            let handle = session.handle();
            tokio::spawn(async move {
                let output = tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(&command)
                    .output()
                    .await
                    .unwrap();
                let _ = handle.data(channel, output.stdout).await;
                let _ = handle
                    .exit_status_request(channel, output.status.code().unwrap_or(1) as u32)
                    .await;
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
            });
        }
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        assert_eq!(address, "127.0.0.1", "the far end must stay on loopback");
        let Ok(listener) = tokio::net::TcpListener::bind(("127.0.0.1", *port as u16)).await else {
            return Ok(false);
        };
        let bound = u32::from(listener.local_addr().unwrap().port());
        *port = bound;
        let handle = session.handle();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, peer)) = listener.accept().await {
                let handle = handle.clone();
                tokio::spawn(async move {
                    let Ok(channel) = handle
                        .channel_open_forwarded_tcpip(
                            "127.0.0.1",
                            bound,
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await
                    else {
                        return;
                    };
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut socket).await;
                });
            }
        });
        self.listeners.0.lock().unwrap().insert(bound, task);
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        _address: &str,
        port: u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(match self.listeners.0.lock().unwrap().remove(&port) {
            Some(task) => {
                task.abort();
                true
            }
            None => false,
        })
    }
}

async fn start_agent_host() -> u16 {
    let config = Arc::new(server::Config {
        keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&[9; 32]))],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(config, socket, AgentHost::default()).await
                {
                    let _ = running.await;
                }
            });
        }
    });
    port
}

struct Pty {
    child: Child,
    a: String,
    _dir: tempfile::TempDir,
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn socat() -> Option<Pty> {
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
    Some(Pty {
        child,
        a,
        _dir: dir,
    })
}

async fn call(
    router: &axum::Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("x-probex-token", TOKEN)
        .body(
            body.map(|b| Body::from(b.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Attach through the SSH session, retrying while it finishes logging in.
async fn attach_over(router: &axum::Router, serial: &str, ssh: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (status, body) = call(
            router,
            "POST",
            "/api/mcp/attach",
            Some(json!({"sessionId": serial, "mode": "write", "remote": {"sshSessionId": ssh}})),
        )
        .await;
        if status == StatusCode::CREATED {
            return body;
        }
        assert!(
            Instant::now() < deadline,
            "attach never succeeded: {status} {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn port_closed(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn one_click_tunnel_reaches_the_app_and_dies_with_the_attachment() {
    let Some(pty) = socat() else { return };
    let dir = tempfile::tempdir().unwrap();
    let state =
        probex_api::app::boot(probex_api::app::BootOptions::isolated(dir.path(), TOKEN)).unwrap();
    let listener = probex_api::bind(0).await.unwrap();
    let app_port = listener.local_addr().unwrap().port();
    state
        .service
        .set_endpoint(format!("http://127.0.0.1:{app_port}"));
    tokio::spawn(probex_api::serve(listener, state.clone()));
    let router = probex_api::router(state.clone());
    let host_port = start_agent_host().await;

    let (_, serial) = call(
        &router,
        "POST",
        "/api/serial/connect",
        Some(json!({"port": pty.a, "baudrate": 115200})),
    )
    .await;
    let serial = serial["sessionId"].as_str().unwrap().to_string();
    let (status, ssh) = call(
        &router,
        "POST",
        "/api/ssh/connect",
        Some(json!({
            "host": "127.0.0.1", "port": host_port, "username": "probe",
            "password": "secret", "command": "idle", "strictHostKeyChecking": false,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ssh}");
    let ssh = ssh["sessionId"].as_str().unwrap().to_string();

    let attach = attach_over(&router, &serial, &ssh).await;
    let tunnel = &attach["remote"]["automatic"];
    assert_eq!(tunnel["sshSessionId"], ssh.as_str(), "{attach}");
    let far_port = tunnel["port"].as_u64().unwrap() as u16;
    // The app's own port is taken on this (shared) host, so the server picked one.
    assert_ne!(far_port, app_port);
    let guide_url = attach["links"]["guideUrl"].as_str().unwrap().to_string();
    assert!(guide_url.starts_with(&format!("http://127.0.0.1:{far_port}/agent/")));
    assert_eq!(attach["attachment"]["tunnel"]["port"], far_port);
    if Command::new("curl")
        .arg("--version")
        .stdout(Stdio::null())
        .status()
        .is_ok()
    {
        assert_eq!(attach["tunnelCheck"]["status"], "ok", "{attach}");
    }

    // What the agent does: read the guide through the tunnel.
    let guide = reqwest::get(&guide_url).await.unwrap();
    assert_eq!(guide.status(), 200);
    assert!(guide.text().await.unwrap().contains(&pty.a));

    // Revoking takes the tunnel down with the link.
    let attach_id = attach["attachment"]["attachId"].as_str().unwrap();
    let (status, _) = call(
        &router,
        "DELETE",
        &format!("/api/mcp/attach/{attach_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        port_closed(far_port).await,
        "the tunnel outlived its attachment"
    );

    // Ending the SSH session revokes what rode on it.
    let attach = attach_over(&router, &serial, &ssh).await;
    let far_port = attach["remote"]["automatic"]["port"].as_u64().unwrap() as u16;
    let (status, _) = call(&router, "POST", &format!("/api/ssh/{ssh}/disconnect"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&router, "GET", "/api/mcp/attachments", None).await;
    assert_eq!(list["attachments"], json!([]), "{list}");
    assert!(port_closed(far_port).await);

    // A serial session is not a way to the agent's host.
    let (status, body) = call(
        &router,
        "POST",
        "/api/mcp/attach",
        Some(json!({"sessionId": serial, "remote": {"sshSessionId": serial}})),
    )
    .await;
    assert_eq!(status.as_u16(), 409, "{body}");
}
