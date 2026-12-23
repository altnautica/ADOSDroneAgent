//! The log filter every native service starts with.
//!
//! `RUST_LOG`, when it is set, wins: it is how a developer turns on one module.
//! Otherwise the operator's `logging.level` from the agent config decides, so
//! the level chosen in the settings reaches every service at its next start.

use std::path::Path;

use serde::Deserialize;

/// The filter used when neither `RUST_LOG` nor the config names a level.
const DEFAULT: &str = "info";

/// The `tracing` filter directives for this process, for `EnvFilter::new`.
pub fn directives() -> String {
    directives_from(
        std::env::var("RUST_LOG").ok().as_deref(),
        &crate::paths::config_path(),
    )
}

/// [`directives`] from an explicit `RUST_LOG` value and config path. An
/// unreadable or malformed config, or a level it does not know, reads as `info`.
fn directives_from(rust_log: Option<&str>, config: &Path) -> String {
    if let Some(set) = rust_log.map(str::trim).filter(|v| !v.is_empty()) {
        return set.to_string();
    }
    let level = std::fs::read_to_string(config)
        .ok()
        .and_then(|text| serde_norway::from_str::<Config>(&text).ok())
        .and_then(|c| c.logging.level)
        .unwrap_or_default();
    match level.trim().to_ascii_lowercase().as_str() {
        // The agent's own crates only: at `debug` the HTTP, D-Bus and mDNS
        // libraries write far more than the services do.
        "debug" => "info,ados=debug",
        "warning" => "warn",
        // `tracing` has no level above `error`.
        "error" | "critical" => "error",
        _ => DEFAULT,
    }
    .to_string()
}

#[derive(Default, Deserialize)]
struct Config {
    #[serde(default)]
    logging: Logging,
}

#[derive(Default, Deserialize)]
struct Logging {
    #[serde(default)]
    level: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_level(rust_log: Option<&str>, yaml: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        directives_from(rust_log, &path)
    }

    #[test]
    fn the_configured_level_is_the_filter_when_rust_log_is_unset() {
        for (level, want) in [
            ("debug", "info,ados=debug"),
            ("info", "info"),
            ("warning", "warn"),
            ("error", "error"),
            ("critical", "error"),
            ("loud", "info"),
        ] {
            let yaml = format!("agent:\n  name: my-drone\nlogging:\n  level: {level}\n");
            assert_eq!(with_level(None, &yaml), want, "{level}");
            assert_eq!(with_level(Some(" "), &yaml), want, "an empty RUST_LOG");
        }
    }

    #[test]
    fn rust_log_wins_and_a_config_without_a_level_is_info() {
        let warning = "logging:\n  level: warning\n";
        assert_eq!(
            with_level(Some("ados_video=trace"), warning),
            "ados_video=trace"
        );
        assert_eq!(with_level(None, "logging:\n  max_size_mb: 50\n"), "info");
        assert_eq!(with_level(None, "logging: [typo\n"), "info");
        assert_eq!(
            directives_from(None, Path::new("/nonexistent/ados/config.yaml")),
            "info"
        );
    }
}
