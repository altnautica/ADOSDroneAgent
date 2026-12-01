//! `ados-input`: the daemon body lives in the library (`ados_hid::daemon::run_input`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_hid::daemon::run_input()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-input: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
