//! Moving every agent service onto the build that is on disk: one stop of all
//! of them, one start of the supervisor.
//!
//! The start step runs this after an install and the rollback runs it after
//! putting the previous build back. The whole cycle is handed to systemd as one
//! transient unit, so an installer that dies between the stop and the start (a
//! kill, an out-of-memory kill, a lost session) never leaves the flight
//! services stopped: systemd finishes the cycle without it.

use std::path::Path;

use ados_protocol::host_kind::HostKind;
use ados_protocol::units::AGENT_TARGET;
use ados_term::exec::{self, CmdResult};

/// The supervisor's unit. Its start brings every service of the profile up.
pub const SUPERVISOR_UNIT: &str = "ados-supervisor.service";

/// The logging and telemetry store's unit.
const LOG_STORE_UNIT: &str = "ados-logd.service";

/// The host's service manager, injected so the cycle and the rollback are
/// testable without one.
pub trait Services {
    /// Run `systemctl args...`.
    fn systemctl(&mut self, args: &[&str]) -> CmdResult;
    /// Run `cycle` outside this process and wait for it. The result is the
    /// supervisor start's.
    fn detached(&mut self, cycle: &Cycle) -> CmdResult;
}

/// The running host's systemd.
pub struct HostServices;

impl Services for HostServices {
    fn systemctl(&mut self, args: &[&str]) -> CmdResult {
        exec::run("systemctl", args)
    }

    fn detached(&mut self, cycle: &Cycle) -> CmdResult {
        exec::run(
            "systemd-run",
            &[
                "--wait",
                "--collect",
                "--description=ADOS agent service cycle",
                "/bin/sh",
                "-c",
                &cycle.script(),
            ],
        )
    }
}

/// What this node runs, which decides the unit sets of a cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// The node's profile (underscore form).
    pub profile: String,
    /// The kind of machine.
    pub host: HostKind,
    /// Whether a personal computer was told to run the fleet hotspot.
    pub hotspot: bool,
    /// Whether `logging.store.enabled` asks for the log store.
    pub log_store: bool,
}

impl Placement {
    /// The placement of `profile` on `host`, with the log store as the node's
    /// config sets it.
    pub fn new(profile: &str, host: HostKind, hotspot: bool) -> Self {
        let config = std::fs::read_to_string(crate::env::CONFIG_YAML).ok();
        Placement {
            profile: profile.to_string(),
            host,
            hotspot,
            log_store: crate::steps::systemd::logd_unit_wanted(config.as_deref()),
        }
    }

    /// The placement the node's own files record.
    pub fn recorded() -> Self {
        let conf = std::fs::read_to_string(crate::env::PROFILE_CONF).ok();
        let profile = crate::steps::preflight::resolve_profile(None, conf.as_deref());
        Placement::new(
            &profile,
            ados_protocol::host_kind::read_host_kind(),
            crate::host::stored_hotspot(),
        )
    }
}

/// One service cycle: the stops, then the supervisor's start, then the units
/// kicked without waiting for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    /// The units of each `systemctl stop`, in order.
    pub stops: Vec<Vec<String>>,
    /// The units started with `--no-block` once the supervisor is up.
    pub kicks: Vec<String>,
}

impl Cycle {
    /// The cycle for `placement`.
    ///
    /// Never a `restart`, for two reasons that together kept a ground station's
    /// media server running on a node reinstalled as a drone, holding the ports
    /// the drone's own media server binds:
    /// - the supervisor running until now is the previous profile's, and it
    ///   restarts any unit it supervises the moment that unit dies, so the other
    ///   profile's units can only be stopped for good once it is down;
    /// - a restart propagates to every `PartOf=` unit as a restart of whatever
    ///   is still active, so a unit revived in that window survives it.
    ///
    /// The first stop names the agent target, the supervisor and every unit
    /// `PartOf=` either (their `ConsistsOf`) in one call, so it returns only
    /// once all of them are down. A stop of the target alone returns when the
    /// target's own job ends, with the propagated stops still queued behind
    /// ordering, and the start then cancels them: an upgrade left the MAVLink
    /// router running its old binary. Both parents are asked, because the units
    /// running now may be the previous release's, which hang off the supervisor
    /// instead of the target. `gone` are running units whose files were just
    /// removed, which no parent lists any more. The second stop covers the other
    /// profile's units, a template by its running instances.
    pub fn plan(placement: &Placement, gone: &[String], services: &mut dyn Services) -> Cycle {
        let parts = services.systemctl(&[
            "show",
            "--property=ConsistsOf",
            "--value",
            AGENT_TARGET,
            SUPERVISOR_UNIT,
        ]);
        let mut agent = vec![AGENT_TARGET.to_string(), SUPERVISOR_UNIT.to_string()];
        let gone = gone.iter().map(String::as_str);
        for unit in parts.stdout.split_whitespace().chain(gone) {
            if !agent.iter().any(|u| u == unit) {
                agent.push(unit.to_string());
            }
        }
        let owned = |units: Vec<&'static str>| -> Vec<String> {
            units.into_iter().map(str::to_string).collect()
        };
        let other: Vec<String> = crate::steps::systemd::other_profile_units(
            &placement.profile,
            placement.host,
            placement.hotspot,
        )
        .into_iter()
        .map(stop_name)
        .collect();
        let mut stops = vec![agent];
        if !other.is_empty() {
            stops.push(other);
        }

        // The profile's start set (the unit table's `start_on_install` rows): a
        // unit left inactive before this run needs the explicit start, the
        // health gate waits for the control front, and on a ground station
        // several are `WantedBy=multi-user.target`, which a supervisor start
        // never pulls in. A unit that is not deployed is a no-op, and a start
        // condition keeps one whose binary has not landed inactive.
        let mut kicks = Vec::new();
        if placement.log_store {
            kicks.push(LOG_STORE_UNIT.to_string());
        }
        kicks.extend(owned(crate::steps::systemd::start_units(
            &placement.profile,
            placement.host,
            placement.hotspot,
        )));
        Cycle { stops, kicks }
    }

    /// The shell script systemd runs. It exits with the supervisor start's
    /// result: the target's own start succeeds even when the supervisor fails.
    pub fn script(&self) -> String {
        let quoted = |units: &[String]| {
            units
                .iter()
                .map(|u| format!("'{u}'"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut out = String::new();
        for units in &self.stops {
            out.push_str(&format!("systemctl stop {}\n", quoted(units)));
        }
        out.push_str(&format!(
            "systemctl start '{AGENT_TARGET}' '{SUPERVISOR_UNIT}' || exit 1\n"
        ));
        if !self.kicks.is_empty() {
            out.push_str(&format!(
                "systemctl start --no-block {}\n",
                quoted(&self.kicks)
            ));
        }
        out.push_str("exit 0\n");
        out
    }
}

/// The `systemctl stop` argument that covers a unit: itself, or every running
/// instance of a template, which has no process of its own.
fn stop_name(unit: &str) -> String {
    ados_protocol::units::instances(unit).unwrap_or_else(|| unit.to_string())
}

/// Bring the services up on the installed build for `placement`, stopping the
/// `gone` units with the rest ([`Cycle::plan`]). Returns the supervisor start's
/// result.
pub fn run(placement: &Placement, gone: &[String], services: &mut dyn Services) -> CmdResult {
    let cycle = Cycle::plan(placement, gone, services);
    crate::fault::point();
    let res = services.detached(&cycle);
    crate::fault::point();
    res
}

/// Whether `name` is a systemd unit file the agent ships: `ados-*`, plus the
/// agent target and slice (`ados.*`).
pub fn is_agent_unit(name: &str) -> bool {
    let agent = name.starts_with("ados-") || name.starts_with("ados.");
    let unit = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "service" | "slice" | "target" | "timer"));
    agent && unit
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILES: [&str; 5] = ["drone", "ground_station", "workstation", "compute", "visor"];

    /// A service manager that answers `ConsistsOf` with `parts` and records
    /// what it was asked.
    #[derive(Default)]
    struct Recorder {
        parts: &'static str,
        asked: Vec<Vec<String>>,
    }

    impl Services for Recorder {
        fn systemctl(&mut self, args: &[&str]) -> CmdResult {
            self.asked
                .push(args.iter().map(|a| a.to_string()).collect());
            CmdResult {
                code: Some(0),
                stdout: self.parts.to_string(),
                stderr: String::new(),
                spawned: true,
            }
        }
        fn detached(&mut self, _cycle: &Cycle) -> CmdResult {
            self.systemctl(&["detached"])
        }
    }

    /// These cases pin the appliance lists, the set every shipped board acts
    /// on; the personal lists have their own cases in the unit-list tests.
    fn placement(profile: &str) -> Placement {
        Placement {
            profile: profile.to_string(),
            host: HostKind::Appliance,
            hotspot: false,
            log_store: false,
        }
    }

    fn plan(profile: &str, parts: &'static str) -> Cycle {
        let mut services = Recorder {
            parts,
            ..Recorder::default()
        };
        let cycle = Cycle::plan(&placement(profile), &[], &mut services);
        assert_eq!(
            services.asked,
            [[
                "show",
                "--property=ConsistsOf",
                "--value",
                "ados.target",
                "ados-supervisor.service"
            ]]
        );
        cycle
    }

    /// Regression: a ground station reinstalled as a drone kept its media
    /// server running. The other profile's units are stopped only once the
    /// supervisor is down, and the supervisor is stopped and started, never
    /// restarted.
    #[test]
    fn the_other_profile_is_stopped_while_the_supervisor_is_down() {
        for profile in PROFILES {
            let cycle = plan(profile, "");
            let other: Vec<String> =
                crate::steps::systemd::other_profile_units(profile, HostKind::Appliance, false)
                    .into_iter()
                    .map(stop_name)
                    .collect();
            assert_eq!(cycle.stops[0], [AGENT_TARGET, SUPERVISOR_UNIT], "{profile}");
            assert_eq!(cycle.stops[1], other, "{profile}");
            // Nothing stopped here is started again by the start set.
            assert!(
                other.iter().all(|u| !cycle.kicks.iter().any(|k| k == u)),
                "{profile}"
            );
            let script = cycle.script();
            assert!(!script.contains("restart"), "{profile}: {script}");
            let last_stop = script.rfind("systemctl stop").unwrap();
            assert!(last_stop < script.find("systemctl start").unwrap());
        }
        let stopped = |profile: &str, unit: &str| plan(profile, "").stops[1].contains(&unit.into());
        assert!(stopped("drone", "ados-mediamtx-gs.service"));
        assert!(stopped("ground_station", "ados-video.service"));
        // An access point's instances are stopped by pattern: the template
        // itself never runs.
        assert!(stopped("drone", "ados-hostapd@*.service"));
    }

    /// Regression: an upgrade left the MAVLink router on its old binary. Its
    /// stop was still queued behind ordering when the start cancelled it, so
    /// every member is named in the one stop that waits for all of them.
    #[test]
    fn every_member_unit_is_stopped_by_name_before_the_start() {
        // `show` on two units separates the values with a blank line, and the
        // supervisor is itself part of the target.
        let cycle = plan(
            "drone",
            "ados-supervisor.service ados-mavlink.service\n\nados-video.service\n",
        );
        assert_eq!(
            cycle.stops[0],
            [
                "ados.target",
                "ados-supervisor.service",
                "ados-mavlink.service",
                "ados-video.service"
            ]
        );
    }

    #[test]
    fn the_script_reports_the_supervisor_and_kicks_without_waiting() {
        let cycle = Cycle {
            stops: vec![vec!["ados.target".into(), "ados-a\\x2db.service".into()]],
            kicks: vec!["ados-control.service".into()],
        };
        assert_eq!(
            cycle.script(),
            "systemctl stop 'ados.target' 'ados-a\\x2db.service'\n\
             systemctl start 'ados.target' 'ados-supervisor.service' || exit 1\n\
             systemctl start --no-block 'ados-control.service'\n\
             exit 0\n"
        );
        // systemd expands `$` in a transient unit's command line.
        assert!(!plan("ground_station", "").script().contains('$'));
    }

    #[test]
    fn the_start_set_brings_the_front_back_and_the_store_only_when_wanted() {
        for profile in PROFILES {
            let kicks = plan(profile, "").kicks;
            for unit in ["ados-control.service", "ados-plugin-host.service"] {
                assert!(kicks.iter().any(|k| k == unit), "{profile} lacks {unit}");
            }
            assert!(!kicks
                .iter()
                .any(|k| k == LOG_STORE_UNIT || k == SUPERVISOR_UNIT));
        }
        let wanted = Placement {
            log_store: true,
            ..placement("drone")
        };
        let kicks = Cycle::plan(&wanted, &[], &mut Recorder::default()).kicks;
        assert!(kicks.iter().any(|k| k == LOG_STORE_UNIT));
        let gs = plan("ground_station", "").kicks;
        for unit in [
            "ados-wfb-rx.service",
            "ados-setup-captive.service",
            // Every pairing call reaches this daemon over its socket.
            "ados-mesh-pairing.service",
        ] {
            assert!(gs.iter().any(|k| k == unit), "{unit}");
        }
    }

    #[test]
    fn the_target_and_slice_are_agent_units_and_plugin_state_is_not() {
        for unit in [
            "ados.target",
            "ados.slice",
            "ados-video.service",
            "ados-x.timer",
        ] {
            assert!(is_agent_unit(unit), "{unit}");
        }
        for other in ["ados-notes.txt", "other.service", "ados-video.service.d"] {
            assert!(!is_agent_unit(other), "{other}");
        }
    }
}
