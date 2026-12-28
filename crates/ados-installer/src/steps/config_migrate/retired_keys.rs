//! The install-time rewrite of config keys whose shape changed.
//!
//! - `network.hotspot.channel` / `interface` described one radio; the hotspot
//!   now takes a `radios` list, and an empty one picks the radios itself. A
//!   value the operator set becomes one entry. So does the 2.4 GHz channel of a
//!   hotspot that is in use, the default included: its clients may have no
//!   other band. Otherwise the old defaults are dropped.
//! - `video.camera.thumbnail` described a second encoder setting; the lower
//!   video tiers are fixed, so the block is dropped.

use std::path::Path;

use ados_config::hotspot::DEFAULT_MAX_STATIONS;
use ados_config::store::update_config;
use ados_protocol::netif::{self, WirelessIface};
use serde_norway::{Mapping, Value as Yaml};

/// The channel an untouched hotspot config carried.
const OLD_DEFAULT_CHANNEL: u64 = 6;
/// The channel an automatic first radio uses.
const AUTO_CHANNEL: u64 = 36;

/// The config the one-radio hotspot ran on. The `systemd` step removes it later,
/// so while it is there the hotspot this station had was the old one.
const OLD_HOTSPOT_CONF: &str = "/etc/ados/hostapd-gs.conf";

/// Rewrite the config at `config` through the shared config writer. `Ok(true)`
/// when the file changed; an absent config is left alone.
pub fn apply(config: &Path) -> Result<bool, String> {
    if !config.is_file() {
        return Ok(false);
    }
    let adapters = netif::list_wireless();
    let had_hotspot = Path::new(OLD_HOTSPOT_CONF).exists();
    let write = update_config(config, |root| {
        migrate(root, &adapters, had_hotspot);
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    if write.wrote {
        tracing::info!("rewrote config keys whose shape changed");
    }
    Ok(write.wrote)
}

/// What a radio entry matches the interface `iface` by: its address, because
/// interface names move between boots. Empty, for any adapter, when it is gone
/// or its address is made up anew at every boot.
fn selector(adapters: &[WirelessIface], iface: &str) -> String {
    adapters
        .iter()
        .find(|a| a.name == iface)
        .and_then(|a| a.mac.clone())
        .filter(|mac| !netif::is_made_up_mac(mac))
        .unwrap_or_default()
}

/// [`apply`] on a parsed document, on a machine with `adapters`. `had_hotspot`
/// is whether the one-radio hotspot ever ran on it.
fn migrate(root: &mut Mapping, adapters: &[WirelessIface], had_hotspot: bool) {
    if let Some(hotspot) = block(root, &["network", "hotspot"]) {
        migrate_radio(hotspot, adapters, had_hotspot);
    }
    if let Some(camera) = block(root, &["video", "camera"]) {
        camera.remove("thumbnail");
    }
}

/// The mapping at `keys`, without creating it.
fn block<'a>(root: &'a mut Mapping, keys: &[&str]) -> Option<&'a mut Mapping> {
    keys.iter()
        .try_fold(root, |at, key| at.get_mut(*key)?.as_mapping_mut())
}

fn migrate_radio(hotspot: &mut Mapping, adapters: &[WirelessIface], had_hotspot: bool) {
    let channel = hotspot.remove("channel");
    let interface = hotspot.remove("interface");
    if hotspot.contains_key("radios") {
        return;
    }
    let in_use = had_hotspot && hotspot.get("enabled").and_then(Yaml::as_bool) == Some(true);
    let channel = channel
        .as_ref()
        .and_then(Yaml::as_u64)
        .filter(|c| usable_channel(*c))
        .or(in_use.then_some(OLD_DEFAULT_CHANNEL))
        .filter(|c| in_use || *c != OLD_DEFAULT_CHANNEL);
    let interface = interface
        .as_ref()
        .and_then(Yaml::as_str)
        .map(str::trim)
        .filter(|i| !i.is_empty());
    if channel.is_none() && interface.is_none() {
        return;
    }
    let channel = channel.unwrap_or(AUTO_CHANNEL);
    let (width, standard) = if channel <= 13 { (20, "n") } else { (80, "ac") };
    let mut radio = Mapping::new();
    radio.insert("id".into(), "a".into());
    radio.insert(
        "match".into(),
        interface
            .map(|iface| selector(adapters, iface))
            .unwrap_or_default()
            .into(),
    );
    radio.insert("channel".into(), channel.into());
    radio.insert("width_mhz".into(), width.into());
    radio.insert("standard".into(), standard.into());
    radio.insert("max_stations".into(), DEFAULT_MAX_STATIONS.into());
    hotspot.insert("radios".into(), Yaml::Sequence(vec![radio.into()]));
}

/// The channels a hotspot radio may use.
fn usable_channel(channel: u64) -> bool {
    matches!(
        channel,
        1..=13 | 36 | 40 | 44 | 48 | 149 | 153 | 157 | 161 | 165
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, mac: &str) -> WirelessIface {
        WirelessIface {
            name: name.into(),
            driver: "brcmfmac".into(),
            phy: None,
            mac: Some(mac.into()),
            usb_path: None,
            usb_id: None,
        }
    }

    /// On a machine with one adapter that has an address and one that makes it
    /// up.
    fn migrated_on(body: &str, had_hotspot: bool) -> Yaml {
        let adapters = [
            adapter("wlan1", "00:c0:ca:00:00:01"),
            adapter("wlan2", "8a:11:22:33:44:55"),
        ];
        let mut root: Mapping = serde_norway::from_str(body).unwrap();
        migrate(&mut root, &adapters, had_hotspot);
        Yaml::Mapping(root)
    }

    fn migrated(body: &str) -> Yaml {
        migrated_on(body, false)
    }

    fn yaml(body: &str) -> Yaml {
        serde_norway::from_str(body).unwrap()
    }

    #[test]
    fn the_old_defaults_become_the_automatic_radios() {
        assert_eq!(
            migrated(
                "network:\n  hotspot:\n    enabled: true\n    channel: 6\n    interface: \"\"\n"
            ),
            yaml("network:\n  hotspot:\n    enabled: true\n")
        );
        // A channel no radio may use is as good as unset.
        assert_eq!(
            migrated("network:\n  hotspot:\n    channel: 52\n"),
            yaml("network:\n  hotspot: {}\n")
        );
    }

    #[test]
    fn an_operators_channel_and_interface_become_one_radio() {
        assert_eq!(
            migrated("network:\n  hotspot:\n    channel: 11\n    interface: wlan1\n"),
            yaml(
                "network:\n  hotspot:\n    radios:\n      - id: a\n        \
                 match: \"00:c0:ca:00:00:01\"\n        channel: 11\n        width_mhz: 20\n        \
                 standard: n\n        max_stations: 13\n"
            )
        );
        // An interface alone moves to 5 GHz; one that is gone matches any.
        assert_eq!(
            migrated("network:\n  hotspot:\n    channel: 6\n    interface: wlan9\n"),
            yaml(
                "network:\n  hotspot:\n    radios:\n      - id: a\n        match: \"\"\n        \
                 channel: 36\n        width_mhz: 80\n        standard: ac\n        \
                 max_stations: 13\n"
            )
        );
    }

    #[test]
    fn radios_already_listed_are_kept() {
        assert_eq!(
            migrated("network:\n  hotspot:\n    channel: 11\n    radios: []\n"),
            yaml("network:\n  hotspot:\n    radios: []\n")
        );
    }

    #[test]
    fn the_thumbnail_block_is_dropped_and_the_camera_kept() {
        assert_eq!(
            migrated("video:\n  camera:\n    width: 1280\n    thumbnail:\n      width: 320\n"),
            yaml("video:\n  camera:\n    width: 1280\n")
        );
    }

    #[test]
    fn a_current_file_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        assert_eq!(apply(&config), Ok(false), "no config yet");
        std::fs::write(
            &config,
            "# mine\nnetwork:\n  hotspot:\n    enabled: true\n    channel: 6\n",
        )
        .unwrap();
        assert_eq!(apply(&config), Ok(true));
        let before = std::fs::read_to_string(&config).unwrap();
        assert_eq!(apply(&config), Ok(false));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }

    /// Clients of a hotspot in use may have nothing but 2.4 GHz, and they are
    /// what an upgrade must not strand.
    #[test]
    fn a_hotspot_in_use_stays_on_its_2ghz_channel() {
        for (channel, stays) in [("    channel: 6\n", 6), ("", 6), ("    channel: 11\n", 11)] {
            let old = format!("network:\n  hotspot:\n    enabled: true\n{channel}");
            let new = migrated_on(&old, true);
            let radio = &new["network"]["hotspot"]["radios"][0];
            let get = |key: &str| radio[key].clone();
            assert_eq!(get("channel"), Yaml::from(stays));
            assert_eq!(get("width_mhz"), Yaml::from(20));
            assert_eq!(get("standard"), Yaml::from("n"));
            assert_eq!(get("match"), Yaml::from(""));
        }
        // Switched off, or never run here: the new default.
        for (enabled, had_hotspot) in [(false, true), (true, false)] {
            let old = format!("network:\n  hotspot:\n    enabled: {enabled}\n    channel: 6\n");
            assert_eq!(
                migrated_on(&old, had_hotspot),
                yaml(&format!("network:\n  hotspot:\n    enabled: {enabled}\n"))
            );
        }
    }

    /// The chip makes up an address at every boot, so a match on it would never
    /// be found again.
    #[test]
    fn a_made_up_address_is_not_a_match() {
        let new = migrated("network:\n  hotspot:\n    channel: 11\n    interface: wlan2\n");
        let radio = &new["network"]["hotspot"]["radios"][0];
        assert_eq!(radio["match"], Yaml::from(""));
        assert_eq!(radio["channel"], Yaml::from(11));
    }
}
