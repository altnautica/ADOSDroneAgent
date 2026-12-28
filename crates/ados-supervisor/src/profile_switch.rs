//! `ados-supervisor switch-profile`: bring the node's units onto the profile its
//! config now names, the runtime half of a profile change.
//!
//! A profile change through the setup API persists `agent.profile`, then runs
//! this as a transient unit (`systemd-run`): the sequence stops the whole
//! agent, so it has to run outside the agent's own services, and outside the
//! API's sandbox to write the unit links. It does what an install of that
//! profile does to the units, in the same order:
//!
//! 1. stop `ados.target`, and with it every unit of the agent. While the
//!    previous profile's supervisor runs it restarts any unit it supervises the
//!    moment that unit dies, so nothing below can stick before it is down;
//! 2. stop and disable the other profile's units;
//! 3. enable the profile's own units;
//! 4. start the supervisor (a start, never a restart: a restart would carry
//!    every still-active unit into the new profile);
//! 5. kick the profile's start set with `--no-block`.
//!
//! Before any of that it points `profile.conf` at the profile, as an install
//! does: a later bare `--upgrade` takes its profile from that file, and a stale
//! one would reinstall the node as the profile it just left.
//!
//! Every list comes from the unit table (`ados_protocol::units`), the same lists
//! the installer acts on.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use ados_protocol::units;

use crate::config::AgentConfig;

/// The supervisor's unit.
const SUPERVISOR: &str = "ados-supervisor.service";
/// Where the unit files are deployed.
const SYSTEMD_DIR: &str = "/etc/systemd/system";
/// Lets the API's reply to the request that dispatched the switch flush before
/// the agent (and so the API) goes down.
const REPLY_GRACE: Duration = Duration::from_secs(1);

/// Run the switch for `profile` (underscore form) through an injected
/// `systemctl` runner. `deployed` answers whether a unit file is present: a
/// unit this node does not ship is not enabled. `hotspot` is whether a personal
/// computer was asked to host one. Returns whether the supervisor started.
pub fn switch_units(
    profile: &str,
    host: units::HostKind,
    hotspot: bool,
    deployed: &dyn Fn(&str) -> bool,
    systemctl: &mut dyn FnMut(&[&str]) -> bool,
) -> bool {
    systemctl(&["stop", units::AGENT_TARGET]);
    for unit in units::other_profile_units(profile, host, hotspot) {
        // A template runs as its instances and has no enable link.
        if let Some(instances) = units::instances(unit) {
            systemctl(&["stop", &instances]);
            continue;
        }
        systemctl(&["stop", unit]);
        systemctl(&["disable", unit]);
    }
    for unit in units::profile_enable_units(profile, host, hotspot) {
        if deployed(unit) {
            systemctl(&["enable", unit]);
        }
    }
    // This pulls the target back in with it.
    let started = systemctl(&["start", SUPERVISOR]);
    for unit in units::start_units(profile, host, hotspot) {
        systemctl(&["start", "--no-block", unit]);
    }
    started
}

/// `profile.conf` with its `profile:` line naming `profile`, every other line
/// (the install channel, a pinned version) kept. `None` when it already does.
pub fn profile_conf_with(body: &str, profile: &str) -> Option<String> {
    let line = format!("profile: {profile}");
    let mut found = false;
    let mut out: Vec<String> = Vec::new();
    for l in body.lines() {
        if l.trim_start().starts_with("profile:") || l.trim_start().starts_with("profile=") {
            if found {
                continue;
            }
            found = true;
            if l.trim() == line {
                out.push(l.to_string());
            } else {
                out.push(line.clone());
            }
        } else {
            out.push(l.to_string());
        }
    }
    if !found {
        out.insert(0, line);
    }
    let mut joined = out.join("\n");
    joined.push('\n');
    (joined != body).then_some(joined)
}

/// Point the node's `profile.conf` at `profile`, atomically.
fn persist_profile_conf(profile: &str) {
    let path = ados_config::profile_conf_path();
    let body = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(updated) = profile_conf_with(&body, profile) else {
        return;
    };
    if let Err(e) = ados_protocol::sidecar::write_durable(&path, updated.as_bytes()) {
        eprintln!(
            "ados-supervisor switch-profile: writing {} failed: {e}",
            path.display()
        );
    }
}

/// Wait out the reply grace, then resolve the profile. The profile is read
/// after the wait, not before: a config write that lands while the reply
/// flushes is the one the switch has to follow.
fn profile_after_grace(wait: impl FnOnce(), resolve: impl FnOnce() -> String) -> String {
    wait();
    resolve()
}

/// Ceiling for one `systemctl` call. Stopping the target waits out every unit's
/// own stop timeout, so this sits well above systemd's 90 s default.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(300);

/// The `switch-profile` entry: resolve the profile exactly as the supervisor
/// will at its start, then run the switch against the host's systemd.
pub fn run() -> ExitCode {
    let profile = profile_after_grace(
        || std::thread::sleep(REPLY_GRACE),
        || AgentConfig::load_quiet().profile_gate(),
    );
    eprintln!("ados-supervisor switch-profile: switching units to {profile}");
    persist_profile_conf(&profile);
    let deployed = |unit: &str| Path::new(SYSTEMD_DIR).join(unit).exists();
    let mut systemctl = |args: &[&str]| {
        let out = ados_proc::Cmd::new("systemctl")
            .args(args)
            .run_blocking(SYSTEMCTL_TIMEOUT);
        if !out.success() {
            eprintln!(
                "ados-supervisor switch-profile: systemctl {} failed ({out:?})",
                args.join(" ")
            );
        }
        out.success()
    };
    let host = units::read_host_kind();
    let hotspot = ados_protocol::host_kind::hotspot_allowed();
    if switch_units(&profile, host, hotspot, &deployed, &mut systemctl) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILES: [&str; 5] = ["drone", "ground_station", "workstation", "compute", "visor"];

    /// These tests pin the appliance lists, which are what every shipped board
    /// runs; the personal lists have their own cases in the installer's unit
    /// list tests.
    const HOST: units::HostKind = units::HostKind::Appliance;

    fn calls_for(profile: &str) -> Vec<String> {
        let mut calls = Vec::new();
        assert!(switch_units(profile, HOST, false, &|_| true, &mut |args| {
            calls.push(args.join(" "));
            true
        }));
        calls
    }

    /// Regression: a runtime profile change only restarted the supervisor, so
    /// the previous profile's units stayed enabled, and any still running were
    /// carried over by the restart (a ground station switched to a drone kept
    /// its media server on the ports the drone's binds).
    #[test]
    fn the_switch_matches_an_install_of_the_profile() {
        for profile in PROFILES {
            let calls = calls_for(profile);
            let pos = |c: &str| calls.iter().position(|x| x == c);
            let stop_all = pos("stop ados.target").unwrap();
            let start_sup = pos("start ados-supervisor.service").unwrap();
            assert_eq!(stop_all, 0, "{profile}");
            assert!(calls.iter().all(|c| !c.starts_with("restart")), "{profile}");
            for unit in units::other_profile_units(profile, HOST, false) {
                if let Some(instances) = units::instances(unit) {
                    let stop = pos(&format!("stop {instances}")).unwrap();
                    assert!(stop_all < stop && stop < start_sup, "{unit}");
                    assert_eq!(pos(&format!("disable {unit}")), None, "{unit}");
                    continue;
                }
                let stop = pos(&format!("stop {unit}")).unwrap();
                let disable = pos(&format!("disable {unit}")).unwrap();
                assert!(
                    stop_all < stop && stop < disable && disable < start_sup,
                    "{unit}"
                );
            }
            for unit in units::profile_enable_units(profile, HOST, false) {
                assert!(
                    pos(&format!("enable {unit}")).unwrap() < start_sup,
                    "{unit}"
                );
            }
            for unit in units::start_units(profile, HOST, false) {
                assert!(
                    pos(&format!("start --no-block {unit}")).unwrap() > start_sup,
                    "{unit}"
                );
            }
        }
        let drone = calls_for("drone");
        assert!(drone.contains(&"disable ados-mediamtx-gs.service".to_string()));
        assert!(drone.contains(&"stop ados-hostapd@*.service".to_string()));
        let gs = calls_for("ground_station");
        assert!(gs.contains(&"disable ados-video.service".to_string()));
        assert!(gs.contains(&"enable ados-mesh-pairing.service".to_string()));
        // A unit the supervisor manages has no enable link to create.
        assert!(!gs.contains(&"enable ados-mediamtx-gs.service".to_string()));
    }

    #[test]
    fn an_undeployed_unit_is_not_enabled_and_a_failed_start_is_reported() {
        let mut calls = Vec::new();
        let started = switch_units(
            "ground_station",
            HOST,
            false,
            &|u| u != "ados-kiosk.service",
            &mut |args| {
                calls.push(args.join(" "));
                args != ["start", SUPERVISOR]
            },
        );
        assert!(!started);
        assert!(!calls.contains(&"enable ados-kiosk.service".to_string()));
        assert!(calls.contains(&"enable ados-mesh-pairing.service".to_string()));
    }

    /// A switch left `profile.conf` naming the old profile, which a later bare
    /// `--upgrade` would have reinstalled the node as.
    #[test]
    fn profile_conf_names_the_new_profile_and_keeps_the_rest() {
        let body = "profile: ground_station\nchannel: edge\nversion: 0.108.2\n";
        assert_eq!(
            profile_conf_with(body, "drone").as_deref(),
            Some("profile: drone\nchannel: edge\nversion: 0.108.2\n")
        );
        assert_eq!(
            profile_conf_with("profile: drone\nchannel: edge\n", "drone"),
            None
        );
        // The legacy `key=value` line is replaced; an absent file gains one.
        assert_eq!(
            profile_conf_with("profile=drone\n", "visor").as_deref(),
            Some("profile: visor\n")
        );
        assert_eq!(
            profile_conf_with("", "drone").as_deref(),
            Some("profile: drone\n")
        );
    }

    /// The profile was read before the reply grace, so a config write landing
    /// while the reply flushed was missed.
    #[test]
    fn the_profile_is_read_after_the_grace() {
        let order = std::cell::RefCell::new(Vec::new());
        let profile = profile_after_grace(
            || order.borrow_mut().push("wait"),
            || {
                order.borrow_mut().push("resolve");
                "drone".to_string()
            },
        );
        assert_eq!(profile, "drone");
        assert_eq!(*order.borrow(), ["wait", "resolve"]);
    }
}
