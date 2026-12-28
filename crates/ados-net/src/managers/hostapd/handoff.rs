//! Which radio runs which hostapd, and giving one up for a client join.
//!
//! The rendered configs are the record: they outlive this process, so a client
//! join in another one, and this one after a restart, both know which adapter a
//! radio was on.

use std::path::Path;

use super::*;

/// The value of `key=` in a rendered hostapd config.
fn directive<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .filter(|v| !v.is_empty())
}

/// Every radio id with a config in `dir`, and that config.
pub(super) fn configs(dir: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".conf")?.to_string();
            Some((id, std::fs::read_to_string(entry.path()).ok()?))
        })
        .collect();
    out.sort();
    out
}

/// The adapter (MAC address) each radio in `dir` was last served on.
pub(super) fn served_adapters(dir: &Path) -> BTreeMap<String, String> {
    configs(dir)
        .into_iter()
        .filter_map(|(id, body)| Some((id, directive(&body, "bssid")?.to_string())))
        .collect()
}

/// The hostapd unit configured on `iface`, if any. It may not be running.
pub fn hosting_unit(iface: &str) -> Option<String> {
    hosting_unit_in(Path::new(netif::HOSTAPD_CONF_DIR), iface)
}

pub(super) fn hosting_unit_in(dir: &Path, iface: &str) -> Option<String> {
    configs(dir)
        .into_iter()
        .find(|(_, body)| directive(body, "interface") == Some(iface))
        .map(|(id, _)| netif::hostapd_unit(&id))
}

/// Give `iface` up for a client join: stop the hotspot on it and hand it back to
/// NetworkManager. The other radios keep serving. The caller marks the
/// interface as claimed first ([`crate::paths::ap_was_enabled_flag`]), or the
/// next pass would start the hotspot on it again.
pub async fn release_radio(runner: &dyn CmdRunner, iface: &str) {
    let Some(unit) = hosting_unit(iface) else {
        return;
    };
    let stopped = runner.run(&["systemctl", "stop", &unit], CMD_TIMEOUT).await;
    if !stopped.ok() {
        warn!(unit = %unit, iface, "hotspot_radio_release_stop_failed");
    }
    network::hand_to_nm(runner, iface, true).await;
    info!(unit = %unit, iface, "hotspot_radio_released_for_client");
}
