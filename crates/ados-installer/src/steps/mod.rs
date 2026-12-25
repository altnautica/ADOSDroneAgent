//! The install steps.
//!
//! Each step is a unit struct implementing [`crate::graph::Step`] with the
//! correct id / requires / checkpoint / kind. Each `run` body does the real
//! OS work for its stage (apt/DKMS/systemctl, venv provisioning, binary
//! fetch/verify, config write, health check). The dependency edges encoded
//! here ARE the contract: the graph engine relies on them to guarantee the
//! install ordering invariant.
//!
//! The dependency chain (→ means "must run after"):
//!
//! ```text
//!   preflight ── upgrade_recovery (undo a run that never ended)
//!       │      └─ purge_residue, legacy_nat (independent, optional)
//!      deps
//!       ├── release_probe ── upgrade_open
//!       │                        ├── venv_agent ── config_identity ─┐
//!       │                        └── fetch_binaries ────────────────┤
//!       └── dkms (optional)                │
//!                                          │
//!              systemd  ←── fetch_binaries + config_identity
//!                 │
//!               start  ←── systemd + fetch_binaries
//!                 │
//!               health
//!                 ├── upgrade_commit
//!             extensions (optional)
//! ```

use crate::graph::Step;

pub mod aic8800_tune;
pub mod appliance;
pub mod apt_reclaim;
pub mod boot_config;
pub mod chrony_ados;
pub mod config_identity;
pub mod config_migrate;
pub mod deps;
pub mod dkms;
pub mod extensions;
pub mod fetch_binaries;
pub mod gpu_provision;
pub mod health;
pub mod i2c_enable;
pub mod legacy_nat;
pub mod network_mac_pin;
pub mod network_stack;
pub mod npu_provision;
pub mod portable_python;
pub mod pps_overlay;
pub mod preflight;
pub mod purge_residue;
pub mod radiod;
pub mod reboot;
pub mod rtl_regulatory;
pub mod start;
pub mod systemd;
pub mod tailscale;
pub mod tile_pack;
pub mod ui_bundles;
pub mod upgrade;
pub mod venv_agent;
pub mod watchdog;
pub mod wfb_ng;
pub mod wfb_unmanaged;
pub mod wifi_join;

/// Assemble the full fresh-install step chain. The graph engine orders these
/// by their declared `requires`, so the insertion order here is only the
/// stable tiebreak, not the execution order.
pub fn full_install_chain() -> Vec<Box<dyn Step>> {
    vec![
        Box::new(preflight::Preflight),
        // Before anything else changes the node: an upgrade that was killed
        // part-way is taken back to the build it started from.
        Box::new(upgrade::Recover),
        Box::new(purge_residue::PurgeResidue),
        Box::new(legacy_nat::LegacyNat),
        Box::new(deps::Deps),
        // Watermark the WFB radios as NM-unmanaged from the first boot, before
        // any network service (and NM itself) can autoconnect a client profile
        // to the flight radio.
        Box::new(wfb_unmanaged::WfbUnmanaged),
        // Hand the management Wi-Fi to NetworkManager on a host that runs
        // another stack, before anything (the wizard-less join, the agent)
        // drives it with nmcli. The wired link is never touched live.
        Box::new(network_stack::NetworkStack),
        // Right after the packages land, before the venv / fetched binaries /
        // DKMS build ask for space: the downloaded .debs have no further use.
        Box::new(apt_reclaim::AptReclaim),
        // The last two steps before the installed agent is touched: the release
        // is there, and the installed build is saved.
        Box::new(fetch_binaries::ReleaseProbe),
        Box::new(upgrade::Open),
        Box::new(venv_agent::VenvAgent),
        Box::new(config_identity::ConfigIdentity),
        // Right after the config exists and before `systemd`/`start` bring any
        // unit up: migration is an install-time action, never a per-process
        // boot action, and no unit has loaded config yet at this point.
        Box::new(config_migrate::ConfigMigrate),
        // After both and before `fetch_binaries`: it merges the vision
        // settings into the written config, and the fetch picks the vision
        // build by them.
        Box::new(npu_provision::NpuProvision),
        Box::new(wfb_ng::WfbNg),
        Box::new(fetch_binaries::FetchBinaries),
        Box::new(radiod::Radiod),
        Box::new(dkms::Dkms),
        Box::new(network_mac_pin::NetworkMacPin),
        Box::new(wifi_join::WifiJoin),
        Box::new(rtl_regulatory::RtlRegulatory),
        Box::new(aic8800_tune::Aic8800Tune),
        Box::new(appliance::Appliance),
        Box::new(gpu_provision::GpuProvision),
        Box::new(i2c_enable::I2cEnable),
        // After config_identity, so the display installer's pristine boot-config
        // snapshot exists before the PPS overlay touches the same file; its
        // reboot signal is read by `reboot` at the end.
        Box::new(pps_overlay::PpsOverlay),
        Box::new(chrony_ados::ChronyAdos),
        Box::new(systemd::Systemd),
        Box::new(start::Start),
        Box::new(health::Health),
        Box::new(upgrade::Commit),
        // After health, so the plugin host (its sockets and its loopback guard)
        // and the control surface are up before the Reconstruct extension is
        // installed and enabled against them.
        Box::new(extensions::Extensions),
        // After health, so a failed install never has to roll a bundle back.
        Box::new(ui_bundles::UiBundles),
        // Late in the run (it needs only deps), so a large download does not
        // hold up the node coming up; nothing depends on it.
        Box::new(tile_pack::TilePack),
        // After health and off the critical path: Tailscale only when asked for.
        Box::new(tailscale::Tailscale),
        // LAST, after health. Arming a hard-reset-on-stall BEFORE the step that
        // starts every service meant a slow startup reset the board mid-install,
        // and again on every boot after. It is default-off now, but someone will
        // opt in, and arming it before the step most likely to stall is wrong on
        // its own merits.
        Box::new(watchdog::Watchdog),
        // LAST of all: read `/run/ados/reboot-required` and decide whether the
        // installer performs the single automatic reboot. It only records the
        // decision — the binary reboots after the closing summary is drawn, so
        // the operator always sees WHY the box is about to go away.
        Box::new(reboot::Reboot),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::topo_order;

    #[test]
    fn full_chain_orders_cleanly() {
        let steps = full_install_chain();
        let order = topo_order(&steps).expect("the install chain must be a valid DAG");
        assert_eq!(order.len(), 37);

        let pos = |id: &str| order.iter().position(|x| x == id).unwrap();
        // Spot-check the load-bearing edges.
        assert!(pos("preflight") < pos("deps"));
        // The armed check covers the restart a recovery ends in, and nothing
        // changes the node before the recovery is done.
        assert_eq!(pos("preflight"), 0);
        assert_eq!(pos("upgrade_recovery"), 1);
        // The release is proven and the installed build saved before the agent
        // package or any binary is replaced, and the transaction closes the
        // moment the new build is healthy.
        assert!(pos("deps") < pos("release_probe"));
        assert!(pos("release_probe") < pos("upgrade_open"));
        assert!(pos("upgrade_open") < pos("venv_agent"));
        assert!(pos("upgrade_open") < pos("fetch_binaries"));
        assert_eq!(pos("upgrade_commit"), pos("health") + 1);
        // The chrony drop-in is written once chrony itself may be installed.
        assert!(pos("deps") < pos("chrony_ados"));
        // The apt reclaim runs after the packages are installed and before the
        // space-hungry steps that follow, so the freed disk is available to them.
        assert!(pos("deps") < pos("apt_reclaim"));
        assert!(pos("apt_reclaim") < pos("venv_agent"));
        assert!(pos("apt_reclaim") < pos("fetch_binaries"));
        // The headless Wi-Fi join runs after config (hostname is set before the
        // box appears on the joined network).
        assert!(pos("config_identity") < pos("wifi_join"));
        // NetworkManager owns the Wi-Fi before the headless join drives it,
        // and the WFB radios are unmanaged before it ever starts.
        assert!(pos("network_stack") < pos("wifi_join"));
        assert!(pos("wfb_unmanaged") < pos("network_stack"));
        assert!(pos("deps") < pos("network_stack"));
        // The NPU runtime provisioning installs its wheel into the agent venv,
        // so it must run after the venv exists.
        assert!(pos("venv_agent") < pos("npu_provision"));
        // It merges its settings into the node's config, so the config must be
        // written first: a config it created itself would be left alone as an
        // existing one, without the node's name, profile and region. The
        // vision build is then fetched for the backend it chose.
        assert!(pos("config_identity") < pos("npu_provision"));
        assert!(pos("config_migrate") < pos("npu_provision"));
        assert!(pos("npu_provision") < pos("fetch_binaries"));
        // The MAC pin runs after config (machine-id + /etc/ados exist) and
        // after the config migration, so interface-named overrides are already
        // translated to adapter keys before the reconcile sweeps stale links.
        assert!(pos("config_identity") < pos("network_mac_pin"));
        assert!(pos("config_migrate") < pos("network_mac_pin"));
        assert!(pos("deps") < pos("venv_agent"));
        assert!(pos("deps") < pos("fetch_binaries"));
        assert!(pos("deps") < pos("dkms"));
        assert!(pos("venv_agent") < pos("wfb_ng"));
        assert!(pos("wfb_ng") < pos("systemd"));
        assert!(pos("venv_agent") < pos("config_identity"));
        assert!(pos("fetch_binaries") < pos("systemd"));
        // The radio driver's binary lands before systemd deploys and
        // reconciles its unit.
        assert!(pos("venv_agent") < pos("radiod"));
        assert!(pos("radiod") < pos("systemd"));
        assert!(pos("config_identity") < pos("systemd"));
        // The operating-region driver options seed runs after config + the driver
        // build, before systemd brings the radio up.
        assert!(pos("config_identity") < pos("rtl_regulatory"));
        assert!(pos("dkms") < pos("rtl_regulatory"));
        assert!(pos("rtl_regulatory") < pos("systemd"));
        // The AIC8800 onboard-WiFi stability tune runs after config, before the
        // radio comes up.
        assert!(pos("config_identity") < pos("aic8800_tune"));
        assert!(pos("aic8800_tune") < pos("systemd"));
        // The appliance keep-awake + quiet-background-daemons step runs after
        // config so /etc is ready.
        assert!(pos("config_identity") < pos("appliance"));
        // The scoped-libmali GPU provisioning runs after deps + config, before
        // systemd starts the kiosk (so the render marker is in place).
        assert!(pos("deps") < pos("gpu_provision"));
        assert!(pos("config_identity") < pos("gpu_provision"));
        assert!(pos("gpu_provision") < pos("systemd"));
        // The PPS overlay edits the boot config after the display installer
        // (inside config_identity) has taken its pristine snapshot, and stages
        // its reboot before the reboot step reads the signal.
        assert!(pos("config_identity") < pos("pps_overlay"));
        assert!(pos("pps_overlay") < pos("reboot"));
        // The hardware watchdog arms after the apt/systemd upgrade is done.
        assert!(pos("deps") < pos("watchdog"));
        // The pending-reboot reader runs after the health gate has had its say
        // on a running agent: the reboot is the last thing that happens to the
        // box, and a reboot before health would report on a node it never saw.
        assert!(pos("health") < pos("reboot"));
        assert!(pos("systemd") < pos("start"));
        assert!(pos("fetch_binaries") < pos("start"));
        assert!(pos("start") < pos("health"));
        // The extension installs against a running, health-checked node, and
        // the reboot decision is taken after it.
        assert!(pos("health") < pos("extensions"));
        assert!(pos("extensions") < pos("reboot"));
        // The field tile pack download waits for curl, and runs after the node
        // is up so a large pack never delays it.
        assert!(pos("deps") < pos("tile_pack"));
        assert!(pos("health") < pos("tile_pack"));
        // Tailscale joins a node that is already up and health-checked.
        assert!(pos("health") < pos("tailscale"));
        // The operator UI bundles change only once every required step passed.
        assert!(pos("health") < pos("ui_bundles"));
        // Config migration runs after the config is written and before
        // anything starts a unit that would load it. This edge is the whole
        // point of the step: it is what keeps migration off eleven concurrent
        // startup paths.
        assert!(pos("config_identity") < pos("config_migrate"));
        assert!(pos("config_migrate") < pos("systemd"));
        assert!(pos("config_migrate") < pos("start"));
    }

    /// A `--ref` pin is resolved in two places that must stay in this order: the
    /// venv step checks the source tree out at that revision and expands an
    /// abbreviated pin to its full object name against the clone's own object
    /// store, and the binary fetch then addresses `rev-<full sha>`. Neither
    /// requires the other, so nothing but the insertion order in
    /// [`full_install_chain`] keeps them this way round — swap them and a
    /// pinned install with an abbreviated `--ref` asks GitHub for a release tag
    /// no commit prefix can name, which 404s every binary while the error blames
    /// the workflow's path filter.
    #[test]
    fn the_pin_is_expanded_before_it_is_used_to_address_a_release() {
        let steps = full_install_chain();
        let order = topo_order(&steps).expect("the install chain must be a valid DAG");
        let pos = |id: &str| order.iter().position(|x| x == id).unwrap();
        assert!(
            pos("venv_agent") < pos("fetch_binaries"),
            "venv_agent expands --ref for fetch_binaries; see Ctx::rev"
        );
    }
}
