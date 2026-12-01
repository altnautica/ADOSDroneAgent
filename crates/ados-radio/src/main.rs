//! `ados-radio` binary — the WFB TX service for the drone profile. The service
//! lives in [`ados_radio::daemon`]; this entry only hands over to it.

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_radio::daemon::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-radio: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
