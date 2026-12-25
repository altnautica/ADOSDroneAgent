//! `ados-clock`: the daemon body lives in the library (`ados_clock_service::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_clock_service::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-clock")
}
