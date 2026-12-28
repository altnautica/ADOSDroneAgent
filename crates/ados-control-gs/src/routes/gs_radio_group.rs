//! Moving a drone from one radio group of this station to another.
//!
//! The receive plane holds the groups and follows the move
//! ([`ados_groundlink::groups`]); the drone changes channel by itself and goes
//! back by itself when it does not hear this station on the new one. This is the
//! part between them:
//!
//! 1. the new group is told to listen for the drone, and is waited for;
//! 2. the drone is asked, over the link it has now;
//! 3. the receive plane says on which channel it was heard after it decided;
//! 4. only then does the registry name the new group.
//!
//! ## When something is lost
//!
//! Three things hold the state: the receive plane (which groups listen), the
//! registry (which group the drone is on) and the drone (which channel it is on).
//! Whatever is lost, two rules bring them together. The drone settles only where
//! it hears the station, and says where it is, every ten seconds, for good. And
//! every group listens for a drone that was quiet for a minute or has not been
//! heard since the receive plane started, and takes it for where it is heard.
//!
//! | Lost or restarted | The drone | The station |
//! |---|---|---|
//! | the receive plane does not answer `begin` | was not asked, stays | forgets the move after 30 s |
//! | this service, before the drone was asked | was not asked, stays | hears it on the old channel, or forgets the move |
//! | the request to the drone | was not asked, stays | no answer proves nothing: hears it on the old channel |
//! | the request waits in the drone | refuses it after 2 s, stays | the refusal ends the move; without one, hears it on the old channel |
//! | the drone's answer | goes | no answer proves nothing: hears it on the new channel |
//! | the station's beacons on the new channel | goes back after 3 s | hears it on the old channel |
//! | the drone's beacons from the new channel | stays | both groups listen, then all do, until one is heard |
//! | this service, after the drone was asked | goes | [`settle_arrivals`] writes the registry when it runs again |
//! | the receive plane, during the move | goes, or back after 3 s | takes the move up again from its own file |
//! | the station's power, at any step | stays where it settled | every group listens for every drone until it is heard |
//! | the registry write | stays | is written again every 2 s |
//! | the drone's radio service or its power | comes up on its last saved home | every group listens for it once it is quiet |
//! | the new channel itself, later | after 2 min looks on its pairing channel | the first group listens for it there |

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};
use ados_link_model::fleet_members::Bearer;
use ados_protocol::commands::GroundlinkCommand;
use ados_protocol::radio_groups::{
    GroupMove, MoveState, RadioGroupsDoc, DRONE_MOVE_PATH, MOVE_ANSWERED_WITHIN,
    MOVE_SETTLES_WITHIN,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::gs_cmd::groundlink_cmd_within;
use super::gs_fleet_members::actions::{lane_to, MoveResult};
use super::gs_fleet_members::fleet_control;
use super::gs_fleet_members::lane::Answer;
use super::gs_wfb_pair::fleet_registry_write;

/// Who wants the drone moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskedBy {
    /// Refused while the drone is armed.
    Operator,
    /// The balance of the airtime, which moves a drone in steady flight too.
    Balancer,
}

/// The receive plane answers a step of a move from memory.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the new group may take: its transmitters may have to start again.
const READY_WITHIN: Duration = Duration::from_secs(12);
/// Bounds the request to the drone over either link.
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after it decided the drone is waited for. It beacons twice a second
/// for ten seconds.
const HEARD_WITHIN: Duration = Duration::from_secs(12);
const _: () = assert!(
    COMMAND_TIMEOUT.as_millis() * 3
        + READY_WITHIN.as_millis()
        + ASK_TIMEOUT.as_millis()
        + MOVE_SETTLES_WITHIN.as_millis()
        + HEARD_WITHIN.as_millis()
        < MOVE_ANSWERED_WITHIN.as_millis()
);
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// How often a finished move nobody waited for is looked for.
const SETTLE_EVERY: Duration = Duration::from_secs(2);

/// How the drone answered.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Going,
    Refused(String),
    /// No answer that says so: it may be going.
    Silent,
}

impl From<Result<Answer, String>> for Asked {
    fn from(answer: Result<Answer, String>) -> Self {
        let Ok(answer) = answer else {
            return Self::Silent;
        };
        let error = answer.body.get("error").and_then(Value::as_str);
        match answer.status {
            200..300 => Self::Going,
            // Only its own word that the radio was never reached is a refusal;
            // any other server error leaves open what the radio did.
            500.. if error != Some("E_RADIO_DOWN") => Self::Silent,
            _ => Self::Refused(answer.reason()),
        }
    }
}

/// What a move works with.
trait Station: Send + Sync {
    fn command(&self, cmd: GroundlinkCommand) -> impl Future<Output = Result<(), String>> + Send;
    /// The groups now; `None` while the receive plane is not running.
    fn groups(&self) -> impl Future<Output = Option<RadioGroupsDoc>> + Send;
    fn ask(&self, body: Value) -> impl Future<Output = Asked> + Send;
    /// Name `group` as the drone's in the registry.
    fn keep(&self, group: &str) -> impl Future<Output = bool> + Send;
    /// The group the registry names for the drone.
    fn kept(&self) -> impl Future<Output = Option<String>> + Send;
    /// Now, in unix milliseconds.
    fn now_ms(&self) -> u64;
}

struct Live {
    state: AppState,
    slot: FleetSlot,
}

impl Station for Live {
    async fn command(&self, cmd: GroundlinkCommand) -> Result<(), String> {
        let reply = groundlink_cmd_within(&cmd, COMMAND_TIMEOUT)
            .await
            .ok_or("The radio receiver does not answer.")?;
        if reply.get("ok") == Some(&Value::Bool(true)) {
            return Ok(());
        }
        let why = reply.get("detail").and_then(Value::as_str);
        Err(why.unwrap_or("The radio receiver refused.").to_owned())
    }

    async fn groups(&self) -> Option<RadioGroupsDoc> {
        offload(|| RadioGroupsDoc::read_fresh(&ados_protocol::paths::run_dir(), SystemTime::now()))
            .await
            .flatten()
    }

    async fn ask(&self, body: Value) -> Asked {
        let Some(lane) = lane_to(&self.state, &fleet_control(), &self.slot) else {
            return Asked::Refused("The drone is not reachable right now.".into());
        };
        let answer = lane.post(DRONE_MOVE_PATH, &body, ASK_TIMEOUT).await;
        tracing::info!(device_id = %self.slot.device_id, ?answer, "radio_group_move_asked");
        answer.into()
    }

    async fn keep(&self, group: &str) -> bool {
        let (id, group) = (self.slot.device_id.clone(), group.to_owned());
        offload(move || keep_group(Path::new(FLEET_REGISTRY_PATH), &id, &group))
            .await
            .unwrap_or(false)
    }

    async fn kept(&self) -> Option<String> {
        let id = self.slot.device_id.clone();
        let slot = offload(move || super::gs_fleet_members::registered(&id)).await??;
        Some(slot.group_id().to_owned())
    }

    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

/// Name `group` as `device_id`'s in the registry at `path`; whether it is.
fn keep_group(path: &Path, device_id: &str, group: &str) -> bool {
    let _write = fleet_registry_write();
    let mut registry = FleetRegistry::load(path);
    if !registry.set_group(device_id, group) {
        return registry
            .slots()
            .any(|s| s.device_id == device_id && s.group_id() == group);
    }
    match registry.persist(path) {
        Ok(()) => {
            tracing::info!(device_id, group, "radio_group_changed");
            true
        }
        Err(e) => {
            tracing::error!(device_id, group, error = %e, "radio_group_not_saved");
            false
        }
    }
}

/// Move the drone on `slot` to radio group `group`: `moved` once this station
/// has heard it there. Takes some seconds, and goes on when the caller gives up.
pub async fn move_to_group(
    state: &AppState,
    slot: &FleetSlot,
    group: &str,
    by: AskedBy,
) -> MoveResult {
    let member = fleet_control().member(slot);
    if by == AskedBy::Operator && member.armed == Some(true) {
        return MoveResult::stays("The drone is armed. Disarm it to move it.");
    }
    if member.bearer == Bearer::None {
        return MoveResult::stays("The drone is not reachable right now.");
    }
    let station = Live {
        state: state.clone(),
        slot: slot.clone(),
    };
    let (number, group) = (slot.slot, group.to_owned());
    tokio::spawn(async move { carry_out(&station, number, &group, by).await })
        .await
        .unwrap_or_else(|_| MoveResult::stays("The move failed. Try again."))
}

async fn carry_out(station: &impl Station, slot: u8, to: &str, by: AskedBy) -> MoveResult {
    let begin = GroundlinkCommand::GroupMoveBegin {
        slot: Some(slot),
        to: Some(to.to_owned()),
    };
    if let Err(why) = station.command(begin).await {
        return MoveResult::stays(why);
    }
    // Neither of these takes the drone anywhere, so the move is forgotten.
    let forget = |why: String| async move {
        let _ = station
            .command(GroundlinkCommand::GroupMoveEnd { slot: Some(slot) })
            .await;
        MoveResult::stays(why)
    };
    let ready = |m: &GroupMove| m.to == to && m.state == MoveState::Ready;
    let Some(channel) = when(station, slot, READY_WITHIN, ready).await else {
        return forget(format!("Radio group {to} did not get ready in time.")).await;
    };
    // From here on the drone may be gone at any moment, answer or not. The
    // latest it can decide moves closer once it has answered.
    let told = |within: Duration| {
        station.command(GroundlinkCommand::GroupMoveTold {
            slot: Some(slot),
            settles_at_ms: Some(station.now_ms() + within.as_millis() as u64),
        })
    };
    if let Err(why) = told(ASK_TIMEOUT + MOVE_SETTLES_WITHIN).await {
        return forget(why).await;
    }
    let ask = json!({
        "group": to, "channel": channel, "automatic": by == AskedBy::Balancer,
    });
    match station.ask(ask).await {
        Asked::Refused(why) => return forget(why).await,
        // Refused only when the drone was heard already.
        Asked::Going => drop(told(MOVE_SETTLES_WITHIN).await),
        Asked::Silent => {}
    }
    let over = |m: &GroupMove| matches!(m.state, MoveState::Arrived | MoveState::Returned);
    let end = settled(station, slot, to, MOVE_SETTLES_WITHIN + HEARD_WITHIN, over).await;
    match end {
        Some(MoveState::Arrived) if station.keep(to).await => MoveResult::moves(),
        Some(MoveState::Arrived) => MoveResult::stays(
            "The drone moved, but its radio group could not be saved. It is tried again.",
        ),
        Some(_) => MoveResult::stays(format!(
            "The drone did not hear this ground station on channel {channel} and went back."
        )),
        None => MoveResult::stays(
            "The drone was not heard after it was asked to move. It is listened for on every channel.",
        ),
    }
}

/// Wait until `slot`'s move is `there`; the channel it goes to.
async fn when(
    station: &impl Station,
    slot: u8,
    within: Duration,
    there: impl Fn(&GroupMove) -> bool + Send,
) -> Option<u8> {
    let give_up = Instant::now() + within;
    while Instant::now() < give_up {
        if let Some(doc) = station.groups().await {
            if let Some(m) = doc.moves.iter().find(|m| m.slot == slot && there(m)) {
                return doc.channel_of(Some(&m.to));
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    None
}

/// Wait until the drone was heard; where its move ended.
async fn settled(
    station: &impl Station,
    slot: u8,
    to: &str,
    within: Duration,
    over: impl Fn(&GroupMove) -> bool + Send,
) -> Option<MoveState> {
    let give_up = Instant::now() + within;
    while Instant::now() < give_up {
        let moves = station.groups().await.map(|doc| doc.moves);
        if let Some(moves) = moves {
            match moves.iter().find(|m| m.slot == slot) {
                Some(m) if over(m) => return Some(m.state),
                Some(_) => {}
                // Finished by `settle_arrivals` meanwhile.
                None if station.kept().await.as_deref() == Some(to) => {
                    return Some(MoveState::Arrived)
                }
                None => {}
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    None
}

/// Name the new group of every drone that arrived while nobody waited for it,
/// for the life of the service.
pub async fn settle_arrivals() {
    let registry = PathBuf::from(FLEET_REGISTRY_PATH);
    let mut tick = tokio::time::interval(SETTLE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let registry = registry.clone();
        offload(move || {
            let run_dir = ados_protocol::paths::run_dir();
            if let Some(doc) = RadioGroupsDoc::read_fresh(&run_dir, SystemTime::now()) {
                keep_arrivals(&registry, &doc);
            }
        })
        .await;
    }
}

fn keep_arrivals(registry: &Path, doc: &RadioGroupsDoc) {
    for m in doc.moves.iter().filter(|m| m.state == MoveState::Arrived) {
        keep_group(registry, &m.device_id, &m.to);
    }
}

#[cfg(test)]
mod air_tests;
#[cfg(test)]
mod tests;
