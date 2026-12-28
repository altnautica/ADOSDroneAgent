//! One radio's hostapd config.

use ados_config::hotspot::WifiStandard;

use super::channel::{centre, is_2ghz, widens_up};
use super::plan::Serving;

/// The `ht_capab` value for a radio's 802.11n capability word. Only what the
/// radio reports is claimed: hostapd refuses a config that asks for more.
pub(super) fn ht_capab(word: u16, width: u16, channel: u16) -> String {
    let wide = width >= 40;
    let bit = |n: u16| word & (1 << n) != 0;
    let mut out = String::new();
    let mut push = |on: bool, flag: &str| {
        if on {
            out.push_str(flag);
        }
    };
    push(bit(0), "[LDPC]");
    push(wide && widens_up(channel), "[HT40+]");
    push(wide && !widens_up(channel), "[HT40-]");
    push(bit(5), "[SHORT-GI-20]");
    push(wide && bit(6), "[SHORT-GI-40]");
    push(bit(7), "[TX-STBC]");
    match (word >> 8) & 0x3 {
        1 => push(true, "[RX-STBC1]"),
        2 => push(true, "[RX-STBC12]"),
        3 => push(true, "[RX-STBC123]"),
        _ => {}
    }
    push(bit(11), "[MAX-AMSDU-7935]");
    out
}

/// The `vht_capab` value for a radio's 802.11ac capability word. Beamforming is
/// left out: these are two-antenna radios serving many clients.
pub(super) fn vht_capab(word: u32) -> String {
    let bit = |n: u32| word & (1 << n) != 0;
    let mut out = String::new();
    match word & 0x3 {
        1 => out.push_str("[MAX-MPDU-7991]"),
        2 => out.push_str("[MAX-MPDU-11454]"),
        _ => {}
    }
    for (on, flag) in [
        (bit(4), "[RXLDPC]"),
        (bit(5), "[SHORT-GI-80]"),
        (bit(7), "[TX-STBC-2BY1]"),
    ] {
        if on {
            out.push_str(flag);
        }
    }
    match (word >> 8) & 0x7 {
        1 => out.push_str("[RX-STBC-1]"),
        2 => out.push_str("[RX-STBC-12]"),
        3 => out.push_str("[RX-STBC-123]"),
        4 => out.push_str("[RX-STBC-1234]"),
        _ => {}
    }
    match (word >> 23) & 0x7 {
        0 => {}
        exp => out.push_str(&format!("[MAX-A-MPDU-LEN-EXP{exp}]")),
    }
    for (on, flag) in [
        (bit(28), "[RX-ANTENNA-PATTERN]"),
        (bit(29), "[TX-ANTENNA-PATTERN]"),
    ] {
        if on {
            out.push_str(flag);
        }
    }
    out
}

/// The whole config, one directive a line in a fixed order. The strings were
/// checked by `validate_ap_settings`: a newline in one would add a directive.
pub(super) fn hostapd_conf(radio: &Serving, ssid: &str, passphrase: &str, country: &str) -> String {
    let mut out = String::with_capacity(1024);
    let mut put = |key: &str, value: &str| {
        out.push_str(key);
        out.push('=');
        out.push_str(value);
        out.push('\n');
    };
    put("interface", &radio.iface);
    put("bridge", ados_protocol::netif::HOTSPOT_BRIDGE);
    put("driver", "nl80211");
    // The adapter's own address, spelled out: a drone is told which radio to
    // prefer by it, and an interface address can be randomized.
    if let Some(mac) = &radio.mac {
        put("bssid", mac);
    }
    put("ssid", ssid);
    put("country_code", country);
    put("ieee80211d", "1");
    put("hw_mode", if is_2ghz(radio.channel) { "g" } else { "a" });
    put("channel", &radio.channel.to_string());
    if let Some(ht) = radio.ht {
        put("ieee80211n", "1");
        let capab = ht_capab(ht, radio.width_mhz, radio.channel);
        if !capab.is_empty() {
            put("ht_capab", &capab);
        }
    }
    // 0 covers 20 and 40 MHz, 1 is 80 MHz.
    let oper_width = if radio.width_mhz == 80 { "1" } else { "0" };
    let centre = centre(radio.channel, radio.width_mhz).unwrap_or(radio.channel);
    if let (WifiStandard::Ac | WifiStandard::Ax, Some(vht)) = (radio.standard, radio.vht) {
        put("ieee80211ac", "1");
        let capab = vht_capab(vht);
        if !capab.is_empty() {
            put("vht_capab", &capab);
        }
        put("vht_oper_chwidth", oper_width);
        put("vht_oper_centr_freq_seg0_idx", &centre.to_string());
    }
    if radio.standard == WifiStandard::Ax {
        put("ieee80211ax", "1");
        put("he_oper_chwidth", oper_width);
        put("he_oper_centr_freq_seg0_idx", &centre.to_string());
    }
    put("wmm_enabled", "1");
    // A full radio turns the next client away and stops answering its probes,
    // so it picks another radio of the same name.
    put("max_num_sta", &radio.max_stations.to_string());
    put("no_probe_resp_if_max_sta", "1");
    // A client that vanished (out of range, power cut) is polled and dropped
    // after this many seconds, so it does not hold one of the few places.
    put("ap_max_inactivity", "30");
    put("ap_isolate", "1");
    put("auth_algs", "1");
    put("macaddr_acl", "0");
    put("ignore_broadcast_ssid", "0");
    put("wpa", "2");
    put("wpa_passphrase", passphrase);
    put("wpa_key_mgmt", "WPA-PSK");
    put("wpa_pairwise", "CCMP");
    put("rsn_pairwise", "CCMP");
    out
}
