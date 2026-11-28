//! [`Cmd`]: the description of a short-lived command, and the only place the
//! agent turns one into a process.
//!
//! Every daemon builds its external commands here instead of calling
//! `std::process::Command` or `tokio::process::Command` itself, so the
//! guarantees live in one place: a hard timeout, the child leading its own
//! process group (a timeout kills everything it forked), both output pipes
//! drained so a chatty child never blocks, stdin either null or fed from a
//! buffer, and a spawn that hits `ETXTBSY` on a binary written moments ago
//! retried instead of misread. Long-lived children use [`crate::GroupChild`].

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use crate::run::{Outcome, RunOutcome};

/// A command to run: program, arguments, and optional environment additions,
/// working directory and stdin bytes.
#[derive(Debug, Clone)]
pub struct Cmd {
    pub(crate) program: OsString,
    pub(crate) args: Vec<OsString>,
    pub(crate) env: Vec<(OsString, OsString)>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) stdin: Option<Vec<u8>>,
}

impl Cmd {
    /// `program`, resolved on `PATH` like a shell would when it has no `/`.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
            stdin: None,
        }
    }

    /// Append one argument.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Append arguments.
    pub fn args<I>(mut self, args: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Add one environment variable to the inherited environment.
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Run in `dir` instead of the caller's working directory.
    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    /// Feed `data` on stdin, then close it. Keeps a secret (a passphrase) out
    /// of the argument vector and so out of `/proc/<pid>/cmdline`. Without
    /// this the child's stdin is null.
    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    /// `program arg…`, for log lines.
    pub fn label(&self) -> String {
        let mut out = self.program.to_string_lossy().into_owned();
        for arg in &self.args {
            out.push(' ');
            out.push_str(&arg.to_string_lossy());
        }
        out
    }

    /// Run on the tokio runtime and capture raw output. The process group is
    /// killed when `timeout` elapses; dropping the future kills the leader.
    pub async fn output(&self, timeout: Duration) -> Outcome<Vec<u8>> {
        crate::run::output_async(self, timeout).await
    }

    /// [`output`](Self::output) with the output decoded lossily.
    pub async fn run(&self, timeout: Duration) -> RunOutcome {
        self.output(timeout).await.into_text()
    }

    /// Run on the calling thread and capture raw output; the whole process
    /// group is killed and reaped when `timeout` elapses.
    pub fn output_blocking(&self, timeout: Duration) -> Outcome<Vec<u8>> {
        crate::run::output_blocking(self, timeout)
    }

    /// [`output_blocking`](Self::output_blocking) with the output decoded
    /// lossily.
    pub fn run_blocking(&self, timeout: Duration) -> RunOutcome {
        self.output_blocking(timeout).into_text()
    }

    /// Run interactively in the foreground: the child inherits this process's
    /// terminal (stdin, stdout, stderr), has SIGINT and SIGQUIT restored to
    /// their default disposition (a caller that ignores them while the child
    /// runs keeps Ctrl-C for the child), and is waited for with no timeout.
    /// For an operator UI handing the terminal to a command; never for a
    /// daemon.
    pub fn run_foreground(&self) -> io::Result<ExitStatus> {
        let mut cmd = self.std_command();
        #[cfg(unix)]
        // SAFETY: the hook runs in the forked child before exec and only calls
        // the async-signal-safe `signal(2)`.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                nix::libc::signal(nix::libc::SIGINT, nix::libc::SIG_DFL);
                nix::libc::signal(nix::libc::SIGQUIT, nix::libc::SIG_DFL);
                Ok(())
            });
        }
        cmd.status()
    }

    /// The program, arguments, environment and working directory; stdio and
    /// grouping are the runner's to set.
    pub(crate) fn std_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        cmd
    }
}
