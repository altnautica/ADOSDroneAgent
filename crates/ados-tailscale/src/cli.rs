//! The `tailscale` CLI calls: status, login, HTTPS publish and logout.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;

use crate::parse::{self, UpEvent};
use crate::{ServeMode, TailscaleError, TailscaleStatus, CONTROL_PORT, PROXY_PROTOCOL_PORT};

/// The bound on a short `tailscale` call (status, serve, logout).
const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long [`connect`] waits for `tailscale up` to report a login link or a
/// connected state.
const UP_REPORT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a `tailscale up` waiting on a browser login is kept running.
const UP_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// The cancel handle of the `tailscale up` still waiting on a login, so a new
/// connect replaces it rather than stacking a second one.
static PENDING_UP: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

/// Where the CLI is looked for when it is not on `PATH`.
const FALLBACK_DIRS: [&str; 3] = ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];

/// The `tailscale` CLI on this host, if installed.
pub(crate) fn binary() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(FALLBACK_DIRS.iter().map(PathBuf::from))
        .map(|dir| dir.join("tailscale"))
        .find(|p| p.is_file())
}

/// Run `tailscale args` bounded by [`CALL_TIMEOUT`].
async fn call(bin: &Path, args: &[&str]) -> ados_proc::RunOutcome {
    ados_proc::run::run(&bin.to_string_lossy(), args, &[], CALL_TIMEOUT).await
}

/// A failed call as an error: its stderr, else its stdout, else how it ended.
fn failure(what: &str, outcome: &ados_proc::RunOutcome) -> TailscaleError {
    let text = [outcome.stderr(), outcome.stdout()]
        .into_iter()
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match outcome {
            ados_proc::Outcome::TimedOut => "timed out".to_string(),
            ados_proc::Outcome::SpawnFailed(e) | ados_proc::Outcome::WaitFailed(e) => e.clone(),
            _ => format!("exit {:?}", outcome.code()),
        });
    TailscaleError::Command(format!("{what}: {text}"))
}

/// Tailscale's state on this node, read from the CLI. Never fails: anything
/// the CLI does not answer is left empty. The install job is this process's.
pub async fn status() -> TailscaleStatus {
    let mut out = TailscaleStatus {
        schema: crate::STATUS_SCHEMA,
        install_job: crate::install_job(),
        ..TailscaleStatus::default()
    };
    let Some(bin) = binary() else {
        out.updated_at_ms = crate::now_ms();
        return out;
    };
    out.installed = true;
    let (version, daemon, serve) = tokio::join!(
        call(&bin, &["version"]),
        call(&bin, &["status", "--json"]),
        call(&bin, &["serve", "status", "--json"]),
    );
    out.version = version
        .stdout_if_ok()
        .and_then(|s| s.lines().next())
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty());
    // `status --json` prints the document even when it exits non-zero for a
    // logged-out node, so parse whatever came back.
    if let Some(d) = parse::parse_status(daemon.stdout()) {
        out.backend_state = d.backend_state;
        out.auth_url = d.auth_url;
        out.dns_name = d.dns_name;
        out.tailnet = d.tailnet;
        out.ips = d.ips;
        out.https_available = d.https_available;
    }
    if let Some(json) = serve.stdout_if_ok() {
        out.serve = parse::parse_serve(json, out.dns_name.as_deref());
    }
    out.updated_at_ms = crate::now_ms();
    out
}

/// Start the daemon where systemd runs it. Elsewhere (a desktop host) the
/// daemon is the Tailscale app's, already running.
#[cfg(target_os = "linux")]
async fn start_daemon() -> Result<(), TailscaleError> {
    let outcome = ados_proc::run::run(
        "systemctl",
        &["enable", "--now", "tailscaled"],
        &[],
        Duration::from_secs(30),
    )
    .await;
    if outcome.success() {
        Ok(())
    } else {
        Err(failure("start tailscaled", &outcome))
    }
}

#[cfg(not(target_os = "linux"))]
async fn start_daemon() -> Result<(), TailscaleError> {
    Ok(())
}

/// Write `key` to a private file under the run directory for
/// `tailscale up --auth-key=file:<path>`, so it never shows on a command line.
fn write_key_file(key: &str) -> Result<PathBuf, TailscaleError> {
    let path = ados_protocol::paths::run_dir().join("tailscale-auth-key");
    ados_protocol::sidecar::write_atomic(&path, key.trim().as_bytes(), 0o600)
        .map_err(|e| TailscaleError::Command(format!("store the auth key: {e}")))?;
    Ok(path)
}

/// Log this node in to a tailnet as `hostname`. Returns the login link the
/// operator opens to approve the node, or `None` when the node is connected
/// (already, or at once with `auth_key`). The `tailscale up` waiting on a
/// browser login keeps running for up to fifteen minutes.
///
/// DNS settings from the tailnet are not accepted (`--accept-dns=false`), so
/// the node's own resolver stays as it is.
pub async fn connect(
    auth_key: Option<&str>,
    hostname: &str,
) -> Result<Option<String>, TailscaleError> {
    let Some(bin) = binary() else {
        return Err(TailscaleError::NotInstalled);
    };
    start_daemon().await?;
    if status().await.is_running() {
        return Ok(None);
    }
    let key_file = match auth_key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => Some(write_key_file(key)?),
        None => None,
    };
    let mut args = vec![
        "up".to_string(),
        "--json".to_string(),
        "--accept-dns=false".to_string(),
        format!("--hostname={hostname}"),
    ];
    if let Some(path) = &key_file {
        args.push(format!("--auth-key=file:{}", path.display()));
    }
    let bin = bin.to_string_lossy().into_owned();
    let spawned = GroupChild::spawn(
        "tailscale-up",
        Spec {
            program: &bin,
            args: &args,
            stdout: StdoutMode::Piped,
            stderr: StderrMode::Piped,
        },
    );
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            remove_key_file(key_file.as_deref());
            return Err(TailscaleError::Command(format!("start tailscale up: {e}")));
        }
    };
    let (report_tx, report_rx) = oneshot::channel();
    let (cancel_tx, cancel_rx) = oneshot::channel();
    if let Some(previous) = PENDING_UP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .replace(cancel_tx)
    {
        let _ = previous.send(());
    }
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    tokio::spawn(supervise_up(child, stdout, stderr, report_tx, cancel_rx));
    let report = tokio::time::timeout(UP_REPORT_TIMEOUT, report_rx).await;
    remove_key_file(key_file.as_deref());
    match report {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(TailscaleError::Command(
            "tailscale up ended without a report".into(),
        )),
        Err(_) => Err(TailscaleError::Command(
            "tailscale up did not report a login link in time".into(),
        )),
    }
}

fn remove_key_file(path: Option<&Path>) {
    if let Some(path) = path {
        let _ = std::fs::remove_file(path);
    }
}

/// Own one `tailscale up`: read its JSON events until the first login link or
/// connected state and report it, keep draining its output, and end it after
/// [`UP_LIFETIME`] or when a newer connect cancels it.
async fn supervise_up(
    mut child: GroupChild,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    report: oneshot::Sender<Result<Option<String>, TailscaleError>>,
    mut cancel: oneshot::Receiver<()>,
) {
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        if let Some(mut err) = stderr {
            let mut buf = Vec::new();
            let _ = (&mut err).take(16 * 1024).read_to_end(&mut buf).await;
            text = String::from_utf8_lossy(&buf).trim().to_string();
            // Drain anything past the kept prefix so the child never blocks.
            let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
        }
        text
    });
    let mut report = Some(report);
    let lifetime = tokio::time::sleep(UP_LIFETIME);
    tokio::pin!(lifetime);
    if let Some(mut out) = stdout {
        let mut buf = Vec::new();
        let mut start = 0usize;
        let mut chunk = [0u8; 4096];
        loop {
            tokio::select! {
                read = out.read(&mut chunk) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if report.is_some() {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(event) = parse::scan_up_events(&buf, &mut start) {
                                let result = match event {
                                    UpEvent::Login(url) => Some(url),
                                    UpEvent::Running => None,
                                };
                                if let Some(tx) = report.take() {
                                    let _ = tx.send(Ok(result));
                                }
                                buf = Vec::new();
                            }
                        }
                    }
                },
                _ = &mut lifetime => {
                    child.terminate(Duration::from_secs(2)).await;
                    return;
                }
                _ = &mut cancel => {
                    child.terminate(Duration::from_secs(2)).await;
                    return;
                }
            }
        }
    }
    let exit = child.wait().await;
    if let Some(tx) = report.take() {
        let result = match exit {
            Ok(status) if status.success() => Ok(None),
            Ok(status) => {
                let text = errors.await.unwrap_or_default();
                Err(TailscaleError::Command(format!(
                    "tailscale up exited with {status}: {text}"
                )))
            }
            Err(e) => Err(TailscaleError::Command(format!("tailscale up: {e}"))),
        };
        let _ = tx.send(result);
    }
}

/// Turn the HTTPS publish of the control front on or off. On picks the mode
/// the installed Tailscale supports; off removes whichever mode is on.
pub async fn set_https(enabled: bool) -> Result<TailscaleStatus, TailscaleError> {
    let Some(bin) = binary() else {
        return Err(TailscaleError::NotInstalled);
    };
    let current = status().await;
    if enabled {
        if !current.is_running() {
            return Err(TailscaleError::NotConnected);
        }
        if !current.https_available {
            return Err(TailscaleError::HttpsNotEnabled);
        }
        let proxy_target = format!("tcp://127.0.0.1:{PROXY_PROTOCOL_PORT}");
        let http_target = format!("http://127.0.0.1:{CONTROL_PORT}");
        let args: Vec<&str> = match parse::publish_mode_for(current.version.as_deref()) {
            ServeMode::ProxyProtocol => vec![
                "serve",
                "--bg",
                "--yes",
                "--tls-terminated-tcp=443",
                "--proxy-protocol=2",
                &proxy_target,
            ],
            ServeMode::Http => vec!["serve", "--bg", "--yes", "--https=443", &http_target],
        };
        let outcome = call(&bin, &args).await;
        if !outcome.success() {
            return Err(failure("tailscale serve", &outcome));
        }
    } else if let Some(mode) = current.serve.mode {
        let off: &[&str] = match mode {
            ServeMode::ProxyProtocol => &["serve", "--tls-terminated-tcp=443", "off"],
            ServeMode::Http => &["serve", "--https=443", "off"],
        };
        let outcome = call(&bin, off).await;
        if !outcome.success() {
            return Err(failure("tailscale serve off", &outcome));
        }
    }
    Ok(status().await)
}

/// Log this node out of its tailnet.
pub async fn logout() -> Result<TailscaleStatus, TailscaleError> {
    let Some(bin) = binary() else {
        return Err(TailscaleError::NotInstalled);
    };
    let outcome = call(&bin, &["logout"]).await;
    if !outcome.success() {
        return Err(failure("tailscale logout", &outcome));
    }
    Ok(status().await)
}
