//! `ados-mavlink-router` binary: a thin entry point into
//! [`ados_mavlink_router::daemon::run`].

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    ados_mavlink_router::daemon::run()
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("ados-mavlink-router: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    ExitCode::from(2)
}
