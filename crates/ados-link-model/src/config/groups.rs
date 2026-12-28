//! The radio groups a ground station can run, and how many it does run.
//!
//! ```yaml
//! radio:
//!   groups:
//!     - { id: g1, channel: null }
//!     - { id: g2, channel: 153 }
//! ```
//!
//! The first group is the one drones pair on, so without a channel of its own it
//! is on the station's (`video.wfb.channel`): a station that gets more adapters
//! stays where its drones are. Another group on that same channel is left out.
//!
//! The list says which channels may be used; the adapters present say how many
//! of them are ([`group_count`]). Each group is 20 MHz wide.

use ados_protocol::radio_groups::MAX_GROUPS;
use ados_protocol::wfb_status::get_channel;
use serde::{Deserialize, Serialize};

pub use ados_protocol::radio_groups::FIRST_GROUP;

use super::fleet::GROUP_UPLINK_PORT_FIRST;

/// One `radio.groups` entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RadioGroup {
    /// `g1` to `g4`.
    pub id: String,
    /// `None`, for the first group only: the station's own channel.
    #[serde(default)]
    pub channel: Option<u8>,
}

/// A group that can run, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChannel {
    pub id: String,
    pub channel: u8,
}

/// The groups of a config that names none.
pub fn default_groups() -> Vec<RadioGroup> {
    [None, Some(153), Some(161), Some(165)]
        .into_iter()
        .zip(1..)
        .map(|(channel, n)| RadioGroup {
            id: format!("g{n}"),
            channel,
        })
        .collect()
}

/// The number in a group id: 1 for `g1`. `None` for anything else.
pub fn group_number(id: &str) -> Option<u8> {
    let n: u8 = id.strip_prefix('g')?.parse().ok()?;
    ((1..=MAX_GROUPS as u8).contains(&n) && id == format!("g{n}")).then_some(n)
}

/// The groups that can run at a station whose own channel is `home`, in id
/// order. The first is always there: on the channel the list gives it, else on
/// `home`. An entry that cannot run is left out: an unknown or repeated id, a
/// channel the radio does not have, or one an earlier group is on. Pure.
pub fn usable_groups(groups: &[RadioGroup], home: u8) -> Vec<GroupChannel> {
    let real = |channel: &u8| get_channel(i64::from(*channel)).is_some();
    let own = groups.iter().find(|g| g.id == FIRST_GROUP);
    let mut usable = vec![GroupChannel {
        id: FIRST_GROUP.to_owned(),
        channel: own.and_then(|g| g.channel).filter(real).unwrap_or(home),
    }];
    for g in groups.iter().filter(|g| g.id != FIRST_GROUP) {
        let free = |c: &u8| !usable.iter().any(|u| u.id == g.id || u.channel == *c);
        match g.channel.filter(real).filter(free) {
            Some(channel) if group_number(&g.id).is_some() => usable.push(GroupChannel {
                id: g.id.clone(),
                channel,
            }),
            _ => tracing::warn!(id = %g.id, channel = ?g.channel, "radio_group_ignored"),
        }
    }
    usable.sort_by(|a, b| a.id.cmp(&b.id));
    usable
}

/// How many groups run on `adapters` usable adapters: one for every pair, at
/// least one and at most as many as are `configured`. One, two or three
/// adapters are one group, all on one channel.
pub fn group_count(adapters: usize, configured: usize) -> usize {
    configured.min((adapters / 2).max(1))
}

/// The loopback port of group `id`'s control uplink transmitter. The first
/// group keeps the port a station with one group uses.
pub fn control_uplink_port(id: &str, base: u16) -> u16 {
    group_port(id, base, 0)
}

/// The loopback port of group `id`'s aux uplink transmitter; `base` is the
/// configured one.
pub fn aux_uplink_port(id: &str, base: u16) -> u16 {
    group_port(id, base, 1)
}

fn group_port(id: &str, base: u16, plane: u16) -> u16 {
    match group_number(id) {
        Some(n) if n > 1 => GROUP_UPLINK_PORT_FIRST + (u16::from(n) - 2) * 2 + plane,
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    #[test]
    fn a_pair_of_adapters_is_a_group_up_to_the_configured_ones() {
        let counts: Vec<usize> = [0, 1, 2, 3, 4, 5, 6, 8, 12]
            .into_iter()
            .map(|n| group_count(n, 4))
            .collect();
        assert_eq!(counts, [1, 1, 1, 1, 2, 2, 3, 4, 4]);
        assert_eq!(group_count(8, 2), 2);
    }

    #[test]
    fn a_group_that_cannot_run_is_left_out_and_the_first_always_is_there() {
        let g = |id: &str, channel| RadioGroup {
            id: id.into(),
            channel,
        };
        let on = |groups: &[RadioGroup], home| -> Vec<(String, u8)> {
            let usable = usable_groups(groups, home).into_iter();
            usable.map(|g| (g.id, g.channel)).collect()
        };
        let named = |list: &[(&str, u8)]| -> Vec<(String, u8)> {
            list.iter().map(|(id, c)| ((*id).to_owned(), *c)).collect()
        };
        let odd = [
            g("g3", Some(161)),
            g("g2", Some(161)),
            g("g2", Some(153)),
            g("g9", Some(165)),
            g("g4", Some(14)),
        ];
        assert_eq!(
            on(&odd, 149),
            named(&[("g1", 149), ("g2", 153), ("g3", 161)])
        );
        // The first group stays on the station's channel, and one that would
        // share it gives way.
        let own = on(&default_groups(), 157);
        assert_eq!(
            own,
            named(&[("g1", 157), ("g2", 153), ("g3", 161), ("g4", 165)])
        );
        let clash = on(&default_groups(), 153);
        assert_eq!(clash, named(&[("g1", 153), ("g3", 161), ("g4", 165)]));
        // An operator's own choice for it stands.
        let chosen = on(&[g("g1", Some(153)), g("g2", Some(153))], 157);
        assert_eq!(chosen, named(&[("g1", 153)]));
    }

    #[test]
    fn no_uplink_port_is_another_s_or_reserved() {
        let aux = ados_config::aux_ports::DEFAULT_AUX_TX_PORT;
        let mut ports = Vec::new();
        for g in default_groups() {
            ports.push(control_uplink_port(&g.id, 5810));
            ports.push(aux_uplink_port(&g.id, aux));
        }
        assert_eq!(&ports[..2], [5810, 5602], "one group keeps its ports");
        let distinct: std::collections::BTreeSet<u16> = ports.iter().copied().collect();
        assert_eq!(distinct.len(), ports.len());
        let slots = 0..=u16::from(FLEET_MAX_SLOTS);
        let receivers: Vec<u16> = slots
            .flat_map(|s| {
                [
                    VIDEO_RX_PORT_BASE + s,
                    AUX_RX_PORT_BASE + s,
                    CONTROL_RX_PORT_BASE + s,
                ]
            })
            .chain([
                PROVISIONAL_UPLINK_PORT,
                PROVISIONAL_AUX_RX_PORT,
                PROVISIONAL_CONTROL_RX_PORT,
            ])
            .collect();
        for p in &ports[2..] {
            assert!(!receivers.contains(p), "{p} is a receiver's");
            assert!(!RESERVED_PLANE_PORTS.contains(p), "{p} is a plane's");
            assert!(is_fleet_rx_port(*p), "{p} is not kept from operators");
            assert!(aux_port_collision(*p, 5603).is_some());
        }
    }
}
