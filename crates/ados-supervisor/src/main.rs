//! `ados-supervisor` binary: a thin shim over [`ados_supervisor::daemon::run`],
//! or, as `ados-supervisor switch-profile`, the one-shot that moves the node's
//! units onto the profile its config names ([`ados_supervisor::profile_switch`]).

#[cfg(unix)]
use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => ados_supervisor::daemon::run(),
        Some("switch-profile") => ados_supervisor::profile_switch::run(),
        Some(other) => {
            eprintln!("usage: ados-supervisor [switch-profile] (unknown argument {other:?})");
            ExitCode::from(64)
        }
    }
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-supervisor: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
