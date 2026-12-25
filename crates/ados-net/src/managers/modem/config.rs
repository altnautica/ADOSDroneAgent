//! The operator's modem settings: the persisted config, the session it asks
//! for, and the APN rules.

use serde::Deserialize;

/// IMSI MCC-MNC prefix → APN for Indian carriers (MCC 404/405). Kept small and
/// maintained rather than pulling a full mobile-network list. Verbatim from
/// `_IMSI_APN_MAP`.
pub const IMSI_APN_MAP: &[(&str, &str)] = &[
    // Jio (Reliance)
    ("405857", "jionet"),
    ("405854", "jionet"),
    ("405855", "jionet"),
    ("405856", "jionet"),
    ("405874", "jionet"),
    // Airtel
    ("40410", "airtelgprs.com"),
    ("40445", "airtelgprs.com"),
    ("40449", "airtelgprs.com"),
    ("40490", "airtelgprs.com"),
    ("40492", "airtelgprs.com"),
    ("40493", "airtelgprs.com"),
    ("40494", "airtelgprs.com"),
    ("40495", "airtelgprs.com"),
    ("40496", "airtelgprs.com"),
    ("40497", "airtelgprs.com"),
    ("40498", "airtelgprs.com"),
    // Vi (Vodafone Idea)
    ("40411", "portalnmms"),
    ("40443", "www"),
    ("40446", "www"),
    // BSNL
    ("40434", "bsnlnet"),
    ("40438", "bsnlnet"),
    ("40451", "bsnlnet"),
    ("40453", "bsnlnet"),
    ("40459", "bsnlnet"),
];

/// Resolve an APN from an IMSI by longest-matching the prefix table. Mirrors the
/// Python `startswith` scan (first match in declared order wins).
pub fn apn_for_imsi(imsi: &str) -> Option<&'static str> {
    IMSI_APN_MAP
        .iter()
        .find(|(prefix, _)| imsi.starts_with(prefix))
        .map(|(_, apn)| *apn)
}

/// An APN is 1-63 characters of `[A-Za-z0-9.-]`. It is spliced into an AT
/// command line on the AT fallback path, so nothing else is ever accepted.
pub fn validate_apn(apn: &str) -> Result<(), String> {
    let ok = (1..=63).contains(&apn.len())
        && apn
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err("APN must be 1-63 characters of letters, digits, '.' and '-'".to_string())
    }
}

/// Why a modem setting was not saved. The text opens with the code the command
/// socket and the REST route carry.
#[derive(Debug, thiserror::Error)]
pub enum ModemConfigError {
    #[error("E_INVALID_APN: {0}")]
    Apn(String),
    #[error("E_CONFIG_WRITE_FAILED: the modem settings could not be saved: {0}")]
    Write(String),
}

/// The cellular session the daemon should drive given the persisted config.
/// The daemon owns the modem (the REST modem write path only persists the
/// config file), so it re-reads the file each poll and reconciles the live
/// session to this desired state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModemSession {
    /// Dial the data session (config file present AND `enabled` is true).
    Up,
    /// Keep the data session down (config file present, `enabled` false or
    /// absent).
    Down,
    /// Leave the modem untouched (no config file → never auto-dial a bare board).
    Leave,
}

/// Decide the desired cellular session from the persisted config. A board with
/// no config file is left alone (`Leave`), so a bench box never auto-dials. With
/// a config file present only an explicit `enabled: true` dials: every surface
/// shows an absent key as off, and a cellular session spends metered data.
pub fn desired_modem_session(config_present: bool, cfg: &ModemConfig) -> ModemSession {
    if !config_present {
        return ModemSession::Leave;
    }
    if cfg.enabled() {
        ModemSession::Up
    } else {
        ModemSession::Down
    }
}

/// Persisted modem config sidecar (`{apn, cap_gb, enabled}`).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ModemConfig {
    #[serde(default)]
    pub apn: Option<String>,
    #[serde(default)]
    pub cap_gb: Option<f64>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl ModemConfig {
    /// Load the persisted modem config from `path`, falling back to defaults on
    /// any read/parse error (an absent sidecar is the no-modem-configured case).
    pub fn load(path: &std::path::Path) -> Self {
        ados_protocol::sidecar::read_fresh_from(
            path,
            "ground-station-modem",
            std::time::SystemTime::now(),
        )
        .fresh()
        .unwrap_or_default()
    }

    /// Whether the operator switched the modem on. An absent key is off.
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(false)
    }

    /// Render byte-identically to Python `json.dumps({apn, cap_gb, enabled})`
    /// (default `", "` / `": "` separators, key order apn → cap_gb → enabled,
    /// floats rendered the same way serde and Python both render them, no
    /// trailing newline). Only the present fields are emitted, matching the
    /// Python dict that only carries set keys.
    pub fn render_json(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(apn) = &self.apn {
            parts.push(format!("\"apn\": {}", json_str(apn)));
        }
        if let Some(cap) = self.cap_gb {
            parts.push(format!("\"cap_gb\": {}", json_num(cap)));
        }
        if let Some(enabled) = self.enabled {
            parts.push(format!("\"enabled\": {enabled}"));
        }
        format!("{{{}}}", parts.join(", "))
    }
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn json_num(n: f64) -> String {
    serde_json::to_string(&n).unwrap_or_else(|_| "0".into())
}
