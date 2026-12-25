//! The panel driver install, run as a job the wizard polls.
//!
//! The installer script compiles an overlay and writes the boot configuration,
//! which this unit's sandbox cannot, so it runs in a transient systemd unit of
//! its own. One job runs at a time; the last few are kept, so a reloaded page
//! still finds its result. An agent restart forgets them, which is harmless: the
//! script can be run again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_control_core::probe::{on_path, status_only};
use ados_proc::lines::BoundedLines;
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::Serialize;
use tokio::io::AsyncRead;

use crate::routes::setup::now_iso;

/// A first install fetches packages and takes minutes. One past this is hung,
/// and would refuse every later install.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

const LOG_LINES: usize = 40;
const JOBS_KEPT: usize = 16;

const SCRIPT: &str = "install-display-overlay.sh";
const SCRIPT_DIRS: [&str; 2] = [
    "/opt/ados/source/scripts/drivers",
    "/usr/local/share/ados/scripts/drivers",
];

const SCRIPT_MISSING: &str = "The display-overlay installer script is not present on this agent. \
SSH into the box and run `curl -fsSL https://raw.githubusercontent.com/altnautica/ADOSDroneAgent/\
main/scripts/install.sh | sudo bash -s -- --upgrade` once to persist the driver scripts under \
/opt/ados/source/, then click Install again. This is a one-time fix per agent.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum DisplayJobStatus {
    Queued,
    Running,
    Done,
    Failed,
}

/// One install run, as the wizard polls it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DisplayJob {
    pub job_id: String,
    pub status: DisplayJobStatus,
    pub display_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
    /// The last lines the installer printed.
    pub log_tail: Vec<String>,
}

impl DisplayJob {
    /// The finished job of an operator who skipped the step.
    pub fn skipped() -> Self {
        let now = now_iso();
        Self {
            job_id: "skip".into(),
            status: DisplayJobStatus::Done,
            display_id: "none".into(),
            started_at: now.clone(),
            finished_at: Some(now),
            exit_code: Some(0),
            log_tail: vec!["operator skipped the display step".into()],
        }
    }

    fn unfinished(&self) -> bool {
        self.finished_at.is_none()
    }

    fn log(&mut self, line: String) {
        if self.log_tail.len() == LOG_LINES {
            self.log_tail.remove(0);
        }
        self.log_tail.push(line);
    }
}

/// Why an install did not start.
#[derive(Debug, PartialEq, Eq)]
pub enum NotStarted {
    /// Another install is under way.
    Busy(String),
    /// The installer script is not on this node.
    NoScript,
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(job) => write!(f, "another install job ({job}) is running"),
            Self::NoScript => f.write_str(SCRIPT_MISSING),
        }
    }
}

/// The installs of this process.
#[derive(Clone, Default)]
pub struct Installs(Arc<Mutex<Vec<DisplayJob>>>);

/// The one job list the routes share.
pub fn installs() -> &'static Installs {
    static INSTALLS: std::sync::LazyLock<Installs> = std::sync::LazyLock::new(Installs::default);
    &INSTALLS
}

impl Installs {
    pub fn get(&self, job_id: &str) -> Option<DisplayJob> {
        self.0.lock().iter().find(|j| j.job_id == job_id).cloned()
    }

    /// Install the driver of `display_id`, which the caller has checked the
    /// board declares: it becomes an argument of a root script.
    pub async fn start(&self, display_id: &str) -> Result<DisplayJob, NotStarted> {
        let script = script().ok_or(NotStarted::NoScript);
        let job = self.queue(display_id, script.is_ok())?;
        let run = Run::of(&script?, &job).await;
        let installs = self.clone();
        let id = job.job_id.clone();
        tokio::spawn(async move { installs.run(&id, run, INSTALL_TIMEOUT).await });
        Ok(job)
    }

    /// Add a job, unless one is unfinished. With no script nothing is added.
    fn queue(&self, display_id: &str, script_present: bool) -> Result<DisplayJob, NotStarted> {
        let mut jobs = self.0.lock();
        if let Some(active) = jobs.iter().find(|j| j.unfinished()) {
            return Err(NotStarted::Busy(active.job_id.clone()));
        }
        if !script_present {
            return Err(NotStarted::NoScript);
        }
        let mut id = [0u8; 6];
        // Ids only have to differ from the few jobs kept.
        if getrandom::fill(&mut id).is_err() {
            id = (jobs.len() as u64).to_le_bytes()[..6]
                .try_into()
                .unwrap_or(id);
        }
        let job = DisplayJob {
            job_id: hex::encode(id),
            status: DisplayJobStatus::Queued,
            display_id: display_id.to_string(),
            started_at: now_iso(),
            finished_at: None,
            exit_code: None,
            log_tail: Vec::new(),
        };
        if jobs.len() == JOBS_KEPT {
            jobs.remove(0);
        }
        jobs.push(job.clone());
        Ok(job)
    }

    fn edit(&self, job_id: &str, change: impl FnOnce(&mut DisplayJob)) {
        if let Some(job) = self.0.lock().iter_mut().find(|j| j.job_id == job_id) {
            change(job);
        }
    }

    async fn run(&self, job_id: &str, run: Run, timeout: Duration) {
        self.edit(job_id, |job| {
            job.status = DisplayJobStatus::Running;
            job.log(format!("[{}] starting {}", now_iso(), run.argv.join(" ")));
        });
        let (code, last) = match tokio::time::timeout(timeout, self.drive(job_id, &run)).await {
            Ok(Ok(code)) => (code, format!("exit code {code}")),
            Ok(Err(e)) => (-1, format!("the installer did not run: {e}")),
            Err(_) => {
                // The script runs in the transient unit: ending our client
                // would leave it running.
                if let Some(unit) = &run.unit {
                    status_only("systemctl", &["stop", unit], Duration::from_secs(30)).await;
                }
                let limit = timeout.as_secs();
                (
                    -1,
                    format!("install did not finish within {limit} s; stopped"),
                )
            }
        };
        if code != 0 {
            tracing::warn!(job = job_id, outcome = %last, "display install failed");
        }
        self.edit(job_id, |job| {
            let now = now_iso();
            job.log(format!("[{now}] {last}"));
            job.exit_code = Some(code);
            job.status = if code == 0 {
                DisplayJobStatus::Done
            } else {
                DisplayJobStatus::Failed
            };
            job.finished_at = Some(now);
        });
    }

    async fn drive(&self, job_id: &str, run: &Run) -> std::io::Result<i32> {
        let (program, args) = run
            .argv
            .split_first()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut child = GroupChild::spawn(
            "display-install",
            Spec {
                program,
                args,
                stdout: StdoutMode::Piped,
                stderr: StderrMode::Piped,
            },
        )?;
        let (stdout, stderr) = (child.take_stdout(), child.take_stderr());
        tokio::join!(self.follow(job_id, stdout), self.follow(job_id, stderr));
        Ok(child.wait().await?.code().unwrap_or(-1))
    }

    /// Append every line of `stream` to the job's log.
    async fn follow(&self, job_id: &str, stream: Option<impl AsyncRead + Unpin>) {
        let Some(stream) = stream else {
            return;
        };
        let mut lines = BoundedLines::new(stream);
        while let Some(line) = lines.next_line().await {
            self.edit(job_id, |job| job.log(line));
        }
    }
}

/// What runs the installer, and the transient unit it runs in.
struct Run {
    argv: Vec<String>,
    unit: Option<String>,
}

impl Run {
    /// Under systemd in a transient unit; directly on a host without it.
    async fn of(script: &Path, job: &DisplayJob) -> Self {
        let install = [
            script.display().to_string(),
            "--display".to_string(),
            job.display_id.clone(),
        ];
        if !on_path("systemd-run").await {
            let argv = install.to_vec();
            return Self { argv, unit: None };
        }
        let unit = format!("ados-display-install-{}", job.job_id);
        let mut argv: Vec<String> = ["systemd-run", "--quiet", "--pipe", "--collect", "--unit"]
            .map(str::to_string)
            .to_vec();
        argv.push(unit.clone());
        argv.extend(install);
        Self {
            argv,
            unit: Some(unit),
        }
    }
}

fn script() -> Option<PathBuf> {
    SCRIPT_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(SCRIPT))
        .find(|path| path.is_file())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Run {
        Run {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            unit: None,
        }
    }

    async fn finish(script: &str, timeout: Duration) -> DisplayJob {
        let installs = Installs::default();
        let job = installs.queue("panel", true).unwrap();
        installs.run(&job.job_id, sh(script), timeout).await;
        installs.get(&job.job_id).unwrap()
    }

    #[tokio::test]
    async fn a_run_reports_its_exit_code_and_last_lines() {
        let limit = Duration::from_secs(20);
        let job = finish("echo one; echo two >&2", limit).await;
        assert_eq!(job.status, DisplayJobStatus::Done);
        assert_eq!(job.exit_code, Some(0));
        assert!(job.finished_at.is_some());
        for line in ["one", "two"] {
            assert!(job.log_tail.iter().any(|l| l == line), "{:?}", job.log_tail);
        }
        let job = finish("exit 3", limit).await;
        assert_eq!(job.status, DisplayJobStatus::Failed);
        assert_eq!(job.exit_code, Some(3));
        let job = finish(
            "i=0; while [ $i -lt 90 ]; do echo $i; i=$((i+1)); done",
            limit,
        )
        .await;
        assert_eq!(job.log_tail.len(), LOG_LINES);
        assert!(job.log_tail.iter().any(|l| l == "89"));
    }

    #[tokio::test]
    async fn a_hung_run_is_stopped_and_frees_the_slot() {
        let installs = Installs::default();
        let job = installs.queue("panel", true).unwrap();
        let busy = NotStarted::Busy(job.job_id.clone());
        assert_eq!(installs.queue("panel", true), Err(busy));
        let hung = sh("sleep 30");
        installs
            .run(&job.job_id, hung, Duration::from_millis(100))
            .await;
        let job = installs.get(&job.job_id).unwrap();
        assert_eq!(job.status, DisplayJobStatus::Failed);
        assert!(job.log_tail.last().unwrap().contains("did not finish"));
        assert!(installs.queue("panel", true).is_ok());
    }

    #[test]
    fn a_missing_script_takes_no_slot_and_old_jobs_are_dropped() {
        let installs = Installs::default();
        assert_eq!(installs.queue("panel", false), Err(NotStarted::NoScript));
        let mut first = None;
        for _ in 0..=JOBS_KEPT {
            let job = installs.queue("panel", true).unwrap();
            installs.edit(&job.job_id, |j| j.finished_at = Some(String::new()));
            first.get_or_insert(job.job_id);
        }
        assert_eq!(installs.0.lock().len(), JOBS_KEPT);
        assert!(installs.get(&first.unwrap()).is_none());
    }
}
