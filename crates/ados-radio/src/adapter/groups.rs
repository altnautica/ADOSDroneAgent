//! Which radio groups run and which adapters each one gets.
//!
//! A group is one channel and the adapters tuned to it. [`GroupPlanner`] turns
//! the adapters that are present into groups: one group for every pair, the two
//! of a pair on different USB hubs wherever the hubs allow, so a dead hub takes
//! one adapter from several groups and never both from one. It is pure over its
//! inputs and keeps what it decided: a group keeps its adapters when another
//! one loses or gains some, so only the group that changed has to restart.

use std::collections::{BTreeMap, BTreeSet};

use ados_link_model::config::{group_count, AdapterRole, RadioAdaptersConfig, FIRST_GROUP};

use super::roles::{resolve_roles, ResolvedAdapter};
use super::select::DetectedAdapter;

/// One group that runs and the adapters it has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupAdapters {
    pub id: String,
    /// The channel the config gives it.
    pub channel: u8,
    /// In the order the radio processes number them, then on the first group
    /// those that carry no link. None that does while all it had are gone.
    pub adapters: Vec<ResolvedAdapter>,
}

/// What names an adapter across replugs: its USB path, which is the port it is
/// in, else its MAC, else its interface name.
pub fn adapter_key(a: &DetectedAdapter) -> &str {
    a.usb_path
        .as_deref()
        .or(a.mac.as_deref())
        .unwrap_or(&a.ifname)
}

/// The hub an adapter hangs off: its USB path without the last port (`1-1` for
/// `1-1.3`, `2` for `2-4`). `None` when it is not on USB.
fn hub(a: &DetectedAdapter) -> Option<&str> {
    let path = a.usb_path.as_deref()?;
    path.rfind(['.', '-']).map(|at| &path[..at])
}

/// True for an adapter that carries the link, as opposed to the mesh, the
/// channel survey or nothing.
fn carries_link(role: AdapterRole) -> bool {
    role.receives() || role == AdapterRole::Tx
}

/// Decides the groups and remembers the decision for the service's lifetime.
#[derive(Debug, Default)]
pub struct GroupPlanner {
    /// The groups that ran so far. A group that lost its adapters is still one:
    /// its drones wait on its channel.
    running: BTreeSet<String>,
    /// The group each adapter is on, by [`adapter_key`]. Kept while the adapter
    /// is gone, so it comes back to the same one.
    placed: BTreeMap<String, String>,
}

impl GroupPlanner {
    /// The groups to run on `adapters` at a station whose own channel is `home`.
    /// `held` are the groups that registered
    /// drones are on: each keeps running while there is an adapter for it, so a
    /// station that comes up with fewer adapters does not strand them.
    ///
    /// With one group every adapter is on it, with the roles
    /// [`resolve_roles`] gives.
    pub fn plan(
        &mut self,
        adapters: &[DetectedAdapter],
        cfg: &RadioAdaptersConfig,
        home: u8,
        held: &BTreeSet<String>,
    ) -> Vec<GroupAdapters> {
        let resolved = resolve_roles(adapters, cfg, false);
        let link: Vec<usize> = (0..resolved.len())
            .filter(|&i| carries_link(resolved[i].role))
            .collect();
        let groups = cfg.groups(home);
        let configured = |id: &str| groups.iter().any(|g| g.id == id);
        // An operator's choice of group for each adapter.
        let chosen: Vec<Option<String>> = resolved
            .iter()
            .map(|r| {
                cfg.entry_for(r.adapter.mac.as_deref(), r.adapter.usb_path.as_deref())
                    .and_then(|e| e.group.clone())
                    .filter(|id| configured(id))
            })
            .collect();

        self.running.retain(|id| configured(id));
        let wanted = |id: &str| {
            id == FIRST_GROUP
                || held.contains(id)
                || link.iter().any(|&i| chosen[i].as_deref() == Some(id))
        };
        let needed = groups.iter().filter(|g| wanted(&g.id)).count();
        let count = group_count(link.len(), groups.len()).max(needed.min(link.len()));
        let mut order: Vec<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        order.sort_by_key(|id| (*id != FIRST_GROUP, !wanted(id)));
        self.running
            .extend(order.into_iter().take(count).map(str::to_owned));

        if self.running.len() == 1 {
            return groups
                .into_iter()
                .filter(|g| self.running.contains(&g.id))
                .map(|g| GroupAdapters {
                    id: g.id,
                    channel: g.channel,
                    adapters: resolved.clone(),
                })
                .collect();
        }

        let mut members = self.place(&resolved, &link, &chosen);
        let mut hub_tx: BTreeMap<Option<&str>, usize> = BTreeMap::new();
        groups
            .iter()
            .filter(|g| self.running.contains(&g.id))
            .map(|g| {
                let mut on = members.remove(g.id.as_str()).unwrap_or_default();
                on.sort_unstable();
                let mut list: Vec<ResolvedAdapter> =
                    on.iter().map(|&i| resolved[i].clone()).collect();
                let entry = |r: &ResolvedAdapter| {
                    cfg.entry_for(r.adapter.mac.as_deref(), r.adapter.usb_path.as_deref())
                };
                let transmits =
                    |r: &ResolvedAdapter| matches!(r.role, AdapterRole::Rxtx | AdapterRole::Tx);
                // Adapters the operator gave a role keep it; the others receive,
                // and one of them transmits when nothing else in the group does.
                for r in list.iter_mut().filter(|r| entry(r).is_none()) {
                    r.role = AdapterRole::Rx;
                }
                if !list.iter().any(transmits) {
                    let free = list
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| entry(r).is_none())
                        // Transmitters are spread over the hubs too.
                        .min_by_key(|(at, r)| {
                            (hub_tx.get(&hub(&r.adapter)).copied().unwrap_or(0), *at)
                        })
                        .map(|(at, _)| at);
                    if let Some(at) = free {
                        list[at].role = AdapterRole::Rxtx;
                    }
                }
                if let Some(tx) = on.iter().zip(&list).find(|(_, r)| transmits(r)) {
                    *hub_tx.entry(hub(&resolved[*tx.0].adapter)).or_default() += 1;
                }
                // The adapters that carry no link belong to no group; the first
                // one lists them.
                if g.id == FIRST_GROUP {
                    list.extend(resolved.iter().filter(|r| !carries_link(r.role)).cloned());
                }
                GroupAdapters {
                    id: g.id.clone(),
                    channel: g.channel,
                    adapters: list,
                }
            })
            .collect()
    }

    /// Put every adapter in `link` on a running group: where the operator chose,
    /// else where it was, else where it is needed. Records the outcome.
    fn place(
        &mut self,
        resolved: &[ResolvedAdapter],
        link: &[usize],
        chosen: &[Option<String>],
    ) -> BTreeMap<String, Vec<usize>> {
        let key = |i: usize| adapter_key(&resolved[i].adapter);
        let on_hub = |i: usize| hub(&resolved[i].adapter);
        let mut members: BTreeMap<String, Vec<usize>> = self
            .running
            .iter()
            .map(|id| (id.clone(), Vec::new()))
            .collect();
        let mut free: Vec<usize> = Vec::new();
        for &i in link {
            let at = chosen[i].as_ref().or_else(|| self.placed.get(key(i)));
            match at.and_then(|id| members.get_mut(id)) {
                Some(on) => on.push(i),
                None => free.push(i),
            }
        }
        // Adapters that only went away never move the ones that stayed.
        let arrived = !free.is_empty();
        free.sort_by(|&a, &b| key(a).cmp(key(b)));
        for i in free {
            let home = members
                .iter()
                .min_by_key(|(_, on)| {
                    let shares_hub =
                        on_hub(i).is_some() && on.iter().any(|&o| on_hub(o) == on_hub(i));
                    (on.len(), shares_hub)
                })
                .map(|(id, _)| id.clone());
            if let Some(on) = home.and_then(|id| members.get_mut(&id)) {
                on.push(i);
            }
        }
        if arrived {
            self.even_out(&mut members, chosen, on_hub);
        }
        for (id, on) in &members {
            for &i in on {
                self.placed.insert(key(i).to_owned(), id.clone());
            }
        }
        members
    }

    /// Move adapters from the fullest group to the emptiest until they are
    /// within one of each other. An adapter the operator placed stays.
    fn even_out<'a>(
        &self,
        members: &mut BTreeMap<String, Vec<usize>>,
        chosen: &[Option<String>],
        on_hub: impl Fn(usize) -> Option<&'a str>,
    ) {
        let movable = |on: &[usize]| on.iter().any(|&i| chosen[i].is_none());
        loop {
            let fullest = members
                .iter()
                .filter(|(_, on)| movable(on))
                .max_by_key(|(_, on)| on.len())
                .map(|(id, on)| (id.clone(), on.len()));
            let emptiest = members
                .iter()
                .min_by_key(|(_, on)| on.len())
                .map(|(id, on)| (id.clone(), on.len()));
            let (Some((from, most)), Some((to, least))) = (fullest, emptiest) else {
                return;
            };
            // A pair is a whole group: it is split only for a group that never
            // had an adapter, not for one whose adapters died.
            let died = least == 0 && self.placed.values().any(|id| *id == to);
            if most < least + 2 || (most == 2 && died) {
                return;
            }
            let there: Vec<Option<&str>> = members[&to].iter().map(|&i| on_hub(i)).collect();
            let gives = members[&from]
                .iter()
                .copied()
                .filter(|&i| chosen[i].is_none())
                .max_by_key(|&i| (!there.contains(&on_hub(i)), i));
            let Some(i) = gives else { return };
            if let Some(on) = members.get_mut(&from) {
                on.retain(|&o| o != i);
            }
            if let Some(on) = members.get_mut(&to) {
                on.push(i);
            }
        }
    }
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
