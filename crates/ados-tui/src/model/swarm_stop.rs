//! The swarm this node is in, as `GET /api/swarm/neighbors` reports it, and
//! whether a swarm stop reached each slot: the rule of the shared
//! `web-shared/src/hud/swarm-stop.ts`.
//!
//! A stop is two things per drone. The latch (`POST /api/swarm/stop`, spread
//! over the swarm radio) keeps the swarm layer from moving it. Pause ends
//! whatever else is flying it. A slot counts as stopped only when both are
//! shown to have landed, or when it is latched and on the ground. Everything
//! else is "not confirmed", with the reason.

use std::collections::BTreeMap;

use serde_json::Value;

/// The neighbour table route.
pub const SWARM_NEIGHBORS_PATH: &str = "/api/swarm/neighbors";

/// After this long without proof a slot reads "not confirmed". It still turns
/// to confirmed when the proof arrives late.
pub const STOP_CONFIRM_MS: u64 = 5000;

/// A beacon older than this proves nothing about the drone now.
pub const STOP_READING_FRESH_MS: u64 = 3000;

/// What one slot's newest beacon (or the node's own answer) says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub latched: bool,
    pub epoch: u64,
    pub airborne: bool,
    /// Airborne when last heard and silent since.
    pub ghost: bool,
    pub age_ms: u64,
}

/// What became of one request to one drone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// Nothing was sent.
    No,
    /// Sent, no answer yet.
    Waiting,
    /// Taken.
    Ok,
    /// Refused or failed, with why.
    Failed(String),
}

/// Why a slot is not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Silent,
    NotLatched,
    Resumed,
    PauseFailed(String),
    PauseNoAnswer,
    PauseNotSent,
}

impl Reason {
    /// The reason in words short enough for the Pilot column.
    pub fn text(&self) -> String {
        match self {
            Self::Silent => "nothing heard from it".into(),
            Self::NotLatched => "heard, has not taken the stop".into(),
            Self::Resumed => "swarm resumed after this stop".into(),
            Self::PauseFailed(why) => format!("Pause refused: {why}"),
            Self::PauseNoAnswer => "latched, Pause got no answer".into(),
            Self::PauseNotSent => "latched, no Pause sent from here".into(),
        }
    }
}

/// Whether the stop reached one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    Waiting,
    NotConfirmed(Reason),
}

/// The verdict on one slot. `epoch` is the one the stop got on the swarm radio
/// (`None`: no node answered it), `latch` the stop sent straight to that drone's
/// own agent, `elapsed_ms` the time since the stop was sent.
pub fn verdict(
    epoch: Option<u64>,
    latch: &Sent,
    pause: &Sent,
    reading: Option<&Reading>,
    elapsed_ms: u64,
) -> Verdict {
    let heard = reading.filter(|r| !r.ghost && r.age_ms < STOP_READING_FRESH_MS);
    let current = heard.filter(|r| epoch.is_some_and(|e| r.epoch >= e));
    // A newer, unlatched epoch: someone resumed the swarm after this stop.
    if current.is_some_and(|r| !r.latched) {
        return Verdict::NotConfirmed(Reason::Resumed);
    }
    let latched = *latch == Sent::Ok || current.is_some();
    let landed = heard.is_some_and(|r| !r.airborne);
    if latched && (*pause == Sent::Ok || landed) {
        return Verdict::Confirmed;
    }
    if elapsed_ms < STOP_CONFIRM_MS && (!latched || *pause == Sent::Waiting) {
        return Verdict::Waiting;
    }
    Verdict::NotConfirmed(match pause {
        _ if !latched && heard.is_none() => Reason::Silent,
        _ if !latched => Reason::NotLatched,
        Sent::Failed(why) => Reason::PauseFailed(why.clone()),
        Sent::No => Reason::PauseNotSent,
        Sent::Waiting | Sent::Ok => Reason::PauseNoAnswer,
    })
}

/// One slot of the fleet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmSlot {
    pub slot: u64,
    /// This node's own slot.
    pub own: bool,
    /// What its newest beacon says; `None` when none is heard.
    pub reading: Option<Reading>,
}

/// The swarm as this node sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmView {
    /// Every slot issued or heard, ascending.
    pub slots: Vec<SwarmSlot>,
    /// The epoch of the stop this node holds, while it holds one.
    pub held: Option<u64>,
}

impl SwarmView {
    /// The view, or `None` when this node runs no swarm bus.
    pub fn from_value(v: &Value) -> Option<Self> {
        v.get("fleet_id")?.as_u64()?;
        let flag = |r: &Value, key: &str| r.get(key).and_then(Value::as_bool);
        let num = |r: &Value, key: &str| r.get(key).and_then(Value::as_u64);
        let rows = |key: &str| v.get(key).and_then(Value::as_array).into_iter().flatten();
        let stop = v.get("swarm_stop").and_then(|s| {
            let latched = flag(s, "latched")?;
            Some((latched, num(s, "epoch")?))
        });

        let mut slots: BTreeMap<u64, Option<Reading>> = rows("slots")
            .filter_map(|r| Some((num(r, "slot")?, None)))
            .collect();
        slots.extend(rows("neighbors").filter_map(|r| {
            let reading = Reading {
                latched: flag(r, "stop_latched") == Some(true),
                epoch: num(r, "stop_epoch").unwrap_or(0),
                // A row that does not say it is on the ground may be in the air.
                airborne: flag(r, "airborne") != Some(false),
                ghost: flag(r, "ghost") == Some(true),
                age_ms: num(r, "age_ms").unwrap_or(u64::MAX),
            };
            Some((num(r, "slot")?, Some(reading)))
        }));
        // A ground station is slot 0 and flies nothing.
        let own = num(v, "slot").filter(|s| *s > 0);
        if let Some(own) = own {
            let airborne = v.get("own").and_then(|o| flag(o, "airborne")) != Some(false);
            let reading = stop.map(|(latched, epoch)| Reading {
                latched,
                epoch,
                airborne,
                ghost: false,
                age_ms: 0,
            });
            slots.insert(own, reading);
        }
        Some(Self {
            slots: slots
                .into_iter()
                .map(|(slot, reading)| SwarmSlot {
                    slot,
                    own: own == Some(slot),
                    reading,
                })
                .collect(),
            held: stop.and_then(|(latched, epoch)| latched.then_some(epoch)),
        })
    }

    /// Whether there is a swarm to stop: another drone beside this node, or a
    /// stop still held.
    pub fn in_swarm(&self) -> bool {
        self.held.is_some() || self.slots.iter().any(|s| !s.own)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEARD: Reading = Reading {
        latched: true,
        epoch: 8,
        airborne: true,
        ghost: false,
        age_ms: 200,
    };

    fn failed() -> Sent {
        Sent::Failed("failsafe".into())
    }

    #[test]
    fn a_slot_is_confirmed_on_the_latch_and_a_pause_or_the_ground() {
        let landed = Reading {
            airborne: false,
            ..HEARD
        };
        let later = Reading { epoch: 9, ..HEARD };
        for (latch, pause, reading) in [
            (Sent::No, Sent::Ok, Some(HEARD)),
            (Sent::Ok, Sent::Ok, None),
            (Sent::No, failed(), Some(landed)),
            (Sent::No, Sent::Ok, Some(later)),
        ] {
            let got = verdict(Some(8), &latch, &pause, reading.as_ref(), STOP_CONFIRM_MS);
            assert_eq!(got, Verdict::Confirmed, "{latch:?} {pause:?} {reading:?}");
        }
    }

    #[test]
    fn everything_else_is_not_confirmed_with_its_reason() {
        let with = |f: fn(&mut Reading)| {
            let mut r = HEARD;
            f(&mut r);
            Some(r)
        };
        let (no, ok) = (Sent::No, Sent::Ok);
        for (epoch, latch, pause, reading, reason) in [
            (Some(8), &no, &ok, with(|r| r.epoch = 7), Reason::NotLatched),
            (None, &no, &ok, Some(HEARD), Reason::NotLatched),
            (Some(8), &no, &ok, with(|r| r.ghost = true), Reason::Silent),
            (Some(8), &no, &ok, with(|r| r.age_ms = 3000), Reason::Silent),
            (Some(8), &no, &ok, None, Reason::Silent),
            (
                Some(8),
                &ok,
                &ok,
                with(|r| (r.latched, r.epoch) = (false, 9)),
                Reason::Resumed,
            ),
            (
                Some(8),
                &no,
                &failed(),
                Some(HEARD),
                Reason::PauseFailed("failsafe".into()),
            ),
            (
                Some(8),
                &no,
                &Sent::Waiting,
                Some(HEARD),
                Reason::PauseNoAnswer,
            ),
            (Some(8), &no, &no, Some(HEARD), Reason::PauseNotSent),
        ] {
            let got = verdict(epoch, latch, pause, reading.as_ref(), STOP_CONFIRM_MS);
            assert_eq!(got, Verdict::NotConfirmed(reason), "{pause:?} {reading:?}");
        }
    }

    #[test]
    fn proof_is_waited_for_until_the_deadline_and_a_refusal_ends_the_wait() {
        let early = STOP_CONFIRM_MS - 1;
        let at = |pause: &Sent, reading: Option<&Reading>| {
            verdict(Some(8), &Sent::No, pause, reading, early)
        };
        assert_eq!(at(&Sent::Ok, None), Verdict::Waiting);
        assert_eq!(at(&Sent::Waiting, Some(&HEARD)), Verdict::Waiting);
        assert_eq!(
            at(&failed(), Some(&HEARD)),
            Verdict::NotConfirmed(Reason::PauseFailed("failsafe".into()))
        );
    }

    #[test]
    fn the_view_lists_every_slot_issued_or_heard_and_this_nodes_own() {
        let view = SwarmView::from_value(&json!({
            "fleet_id": 1,
            "slot": 2,
            "swarm_stop": {"latched": true, "epoch": 8},
            "own": {"airborne": false},
            "slots": [{"slot": 5, "device_id": "ados-e"}],
            "neighbors": [{"slot": 3, "stop_latched": true, "stop_epoch": 8, "age_ms": 200, "airborne": true}],
        }))
        .expect("a running bus");
        let slots: Vec<_> = view.slots.iter().map(|s| (s.slot, s.own)).collect();
        assert_eq!(slots, [(2, true), (3, false), (5, false)]);
        assert_eq!(view.held, Some(8));
        assert_eq!(view.slots[1].reading, Some(HEARD));
        assert_eq!(view.slots[2].reading, None);
        assert!(view.slots[0].reading.is_some_and(|r| !r.airborne));
    }

    #[test]
    fn a_node_alone_or_without_a_bus_is_in_no_swarm() {
        let alone = json!({"fleet_id": 1, "slot": 2, "neighbors": [], "slots": [],
            "swarm_stop": {"latched": false, "epoch": 0}});
        assert!(!SwarmView::from_value(&alone).unwrap().in_swarm());
        let mut held = alone.clone();
        held["swarm_stop"]["latched"] = json!(true);
        assert!(SwarmView::from_value(&held).unwrap().in_swarm());
        assert_eq!(SwarmView::from_value(&json!({"fleet_id": null})), None);
    }
}
