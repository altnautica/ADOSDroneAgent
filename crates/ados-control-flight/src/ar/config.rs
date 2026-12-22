//! The `ar:` block of the agent config.

use std::path::Path;

use serde::Deserialize;

use super::FAST_HZ;

/// The `ar:` block of the agent config.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ArConfig {
    pub enabled: bool,
    pub rate_hz: f64,
}

impl Default for ArConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rate_hz: 10.0,
        }
    }
}

impl ArConfig {
    /// Read `ar:` from the config file; defaults on absence or a parse error.
    pub fn load_from(path: &Path) -> Self {
        #[derive(Deserialize, Default)]
        struct Root {
            #[serde(default)]
            ar: ArConfig,
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut cfg = serde_norway::from_str::<Root>(&text)
            .map(|r| r.ar)
            .unwrap_or_default();
        if !(1.0..=FAST_HZ).contains(&cfg.rate_hz) {
            cfg.rate_hz = ArConfig::default().rate_hz;
        }
        cfg
    }
}
