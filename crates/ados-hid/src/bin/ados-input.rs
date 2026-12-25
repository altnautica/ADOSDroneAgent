//! `ados-input`: the daemon body lives in the library (`ados_hid::daemon::run_input`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_hid::daemon::run_input()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-input")
}
