//! What the previous owner leaves behind outside `/etc/ados`: the flight log
//! database, the saved Wi-Fi networks and the Tailscale login. Each is cleared
//! on its own, bounded, and a failure is reported by name without stopping the
//! rest.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use ados_net::cmd::CmdRunner;
use ados_net::managers::wifi_client::forget_all_networks;
use ados_tailscale::TailscaleError;

/// How long one step may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);

/// How long stopping the log store may take.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

const LOG_STORE_UNIT: &str = "ados-logd.service";

/// The names the reply lists each step under.
pub(super) const LOG_STORE: &str = "flight log database";
pub(super) const WIFI: &str = "saved Wi-Fi networks";
pub(super) const TAILSCALE: &str = "Tailscale login";

/// What was cleared, and what was not with the reason.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Cleared {
    pub done: Vec<&'static str>,
    pub failed: Vec<String>,
}

impl Cleared {
    fn record(&mut self, name: &'static str, outcome: Result<(), String>) {
        match outcome {
            Ok(()) => self.done.push(name),
            Err(reason) => {
                tracing::warn!(step = name, reason = %reason, "factory_reset_step_failed");
                self.failed.push(format!("{name}: {reason}"));
            }
        }
    }
}

/// Clear all three. `runner` issues the host commands and `logout` signs the
/// node out of its tailnet.
pub(super) async fn clear<L, T>(log_dir: &Path, runner: &dyn CmdRunner, logout: L) -> Cleared
where
    L: Future<Output = Result<T, TailscaleError>>,
{
    let mut cleared = Cleared::default();
    cleared.record(LOG_STORE, bounded(clear_log_store(log_dir, runner)).await);
    cleared.record(
        WIFI,
        bounded(async { forget_all_networks(runner).await.map(|_| ()) }).await,
    );
    cleared.record(
        TAILSCALE,
        bounded(async {
            match logout.await {
                // A node without Tailscale has no login to leave behind.
                Ok(_) | Err(TailscaleError::NotInstalled) => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        })
        .await,
    );
    cleared
}

async fn bounded(step: impl Future<Output = Result<(), String>>) -> Result<(), String> {
    tokio::time::timeout(STEP_TIMEOUT, step)
        .await
        .unwrap_or_else(|_| Err(format!("did not finish in {} s", STEP_TIMEOUT.as_secs())))
}

/// Stop the store, which holds the database open, then empty its folder. The
/// stop's own result does not decide anything: a node with the store off has no
/// unit to stop. The supervisor may bring the store back while the folder is
/// emptied, so a store that runs again is restarted onto the empty folder.
async fn clear_log_store(dir: &Path, runner: &dyn CmdRunner) -> Result<(), String> {
    let stop = stop_log_store();
    let stop: Vec<&str> = stop.iter().map(String::as_str).collect();
    let _ = runner.run(&stop, STOP_TIMEOUT).await;
    let folder = dir.to_path_buf();
    tokio::task::spawn_blocking(move || empty_dir(&folder))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(not(target_os = "macos"))]
    let _ = runner
        .run(
            &["systemctl", "--no-block", "try-restart", LOG_STORE_UNIT],
            STOP_TIMEOUT,
        )
        .await;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn stop_log_store() -> Vec<String> {
    ["systemctl", "stop", LOG_STORE_UNIT]
        .map(str::to_string)
        .to_vec()
}

/// A Mac runs the store under launchd, which leaves a job that exited cleanly
/// down until the supervisor starts it again.
#[cfg(target_os = "macos")]
fn stop_log_store() -> Vec<String> {
    use ados_protocol::launchd::{current_uid, service_target};
    let job = service_target(current_uid(), LOG_STORE_UNIT);
    vec!["launchctl".into(), "kill".into(), "SIGTERM".into(), job]
}

/// Delete everything inside `dir` and keep the folder, which its service's
/// sandbox expects. An absent folder is already empty.
fn empty_dir(dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut first_error = None;
    for entry in entries {
        let removed = entry.and_then(|entry| {
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())
            } else {
                std::fs::remove_file(entry.path())
            }
        });
        match removed {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => first_error = first_error.or(Some(e)),
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_net::cmd::CmdOut;
    use std::sync::Mutex;

    /// Answers `nmcli` from `nmcli_list` and every other command with success,
    /// recording each, and notes whether the store's folder still had its
    /// database when the store was stopped.
    struct Host<'a> {
        nmcli_list: CmdOut,
        log_dir: &'a Path,
        calls: Mutex<Vec<String>>,
        stopped_before_wipe: Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl CmdRunner for Host<'_> {
        async fn run(&self, argv: &[&str], _: Duration) -> CmdOut {
            let line = argv.join(" ");
            if line.contains("logd") && !line.contains("try-restart") {
                *self.stopped_before_wipe.lock().unwrap() = self.log_dir.join("logs.db").exists();
            }
            self.calls.lock().unwrap().push(line.clone());
            if line.contains("connection show") {
                return self.nmcli_list.clone();
            }
            CmdOut {
                rc: 0,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    fn host(log_dir: &Path, nmcli_list: CmdOut) -> Host<'_> {
        std::fs::create_dir_all(log_dir.join("quarantine")).unwrap();
        for file in ["logs.db", "logs.db-wal", "quarantine/old.db"] {
            std::fs::write(log_dir.join(file), "x").unwrap();
        }
        Host {
            nmcli_list,
            log_dir,
            calls: Mutex::default(),
            stopped_before_wipe: Mutex::new(false),
        }
    }

    #[tokio::test]
    async fn the_log_database_the_networks_and_the_tailnet_login_go() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(
            tmp.path(),
            CmdOut {
                rc: 0,
                stdout: "aaa-1:802-11-wireless:Home\nbbb-2:802-3-ethernet:Wired\n".into(),
                stderr: String::new(),
            },
        );
        let mut logged_out = false;
        let cleared = clear(tmp.path(), &host, async {
            logged_out = true;
            Ok(())
        })
        .await;
        assert_eq!(cleared.done, [LOG_STORE, WIFI, TAILSCALE]);
        assert!(cleared.failed.is_empty(), "{cleared:?}");
        assert!(logged_out);
        assert!(tmp.path().is_dir(), "the store's sandbox needs its folder");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        assert!(*host.stopped_before_wipe.lock().unwrap());
        let calls = host.calls.lock().unwrap();
        assert!(calls.contains(&"nmcli connection delete uuid aaa-1".to_string()));
        assert!(!calls.iter().any(|c| c.contains("bbb-2")), "{calls:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_step_that_fails_or_hangs_is_named_and_the_rest_still_run() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(
            tmp.path(),
            CmdOut::failed(8, "NetworkManager is not running"),
        );
        let hangs = std::future::pending::<Result<(), TailscaleError>>();
        let cleared = clear(tmp.path(), &host, hangs).await;
        assert_eq!(cleared.done, [LOG_STORE]);
        assert_eq!(cleared.failed.len(), 2, "{cleared:?}");
        assert!(cleared.failed[0].starts_with(WIFI));
        assert!(cleared.failed[1].starts_with(TAILSCALE));
    }

    #[tokio::test]
    async fn a_node_without_a_store_networks_or_tailscale_is_already_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(
            tmp.path(),
            CmdOut::failed(1, "No such file or directory (os error 2)"),
        );
        let absent = tmp.path().join("never-made");
        let not_installed = async { Err::<(), _>(TailscaleError::NotInstalled) };
        let cleared = clear(&absent, &host, not_installed).await;
        assert_eq!(cleared.done, [LOG_STORE, WIFI, TAILSCALE]);
    }
}
