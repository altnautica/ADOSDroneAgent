//! The operator's flags written into the node's config: the operating region
//! (`--country`), the fleet hotspot (`--hotspot`, `--no-hotspot`,
//! `--hotspot-ssid`, `--hotspot-pass-file`) and the fleet router
//! (`--fleet-router-ssid`, `--fleet-router-pass-file`).
//!
//! Only what a flag names is written, so an upgrade without flags leaves every
//! operator value alone.

use std::path::Path;

use ados_config::store::{section_path, update_config};
use ados_protocol::fleet_join::{default_hostname, is_image_hostname};
use serde_norway::Value as Yaml;

use crate::ctx::Ctx;

/// What the flags ask the config to say.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Choices<'a> {
    /// The country to pin.
    pub(super) region: Option<&'a str>,
    /// Turn the hotspot on or off.
    pub(super) hotspot: Option<bool>,
    /// The hotspot's network name.
    pub(super) ssid: Option<&'a str>,
    /// Turn the fleet router on, with this network name.
    pub(super) router_ssid: Option<&'a str>,
    /// Open the control page to the network. A personal computer answers only
    /// itself otherwise, and the drones on its hotspot or router could not
    /// register.
    pub(super) share_on_lan: bool,
}

impl<'a> Choices<'a> {
    pub(super) fn of(ctx: &'a Ctx) -> Self {
        let station = ctx.profile == "ground_station";
        let hotspot = ctx.args.hotspot.filter(|_| station);
        let router_ssid = ctx.args.fleet_router_ssid.as_deref().filter(|_| station);
        let drones_join = hotspot == Some(true) || router_ssid.is_some();
        Choices {
            region: ctx.region_pinned.as_deref(),
            hotspot,
            ssid: ctx.args.hotspot_ssid.as_deref(),
            router_ssid,
            share_on_lan: drones_join && ctx.host.is_personal(),
        }
    }

    /// Write the choices into the config at `config`, through the shared config
    /// writer. `ack_at` stamps a region that was not pinned before.
    pub(super) fn apply(&self, config: &Path, ack_at: &str) -> std::io::Result<()> {
        if *self == Choices::default() {
            return Ok(());
        }
        update_config(config, |root| {
            if let Some(region) = self.region {
                let reg = section_path(root, &["network", "regulatory"]);
                let is = |key: &str, want: &str| {
                    reg.get(key)
                        .and_then(Yaml::as_str)
                        .is_some_and(|v| v.eq_ignore_ascii_case(want))
                };
                if !(is("mode", "region") && is("region", region)) {
                    reg.insert("mode".into(), "region".into());
                    reg.insert("region".into(), region.into());
                    reg.insert("ack_operator".into(), "installer".into());
                    reg.insert("ack_at".into(), ack_at.into());
                }
            }
            if let Some(enabled) = self.hotspot {
                let hotspot = section_path(root, &["network", "hotspot"]);
                hotspot.insert("enabled".into(), enabled.into());
                if let Some(ssid) = self.ssid {
                    hotspot.insert("ssid".into(), ssid.into());
                }
            }
            if let Some(ssid) = self.router_ssid {
                let router = section_path(root, &["network", "fleet_router"]);
                router.insert("enabled".into(), true.into());
                router.insert("ssid".into(), ssid.into());
            }
            if self.share_on_lan {
                section_path(root, &["host"]).insert("share_on_lan".into(), true.into());
            }
            Ok(())
        })
        .map(|_| ())
        .map_err(std::io::Error::other)
    }
}

/// Keep a Wi-Fi passphrase at `path`, readable by root alone. The access point
/// manager reads the hotspot's there, and generates one only when there is none;
/// the router's goes into the join files.
pub(super) fn store_passphrase(path: &Path, passphrase: &str) -> std::io::Result<()> {
    ados_protocol::sidecar::write_atomic(path, format!("{passphrase}\n").as_bytes(), 0o600)
}

/// The hostname to set: `--name`, else a name of its own for a drone joining a
/// fleet that still carries the one its SD card image shipped with, since every
/// card written from that image does. `None` leaves the hostname alone.
pub(super) fn hostname(
    name: Option<&str>,
    joining: bool,
    current: &str,
    device_id: &str,
) -> Option<String> {
    match name {
        Some(name) => Some(name.to_string()),
        None if joining && is_image_hostname(current) => default_hostname(device_id),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(before: &str, choices: &Choices) -> Yaml {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, before).unwrap();
        choices.apply(&path, "2026-12-27T00:00:00Z").unwrap();
        serde_norway::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    #[test]
    fn a_hotspot_install_turns_it_on_and_opens_the_control_page() {
        let doc = applied(
            "network:\n  hotspot:\n    share_uplink: true\n",
            &Choices {
                region: Some("IN"),
                hotspot: Some(true),
                ssid: Some("ADOS-GS-FIELD"),
                share_on_lan: true,
                ..Choices::default()
            },
        );
        let hotspot = &doc["network"]["hotspot"];
        assert_eq!(hotspot["enabled"], Yaml::from(true));
        assert_eq!(hotspot["ssid"], Yaml::from("ADOS-GS-FIELD"));
        assert_eq!(hotspot["share_uplink"], Yaml::from(true), "kept");
        assert_eq!(doc["host"]["share_on_lan"], Yaml::from(true));
        let reg = &doc["network"]["regulatory"];
        assert_eq!(reg["mode"], Yaml::from("region"));
        assert_eq!(reg["region"], Yaml::from("IN"));
        assert_eq!(reg["ack_at"], Yaml::from("2026-12-27T00:00:00Z"));
    }

    #[test]
    fn a_router_install_turns_it_on_and_keeps_the_rest() {
        let doc = applied(
            "network:\n  hotspot:\n    enabled: true\n  \
             fleet_router:\n    interface: 02:00:00:00:00:0a\n",
            &Choices {
                router_ssid: Some("Field Net"),
                ..Choices::default()
            },
        );
        let router = &doc["network"]["fleet_router"];
        assert_eq!(router["enabled"], Yaml::from(true));
        assert_eq!(router["ssid"], Yaml::from("Field Net"));
        assert_eq!(router["interface"], Yaml::from("02:00:00:00:00:0a"));
        assert_eq!(doc["network"]["hotspot"]["enabled"], Yaml::from(true));
        assert!(doc.get("host").is_none());
    }

    /// Drones register at the control page, so a personal computer opens it for
    /// the router as it does for the hotspot; an appliance has it open.
    #[test]
    fn a_router_opens_the_control_page_of_a_personal_ground_station() {
        use ados_protocol::host_kind::HostKind;
        let mut ctx = Ctx::for_test(crate::checkpoint::Checkpoint::new());
        ctx.args.fleet_router_ssid = Some("Field".into());
        for (profile, host, router_ssid, share_on_lan) in [
            ("ground_station", HostKind::Personal, Some("Field"), true),
            ("ground_station", HostKind::Appliance, Some("Field"), false),
            ("workstation", HostKind::Personal, None, false),
        ] {
            ctx.profile = profile.into();
            ctx.host = host;
            let want = Choices {
                router_ssid,
                share_on_lan,
                ..Choices::default()
            };
            assert_eq!(Choices::of(&ctx), want, "{profile} {host}");
        }
    }

    #[test]
    fn turning_it_off_keeps_the_name_and_a_pinned_region_keeps_its_stamp() {
        let before = "network:\n  hotspot:\n    enabled: true\n    ssid: ADOS-GS-FIELD\n  \
                      regulatory:\n    mode: region\n    region: IN\n    ack_at: \"earlier\"\n";
        let doc = applied(
            before,
            &Choices {
                region: Some("IN"),
                hotspot: Some(false),
                ..Choices::default()
            },
        );
        assert_eq!(doc["network"]["hotspot"]["enabled"], Yaml::from(false));
        assert_eq!(
            doc["network"]["hotspot"]["ssid"],
            Yaml::from("ADOS-GS-FIELD")
        );
        assert_eq!(
            doc["network"]["regulatory"]["ack_at"],
            Yaml::from("earlier")
        );
    }

    #[test]
    fn an_install_without_the_flags_does_not_touch_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let body = "# a comment\nnetwork: {}\n";
        std::fs::write(&path, body).unwrap();
        Choices::default().apply(&path, "").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    }

    #[cfg(unix)]
    #[test]
    fn the_passphrase_file_is_readable_by_root_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ap-passphrase");
        store_passphrase(&path, "correct horse").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "correct horse\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn only_a_joining_drone_with_its_image_name_is_renamed() {
        let id = "0123456789ab";
        assert_eq!(
            hostname(None, true, "raspberrypi", id),
            Some("ados-89ab".to_string())
        );
        assert_eq!(hostname(None, false, "raspberrypi", id), None);
        assert_eq!(hostname(None, true, "field-7", id), None);
        // `--name` always wins.
        assert_eq!(
            hostname(Some("scout"), true, "raspberrypi", id),
            Some("scout".to_string())
        );
    }
}
