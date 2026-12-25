//! `ados-crsf`: the daemon body lives in the library (`ados_crsf::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_crsf::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-crsf")
}
