//! What a hotspot may be called and set to.

use std::collections::BTreeSet;

use ados_config::hotspot::HotspotRadio;

use super::channel;

/// What every ground-station access point's name starts with.
pub const AP_SSID_PREFIX: &str = "ADOS-GS-";

/// Check access point settings before any of them is saved or reaches a
/// hostapd config, the one place they are interpolated raw. An SSID is 1-32
/// bytes with no control characters; a WPA2 passphrase is 8-63 printable ASCII
/// characters. A newline in either string would inject a hostapd directive
/// (`wpa=0` after `wpa=2` opens the network), and an out-of-range value would
/// fail hostapd on restart and take the radio down. The list of radios is
/// checked whole. `None` means "unchanged" and is not checked.
pub fn validate_ap_settings(
    ssid: Option<&str>,
    passphrase: Option<&str>,
    radios: Option<&[HotspotRadio]>,
) -> Result<(), String> {
    if let Some(s) = ssid {
        if s.trim() != s {
            return Err("The network name must not start or end with a space".to_string());
        }
        if s.is_empty() || s.len() > 32 || s.chars().any(char::is_control) {
            return Err("SSID must be 1-32 bytes with no control characters".to_string());
        }
    }
    if let Some(p) = passphrase {
        if !(8..=63).contains(&p.len()) || !p.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err("passphrase must be 8-63 printable ASCII characters".to_string());
        }
        // Everything that shows or takes a passphrase trims it.
        if p.trim() != p {
            return Err("The passphrase must not start or end with a space".to_string());
        }
    }
    let mut ids = BTreeSet::new();
    let mut adapters = BTreeSet::new();
    for radio in radios.unwrap_or_default() {
        validate_radio(radio)?;
        if !ids.insert(radio.id.as_str()) {
            return Err(format!("Two radios have the id {:?}", radio.id));
        }
        let adapter = radio.selector.trim().to_ascii_lowercase();
        if !adapter.is_empty() && !adapters.insert(adapter) {
            return Err(format!(
                "Two radios name the same Wi-Fi adapter, {}",
                radio.selector
            ));
        }
    }
    Ok(())
}

/// Check one radio on its own. The id names a systemd unit and a file.
pub(super) fn validate_radio(radio: &HotspotRadio) -> Result<(), String> {
    let id = &radio.id;
    if !(1..=8).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(format!(
            "Radio id {id:?} must be 1-8 lowercase letters and digits"
        ));
    }
    channel::check(radio.channel)?;
    if ![20, 40, 80].contains(&radio.width_mhz) {
        return Err(format!(
            "Radio {id}: the channel width must be 20, 40 or 80 MHz, not {}",
            radio.width_mhz
        ));
    }
    if !(1..=128).contains(&radio.max_stations) {
        return Err(format!(
            "Radio {id}: the client limit must be 1 to 128, not {}",
            radio.max_stations
        ));
    }
    Ok(())
}

/// First four hex chars of `device_id`, uppercased; zero-padded when there are
/// fewer than four after stripping non-hex characters.
pub fn short_id(device_id: &str) -> String {
    let hex_only: String = device_id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    let padded = if hex_only.len() >= 4 {
        hex_only
    } else {
        format!("{hex_only}0000")
    };
    padded[..4].to_uppercase()
}

/// The AP SSID for a device id (`ADOS-GS-<short_id>`).
pub fn build_ssid(device_id: &str) -> String {
    format!("{AP_SSID_PREFIX}{}", short_id(device_id))
}

/// `configured` when the access point broadcasts it as written: a valid SSID
/// with the ground-station prefix and no `{device_id}` placeholder.
pub fn honoured_ssid(configured: &str) -> Option<&str> {
    let usable = configured.starts_with(AP_SSID_PREFIX)
        && !configured.contains("{device_id}")
        && validate_ap_settings(Some(configured), None, None).is_ok();
    usable.then_some(configured)
}

/// The SSID the access point runs under: the configured one when it is honoured,
/// else the built one.
pub fn resolve_ssid(configured: &str, device_id: &str) -> String {
    honoured_ssid(configured).map_or_else(|| build_ssid(device_id), str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radio(id: &str, selector: &str, channel: u16) -> HotspotRadio {
        serde_json::from_value(serde_json::json!({"id": id, "match": selector, "channel": channel}))
            .unwrap()
    }

    #[test]
    fn short_id_takes_four_hex_uppercased_and_pads() {
        // 'a' and 'd' from "ados" ARE hex, so the stripped string is
        // "ad58c27faf" → first four "ad58" → "AD58".
        assert_eq!(short_id("ados-58c27faf"), "AD58");
        assert_eq!(build_ssid("ados-58c27faf"), "ADOS-GS-AD58");
        assert_eq!(short_id("58c27faf"), "58C2");
        assert_eq!(short_id("ab"), "AB00");
        assert_eq!(short_id(""), "0000");
        // 'g' is not hex; only a-f and digits count.
        assert_eq!(short_id("ggggde12"), "DE12");
    }

    #[test]
    fn a_name_the_access_point_would_not_broadcast_is_replaced() {
        assert_eq!(resolve_ssid("ADOS-GS-FIELD", "58c27faf"), "ADOS-GS-FIELD");
        let long = format!("ADOS-GS-{}", "x".repeat(25));
        for ssid in ["ADOS-{device_id}", "Home", &long, "", "ADOS-GS-\nx"] {
            assert_eq!(resolve_ssid(ssid, "58c27faf"), "ADOS-GS-58C2", "{ssid:?}");
        }
    }

    #[test]
    fn a_space_at_either_end_is_refused_in_plain_words() {
        for (ssid, passphrase) in [
            (Some("ADOS-GS-X "), None),
            (None, Some(" walkwalk1")),
            (None, Some("walkwalk1 ")),
        ] {
            let why = validate_ap_settings(ssid, passphrase, None).unwrap_err();
            assert!(why.contains("must not start or end with a space"), "{why}");
        }
        assert_eq!(
            validate_ap_settings(Some("ADOS-GS-A B"), Some("walk the dog"), None),
            Ok(())
        );
    }

    #[test]
    fn a_radio_list_is_checked_whole() {
        let ok = [
            radio("a", "1-1", 36),
            radio("b", "", 149),
            radio("c", "", 6),
        ];
        assert_eq!(validate_ap_settings(None, None, Some(&ok)), Ok(()));
        assert_eq!(validate_ap_settings(None, None, Some(&[])), Ok(()));
        for (bad, says) in [
            (vec![radio("a", "", 36), radio("a", "", 149)], "the id"),
            (
                vec![
                    radio("a", "AA:BB:CC:00:00:01", 36),
                    radio("b", "aa:bb:cc:00:00:01", 149),
                ],
                "same Wi-Fi adapter",
            ),
            (vec![radio("A", "", 36)], "lowercase"),
            (vec![radio("a/../b", "", 36)], "lowercase"),
            (vec![radio("", "", 36)], "lowercase"),
            (vec![radio("a", "", 52)], "radar"),
            (vec![radio("a", "", 5955)], "6 GHz"),
            (
                vec![HotspotRadio {
                    width_mhz: 160,
                    ..radio("a", "", 36)
                }],
                "width",
            ),
            (
                vec![HotspotRadio {
                    max_stations: 0,
                    ..radio("a", "", 36)
                }],
                "client limit",
            ),
        ] {
            let why = validate_ap_settings(None, None, Some(&bad)).unwrap_err();
            assert!(why.contains(says), "{why}");
        }
    }
}
