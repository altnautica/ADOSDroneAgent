//! A Windows job object holding a spawned command and every process it starts,
//! so a timeout can end the whole tree (the Windows counterpart of the Unix
//! process group).

use std::os::windows::io::RawHandle;
use std::ptr::null;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};

/// An owned job object handle.
pub(super) struct Job(Handle);

struct Handle(HANDLE);

// SAFETY: a job object handle is a kernel handle, valid from any thread of the
// process; `Job` only passes it to thread-agnostic Win32 calls and closes it
// once, in `Drop`.
unsafe impl Send for Handle {}

impl Job {
    /// A new job holding `process`, or `None` when the job cannot be made or
    /// the process cannot join it; the caller then kills the leader alone.
    ///
    /// The job is not set to kill on close: a process the command leaves
    /// running on purpose outlives a normal exit, as it does on Unix.
    pub(super) fn contain(process: RawHandle) -> Option<Job> {
        // SAFETY: both arguments may be null (default security, unnamed job).
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return None;
        }
        // SAFETY: `job` was just created and is open; `process` is the live
        // process handle the caller's `Child` owns.
        if unsafe { AssignProcessToJobObject(job, process as HANDLE) } == 0 {
            // SAFETY: `job` is open and owned here, closed exactly once.
            unsafe { CloseHandle(job) };
            return None;
        }
        Some(Job(Handle(job)))
    }

    /// Terminate every process in the job.
    pub(super) fn terminate(&self) {
        // SAFETY: the handle stays open until `Drop`. A failure (every member
        // already gone) leaves nothing to do.
        unsafe { TerminateJobObject(self.0 .0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned by this `Job`, closed only here.
        unsafe { CloseHandle(self.0 .0) };
    }
}
