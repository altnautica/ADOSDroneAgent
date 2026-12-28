//! The radio groups a ground station runs, and where each one's uplink is.
//!
//! A group is one radio channel and the adapters tuned to it. How many run is
//! decided by the receive plane (`ados-groundlink`) from the adapters it finds,
//! so it is the only one that knows: it publishes [`RadioGroupsDoc`] as the
//! [`RADIO_GROUPS_FILE`] sidecar once a second and on every change, and every
//! other process on the box reads the groups from there.
//!
//! Each running group has its own two uplink transmitters, and each listens on
//! its own loopback port. [`UplinkPorts`] is the one place that turns "send
//! this to that drone" into ports. A ground station that runs one group has the
//! two ports it always had.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// The sidecar's file name under the run directory.
pub const RADIO_GROUPS_FILE: &str = "radio-groups.json";
/// [`RadioGroupsDoc::v`].
pub const RADIO_GROUPS_VERSION: u8 = 1;
/// The group a drone is on until it is moved, and the one that pairs.
pub const FIRST_GROUP: &str = "g1";
/// The drone's route that takes it to another radio group's channel.
pub const DRONE_MOVE_PATH: &str = "/api/wfb/move";
/// How long after it agreed to go a drone has decided which channel it stays on
/// at the latest.
pub const MOVE_SETTLES_WITHIN: Duration = Duration::from_millis(4500);
/// How long a ground station takes at the latest to answer a request to move a
/// drone to another radio group. The move goes on when the caller leaves.
pub const MOVE_ANSWERED_WITHIN: Duration = Duration::from_secs(50);
/// The loopback port of the first group's control uplink transmitter.
pub const BASE_CONTROL_PORT: u16 = 5810;
/// The most groups that can run.
pub const MAX_GROUPS: usize = 4;
/// Past this the writer has stopped and the figures in the document describe
/// nothing. The groups and their ports stay valid: a stopped receive plane
/// transmits for nobody, whatever port is asked.
pub const RADIO_GROUPS_MAX_AGE: Duration = Duration::from_secs(5);

/// What a group is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GroupState {
    /// Coming up.
    #[default]
    Starting,
    /// Tuned and ready, with no drone on it.
    Idle,
    /// Receiving, and transmitting unless a phone holds the uplink.
    Up,
    /// Not running; `detail` says why. It is retried until it runs.
    Down,
}

/// One adapter of a group.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GroupAdapter {
    /// Its USB path, or its interface name when it has none.
    pub id: String,
    /// `rxtx`, `rx` or `tx`.
    pub role: String,
    pub up: bool,
}

/// One drone of a group.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GroupDrone {
    pub device_id: String,
    /// The rate its video last arrived at; `null` until measured.
    #[serde(default)]
    pub mcs: Option<u8>,
    pub slot: u8,
}

/// One running group.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RadioGroupStatus {
    pub adapters: Vec<GroupAdapter>,
    /// The loopback port of its aux uplink transmitter.
    pub aux_port: u16,
    /// Share of the last second the channel carried this fleet's own frames,
    /// 0-100, estimated from what was received and sent. `null` until measured.
    pub busy_pct: Option<f64>,
    pub channel: u8,
    /// The loopback port of its control uplink transmitter.
    pub control_port: u16,
    pub detail: Option<String>,
    /// The registered drones on it.
    pub drones: Vec<GroupDrone>,
    pub id: String,
    /// Loss after error correction over every drone heard on it, 0-100.
    pub loss_pct: Option<f64>,
    pub state: GroupState,
}

/// Where a move of one drone to another group stands on the ground station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MoveState {
    /// The new group is getting ready to hear the drone.
    #[default]
    Preparing,
    /// Both groups listen for the drone; it may be told to go.
    Ready,
    /// Heard on the new channel after the time it would have gone back by.
    Arrived,
    /// Heard on the old channel again after that time.
    Returned,
}

/// One drone between two groups. Both listen for it and both carry what is
/// sent to it until the move ends.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GroupMove {
    pub device_id: String,
    pub from: String,
    /// When the drone decides whether it stays, in unix milliseconds; `null`
    /// until it was told to go.
    pub settles_at_ms: Option<u64>,
    pub slot: u8,
    pub state: MoveState,
    pub to: String,
}

/// The whole document.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RadioGroupsDoc {
    /// The running groups, in id order; empty before the first adapter was
    /// found.
    pub groups: Vec<RadioGroupStatus>,
    /// Whether drones may change channel to avoid interference. Off while
    /// several groups run: a hop would land on a neighbour group.
    pub hopping: bool,
    pub moves: Vec<GroupMove>,
    pub v: u8,
    /// What an operator should know, in plain words.
    pub warnings: Vec<String>,
}

impl RadioGroupsDoc {
    /// The document last written under `run_dir`, whatever its age.
    pub fn read(run_dir: &Path) -> Option<Self> {
        let body = std::fs::read(run_dir.join(RADIO_GROUPS_FILE)).ok()?;
        serde_json::from_slice(&body)
            .ok()
            .filter(|d: &Self| d.v == RADIO_GROUPS_VERSION)
    }

    /// The document under `run_dir` while its writer is alive.
    pub fn read_fresh(run_dir: &Path, now: SystemTime) -> Option<Self> {
        let written = std::fs::metadata(run_dir.join(RADIO_GROUPS_FILE))
            .ok()?
            .modified()
            .ok()?;
        // A write from just after `now` is as fresh as one from just before.
        let age = now.duration_since(written).unwrap_or_default();
        (age <= RADIO_GROUPS_MAX_AGE).then(|| Self::read(run_dir))?
    }

    /// More than one group runs.
    pub fn several(&self) -> bool {
        self.groups.len() > 1
    }

    pub fn group(&self, id: &str) -> Option<&RadioGroupStatus> {
        self.groups.iter().find(|g| g.id == id)
    }

    /// The channel of the group a registration names (`None` is the first).
    /// `None` when that group does not run.
    pub fn channel_of(&self, group: Option<&str>) -> Option<u8> {
        self.group(group.unwrap_or(FIRST_GROUP)).map(|g| g.channel)
    }
}

/// On a drone: what its radio leaves in the `radio-home` sidecar when it settled
/// on another channel, until the control surface has saved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioHome {
    pub channel: u8,
}

/// Who a frame on the uplink is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressee<'a> {
    /// Every drone: it goes out on every running group.
    Fleet,
    /// The drone that holds this fleet slot.
    Slot(u8),
    /// The drone with this device id.
    Device(&'a str),
}

/// At most one port per group, held without allocating: sticks go out 50 times
/// a second.
#[derive(Debug, Clone, Copy, Default)]
pub struct PortSet {
    ports: [u16; MAX_GROUPS],
    len: usize,
}

impl PortSet {
    pub fn one(port: u16) -> Self {
        let mut set = Self::default();
        set.push(port);
        set
    }

    fn push(&mut self, port: u16) {
        if self.len < MAX_GROUPS && !self.contains(&port) {
            self.ports[self.len] = port;
            self.len += 1;
        }
    }
}

impl Deref for PortSet {
    type Target = [u16];

    fn deref(&self) -> &[u16] {
        &self.ports[..self.len]
    }
}

/// The transmitter a port belongs to.
#[derive(Debug, Clone, Copy)]
enum Plane {
    Control,
    Aux,
}

/// How often a reader looks whether the document changed.
const RECHECK: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
struct Seen {
    doc: Option<RadioGroupsDoc>,
    looked_at: Option<Instant>,
    written: Option<SystemTime>,
}

#[derive(Debug)]
struct Inner {
    /// `None` in the process that decides: [`UplinkPorts::publish`] feeds it.
    file: Option<PathBuf>,
    base_control: u16,
    base_aux: u16,
    seen: Mutex<Seen>,
}

/// Which loopback ports carry a frame to a drone.
///
/// A drone is reached on its group's port; one that is changing group on both
/// groups' ports, since it hears only the channel it is on; one no group knows
/// on every group's, because it may be a drone that was just paired. Before the
/// groups are known there is one: the ports a single group uses.
#[derive(Debug, Clone)]
pub struct UplinkPorts(Arc<Inner>);

impl UplinkPorts {
    fn new(file: Option<PathBuf>, base_control: u16, base_aux: u16) -> Self {
        Self(Arc::new(Inner {
            file,
            base_control,
            base_aux,
            seen: Mutex::default(),
        }))
    }

    /// Reads the groups the receive plane published under `run_dir`. `base_aux`
    /// is the configured aux uplink port.
    pub fn from_run_dir(run_dir: &Path, base_control: u16, base_aux: u16) -> Self {
        Self::new(
            Some(run_dir.join(RADIO_GROUPS_FILE)),
            base_control,
            base_aux,
        )
    }

    /// The receive plane's own, fed by [`publish`](Self::publish).
    pub fn live(base_control: u16, base_aux: u16) -> Self {
        Self::new(None, base_control, base_aux)
    }

    /// Take the groups as they are now.
    pub fn publish(&self, doc: RadioGroupsDoc) {
        self.lock().doc = Some(doc);
    }

    /// The groups as last published.
    pub fn groups(&self) -> RadioGroupsDoc {
        self.current().doc.clone().unwrap_or_default()
    }

    /// The control uplink ports that reach `to`.
    pub fn control(&self, to: Addressee<'_>) -> PortSet {
        self.ports(to, Plane::Control)
    }

    /// The aux uplink ports that reach `to`.
    pub fn aux(&self, to: Addressee<'_>) -> PortSet {
        self.ports(to, Plane::Aux)
    }

    fn lock(&self) -> MutexGuard<'_, Seen> {
        self.0.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> MutexGuard<'_, Seen> {
        let mut seen = self.lock();
        if let Some(path) = &self.0.file {
            let now = Instant::now();
            if seen
                .looked_at
                .is_none_or(|at| now.duration_since(at) >= RECHECK)
            {
                seen.looked_at = Some(now);
                let written = std::fs::metadata(path).and_then(|m| m.modified()).ok();
                if written.is_some() && written != seen.written {
                    // A document that does not read keeps the last good one.
                    if let Some(doc) = path.parent().and_then(RadioGroupsDoc::read) {
                        seen.written = written;
                        seen.doc = Some(doc);
                    }
                }
            }
        }
        seen
    }

    fn ports(&self, to: Addressee<'_>, plane: Plane) -> PortSet {
        let port = |g: &RadioGroupStatus| match plane {
            Plane::Control => g.control_port,
            Plane::Aux => g.aux_port,
        };
        let seen = self.current();
        let Some(doc) = seen.doc.as_ref().filter(|d| !d.groups.is_empty()) else {
            return PortSet::one(match plane {
                Plane::Control => self.0.base_control,
                Plane::Aux => self.0.base_aux,
            });
        };
        let is_addressee = |slot: u8, device_id: &str| match to {
            Addressee::Fleet => true,
            Addressee::Slot(s) => s == slot,
            Addressee::Device(d) => d == device_id,
        };
        let mut set = PortSet::default();
        if to != Addressee::Fleet {
            for g in &doc.groups {
                let here = g.drones.iter().any(|d| is_addressee(d.slot, &d.device_id));
                let moving = doc.moves.iter().any(|m| {
                    (m.from == g.id || m.to == g.id) && is_addressee(m.slot, &m.device_id)
                });
                if here || moving {
                    set.push(port(g));
                }
            }
        }
        if set.is_empty() {
            for g in &doc.groups {
                set.push(port(g));
            }
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(n: u16, slots: &[u8]) -> RadioGroupStatus {
        RadioGroupStatus {
            id: format!("g{n}"),
            channel: 149,
            control_port: 7000 + n,
            aux_port: 8000 + n,
            drones: slots
                .iter()
                .map(|&slot| GroupDrone {
                    slot,
                    device_id: format!("drone-{slot:04}"),
                    mcs: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn doc(groups: Vec<RadioGroupStatus>) -> RadioGroupsDoc {
        RadioGroupsDoc {
            groups,
            v: RADIO_GROUPS_VERSION,
            ..Default::default()
        }
    }

    #[test]
    fn a_drone_is_reached_on_its_group_and_the_fleet_on_every_one() {
        let ports = UplinkPorts::live(5810, 5602);
        assert_eq!(&*ports.aux(Addressee::Slot(2)), [5602]);
        assert_eq!(&*ports.control(Addressee::Fleet), [5810]);

        ports.publish(doc(vec![group(1, &[1]), group(2, &[2])]));
        assert_eq!(&*ports.aux(Addressee::Slot(2)), [8002]);
        assert_eq!(&*ports.control(Addressee::Device("drone-0001")), [7001]);
        assert_eq!(&*ports.aux(Addressee::Fleet), [8001, 8002]);
        assert_eq!(
            &*ports.aux(Addressee::Slot(9)),
            [8001, 8002],
            "a drone no group knows may be on any"
        );
    }

    #[test]
    fn a_drone_between_two_groups_is_reached_on_both() {
        let ports = UplinkPorts::live(5810, 5602);
        let mut d = doc(vec![group(1, &[1]), group(2, &[2]), group(3, &[])]);
        d.moves.push(GroupMove {
            slot: 1,
            device_id: "drone-0001".into(),
            from: "g1".into(),
            to: "g3".into(),
            ..Default::default()
        });
        ports.publish(d);
        assert_eq!(&*ports.aux(Addressee::Slot(1)), [8001, 8003]);
        assert_eq!(&*ports.aux(Addressee::Slot(2)), [8002]);
    }

    #[test]
    fn a_reader_follows_the_published_file_and_keeps_the_last_good_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RADIO_GROUPS_FILE);
        let ports = UplinkPorts::from_run_dir(dir.path(), 5810, 5602);
        assert_eq!(&*ports.aux(Addressee::Fleet), [5602]);
        let look_again = || ports.lock().looked_at = None;

        let body = serde_json::to_vec(&doc(vec![group(1, &[1]), group(2, &[2])])).unwrap();
        std::fs::write(&path, body).unwrap();
        look_again();
        assert_eq!(&*ports.aux(Addressee::Slot(2)), [8002]);

        std::fs::write(&path, b"{").unwrap();
        let later = SystemTime::now() + Duration::from_secs(1);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        look_again();
        assert_eq!(&*ports.aux(Addressee::Slot(2)), [8002]);
    }

    #[test]
    fn a_stopped_writer_leaves_no_fresh_document() {
        let dir = tempfile::tempdir().unwrap();
        let body = serde_json::to_vec(&doc(vec![group(1, &[])])).unwrap();
        std::fs::write(dir.path().join(RADIO_GROUPS_FILE), body).unwrap();
        let now = SystemTime::now();
        assert!(RadioGroupsDoc::read_fresh(dir.path(), now).is_some());
        let later = now + RADIO_GROUPS_MAX_AGE + Duration::from_secs(2);
        assert!(RadioGroupsDoc::read_fresh(dir.path(), later).is_none());
        assert_eq!(
            RadioGroupsDoc::read(dir.path()).unwrap().channel_of(None),
            Some(149)
        );
    }
}
