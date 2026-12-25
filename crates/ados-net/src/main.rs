//! `ados-net`: the daemon body lives in the library (`ados_net::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_net::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-net")
}
