//! `ados-net`: the daemon body lives in the library (`ados_net::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_net::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-net: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
