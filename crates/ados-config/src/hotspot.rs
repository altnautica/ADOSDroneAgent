//! The access point's operator settings: the country it advertises, and the
//! saved name, channel, passphrase and interface.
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

use serde::Deserialize;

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
    pub channel: i64,
    /// The passphrase; empty means "not set", which lets the AP manager
    /// generate a per-unit value.
    pub password: String,
    /// The interface pin; empty means "not set", which lets the AP manager
    /// resolve the interface by driver instead of by a name that is not stable
    /// across boots.
    pub interface: String,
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
    for text in [
        &mut hotspot.ssid,
        &mut hotspot.password,
        &mut hotspot.interface,
    ] {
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
        let text = "network:\n  hotspot:\n    password: ' secret '\n    interface: wlan1\n    \
                    ssid: ADOS-GS-FIELD\n    channel: 11\n";
        assert_eq!(
            with_config(text, hotspot_settings_from),
            Ok(HotspotSettings {
                ssid: "ADOS-GS-FIELD".to_string(),
                channel: 11,
                password: "secret".to_string(),
                interface: "wlan1".to_string(),
            })
        );
        let unset = with_config("", hotspot_settings_from).unwrap();
        assert_eq!(
            (unset.password.as_str(), unset.interface.as_str()),
            ("", "")
        );
    }
}
