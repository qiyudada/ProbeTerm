//! Ctrl+C / SIGTERM as a flag, so long-running commands can stop cleanly and
//! still write their report.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Set once the user asked to stop.
#[derive(Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Replace the default "terminate" action of Ctrl+C (and SIGTERM on Unix) with
/// setting the returned flag. Returns once the handlers are registered.
pub fn install() -> StopFlag {
    let flag = StopFlag::default();
    let thread_flag = flag.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("probex-signals".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = ready_tx.send(());
                return;
            };
            runtime.block_on(async move {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{signal, SignalKind};
                    let interrupt = signal(SignalKind::interrupt());
                    let terminate = signal(SignalKind::terminate());
                    let _ = ready_tx.send(());
                    let (Ok(mut interrupt), Ok(mut terminate)) = (interrupt, terminate) else {
                        return;
                    };
                    loop {
                        tokio::select! {
                            _ = interrupt.recv() => thread_flag.set(),
                            _ = terminate.recv() => thread_flag.set(),
                        }
                    }
                }
                #[cfg(windows)]
                {
                    let ctrl_c = tokio::signal::windows::ctrl_c();
                    let _ = ready_tx.send(());
                    let Ok(mut ctrl_c) = ctrl_c else { return };
                    while ctrl_c.recv().await.is_some() {
                        thread_flag.set();
                    }
                }
            });
        });
    if spawned.is_ok() {
        let _ = ready_rx.recv();
    }
    flag
}
