//! `ados-cloud` daemon entry point. The runtime lives in
//! [`ados_cloud::daemon`].

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_cloud::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-cloud: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
