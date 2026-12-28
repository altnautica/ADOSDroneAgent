//! An upgrade killed at every point.
//!
//! The rig is a node in a temp directory: three binaries, their units, the
//! config files and the agent package, plus a service manager that remembers
//! which build each unit was started from. The upgrade runs the installer's own
//! placement, unit deploy, service cycle and transaction code over it.
//! Whatever kills it, the services keep running, and the next run ends on one
//! whole build.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use ados_protocol::host_kind::HostKind;
use ados_protocol::units::AGENT_TARGET;
use ados_term::exec::CmdResult;

use super::restart::part_of;
use super::*;
use crate::cycle::Cycle;
use crate::fault::{kill_after, point};
use crate::steps::fetch_binaries::{dl_sibling, place_binary};
use crate::steps::systemd::deploy_units_in;

const OLD: &str = "old build";
const NEW: &str = "new build";

/// The services both builds run.
const SERVICES: [&str; 3] = ["ados-supervisor", "ados-mavlink", "ados-video"];
/// A service only the new build ships.
const ADDED: &str = "ados-pilot";

struct Rig {
    root: tempfile::TempDir,
    /// The build each running unit was started from.
    running: RefCell<BTreeMap<String, String>>,
    /// Whether the supervisor refuses to start.
    broken: Cell<bool>,
}

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

impl Rig {
    /// A node running the old build, whose units hang off the supervisor.
    fn new() -> Rig {
        let rig = Rig {
            root: tempfile::tempdir().unwrap(),
            running: RefCell::default(),
            broken: Cell::default(),
        };
        for name in SERVICES {
            write(&rig.bin(name), OLD);
            write(
                &rig.etc().join(format!("{name}.service")),
                &rig.unit(name, SUPERVISOR_UNIT),
            );
            write(
                &rig.shipped().join(format!("{name}.service")),
                &rig.unit(name, AGENT_TARGET),
            );
        }
        write(
            &rig.shipped().join(format!("{ADDED}.service")),
            &rig.unit(ADDED, AGENT_TARGET),
        );
        write(&rig.shipped().join(AGENT_TARGET), "[Unit]\n");
        write(&rig.config(), "build: old\n");
        write(&rig.profile_conf(), "profile: drone\n");
        write(&rig.package(), OLD);
        write(&rig.wheel(), OLD);
        rig.services().start_all();
        rig
    }

    fn unit(&self, name: &str, parent: &str) -> String {
        format!(
            "[Unit]\nPartOf={parent}\n[Service]\nExecStart={}\n",
            self.bin(name).display()
        )
    }
    fn bin(&self, name: &str) -> PathBuf {
        self.root.path().join("bin").join(name)
    }
    fn etc(&self) -> PathBuf {
        self.root.path().join("etc")
    }
    fn shipped(&self) -> PathBuf {
        self.root.path().join("shipped")
    }
    fn config(&self) -> PathBuf {
        self.root.path().join("node/config.yaml")
    }
    fn profile_conf(&self) -> PathBuf {
        self.root.path().join("node/profile.conf")
    }
    /// Stands in for the installed agent package.
    fn package(&self) -> PathBuf {
        self.root.path().join("venv/package")
    }
    fn wheel(&self) -> PathBuf {
        self.root
            .path()
            .join("rollback/ados_drone_agent-1.0.0-py3-none-any.whl")
    }

    fn services(&self) -> FakeSystemd<'_> {
        FakeSystemd { rig: self }
    }

    /// The transaction a fresh installer process starts with.
    fn transaction(&self) -> Transaction {
        Transaction::at(self.root.path().join("rollback"))
    }

    fn roll_back(&self, tx: &mut Transaction) -> RollbackReport {
        roll_back_on(
            tx,
            &mut Node {
                unit_dirs: vec![self.etc()],
                venv_dir: self.root.path().join("venv"),
                services: &mut self.services(),
                reinstall_wheel: &mut |wheel: &Path| {
                    write(&self.package(), "half an install");
                    point();
                    std::fs::copy(wheel, self.package()).map_err(|e| e.to_string())?;
                    Ok(())
                },
                placement: &drone,
                flush: &mut || {},
            },
        )
    }

    /// The start of every run: finish what the last one left.
    fn recover(&self) -> Transaction {
        let mut tx = self.transaction();
        if tx.load().unwrap() {
            let report = self.roll_back(&mut tx);
            assert!(report.complete(), "{report:?}");
        }
        tx
    }

    /// One whole upgrade, in the order the step chain runs it. `healthy` is
    /// the health gate's answer.
    fn upgrade(&self, healthy: bool) {
        let mut tx = self.recover();
        point();
        tx.open(
            Some("1.0.0".into()),
            &[&self.config(), &self.profile_conf()],
        )
        .unwrap();

        tx.record_wheel(&self.wheel()).unwrap();
        write(&self.package(), "half an install");
        point();
        write(&self.package(), NEW);
        write(&self.wheel(), NEW);
        write(&self.config(), "build: new\n");
        point();
        write(&self.profile_conf(), "profile: drone\nbuild: new\n");

        for name in SERVICES.iter().copied().chain([ADDED]) {
            let dest = self.bin(name);
            let staged = dl_sibling(&dest);
            write(&staged, NEW);
            place_binary(&mut tx, &staged, &dest).unwrap();
        }

        tx.record_units(&self.shipped(), &self.etc()).unwrap();
        deploy_units_in(&self.shipped(), &self.etc()).unwrap();
        self.services().systemctl(&["daemon-reload"]);

        tx.restarting().unwrap();
        assert!(cycle::run(&drone(), &[], &mut self.services()).success());
        if healthy {
            tx.close(&mut || {}).unwrap();
        } else {
            let report = self.roll_back(&mut tx);
            assert!(report.complete(), "{report:?}");
        }
    }

    /// Everything on the node and running on it, by name. Paths are given
    /// without the rig's root, so two rigs compare.
    fn state(&self) -> BTreeMap<String, String> {
        let root = self.root.path().display().to_string();
        let read = |path: &Path| read(path).replace(&root, "");
        let mut out = BTreeMap::new();
        for name in SERVICES.iter().copied().chain([ADDED]) {
            out.insert(format!("bin/{name}"), read(&self.bin(name)));
        }
        for entry in std::fs::read_dir(self.etc()).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            out.insert(format!("etc/{name}"), read(&entry.path()));
        }
        out.insert("package".into(), read(&self.package()));
        out.insert("wheel".into(), read(&self.wheel()));
        out.insert("config".into(), read(&self.config()));
        out.insert("profile".into(), read(&self.profile_conf()));
        for (unit, build) in self.running.borrow().iter() {
            out.insert(format!("running/{unit}"), build.clone());
        }
        out
    }

    fn assert_flying(&self, when: &str) {
        let running = self.running.borrow();
        for name in SERVICES {
            assert!(
                running.contains_key(&format!("{name}.service")),
                "{name} is stopped after {when}"
            );
        }
    }

    fn assert_settled(&self, when: &str) {
        assert!(
            !self.transaction().load().unwrap(),
            "the transaction is still open after {when}"
        );
    }
}

fn drone() -> Placement {
    Placement {
        profile: "drone".into(),
        host: HostKind::Appliance,
        hotspot: false,
        log_store: false,
    }
}

/// A service manager over the rig's unit files: starting the supervisor starts
/// every service, each from the binary on disk at that moment.
struct FakeSystemd<'a> {
    rig: &'a Rig,
}

impl FakeSystemd<'_> {
    fn start_all(&self) {
        let mut running = self.rig.running.borrow_mut();
        for (name, _) in read_units(&[self.rig.etc()]) {
            if let Some(service) = name.strip_suffix(".service") {
                running
                    .entry(name.clone())
                    .or_insert_with(|| read(&self.rig.bin(service)));
            }
        }
    }

    fn answer(ok: bool, stdout: String) -> CmdResult {
        CmdResult {
            code: Some(i32::from(!ok)),
            stdout,
            stderr: String::new(),
            spawned: true,
        }
    }
}

impl Services for FakeSystemd<'_> {
    fn systemctl(&mut self, args: &[&str]) -> CmdResult {
        let running = |unit: &str| self.rig.running.borrow().contains_key(unit);
        match args {
            ["show", "--property=ConsistsOf", "--value", parents @ ..] => {
                let units = read_units(&[self.rig.etc()]);
                let parts: Vec<String> = parents
                    .iter()
                    .map(|parent| part_of(parent, &units).join(" "))
                    .collect();
                Self::answer(true, parts.join("\n\n"))
            }
            ["is-active", "--quiet", unit] => Self::answer(running(unit), String::new()),
            ["is-enabled", "--quiet", unit] => {
                Self::answer(self.rig.etc().join(unit).is_file(), String::new())
            }
            ["restart", "--no-block", unit] => {
                self.rig.running.borrow_mut().remove(*unit);
                self.start_all();
                Self::answer(true, String::new())
            }
            ["daemon-reload"] => Self::answer(true, String::new()),
            other => panic!("unexpected systemctl {other:?}"),
        }
    }

    /// systemd owns the cycle, so a kill lands before it or after it.
    fn detached(&mut self, cycle: &Cycle) -> CmdResult {
        for unit in cycle.stops.iter().flatten() {
            self.rig.running.borrow_mut().remove(unit);
        }
        // The real cycle names every member, so nothing keeps an old process.
        assert!(
            self.rig.running.borrow().is_empty(),
            "{:?} was not stopped",
            self.rig.running.borrow()
        );
        if self.rig.broken.get() {
            return Self::answer(false, String::new());
        }
        self.start_all();
        Self::answer(true, String::new())
    }
}

/// The node before the upgrade and after a whole one.
fn both_builds() -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let rig = Rig::new();
    let old = rig.state();
    rig.upgrade(true);
    let new = rig.state();
    assert_ne!(old, new);
    assert_eq!(new["running/ados-mavlink.service"], NEW);
    assert_eq!(new["running/ados-pilot.service"], NEW);
    (old, new)
}

/// Every rig an upgrade can leave when it is killed at one point, with a name
/// for the point.
fn killed_upgrades() -> impl Iterator<Item = (Rig, String)> {
    (0..).map_while(|points| {
        let rig = Rig::new();
        let finished = kill_after(points, || rig.upgrade(true)).is_some();
        (!finished).then(|| (rig, format!("a kill at point {points}")))
    })
}

#[test]
fn a_run_killed_anywhere_is_whole_again_after_the_next_one() {
    let (old, new) = both_builds();
    let mut kills = 0;
    for (rig, when) in killed_upgrades() {
        kills += 1;
        rig.assert_flying(&when);

        // The next run rolls back first. If it gets no further (no network,
        // no such release), the node is on the old build.
        let tx = rig.recover();
        assert!(!tx.is_open(), "{when}");
        rig.assert_settled(&when);
        let state = rig.state();
        assert!(
            state == old || state == new,
            "{when}: neither build is whole: {state:#?}"
        );

        // If it goes on, the node is on the new one, and the old build is
        // still there to go back to.
        rig.upgrade(true);
        rig.assert_settled(&when);
        assert_eq!(rig.state(), new, "{when}");
    }
    assert!(kills > 30, "only {kills} points were killed at");
}

#[test]
fn a_recovery_killed_anywhere_is_finished_by_the_next_run() {
    let (old, _) = both_builds();
    // Killed as late as an upgrade can be: everything is replaced and the
    // services run the new build.
    let last = killed_upgrades().count() - 3;
    let mut kills = 0;
    for points in 0.. {
        let rig = Rig::new();
        assert!(kill_after(last, || rig.upgrade(true)).is_none());
        assert_eq!(rig.running.borrow()["ados-video.service"], NEW);
        let finished = kill_after(points, || rig.recover()).is_some();
        let when = format!("a recovery killed at point {points}");
        rig.assert_flying(&when);
        rig.recover();
        rig.assert_settled(&when);
        assert_eq!(rig.state(), old, "{when}");
        if finished {
            break;
        }
        kills += 1;
    }
    assert!(kills > 10, "only {kills} points were killed at");
}

#[test]
fn an_upgrade_that_fails_its_health_gate_returns_to_the_old_build() {
    let rig = Rig::new();
    let old = rig.state();
    rig.upgrade(false);
    assert_eq!(rig.state(), old);
    rig.assert_settled("a failed upgrade");
}

/// The files are all back, but the services are down: the next run has nothing
/// left to restore and still has to start them.
#[test]
fn a_rollback_whose_restart_failed_starts_the_services_next_time() {
    let rig = Rig::new();
    let old = rig.state();
    let last = killed_upgrades().count() - 3;
    assert!(kill_after(last, || rig.upgrade(true)).is_none());

    rig.broken.set(true);
    let mut tx = rig.transaction();
    assert!(tx.load().unwrap());
    let report = rig.roll_back(&mut tx);
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.restart_failed, [SUPERVISOR_UNIT]);
    assert!(rig.running.borrow().is_empty());
    assert!(tx.is_open());

    rig.broken.set(false);
    rig.recover();
    rig.assert_settled("the second try");
    assert_eq!(rig.state(), old);
}

#[test]
fn what_cannot_be_restored_stays_open_and_the_next_upgrade_settles_it() {
    let (_, new) = both_builds();
    let rig = Rig::new();
    let last = killed_upgrades().count() - 3;
    assert!(kill_after(last, || rig.upgrade(true)).is_none());
    std::fs::remove_file(prev_sibling(&rig.bin("ados-video"))).unwrap();

    let mut tx = rig.transaction();
    assert!(tx.load().unwrap());
    let report = rig.roll_back(&mut tx);
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(report.summary().contains("ados-video"));
    rig.assert_flying("a partial rollback");
    let journal = tx.journal().unwrap();
    assert_eq!(
        journal.replaced.iter().collect::<Vec<_>>(),
        [&rig.bin("ados-video")]
    );
    assert!(journal.units.is_none() && journal.files.is_empty());

    // The run goes on from there and lands whole.
    tx.open(None, &[&rig.config()]).unwrap();
    assert!(tx.holds(&rig.bin("ados-video")));
    tx.close(&mut || {}).unwrap();
    rig.upgrade(true);
    assert_eq!(rig.state(), new);
}
