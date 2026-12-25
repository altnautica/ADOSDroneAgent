//! Stop and reload signals.

use std::sync::Arc;

use tokio::sync::Notify;

/// The signals that stop a service, registered once for the process life:
/// SIGTERM and SIGINT on Unix; Ctrl-C and the console close and shutdown events
/// on Windows.
pub struct StopSignals {
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    shutdown: tokio::signal::windows::CtrlShutdown,
}

impl StopSignals {
    /// Register the handlers. From here on the signals no longer end the
    /// process by themselves.
    #[cfg(unix)]
    pub fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            term: signal(SignalKind::terminate())?,
            int: signal(SignalKind::interrupt())?,
        })
    }

    /// Register the handlers.
    #[cfg(windows)]
    pub fn new() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_c, ctrl_close, ctrl_shutdown};
        Ok(Self {
            ctrl_c: ctrl_c()?,
            close: ctrl_close()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    /// Wait for the next stop signal and name it. Cancel-safe: a signal that
    /// arrives while nobody waits is kept.
    #[cfg(unix)]
    pub async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.term.recv() => "SIGTERM",
            _ = self.int.recv() => "SIGINT",
        }
    }

    /// Wait for the next stop signal and name it.
    #[cfg(windows)]
    pub async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.ctrl_c.recv() => "ctrl-c",
            _ = self.close.recv() => "console close",
            _ = self.shutdown.recv() => "system shutdown",
        }
    }
}

/// Resolve on the first stop signal, logging which it was.
///
/// Without handlers this waits forever: the signals then keep their default
/// action and end the process themselves.
pub async fn stop_requested() {
    match StopSignals::new() {
        Ok(mut stop) => {
            let signal = stop.recv().await;
            tracing::info!(signal, "stop signal received");
        }
        Err(e) => {
            tracing::error!(error = %e, "stop_signal_handlers_unavailable");
            std::future::pending().await
        }
    }
}

/// Notified on every SIGHUP, the in-place config reload. A reload that arrives
/// while nobody waits is kept, and a burst counts as one. Never notified off
/// Unix.
pub fn reload_requests() -> Arc<Notify> {
    let reload = Arc::new(Notify::new());
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::hangup()) {
            Ok(mut hup) => {
                let reload = reload.clone();
                tokio::spawn(async move {
                    while hup.recv().await.is_some() {
                        tracing::info!("config_reload_requested");
                        reload.notify_one();
                    }
                });
            }
            Err(e) => tracing::error!(error = %e, "reload_signal_handler_unavailable"),
        }
    }
    reload
}
