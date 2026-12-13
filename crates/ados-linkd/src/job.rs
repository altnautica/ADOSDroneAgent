//! `ados-linkd win-job <program> [args]`: run a sidecar so it cannot outlive
//! the app that started it.
//!
//! The helper ends the child when its own standard input closes (the app
//! quit or crashed, closing the pipe) and passes the child's exit code on
//! otherwise. On Windows it first places itself in a job object set to kill
//! every member when the job's last handle closes, so the child and anything
//! it starts die with the helper however the helper ends, including being
//! terminated.

use std::io::Read;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const POLL: Duration = Duration::from_millis(100);

pub fn run(program: &str, args: &[String]) -> ExitCode {
    // The job's handle stays open for the process life: closing it kills this
    // process too, so the OS closes it at exit, after the exit code is set.
    #[cfg(windows)]
    match win::KillOnClose::for_this_process() {
        Ok(job) => std::mem::forget(job),
        Err(e) => eprintln!("ados-linkd win-job: job object: {e}"),
    }
    supervise(program, args)
}

/// Run `program` until it exits or standard input closes.
fn supervise(program: &str, args: &[String]) -> ExitCode {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ados-linkd win-job: {program}: {e}");
            return ExitCode::from(127);
        }
    };
    let (closed_tx, closed) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut sink = [0u8; 256];
        let mut stdin = std::io::stdin();
        while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
        let _ = closed_tx.send(());
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return ExitCode::from(status.code().map_or(1, |c| c.clamp(0, 255) as u8));
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("ados-linkd win-job: wait: {e}");
                return ExitCode::FAILURE;
            }
        }
        if closed.recv_timeout(POLL).is_ok() {
            let _ = child.kill();
            let _ = child.wait();
            return ExitCode::SUCCESS;
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// A job object that kills its members when its last handle closes.
    pub struct KillOnClose(HANDLE);

    impl KillOnClose {
        /// Create the job and put this process in it; children started after
        /// this join it too.
        pub fn for_this_process() -> std::io::Result<Self> {
            // SAFETY: null security attributes and name make a default,
            // unnamed job object.
            let job = unsafe { CreateJobObjectW(null(), null()) };
            if job.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self(job);
            // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a
            // valid "no limits" value; only the kill-on-close flag is set.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `job.0` is open; the pointer and size describe `info`,
            // which outlives the call.
            let set = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `job.0` is open and GetCurrentProcess returns the
            // pseudo-handle of this process.
            if unsafe { AssignProcessToJobObject(job.0, GetCurrentProcess()) } == 0 {
                // SAFETY: GetLastError reads this thread's last error code.
                let code = unsafe { GetLastError() };
                return Err(std::io::Error::from_raw_os_error(code as i32));
            }
            Ok(job)
        }
    }

    impl Drop for KillOnClose {
        fn drop(&mut self) {
            // SAFETY: the handle is open and owned here, closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_reports_127() {
        assert_eq!(
            supervise("ados-linkd-no-such-program", &[]),
            ExitCode::from(127)
        );
    }
}
