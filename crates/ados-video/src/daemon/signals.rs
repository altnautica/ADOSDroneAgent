//! Signal wiring for the `ados-video` daemon.

use std::sync::Arc;

use ados_protocol::shutdown::Shutdown;
use tokio::sync::Notify;

/// Take over SIGTERM / SIGINT (shut down) and SIGUSR1 (a fresh `/dev/video*`
/// node, per the udev rule).
///
/// The handlers are in place when this returns, not when some task first runs:
/// until then SIGUSR1 has its default action and a camera enumerating during
/// startup would terminate the service. A notification sent before anything
/// waits on `camera_plugged` is kept.
#[cfg(unix)]
pub(super) fn install(shutdown: Shutdown, camera_plugged: Arc<Notify>) -> std::io::Result<()> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigusr1 = signal(SignalKind::user_defined1())?;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sigterm.recv() => {
                    tracing::info!("received SIGTERM");
                    shutdown.trigger();
                    break;
                }
                _ = sigint.recv() => {
                    tracing::info!("received SIGINT");
                    shutdown.trigger();
                    break;
                }
                _ = sigusr1.recv() => {
                    tracing::debug!("received SIGUSR1: camera hotplug");
                    camera_plugged.notify_one();
                }
            }
        }
    });
    Ok(())
}

/// Off unix only Ctrl-C drives shutdown; nothing signals a camera hotplug.
#[cfg(not(unix))]
pub(super) fn install(shutdown: Shutdown, _camera_plugged: Arc<Notify>) -> std::io::Result<()> {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("received Ctrl-C");
            shutdown.trigger();
        }
    });
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A camera hotplug signalled right after the install, before any task of
    /// the runtime ran and before anything waits for it, neither ends the
    /// process nor is lost.
    #[tokio::test]
    async fn a_hotplug_during_startup_is_kept() {
        let plugged = Arc::new(Notify::new());
        let shutdown = Shutdown::new();
        install(shutdown.clone(), Arc::clone(&plugged)).unwrap();
        nix::sys::signal::kill(
            nix::unistd::Pid::this(),
            nix::sys::signal::Signal::SIGUSR1,
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), plugged.notified())
            .await
            .expect("the hotplug reaches the pipeline");
        shutdown.trigger();
    }
}
