//! The access point's operator settings: the country it advertises, and the
//! saved name, passphrase and radios.
//!
//! hostapd's `country_code` was a hardcoded `IN` on every unit, while the
//! radio's own regulatory reconciler defaults to `US` when no region is pinned.
//! So a stock box ran its access point and its radio under two different
//! declared jurisdictions. [`ap_country_from`] resolves the AP's country from
//! the same operator setting the radio reads (`network.regulatory`) with the
//! same default, so the two agree. It governs ONLY the `country_code` line
//! hostapd writes; the radio's reconciler remains the authority for the radio.
//!
//! Each reader returns the parse error instead of a default: the AP manager
//! decides what to run with, and says so.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Country advertised when the operator has pinned no region. Matches the
/// radio reconciler's own default so the two halves of a stock box agree.
pub const DEFAULT_AP_COUNTRY: &str = "US";

#[derive(Deserialize)]
struct Regulatory {
    mode: String,
    region: Option<String>,
}

/// The access point settings the operator saved (`network.hotspot`), as
/// written: the AP manager decides which of them it can run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HotspotSettings {
    /// The network name; the default carries a `{device_id}` placeholder.
    pub ssid: String,
    /// The passphrase; empty means "not set", which lets the AP manager
    /// generate a per-unit value.
    pub password: String,
    /// The radios to run the hotspot on. Empty means automatic: every adapter
    /// that can host one, each on its own channel.
    pub radios: Vec<HotspotRadio>,
}

/// One radio of the hotspot. Every radio broadcasts the same name and takes the
/// same passphrase, so a client moves between them on its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct HotspotRadio {
    /// 1-8 lowercase letters and digits, unique in the list. Names the radio's
    /// unit and is how every surface refers to it.
    pub id: String,
    /// Which adapter: its MAC address or the USB port it is plugged into
    /// (`1-1.2`). Empty takes the next adapter no other entry names.
    #[serde(rename = "match", default)]
    pub selector: String,
    /// 1-13, 36-48 or 149-165.
    pub channel: u16,
    /// 20, 40 or 80. Narrowed to what the channel and the adapter allow.
    #[serde(default = "default_width_mhz")]
    pub width_mhz: u16,
    #[serde(default)]
    pub standard: WifiStandard,
    /// The most clients it accepts; the next one is turned away and joins
    /// another radio.
    #[serde(default = "default_max_stations")]
    pub max_stations: u32,
}

/// The Wi-Fi generation a hotspot radio runs.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum WifiStandard {
    /// 802.11n, the only one a 2.4 GHz channel uses here.
    N,
    /// 802.11ac.
    #[default]
    Ac,
    /// 802.11ax.
    Ax,
}

impl WifiStandard {
    pub const fn as_str(self) -> &'static str {
        match self {
            WifiStandard::N => "n",
            WifiStandard::Ac => "ac",
            WifiStandard::Ax => "ax",
        }
    }
}

/// The channel width a radio runs when none is set.
pub const DEFAULT_WIDTH_MHZ: u16 = 80;

/// The client limit of a radio when none is set. The driver of the USB adapters
/// the hotspot is built around has a table of 20 entries, and what it keeps for
/// itself leaves 13 for clients.
pub const DEFAULT_MAX_STATIONS: u32 = 13;

fn default_width_mhz() -> u16 {
    DEFAULT_WIDTH_MHZ
}

fn default_max_stations() -> u32 {
    DEFAULT_MAX_STATIONS
}

/// Whether a string is a usable ISO country code for hostapd: exactly two
/// ASCII letters. hostapd treats an unusable value as a configuration error and
/// refuses to start, which takes the access point down rather than degrading it.
fn is_usable_country(s: &str) -> bool {
    s.len() == 2 && s.chars().all(|c| c.is_ascii_alphabetic())
}

/// The AP country from the config file at `path`.
///
/// The region counts only when the operator has opted into a jurisdiction
/// (`mode: region`), mirroring the radio's own reading: a region left in the
/// file while the mode is unrestricted is not a pin, and an unpinned unit
/// advertises [`DEFAULT_AP_COUNTRY`]. A pinned region that is not a two-letter
/// code is an error, never handed to hostapd.
pub fn ap_country_from(path: &Path) -> Result<String, String> {
    let reg: Regulatory = crate::schema::load_slice(path, "/network/regulatory")?;
    if !reg.mode.trim().eq_ignore_ascii_case("region") {
        return Ok(DEFAULT_AP_COUNTRY.to_string());
    }
    let region = reg
        .region
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_uppercase)
        .unwrap_or_default();
    if is_usable_country(&region) {
        Ok(region)
    } else {
        Err(format!(
            "network.regulatory.region {region:?} is not a two-letter country code"
        ))
    }
}

/// [`ap_country_from`] on the agent's config file.
pub fn ap_country() -> Result<String, String> {
    ap_country_from(&ados_protocol::paths::config_path())
}

/// The operator's saved access point settings, their text trimmed.
pub fn hotspot_settings_from(path: &Path) -> Result<HotspotSettings, String> {
    let mut hotspot: HotspotSettings = crate::schema::load_slice(path, "/network/hotspot")?;
    for text in [&mut hotspot.ssid, &mut hotspot.password]
        .into_iter()
        .chain(hotspot.radios.iter_mut().map(|r| &mut r.selector))
    {
        *text = text.trim().to_string();
    }
    Ok(hotspot)
}

/// [`hotspot_settings_from`] on the agent's config file.
pub fn hotspot_settings() -> Result<HotspotSettings, String> {
    hotspot_settings_from(&ados_protocol::paths::config_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_config<T>(text: &str, read: fn(&Path) -> T) -> T {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        read(&path)
    }

    fn country(text: &str) -> Result<String, String> {
        with_config(text, ap_country_from)
    }

    #[test]
    fn an_unpinned_unit_matches_the_radios_own_default() {
        assert_eq!(country("").as_deref(), Ok("US"));
        assert_eq!(
            country("network:\n  regulatory:\n    mode: unrestricted\n").as_deref(),
            Ok("US")
        );
        assert_eq!(
            ap_country_from(Path::new("/nonexistent/ados/config.yaml")).as_deref(),
            Ok("US")
        );
    }

    #[test]
    fn a_pinned_region_is_honoured() {
        assert_eq!(
            country("network:\n  regulatory:\n    mode: region\n    region: IN\n").as_deref(),
            Ok("IN")
        );
        assert_eq!(
            country("network:\n  regulatory:\n    mode: region\n    region: de\n").as_deref(),
            Ok("DE"),
            "an operator's lowercase entry is still a pin"
        );
    }

    #[test]
    fn a_region_without_the_mode_is_not_a_pin() {
        assert_eq!(
            country("network:\n  regulatory:\n    region: IN\n").as_deref(),
            Ok("US")
        );
    }

    #[test]
    fn an_unusable_region_or_malformed_config_is_an_error() {
        for bad in ["U", "USA", "00", "1N", "'!!'"] {
            let text = format!("network:\n  regulatory:\n    mode: region\n    region: {bad}\n");
            assert!(
                country(&text).is_err(),
                "region {bad:?} must not reach hostapd"
            );
        }
        assert!(country("network: [not a map").is_err());
    }

    #[test]
    fn hotspot_settings_are_read_trimmed_and_empty_when_unset() {
        let text = "network:\n  hotspot:\n    password: ' secret '\n    ssid: ADOS-GS-FIELD\n\
                    \x20   radios:\n    - {id: a, match: ' 1-1.2 ', channel: 149}\n\
                    \x20   - {id: b, channel: 6, width_mhz: 20, standard: n, max_stations: 4}\n";
        let radio = |id: &str, selector: &str, channel| HotspotRadio {
            id: id.to_string(),
            selector: selector.to_string(),
            channel,
            width_mhz: 80,
            standard: WifiStandard::Ac,
            max_stations: 13,
        };
        assert_eq!(
            with_config(text, hotspot_settings_from),
            Ok(HotspotSettings {
                ssid: "ADOS-GS-FIELD".to_string(),
                password: "secret".to_string(),
                radios: vec![
                    radio("a", "1-1.2", 149),
                    HotspotRadio {
                        width_mhz: 20,
                        standard: WifiStandard::N,
                        max_stations: 4,
                        ..radio("b", "", 6)
                    },
                ],
            })
        );
        let unset = with_config("", hotspot_settings_from).unwrap();
        assert!(unset.password.is_empty() && unset.radios.is_empty());
    }

    #[test]
    fn a_radio_with_an_unknown_standard_is_an_error() {
        let text = "network:\n  hotspot:\n    radios:\n    - {id: a, channel: 36, standard: be}\n";
        assert!(with_config(text, hotspot_settings_from).is_err());
    }
}
