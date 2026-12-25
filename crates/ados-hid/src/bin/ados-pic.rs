//! `ados-pic`: the daemon body lives in the library (`ados_hid::daemon::run_pic`).

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    ados_hid::daemon::run_pic()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    ados_service::linux_only("ados-pic")
}
