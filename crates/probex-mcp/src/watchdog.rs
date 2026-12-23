//! Routed-mode watchdog: leave when the desktop app is gone.
//!
//! A routed bridge is only useful while the app that issued its token is
//! running. Left alone it would sit on its client's stdin for hours and, on
//! Windows, keep `ProbeTerm.exe` locked, so the next update fails with "another
//! program is using this file" long after the window was closed. The attach
//! token is revoked when the app exits, so a bridge that outlives the app can
//! never work again; exiting lets the client see the server end and frees the file.

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// How often the app is probed.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(2);
/// Consecutive failed probes before the app is considered gone.
pub const STRIKES: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// The socket address of an `http://host:port[/...]` endpoint.
pub fn endpoint_addr(endpoint: &str) -> Option<SocketAddr> {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    let authority = rest.split('/').next()?;
    authority.to_socket_addrs().ok()?.next()
}

/// Whether something accepts connections at `addr`.
pub fn is_listening(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok()
}

/// Probe `addr` every `interval`; after `strikes` failures in a row call
/// `on_gone` and stop. A single success resets the count, so a slow moment is
/// not mistaken for the app being gone.
pub fn watch(addr: SocketAddr, interval: Duration, strikes: u32, on_gone: impl FnOnce()) {
    let mut failed = 0;
    loop {
        std::thread::sleep(interval);
        if is_listening(addr) {
            failed = 0;
            continue;
        }
        failed += 1;
        if failed >= strikes {
            on_gone();
            return;
        }
    }
}

/// Run [`watch`] on a background thread that exits the process when the app is gone.
pub fn spawn_exit_when_app_gone(endpoint: &str) {
    let Some(addr) = endpoint_addr(endpoint) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("probex-app-watchdog".into())
        .spawn(move || {
            watch(addr, PROBE_INTERVAL, STRIKES, || {
                eprintln!("probeterm mcp: the ProbeTerm app at {addr} is gone; exiting.");
                std::process::exit(0);
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn endpoint_forms() {
        assert_eq!(
            endpoint_addr("http://127.0.0.1:38471").unwrap().port(),
            38471
        );
        assert_eq!(endpoint_addr("http://127.0.0.1:9/api/x").unwrap().port(), 9);
        assert!(endpoint_addr("not an endpoint").is_none());
    }

    #[test]
    fn leaves_only_after_consecutive_failures() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let gone = Arc::new(AtomicBool::new(false));

        // While the app listens the watchdog never fires.
        let probe_gone = gone.clone();
        let handle = std::thread::spawn(move || {
            watch(addr, Duration::from_millis(20), 3, || {
                probe_gone.store(true, Ordering::SeqCst)
            })
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!gone.load(Ordering::SeqCst), "app is still up");

        drop(listener);
        handle.join().unwrap();
        assert!(
            gone.load(Ordering::SeqCst),
            "closing the app ends the bridge"
        );
    }
}
