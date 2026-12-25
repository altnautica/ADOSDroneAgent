//! `ados-gnss`: the daemon body lives in the library (`ados_gnss::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_gnss::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-gnss")
}
