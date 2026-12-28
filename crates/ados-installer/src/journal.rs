//! Logging init: journald on Linux, fmt fallback elsewhere, `RUST_LOG`-driven.
//!
//! `RUST_LOG` selects the filter (default `info`).

/// Initialize the global tracing subscriber. Idempotent via `try_init`.
pub fn init_logging() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());

    #[cfg(target_os = "linux")]
    {
        use tracing_subscriber::prelude::*;
        use tracing_subscriber::EnvFilter;
        if let Ok(journald) = tracing_journald::layer() {
            // The journal keeps the durable record; the channel layer additively
            // forwards log lines to the live progress UI (a no-op until a
            // log-forwarding renderer attaches).
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(ados_term::progress::ChannelLayer)
                .try_init();
            return;
        }
    }

    // Never stdout: `--json` puts the result document there.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::new(&filter))
        .try_init();
}
