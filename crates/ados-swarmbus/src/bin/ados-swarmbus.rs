//! `ados-swarmbus`: the daemon body lives in the library (`ados_swarmbus::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_swarmbus::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-swarmbus")
}
