//! `ados-tunnel-config`: the daemon body lives in the library (`ados_config_tunnel::daemon::run`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_config_tunnel::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-tunnel-config: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
