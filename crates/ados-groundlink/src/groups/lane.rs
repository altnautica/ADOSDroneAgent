//! One group as its own receive loop sees it.

use super::*;

/// One group's side of the board: what its receive loop reports and asks.
#[derive(Debug, Clone)]
pub struct GroupLane {
    pub(super) board: Arc<GroupBoard>,
    pub(super) id: String,
}

impl GroupLane {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn board(&self) -> &Arc<GroupBoard> {
        &self.board
    }

    fn read<T>(&self, f: impl FnOnce(&Group) -> T) -> Option<T> {
        self.board.lock().groups.get(&self.id).map(f)
    }

    fn write(&self, f: impl FnOnce(&mut Group)) {
        self.board.note(|s| {
            if let Some(g) = s.groups.get_mut(&self.id) {
                f(g);
            }
        });
    }

    /// The group is one of several.
    pub fn one_of_several(&self) -> bool {
        self.board.several()
    }

    /// `base` as this group runs it: the station's own config with one group,
    /// else the group's channel and uplink port.
    pub fn config(&self, base: &WfbConfig) -> WfbConfig {
        let mut config = base.clone();
        let Some(channel) = self.read(|g| g.channel) else {
            return config;
        };
        if self.one_of_several() {
            config.channel = channel;
            config.rendezvous_channel = Some(channel);
            config.fleet_channel = None;
            config.aux_tx_port = self.aux_port();
        }
        config
    }

    pub fn control_port(&self) -> u16 {
        control_uplink_port(&self.id, TX_CONTROL_PORT)
    }

    pub fn aux_port(&self) -> u16 {
        aux_uplink_port(&self.id, self.board.base_aux)
    }

    /// The slots to receive on, from a fresh read of the registry.
    pub fn slots(&self) -> Vec<u8> {
        self.board.refresh_registry();
        self.board.slots(&self.id)
    }

    /// Whether this group speaks for the station while it cannot run: alone, or
    /// first in line with no other group running. A group that is down never
    /// overwrites what a running one publishes.
    pub fn speaks_when_down(&self) -> bool {
        let s = self.board.lock();
        !s.several()
            || (s.groups.keys().next() == Some(&self.id)
                && !s.groups.iter().any(|(id, g)| *id != self.id && runs(g)))
    }

    pub fn set_state(&self, state: GroupState, detail: Option<String>) {
        let same = self.read(|g| g.state == state && g.detail == detail);
        if same == Some(false) {
            self.write(|g| {
                g.state = state;
                g.detail = detail;
                if state != GroupState::Up {
                    g.listening.clear();
                    g.transmitting = false;
                    g.loss_pct = None;
                    g.mcs.clear();
                }
                if state == GroupState::Down {
                    g.adapters.iter_mut().for_each(|a| a.up = false);
                    g.reports.clear();
                }
            });
        }
    }

    pub fn set_adapters(&self, adapters: Vec<GroupAdapter>) {
        self.write(|g| {
            g.adapters = adapters;
            g.dirty = false;
        });
    }

    /// The receivers of `slots` run.
    pub fn set_listening(&self, slots: BTreeSet<u8>) {
        if self.read(|g| g.listening != slots) == Some(true) {
            self.write(|g| g.listening = slots);
        }
    }

    /// The transmitters run on session `epoch`, or stand by.
    pub fn set_transmitting(&self, epoch: Option<u64>) {
        self.write(|g| {
            g.transmitting = epoch.is_some();
            if let Some(epoch) = epoch {
                g.epoch = g.epoch.max(epoch);
                if g.raise_above.is_some_and(|above| g.epoch >= above) {
                    g.raise_above = None;
                }
            }
        });
        // One asked for while they were down is due now.
        self.board.wake();
    }

    /// Take the last interval of every link heard.
    pub fn set_links(&self, links: &[(u8, LinkStats)]) {
        let lost: i64 = links.iter().map(|(_, l)| l.packets_lost).sum();
        let heard: i64 = links.iter().map(|(_, l)| l.packets_received).sum();
        let expected = lost + heard;
        let loss =
            (expected > 0).then(|| (lost.max(0) as f64 * 1000.0 / expected as f64).round() / 10.0);
        let mcs: BTreeMap<u8, u8> = links
            .iter()
            .filter_map(|(slot, l)| Some((*slot, l.mcs_index?)))
            .collect();
        if self.read(|g| g.loss_pct != loss || g.mcs != mcs) == Some(true) {
            self.write(|g| {
                g.loss_pct = loss;
                g.mcs = mcs;
            });
        }
    }

    /// Where this group's receivers tally the airtime they hear.
    pub fn air(&self) -> AirMeter {
        self.read(|g| g.air.clone()).unwrap_or_default()
    }

    /// Take this group's adapter reports and give the station's: every group's,
    /// each naming its group, or just this one's when it is the only group.
    pub fn exchange_reports(&self, own: Vec<RadioAdapterReport>) -> Vec<RadioAdapterReport> {
        let mut s = self.board.lock();
        if !s.several() {
            return own;
        }
        if let Some(g) = s.groups.get_mut(&self.id) {
            g.reports = own;
        }
        s.groups
            .iter()
            .flat_map(|(id, g)| {
                g.reports.iter().map(move |r| RadioAdapterReport {
                    group: Some(id.clone()),
                    ..r.clone()
                })
            })
            .collect()
    }

    /// Resolve once `ready` holds for the group.
    async fn until(&self, ready: impl Fn(&Group) -> bool) {
        let mut changed = self.board.subscribe();
        loop {
            changed.borrow_and_update();
            // A group that is no more has nothing to wait for either.
            if self.read(&ready).unwrap_or(true) {
                return;
            }
            if changed.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    /// Resolve when the adapters have to be looked at again.
    pub async fn until_dirty(&self) {
        self.until(|g| g.dirty).await;
    }

    /// Resolve when the transmitters have to start on a newer session.
    pub async fn until_raised(&self) {
        self.until(|g| g.transmitting && g.raise_above.is_some_and(|above| above > g.epoch))
            .await;
    }
}
