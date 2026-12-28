//! RTL8812EU adapter selection and monitor-mode setup.
//!
//! Scans network interfaces, identifies RTL injection radios by USB VID/PID
//! or driver name, denies AIC8800 and brcmfmac management-wifi adapters, and
//! validates monitor mode with a 4× retry. The single adapter classifier: the
//! Python agent reads its results over the adapter sidecar.
//!
//! All OS calls (iw, nmcli, ip) are Linux-only. On non-Linux hosts this
//! module compiles but `detect_all` always returns no adapters.
//!
//! Grouped into focused sub-modules — `detect` (interface discovery +
//! classification), `probe` (the sysfs and `iw` reads behind it), `select` (candidate ranking + monitor-mode verification of
//! every adapter), `roles` (per-adapter role assignment), `groups` (which radio
//! groups run and the adapters of each), `monitor`
//! (monitor-mode set / verify / restore), `reg` (regulatory domain set /
//! verify / reconcile + channel gating), and `txpower` (TX-power ramp +
//! muted-readback policy) — and re-exported here so callers use one
//! `ados_radio::adapter::*` contract. The shared subprocess runners + the
//! control-interface guard live in this barrel because every sub-module relies
//! on them.

#[cfg(feature = "bench-adapters")]
mod bench;
mod detect;
mod groups;
mod info;
mod monitor;
#[cfg(any(target_os = "linux", test))]
mod probe;
mod reg;
mod roles;
mod select;
mod txpower;

pub use detect::{detect_wfb_adapters, present_wfb_ifaces, usb_speed_degraded, WifiAdapterInfo};
pub use groups::{adapter_key, GroupAdapters, GroupPlanner};
pub use info::{parse_iface_channel, parse_iface_info, read_iface_info, IfaceInfo};
pub use monitor::{
    get_interface_mode, restore_monitor_if_needed, set_managed_mode, set_monitor_mode_verified,
};
pub use reg::{
    assert_reg_ready, dfs_channels, enabled_channels, global_channel_sets, read_reg_status,
    reconcile_reg_domain, set_reg_domain, ReassertOutcome, RegError, RegStatus,
};
pub use roles::{resolve_roles, tx_adapter, AdapterPlan, ResolvedAdapter};
pub use select::{detect_all, DetectedAdapter, DetectionOutcome};
#[cfg(all(test, unix))]
pub(crate) use txpower::ScriptedTxPower;
pub use txpower::{
    apply_tx_power_with, parse_iface_txpower, read_tx_power, set_tx_power_modal, tx_power_ramp,
    IwTxPower, TxPowerIo, MUTED_TX_POWER_DBM,
};

/// Parse the iface carrying the kernel default route out of `ip route` output.
/// Returns the first `dev <iface>` on a `default ...` line, or `None`.
pub(super) fn parse_default_route_iface(text: &str) -> Option<String> {
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.first() == Some(&"default") {
            if let Some(idx) = parts.iter().position(|p| *p == "dev") {
                if let Some(iface) = parts.get(idx + 1) {
                    return Some((*iface).to_string());
                }
            }
        }
    }
    None
}

/// Return the interface carrying the kernel default route, or `None`.
///
/// This is the operator's control path (the iface their SSH / Mission Control
/// session arrives over). The radio adapter selection and monitor-mode setup
/// must never touch it: bringing it down or flipping it to monitor mode would
/// sever the only management link with no fallback and strand the box. Best
/// effort — a missing default route (isolated rig) returns `None`.
pub(super) async fn control_interface() -> Option<String> {
    match run_cmd_output("ip", &["-4", "route", "show", "default"]).await {
        Ok(out) => parse_default_route_iface(&out),
        Err(()) => None,
    }
}

/// Ceiling on every adapter subprocess (`iw`, `ip`, `nmcli`). A driver wedged
/// mid-retune or an unresponsive NetworkManager must cost one failed call, never
/// a bring-up, heartbeat or hop loop parked forever.
pub(crate) const ADAPTER_CMD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) async fn run_cmd(cmd: &str, args: &[&str]) -> Result<(), ()> {
    if run_bounded(cmd, args).await?.success() {
        Ok(())
    } else {
        Err(())
    }
}

pub(super) async fn run_cmd_output(cmd: &str, args: &[&str]) -> Result<String, ()> {
    match run_bounded(cmd, args).await? {
        ados_proc::RunOutcome::Exited { stdout, .. } => Ok(stdout),
        _ => Err(()),
    }
}

/// `cmd args` under [`ADAPTER_CMD_TIMEOUT`]; the runner kills a wedged tool at
/// the deadline. `Err` when it could not be run or did not exit in time.
async fn run_bounded(cmd: &str, args: &[&str]) -> Result<ados_proc::RunOutcome, ()> {
    match ados_proc::run::run(cmd, args, &[], ADAPTER_CMD_TIMEOUT).await {
        out @ ados_proc::RunOutcome::Exited { .. } => Ok(out),
        ados_proc::RunOutcome::TimedOut => {
            tracing::warn!(cmd, ?args, "adapter_cmd_timeout");
            Err(())
        }
        ados_proc::RunOutcome::SpawnFailed(_) | ados_proc::RunOutcome::WaitFailed(_) => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_route_extracts_dev_iface() {
        let line = "default via 192.168.1.1 dev end1 proto dhcp metric 100";
        assert_eq!(parse_default_route_iface(line).as_deref(), Some("end1"));
        // A `dev`-first ordering (no `via`) still resolves.
        assert_eq!(
            parse_default_route_iface("default dev wwan0 scope link").as_deref(),
            Some("wwan0")
        );
    }

    #[test]
    fn parse_default_route_no_default_is_none() {
        // No default-route line in the output → None.
        assert!(parse_default_route_iface("10.0.0.0/24 dev eth0 scope link").is_none());
        assert!(parse_default_route_iface("").is_none());
    }
}
