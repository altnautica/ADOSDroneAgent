//! The tracing subscriber a service starts with.
//!
//! The filter is `RUST_LOG`, else the agent config's `logging.level`
//! ([`ados_protocol::log_filter`]). The logging-daemon layer is best-effort and
//! never blocks the service. Every function here is a no-op when a subscriber
//! is already installed.

use ados_protocol::logd::layer::LogdLayer;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{fmt, EnvFilter};

fn filter() -> EnvFilter {
    EnvFilter::new(ados_protocol::log_filter::directives())
}

/// Log to the journal (stdout where there is none) and to the logging daemon,
/// as `service`.
pub fn init(service: &str) {
    #[cfg(target_os = "linux")]
    if let Ok(journald) = tracing_journald::layer() {
        let _ = tracing_subscriber::registry()
            .with(filter())
            .with(journald)
            .with(LogdLayer::new(service))
            .try_init();
        return;
    }
    init_stdout(service);
}

/// Log to stdout, which the unit sends to the journal, and to the logging
/// daemon, as `service`.
pub fn init_stdout(service: &str) {
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(fmt::layer())
        .with(LogdLayer::new(service))
        .try_init();
}

/// Log to the journal (stdout where there is none) only: for the logging daemon
/// itself, the front that serves it, and one-shots that end before a shipped
/// line would leave.
pub fn init_local() {
    #[cfg(target_os = "linux")]
    if let Ok(journald) = tracing_journald::layer() {
        let _ = tracing_subscriber::registry()
            .with(filter())
            .with(journald)
            .try_init();
        return;
    }
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(fmt::layer())
        .try_init();
}
