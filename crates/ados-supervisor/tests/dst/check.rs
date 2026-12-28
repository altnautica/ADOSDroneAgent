//! The invariants: checked every 100 ms of simulated time while the rigs run,
//! and once more on the settled end state.
//!
//! Every tick, on a rig whose supervisor is up and has no bind call in flight:
//! the normal radio unit runs, the bind unit is stopped, the bind sentinel
//! reads inactive, no socat is left, and a ground station's shared key file
//! (`/etc/drone.key`) is the drone half of the keypair its radio key belongs
//! to. At the end: the bind is either bound on both rigs (the drone took its
//! half of the ground station's keypair, holds the slot it was issued, and
//! auto-pair is disarmed on both) or aborted on both (keys and pair config
//! exactly as before), and a rig's last bind reports `paired` exactly when its
//! key changed. The ground station's key changes only in a bind that asked for
//! a new one: any other keeps it byte for byte, and with it the drone paired
//! before.

use std::time::Duration;

use ados_link_model::config::{FleetIdentity, WfbConfig};
use ados_supervisor::bind::{BindRole, UPSTREAM_DRONE_KEY};
use serde_norway::{Mapping, Value};

use crate::world::{key_origin, lock, Rig, Shared, World, DRONE, GS};

/// The drone the ground station was paired with before the run.
pub const EARLIER_DRONE: &str = "earlier-drone-01";

/// How the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The drone took its half of the ground station's keypair.
    Bound,
    /// Neither rig changed.
    Aborted,
    /// Anything else (a violation).
    Split,
}

/// The pair state of both rigs before the run.
pub struct Snapshot {
    keys: [Option<Vec<u8>>; 2],
    config: [Mapping; 2],
}

impl Snapshot {
    pub fn take(w: &Shared) -> Self {
        let g = lock(w);
        Self {
            keys: [0, 1].map(|i| g.rigs[i].key().map(<[u8]>::to_vec)),
            config: [0, 1].map(|i| g.rigs[i].config.clone()),
        }
    }
}

/// `video.wfb.<key>` from a rig's config.
fn wfb<'a>(r: &'a Rig, key: &str) -> Option<&'a Value> {
    r.config
        .get("video")
        .and_then(|v| v.get("wfb"))
        .and_then(|v| v.get(key))
}

/// Whether auto-pair is still armed on the rig.
pub fn armed(r: &Rig) -> bool {
    wfb(r, "auto_pair_enabled").and_then(Value::as_bool) == Some(true)
}

/// Whether nothing disarmed auto-pair (a missing flag reads as armed).
pub fn armed_or_unset(r: &Rig) -> bool {
    wfb(r, "auto_pair_enabled").and_then(Value::as_bool) != Some(false)
}

/// The radio-at-rest invariant on one rig, as a list of breaks.
fn at_rest(r: &Rig) -> Vec<String> {
    let mut out = Vec::new();
    if !r.unit_running(r.role.normal_unit()) {
        out.push(format!("{}: normal radio unit not running", r.name));
    }
    if r.unit_running(r.role.bind_unit(false)) {
        out.push(format!("{}: bind unit still running", r.name));
    }
    if r.sentinel_active() {
        out.push(format!("{}: bind sentinel still reads active", r.name));
    }
    if r.socats > 0 || r.listening {
        out.push(format!("{}: a bind socat is still alive", r.name));
    }
    out.extend(shared_key_break(r));
    out
}

/// A ground station's `/etc/drone.key` is the secret its drone holds: the
/// hop, presence and swarm keys derive from it on both rigs. It must be the
/// drone half of the keypair the station's radio key belongs to. A bind that
/// never reached its key apply leaves the pair it found; one that minted a
/// fresh pair and stopped there leaves a station decoding its drone's video
/// while every authenticated control frame between them fails.
fn shared_key_break(r: &Rig) -> Option<String> {
    if r.role != BindRole::Gs {
        return None;
    }
    let (generation, _) = r.key().and_then(key_origin)?;
    let shared = r
        .files
        .get(UPSTREAM_DRONE_KEY)
        .and_then(|f| key_origin(&f.data));
    (shared != Some((generation, 0))).then(|| {
        format!(
            "{}: shared key {shared:?} is not the drone half of its radio key's pair {generation}",
            r.name
        )
    })
}

/// Record a break once per message.
fn record(w: &Shared, breaks: Vec<String>) {
    let mut g = lock(w);
    let ms = g.now_ms();
    for b in breaks {
        if !g.violations.iter().any(|v| v.starts_with(&b)) {
            g.log(format!("VIOLATION {b}"));
            g.violations.push(format!("{b} (first at {ms} ms)"));
        }
    }
}

/// The per-tick check.
pub async fn monitor(w: Shared) {
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let breaks: Vec<String> = {
            let g = lock(&w);
            g.rigs
                .iter()
                .filter(|r| r.settled && !r.busy)
                .flat_map(at_rest)
                .collect()
        };
        record(&w, breaks);
    }
}

/// How the pair stands against `before`: the drone on its half of the ground
/// station's keypair, both rigs on the keys they had, or anything else.
pub fn classify(g: &World, before: &Snapshot) -> Outcome {
    let changed = [DRONE, GS].map(|i| g.rigs[i].key().map(<[u8]>::to_vec) != before.keys[i]);
    match changed {
        [false, false] => Outcome::Aborted,
        [true, _] if g.keys_match() => Outcome::Bound,
        _ => Outcome::Split,
    }
}

/// The rig's fleet addressing as written, `None` when it carries none.
fn fleet_of(r: &Rig) -> Option<(u64, u64)> {
    Some((
        wfb(r, "fleet_id").and_then(Value::as_u64)?,
        wfb(r, "fleet_slot").and_then(Value::as_u64)?,
    ))
}

/// The config without its fleet addressing, which a keyless rig takes the
/// moment it is issued, bound or not.
fn pair_fields(config: &Mapping) -> Mapping {
    let mut c = config.clone();
    if let Some(Value::Mapping(wfb)) = c
        .get_mut("video")
        .and_then(|v| v.as_mapping_mut())
        .and_then(|v| v.get_mut("wfb"))
    {
        wfb.remove("fleet_id");
        wfb.remove("fleet_slot");
    }
    c
}

/// A rig's `video.wfb` block read as the radio's config.
pub fn radio_config(r: &Rig) -> Result<WfbConfig, String> {
    let wfb = r
        .config
        .get("video")
        .and_then(|v| v.get("wfb"))
        .cloned()
        .unwrap_or(Value::Mapping(Mapping::new()));
    serde_norway::from_value(wfb).map_err(|e| format!("video.wfb does not parse: {e}"))
}

/// Whether the radio service would bring this rig's link up: its `video.wfb`
/// block read as the radio's config, then the radio's own fleet-identity
/// rule. `Err` names the refusal.
fn radio_accepts(r: &Rig) -> Result<(), String> {
    let cfg = radio_config(r)?;
    let ground = r.role == ados_supervisor::bind::BindRole::Gs;
    match ados_link_model::config::fleet_identity_error(cfg.fleet_id, cfg.fleet_slot, ground) {
        None => Ok(()),
        Some(e) => Err(e.to_string()),
    }
}

/// The end-state check: classify the outcome and record every break.
/// `issued` is the addressing the ground station's registry issued each rig.
pub fn finish(
    w: &Shared,
    before: &Snapshot,
    issued: [FleetIdentity; 2],
    gs_present: bool,
) -> Outcome {
    let mut breaks = Vec::new();
    let outcome = {
        let g = lock(w);
        let rigs = if gs_present {
            &g.rigs[..]
        } else {
            &g.rigs[..1]
        };
        for r in rigs {
            breaks.extend(at_rest(r));
        }
        let changed = [DRONE, GS].map(|i| g.rigs[i].key().map(<[u8]>::to_vec) != before.keys[i]);
        for i in [DRONE, GS] {
            let r = &g.rigs[i];
            // A rig's last reported bind says paired exactly when the rig's
            // key now differs from the key it held when that bind started (a
            // key landing after a failed report is the status lie). A rig
            // whose last attempt never reported (its supervisor was killed, or
            // it never bound) is judged by its enrolment below. A ground station
            // that was not asked for a new key keeps the one it had either way.
            if let Some(state) = r.last_state.as_deref() {
                let took = r.key() != r.last_bind_key.as_deref();
                let takes = r.role == BindRole::Drone || r.last_bind_rekey;
                if (state == "paired" && takes) != took {
                    breaks.push(format!(
                        "{}: last bind reports {state} but its key {}",
                        r.name,
                        if took { "changed" } else { "did not change" }
                    ));
                }
            }
            // A station handing out the key it holds records each bind that
            // landed on its side, so it is held only to the drone it names.
            let hands_out_its_key = i == GS && !r.last_bind_rekey;
            if !changed[i]
                && !hands_out_its_key
                && pair_fields(&r.config) != pair_fields(&before.config[i])
            {
                breaks.push(format!("{}: pair config changed without a new key", r.name));
            }
            if i == GS && !changed[i] {
                let peer = wfb(r, "paired_with_device_id").and_then(Value::as_str);
                if peer != Some(EARLIER_DRONE) {
                    breaks.push(format!("{}: kept its key but records {peer:?}", r.name));
                }
            }
            // Whatever addressing a rig holds is the one it was issued.
            let want = (
                u64::from(issued[i].fleet_id),
                u64::from(issued[i].fleet_slot),
            );
            if let Some(have) = fleet_of(r).filter(|have| *have != want) {
                breaks.push(format!(
                    "{}: holds fleet/slot {have:?}, was issued {want:?}",
                    r.name
                ));
            }
        }
        let origin = [DRONE, GS].map(|i| g.rigs[i].key().and_then(key_origin));
        // A rig that took a key holds a whole enrolment: its half of a
        // generated pair, auto-pair disarmed, and fleet addressing.
        let whole = [
            matches!(origin[DRONE], Some((_, 0))),
            matches!(origin[GS], Some((_, 1))),
        ];
        for i in [DRONE, GS] {
            let r = &g.rigs[i];
            if changed[i] && (!whole[i] || armed(r) || fleet_of(r).is_none()) {
                breaks.push(format!(
                    "{}: partial enrolment: key {:?}, fleet {:?}, armed {}",
                    r.name,
                    origin[i],
                    fleet_of(r),
                    armed(r)
                ));
            }
        }
        let outcome = classify(&g, before);
        if outcome == Outcome::Bound {
            if !matches!(origin, [Some((a, 0)), Some((b, 1))] if a == b) {
                breaks.push(format!(
                    "the rigs took keys of different pairs: drone {:?}, gs {:?}",
                    origin[DRONE], origin[GS]
                ));
            }
            // A bound pair flies: the radio accepts both configs, the drone's
            // slot is the one the ground station's registry holds, and the
            // ground hears it: on its own fleet, or (an auto-paired drone,
            // whose bind carries no fleet id) on the default fleet the ground
            // also listens on when it is on another.
            for r in &g.rigs {
                if let Err(e) = radio_accepts(r) {
                    breaks.push(format!(
                        "{}: the radio refuses the bound config: {e}",
                        r.name
                    ));
                }
            }
            let (drone, gs) = (fleet_of(&g.rigs[DRONE]), fleet_of(&g.rigs[GS]));
            let registry = u64::from(issued[DRONE].fleet_slot);
            let heard = match (drone, gs.and_then(|f| u16::try_from(f.0).ok())) {
                (Some((fleet, slot)), Some(ground)) => {
                    fleet == u64::from(ground)
                        || (ados_link_model::config::provisional_fleet(ground).map(u64::from)
                            == Some(fleet)
                            && slot == u64::from(ados_link_model::config::FIRST_DRONE_SLOT))
                }
                _ => false,
            };
            if drone.map(|f| f.1) != Some(registry) || !heard {
                breaks.push(format!(
                    "bound drone holds fleet/slot {drone:?}; the ground holds fleet {:?}, slot {registry}",
                    gs.map(|f| f.0)
                ));
            }
        }
        outcome
    };
    record(w, breaks);
    outcome
}
