//! The operator's Wi-Fi router for the fleet (`network.fleet_router`): the
//! network a ground station hands its drones instead of, or beside, its own
//! hotspot.
//!
//! The passphrase is not a setting. It is kept in
//! `ados_protocol::fleet_join::FLEET_ROUTER_PSK_FILE`, readable by root alone,
//! so that no config read or backup carries it.

use std::path::Path;

use serde::Deserialize;

/// The saved settings, their text trimmed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FleetRouterSettings {
    pub enabled: bool,
    /// The router's Wi-Fi name.
    pub ssid: String,
    /// The MAC address of the wired port the router is on. Empty means the only
    /// port with an address.
    pub interface: String,
}

/// The settings in the config file at `path`.
pub fn fleet_router_settings_from(path: &Path) -> Result<FleetRouterSettings, String> {
    let mut router: FleetRouterSettings = crate::schema::load_slice(path, "/network/fleet_router")?;
    for text in [&mut router.ssid, &mut router.interface] {
        *text = text.trim().to_string();
    }
    Ok(router)
}

/// [`fleet_router_settings_from`] on the agent's config file.
pub fn fleet_router_settings() -> Result<FleetRouterSettings, String> {
    fleet_router_settings_from(&ados_protocol::paths::config_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<FleetRouterSettings, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        fleet_router_settings_from(&path)
    }

    #[test]
    fn a_station_without_a_router_has_it_off() {
        assert_eq!(read(""), Ok(FleetRouterSettings::default()));
        assert!(read("network: [not a map").is_err());
    }

    #[test]
    fn the_saved_router_is_read_trimmed() {
        let text = "network:\n  fleet_router:\n    enabled: true\n    ssid: ' Field '\n    \
                    interface: ' 02:00:00:00:00:01 '\n";
        assert_eq!(
            read(text),
            Ok(FleetRouterSettings {
                enabled: true,
                ssid: "Field".into(),
                interface: "02:00:00:00:00:01".into(),
            })
        );
    }
}
