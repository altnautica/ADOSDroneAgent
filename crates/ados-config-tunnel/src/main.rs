//! `ados-tunnel-config`: the daemon body lives in the library (`ados_config_tunnel::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_config_tunnel::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-tunnel-config")
}
