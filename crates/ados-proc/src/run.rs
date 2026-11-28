//! Run a short command with a timeout and capture its output.
//!
//! [`run`] is the async form for daemons on a tokio runtime; [`run_blocking`]
//! is the synchronous form for code that already runs on a blocking thread.

use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::process::Command;

/// How a [`run`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The command exited (`code` is `None` on a signal death).
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// The command could not be started.
    SpawnFailed(String),
    /// Waiting on or reading from the command failed.
    WaitFailed(String),
    /// The timeout elapsed; the command was killed.
    TimedOut,
}

impl RunOutcome {
    /// True for an exit with status 0.
    pub fn success(&self) -> bool {
        matches!(self, Self::Exited { code: Some(0), .. })
    }

    /// The captured stdout, or `""` when the command did not exit.
    pub fn stdout(&self) -> &str {
        match self {
            Self::Exited { stdout, .. } => stdout,
            _ => "",
        }
    }
}

/// Run `program args` with `env` added, a null stdin and piped stdout and
/// stderr. The child is killed if `timeout` elapses (or the future is
/// dropped). Output is decoded lossily.
pub async fn run(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    timeout: Duration,
) -> RunOutcome {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return RunOutcome::SpawnFailed(e.to_string()),
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => RunOutcome::Exited {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Ok(Err(e)) => RunOutcome::WaitFailed(e.to_string()),
        Err(_) => RunOutcome::TimedOut,
    }
}

/// Run `cmd` synchronously with a null stdin and piped stdout and stderr, as
/// the leader of its own process group. If `timeout` elapses (before the
/// leader exits, or before a member it left behind closes the output pipes)
/// the whole group is killed and this returns [`RunOutcome::TimedOut`], so a
/// hung tool and anything it forked never outlive the call. Output is decoded
/// lossily.
pub fn run_blocking(mut cmd: std::process::Command, timeout: Duration) -> RunOutcome {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return RunOutcome::SpawnFailed(e.to_string()),
    };
    // Drain both pipes on their own threads so a chatty child never blocks on
    // a full pipe while this thread waits for it to exit.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut nap = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // A member the leader left behind may still hold the pipes:
                // collect the output only until the deadline.
                let out = collect(stdout, deadline);
                let err = collect(stderr, deadline);
                return match (out, err) {
                    (Some(stdout), Some(stderr)) => RunOutcome::Exited {
                        code: status.code(),
                        stdout,
                        stderr,
                    },
                    _ => {
                        // The group outlives its reaped leader only while a
                        // member remains, so its id is still this group's.
                        kill_pgid(child.id());
                        RunOutcome::TimedOut
                    }
                };
            }
            Ok(None) => {}
            Err(e) => {
                kill_group(&mut child);
                return RunOutcome::WaitFailed(e.to_string());
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_group(&mut child);
            // The drain threads are left to finish on their own: a member
            // that escaped the group could hold a pipe open indefinitely.
            return RunOutcome::TimedOut;
        }
        std::thread::sleep(nap.min(deadline - now));
        nap = (nap * 2).min(Duration::from_millis(20));
    }
}

type Drained = std::sync::mpsc::Receiver<Vec<u8>>;

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> Option<Drained> {
    let mut pipe = pipe?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    Some(rx)
}

/// The drained output, or `None` if the pipe is still open at `deadline`.
fn collect(drained: Option<Drained>, deadline: Instant) -> Option<String> {
    let Some(rx) = drained else {
        return Some(String::new());
    };
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// SIGKILL the process group `pgid` (Linux; elsewhere a no-op).
fn kill_pgid(pgid: u32) {
    #[cfg(target_os = "linux")]
    {
        use nix::sys::signal::{killpg, Signal};
        let _ = killpg(nix::unistd::Pid::from_raw(pgid as i32), Signal::SIGKILL);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pgid;
}

/// Kill `child`'s process group (it leads one) and reap the leader.
fn kill_group(child: &mut std::process::Child) {
    kill_pgid(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn captures_exit_code_and_both_streams() {
        let out = run("sh", &["-c", "printf out; printf err >&2; exit 3"], &[], T).await;
        assert_eq!(
            out,
            RunOutcome::Exited {
                code: Some(3),
                stdout: "out".into(),
                stderr: "err".into()
            }
        );
        assert!(!out.success());
    }

    #[tokio::test]
    async fn passes_env_and_reports_success() {
        let out = run("sh", &["-c", "printf \"$X\""], &[("X", "v")], T).await;
        assert!(out.success());
        assert_eq!(out.stdout(), "v");
    }

    #[tokio::test]
    async fn missing_program_is_a_spawn_failure() {
        let out = run("/nonexistent/ados-proc-test", &[], &[], T).await;
        assert!(matches!(out, RunOutcome::SpawnFailed(_)));
        assert_eq!(out.stdout(), "");
    }

    #[tokio::test]
    async fn a_slow_command_times_out() {
        let out = run("sleep", &["10"], &[], Duration::from_millis(100)).await;
        assert_eq!(out, RunOutcome::TimedOut);
    }

    fn sh(script: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn blocking_captures_exit_code_and_both_streams() {
        let out = run_blocking(sh("printf out; printf err >&2; exit 3"), T);
        assert_eq!(
            out,
            RunOutcome::Exited {
                code: Some(3),
                stdout: "out".into(),
                stderr: "err".into()
            }
        );
    }

    #[test]
    fn blocking_missing_program_is_a_spawn_failure() {
        let out = run_blocking(std::process::Command::new("/nonexistent/ados-proc-test"), T);
        assert!(matches!(out, RunOutcome::SpawnFailed(_)));
    }

    #[test]
    fn blocking_timeout_kills_and_reaps_the_child() {
        let pid_file = tempfile::NamedTempFile::new().unwrap();
        let script = format!("echo $$ > {}; exec sleep 5", pid_file.path().display());
        let started = Instant::now();
        let out = run_blocking(sh(&script), Duration::from_millis(100));
        assert_eq!(out, RunOutcome::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
        let pid = std::fs::read_to_string(pid_file.path()).unwrap();
        let pid = pid.trim();
        assert!(!pid.is_empty());
        // Killed and reaped: no zombie entry remains.
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn blocking_timeout_kills_the_whole_group() {
        let pid_file = tempfile::NamedTempFile::new().unwrap();
        // The grandchild keeps the pipes open; only a group kill ends it.
        let script = format!("sleep 5 & echo $! > {}; wait", pid_file.path().display());
        let out = run_blocking(sh(&script), Duration::from_millis(200));
        assert_eq!(out, RunOutcome::TimedOut);
        let pid = std::fs::read_to_string(pid_file.path()).unwrap();
        let pid = pid.trim().to_string();
        // The grandchild is reparented to init, which reaps it shortly after.
        let gone = (0..100).any(|_| {
            let dead = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.contains(") Z "))
                .unwrap_or(true);
            if !dead {
                std::thread::sleep(Duration::from_millis(10));
            }
            dead
        });
        assert!(gone, "grandchild {pid} outlived the group kill");
    }

    #[test]
    fn blocking_a_member_left_holding_the_pipes_cannot_outrun_the_timeout() {
        let pid_file = tempfile::NamedTempFile::new().unwrap();
        // The leader exits at once; its background child keeps stdout open.
        let script = format!("sleep 5 & echo $! > {}; exit 0", pid_file.path().display());
        let started = Instant::now();
        let out = run_blocking(sh(&script), Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(out, RunOutcome::TimedOut);
        let pid = std::fs::read_to_string(pid_file.path()).unwrap();
        let pid = pid.trim().to_string();
        let gone = (0..100).any(|_| {
            let dead = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.contains(") Z "))
                .unwrap_or(true);
            if !dead {
                std::thread::sleep(Duration::from_millis(10));
            }
            dead
        });
        assert!(gone, "left-behind member {pid} outlived the call");
    }
}
