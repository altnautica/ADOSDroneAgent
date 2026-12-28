//! What the board holds: the groups, the registry, the moves and the drones that
//! are looked for.

use super::*;

/// One running group.
#[derive(Debug, Default)]
pub(super) struct Group {
    pub(super) channel: u8,
    pub(super) state: GroupState,
    pub(super) detail: Option<String>,
    pub(super) adapters: Vec<GroupAdapter>,
    /// Its adapters as its receivers last reported them.
    pub(super) reports: Vec<RadioAdapterReport>,
    /// The slots its receivers run for.
    pub(super) listening: BTreeSet<u8>,
    /// Its transmitters run.
    pub(super) transmitting: bool,
    /// The newest session epoch it transmitted on.
    pub(super) epoch: u64,
    /// Transmit again on a session above this.
    pub(super) raise_above: Option<u64>,
    /// Its adapters changed under it: resolve them again.
    pub(super) dirty: bool,
    pub(super) air: AirMeter,
    pub(super) share: AirShare,
    pub(super) busy_pct: Option<f64>,
    pub(super) loss_pct: Option<f64>,
    /// The rate each slot's video last arrived at.
    pub(super) mcs: BTreeMap<u8, u8>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) groups: BTreeMap<String, Group>,
    pub(super) registry: FleetRegistry,
    pub(super) moves: MoveTable,
    pub(super) lost: LostDrones,
    /// The drones every group listens for, wherever they are registered.
    pub(super) sought: BTreeSet<u8>,
    pub(super) warnings: Vec<String>,
}

impl State {
    pub(super) fn several(&self) -> bool {
        self.groups.len() > 1
    }

    /// The running group that serves a registration naming `group`: that one,
    /// or the first while it does not run.
    pub(super) fn serving<'a>(&'a self, group: &'a str) -> &'a str {
        if self.groups.contains_key(group) {
            group
        } else {
            FIRST_GROUP
        }
    }
}

impl State {
    /// Look after the drones that are not where the registry has them. One heard on
    /// another running group's channel is taken for arrived there, unless a move
    /// of it is open, which judges that itself. Whether there is something new.
    pub(super) fn seek(&mut self, heard: impl Fn(&str) -> Option<Heard>, now: Instant) -> bool {
        let mut arrived = Vec::new();
        for d in self.registry.slots() {
            let Some(channel) = self.lost.hear(d.slot, heard(&d.device_id), now) else {
                continue;
            };
            let from = self.serving(d.group_id());
            let on = self.groups.iter().find(|(_, g)| g.channel == channel);
            let Some((to, _)) = on.filter(|(id, _)| *id != from) else {
                continue;
            };
            if self.moves.get(d.slot).is_none() {
                tracing::info!(slot = d.slot, %from, %to, "ground_group_drone_found_elsewhere");
                arrived.push(GroupMove {
                    device_id: d.device_id.clone(),
                    from: from.to_owned(),
                    slot: d.slot,
                    state: MoveState::Arrived,
                    to: to.clone(),
                    ..Default::default()
                });
            }
        }
        let registry = &self.registry;
        self.lost
            .retain(|slot| registry.slots().any(|d| d.slot == slot));
        let quiet: BTreeSet<u8> = self.lost.quiet(now).collect();
        let changed = quiet != self.sought || !arrived.is_empty();
        self.sought = quiet;
        for shown in arrived {
            self.moves.begin(shown, now);
        }
        changed
    }
}

pub(super) fn runs(g: &Group) -> bool {
    matches!(g.state, GroupState::Up | GroupState::Idle)
}

/// The step of a move reads and drives the groups.
pub(super) struct Facts<'a> {
    pub(super) groups: &'a mut BTreeMap<String, Group>,
    /// A group was asked for a newer session.
    pub(super) raised: bool,
}

impl GroupFacts for Facts<'_> {
    fn listening(&self, group: &str, slot: u8) -> bool {
        self.groups
            .get(group)
            .is_some_and(|g| g.transmitting && g.listening.contains(&slot))
    }

    fn epoch(&self, group: &str) -> u64 {
        self.groups.get(group).map_or(0, |g| g.epoch)
    }

    fn channel(&self, group: &str) -> Option<u8> {
        self.groups.get(group).map(|g| g.channel)
    }

    fn raise(&mut self, group: &str, epoch: u64) {
        if let Some(g) = self.groups.get_mut(group) {
            if g.raise_above.is_none_or(|above| above < epoch) {
                g.raise_above = Some(epoch);
                self.raised = true;
            }
        }
    }
}
