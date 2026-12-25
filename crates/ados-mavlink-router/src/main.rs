//! `ados-mavlink-router` binary: a thin entry point into
//! [`ados_mavlink_router::daemon::run`].

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    ados_mavlink_router::daemon::run()
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    ados_service::linux_only("ados-mavlink-router")
}
