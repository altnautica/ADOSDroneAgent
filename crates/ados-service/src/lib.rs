//! What every ADOS daemon's entry point repeats, once.
//!
//! * [`logging`]: the subscriber a service starts with (journald or stdout,
//!   plus the logging daemon).
//! * [`notify`]: systemd readiness, and a watchdog the working loops feed.
//! * [`progress`]: a watchdog ticker coupled to one loop's progress stamps, for
//!   a loop whose passes are too uneven to feed it directly.
//! * [`signals`]: stop and reload signals.
//! * [`exit_code`], [`linux_only`]: what `main` returns.
//!
//! No daemon logic lives here, and this crate depends on no daemon.

use std::process::ExitCode;

pub mod logging;
pub mod notify;
pub mod progress;
pub mod signals;

/// The exit code of a daemon body, its error printed as a `main` returning
/// `Result` prints it.
pub fn exit_code(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            ExitCode::FAILURE
        }
    }
}

/// `main` of a service on a host it does not run on: says so and exits 2.
pub fn linux_only(service: &str) -> ExitCode {
    eprintln!("{service}: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    ExitCode::from(2)
}
