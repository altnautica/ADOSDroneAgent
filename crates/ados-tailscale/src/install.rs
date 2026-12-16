//! Installing Tailscale with its official install script, as a background job
//! whose output goes to `<log dir>/tailscale-install.log`.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use ados_proc::lines::BoundedLines;
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use tokio::io::AsyncWriteExt;

use crate::{InstallJob, InstallState, TailscaleError};

/// The official install script, run through `sh`; stderr joins stdout so the
/// log carries both in order.
const INSTALL_SCRIPT: &str = "exec 2>&1; curl -fsSL https://tailscale.com/install.sh | sh";

/// The install log's file name under the log directory.
pub const INSTALL_LOG: &str = "tailscale-install.log";

/// Lines of the log the job keeps.
const TAIL_LINES: usize = 20;

/// The longest an install may run before it is ended.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The install job this process ran, if any.
static JOB: Mutex<Option<InstallJob>> = Mutex::new(None);

fn set_job(state: InstallState, tail: &VecDeque<String>) {
    *JOB.lock().unwrap_or_else(|p| p.into_inner()) = Some(InstallJob {
        state,
        log_tail: tail.iter().cloned().collect(),
    });
}

/// The install job this process ran, if any.
pub fn install_job() -> Option<InstallJob> {
    JOB.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Start installing Tailscale in the background. Refused when it is already
/// installed or an install is already running. Progress shows in
/// [`install_job`]; the sidecar is rewritten when the job ends.
pub async fn install() -> Result<(), TailscaleError> {
    if crate::cli::binary().is_some() {
        return Err(TailscaleError::AlreadyInstalled);
    }
    if install_job().is_some_and(|j| j.state == InstallState::Running) {
        return Err(TailscaleError::InstallRunning);
    }
    let args = vec!["-c".to_string(), INSTALL_SCRIPT.to_string()];
    let mut child = GroupChild::spawn(
        "tailscale-install",
        Spec {
            program: "sh",
            args: &args,
            stdout: StdoutMode::Piped,
            stderr: StderrMode::Null,
        },
    )
    .map_err(|e| TailscaleError::Command(format!("start the install: {e}")))?;
    set_job(InstallState::Running, &VecDeque::new());
    let stdout = child.take_stdout();
    tokio::spawn(async move {
        let ok = match tokio::time::timeout(INSTALL_TIMEOUT, run_job(&mut child, stdout)).await {
            Ok(ok) => ok,
            Err(_) => {
                child.terminate(Duration::from_secs(5)).await;
                let mut tail = tail_of_job();
                push_line(&mut tail, "install timed out".to_string());
                set_job(InstallState::Failed, &tail);
                false
            }
        };
        tracing::info!(ok, "tailscale_install_finished");
        crate::sidecar::refresh(&crate::sidecar::default_path()).await;
    });
    Ok(())
}

fn tail_of_job() -> VecDeque<String> {
    install_job()
        .map(|j| j.log_tail.into_iter().collect())
        .unwrap_or_default()
}

fn push_line(tail: &mut VecDeque<String>, line: String) {
    if tail.len() == TAIL_LINES {
        tail.pop_front();
    }
    tail.push_back(line);
}

/// Copy the script's output to the log and the job tail, then record how it
/// ended. True when the script exited 0 and the CLI is now present.
async fn run_job(child: &mut GroupChild, stdout: Option<tokio::process::ChildStdout>) -> bool {
    let log_path = ados_protocol::paths::log_dir().join(INSTALL_LOG);
    if let Some(dir) = log_path.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let mut log = tokio::fs::File::create(&log_path).await.ok();
    let mut tail = VecDeque::with_capacity(TAIL_LINES);
    if let Some(out) = stdout {
        let mut lines = BoundedLines::new(out);
        while let Some(line) = lines.next_line().await {
            if let Some(f) = log.as_mut() {
                let _ = f.write_all(line.as_bytes()).await;
                let _ = f.write_all(b"\n").await;
            }
            if !line.trim().is_empty() {
                push_line(&mut tail, line);
                set_job(InstallState::Running, &tail);
            }
        }
    }
    let ok = match child.wait().await {
        Ok(status) if status.success() => crate::cli::binary().is_some(),
        Ok(status) => {
            push_line(&mut tail, format!("install exited with {status}"));
            false
        }
        Err(e) => {
            push_line(&mut tail, format!("install: {e}"));
            false
        }
    };
    let state = if ok {
        InstallState::Done
    } else {
        InstallState::Failed
    };
    set_job(state, &tail);
    ok
}
