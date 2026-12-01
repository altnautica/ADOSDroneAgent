//! `ados-plugin-host` binary: a thin entry into [`ados_plugin_host::daemon::run`].

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    ados_plugin_host::daemon::run()
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("ados-plugin-host: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    ExitCode::from(2)
}
