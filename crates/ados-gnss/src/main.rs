//! `ados-gnss`: the daemon body lives in the library (`ados_gnss::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_gnss::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-gnss: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
