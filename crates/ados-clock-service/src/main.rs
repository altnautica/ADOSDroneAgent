//! `ados-clock`: the daemon body lives in the library (`ados_clock_service::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_clock_service::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-clock: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
