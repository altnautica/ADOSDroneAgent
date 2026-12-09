//! Run a short command with a timeout and capture its output.
//!
//! [`Cmd`] describes the command; [`run`] and [`run_with_stdin`] are the
//! async shorthands for the common program-plus-arguments case.
//! [`Cmd::run_blocking`] is the synchronous form for code that already runs on
//! a blocking thread.
//!
//! Both forms spawn the child as the leader of its own process group and kill
//! the whole group when the timeout elapses, before the leader exits or before
//! a member it left behind closes the output pipes, so a hung tool and
//! anything it forked never outlive the call. On Windows a job object holding
//! the child and everything it starts plays the process group's part.

use std::io::{self, Read, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::cmd::Cmd;

/// How a run ended. `T` is the captured output: raw bytes, or text decoded
/// lossily ([`RunOutcome`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome<T> {
    /// The command exited (`code` is `None` on a signal death).
    Exited {
        code: Option<i32>,
        stdout: T,
        stderr: T,
    },
    /// The command could not be started.
    SpawnFailed(String),
    /// Waiting on or reading from the command failed.
    WaitFailed(String),
    /// The timeout elapsed; the command's process group was killed.
    TimedOut,
}

/// A run whose output is decoded lossily.
pub type RunOutcome = Outcome<String>;

impl<T> Outcome<T> {
    /// True for an exit with status 0.
    pub fn success(&self) -> bool {
        matches!(self, Self::Exited { code: Some(0), .. })
    }

    /// The exit code, or `None` when the command did not exit normally.
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Exited { code, .. } => *code,
            _ => None,
        }
    }

    /// The captured stdout of an exit with status 0, else `None`.
    pub fn stdout_if_ok(&self) -> Option<&T> {
        match self {
            Self::Exited {
                code: Some(0),
                stdout,
                ..
            } => Some(stdout),
            _ => None,
        }
    }
}

impl Outcome<Vec<u8>> {
    /// Decode both output streams lossily.
    pub fn into_text(self) -> RunOutcome {
        match self {
            Self::Exited {
                code,
                stdout,
                stderr,
            } => Outcome::Exited {
                code,
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            },
            Self::SpawnFailed(e) => Outcome::SpawnFailed(e),
            Self::WaitFailed(e) => Outcome::WaitFailed(e),
            Self::TimedOut => Outcome::TimedOut,
        }
    }
}

impl RunOutcome {
    /// The captured stdout, or `""` when the command did not exit.
    pub fn stdout(&self) -> &str {
        match self {
            Self::Exited { stdout, .. } => stdout,
            _ => "",
        }
    }

    /// The captured stderr, or `""` when the command did not exit.
    pub fn stderr(&self) -> &str {
        match self {
            Self::Exited { stderr, .. } => stderr,
            _ => "",
        }
    }
}

/// Run `program args` with `env` added and a null stdin, capturing both output
/// streams. The process group is killed if `timeout` elapses.
pub async fn run(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    timeout: Duration,
) -> RunOutcome {
    with_env(Cmd::new(program).args(args), env)
        .run(timeout)
        .await
}

/// [`run`] with `stdin` fed to the child and then closed.
pub async fn run_with_stdin(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &[u8],
    timeout: Duration,
) -> RunOutcome {
    with_env(Cmd::new(program).args(args), env)
        .stdin(stdin)
        .run(timeout)
        .await
}

fn with_env(cmd: Cmd, env: &[(&str, &str)]) -> Cmd {
    env.iter().fold(cmd, |cmd, (k, v)| cmd.env(k, v))
}

/// `ETXTBSY` on Linux and macOS: a binary still open for writing somewhere
/// (any concurrent fork inherits the writer's descriptor) refuses to exec for
/// a moment after it was written.
const ETXTBSY: i32 = 26;
const BUSY_RETRIES: u32 = 10;
const BUSY_BACKOFF: Duration = Duration::from_millis(20);

fn text_busy(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ETXTBSY)
}

/// The spawnable command: piped stdout and stderr, stdin piped only when there
/// are bytes to feed, and its own process group.
fn prepared(cmd: &Cmd) -> std::process::Command {
    let mut c = cmd.std_command();
    c.stdin(if cmd.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    c
}

pub(crate) async fn output_async(cmd: &Cmd, timeout: Duration) -> Outcome<Vec<u8>> {
    let mut tokio_cmd = tokio::process::Command::from(prepared(cmd));
    tokio_cmd.kill_on_drop(true);
    let mut tries = 0;
    let mut child = loop {
        match tokio_cmd.spawn() {
            Ok(c) => break c,
            Err(e) if text_busy(&e) && tries < BUSY_RETRIES => {
                tries += 1;
                tokio::time::sleep(BUSY_BACKOFF).await;
            }
            Err(e) => return Outcome::SpawnFailed(e.to_string()),
        }
    };
    #[cfg(windows)]
    let job = child.raw_handle().and_then(job::Job::contain);
    let pid = child.id();
    let stdin = child.stdin.take();
    let data = cmd.stdin.as_deref();
    let work = async move {
        // Feed stdin while the output is collected, so a child that writes
        // before it has read everything cannot deadlock against the feed.
        let feed = async {
            if let (Some(mut pipe), Some(data)) = (stdin, data) {
                use tokio::io::AsyncWriteExt;
                // A broken pipe (the child exited before reading) is not an
                // error here: the wait reports the real outcome.
                let _ = pipe.write_all(data).await;
                let _ = pipe.shutdown().await;
            }
        };
        let ((), out) = tokio::join!(feed, child.wait_with_output());
        out
    };
    tokio::pin!(work);
    match tokio::time::timeout(timeout, &mut work).await {
        Ok(Ok(out)) => Outcome::Exited {
            code: out.status.code(),
            stdout: out.stdout,
            stderr: out.stderr,
        },
        Ok(Err(e)) => Outcome::WaitFailed(e.to_string()),
        Err(_) => {
            // Kill the group while the leader is unreaped (its id is still the
            // group's), then drop the wait, whose kill_on_drop reaps it.
            if let Some(pid) = pid {
                kill_pgid(pid);
            }
            #[cfg(windows)]
            if let Some(job) = &job {
                job.terminate();
            }
            Outcome::TimedOut
        }
    }
}

pub(crate) fn output_blocking(cmd: &Cmd, timeout: Duration) -> Outcome<Vec<u8>> {
    let mut command = prepared(cmd);
    let mut tries = 0;
    let mut child = loop {
        match command.spawn() {
            Ok(c) => break c,
            Err(e) if text_busy(&e) && tries < BUSY_RETRIES => {
                tries += 1;
                std::thread::sleep(BUSY_BACKOFF);
            }
            Err(e) => return Outcome::SpawnFailed(e.to_string()),
        }
    };
    #[cfg(windows)]
    let job = job::Job::contain(std::os::windows::io::AsRawHandle::as_raw_handle(&child));
    if let (Some(mut pipe), Some(data)) = (child.stdin.take(), cmd.stdin.clone()) {
        // On its own thread: a child that writes before it has read
        // everything must not deadlock against this feed.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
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
                    (Some(stdout), Some(stderr)) => Outcome::Exited {
                        code: status.code(),
                        stdout,
                        stderr,
                    },
                    _ => {
                        // The group outlives its reaped leader only while a
                        // member remains, so its id is still this group's.
                        #[cfg(windows)]
                        if let Some(job) = &job {
                            job.terminate();
                        }
                        kill_pgid(child.id());
                        Outcome::TimedOut
                    }
                };
            }
            Ok(None) => {}
            Err(e) => {
                #[cfg(windows)]
                if let Some(job) = &job {
                    job.terminate();
                }
                kill_group(&mut child);
                return Outcome::WaitFailed(e.to_string());
            }
        }
        let now = Instant::now();
        if now >= deadline {
            #[cfg(windows)]
            if let Some(job) = &job {
                job.terminate();
            }
            kill_group(&mut child);
            // The drain threads are left to finish on their own: a member
            // that escaped the group could hold a pipe open indefinitely.
            return Outcome::TimedOut;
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
fn collect(drained: Option<Drained>, deadline: Instant) -> Option<Vec<u8>> {
    let Some(rx) = drained else {
        return Some(Vec::new());
    };
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

/// SIGKILL the process group `pgid` (Unix; elsewhere a no-op).
fn kill_pgid(pgid: u32) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{killpg, Signal};
        let _ = killpg(nix::unistd::Pid::from_raw(pgid as i32), Signal::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// Kill `child`'s process group (it leads one) and reap the leader.
fn kill_group(child: &mut std::process::Child) {
    kill_pgid(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
mod job;

#[cfg(test)]
mod tests;
