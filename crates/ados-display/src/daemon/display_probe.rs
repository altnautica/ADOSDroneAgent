//! `ados-display-probe` — boot-time apply-verify-auto-revert oneshot.
//!
//! Runs once per boot (a systemd oneshot, gated by `ConditionPathExists` on the
//! probation marker) to confirm or auto-revert a probationary SPI-LCD overlay.
//! The whole decision lives in [`crate::probe`]; this binary just wires
//! logging and the default real paths and returns 0.

use crate::probe::{self, ProbePaths};

/// The `ados-display-probe` binary's entry point.
pub fn run() -> std::process::ExitCode {
    ados_service::logging::init_local();
    let paths = ProbePaths::default();
    match probe::run(&paths) {
        Ok(outcome) => tracing::info!(?outcome, "display probe complete"),
        Err(e) => tracing::warn!(error = %e, "display probe error"),
    }
    // Always exit 0: an unconfirmed panel is a handled outcome, not a failure.
    std::process::ExitCode::SUCCESS
}
