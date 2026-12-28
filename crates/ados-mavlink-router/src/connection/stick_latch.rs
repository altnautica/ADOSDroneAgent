//! One stick source per vehicle.
//!
//! Every ground station sends its sticks (`MANUAL_CONTROL`,
//! `RC_CHANNELS_OVERRIDE`) as the same system id, so a flight controller fed
//! by two of them alternates between two stick positions. The first client
//! connection to send sticks to a vehicle holds them until it has sent none
//! for [`STICK_LATCH_EXPIRY`]; another connection's stick frames are dropped
//! and counted meanwhile. Every other frame passes.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ados_protocol::aux_mux::DroneAddress;
use ados_protocol::ipc::IpcPeer;
use ados_protocol::mavlink::{msg_id, payload, Frames};

use super::status::steady_now;
use super::{locked, ClientOrigin, FcConnection};
use crate::follow_beacon::LinkId;
use crate::pilot_link::PILOT_INJECTOR;

/// A holder silent for this long gives the sticks up.
pub const STICK_LATCH_EXPIRY: Duration = Duration::from_secs(1);

const MSG_MANUAL_CONTROL: u32 = 69;
const MSG_RC_CHANNELS_OVERRIDE: u32 = 70;

/// Who hands the router a client write: where the bytes came from, and the
/// connection they arrived on (`None` for the router's own sends).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub origin: ClientOrigin,
    pub link: Option<LinkId>,
    /// This node's own services produced the bytes (the router, the control
    /// front, the pilot), so the agent's signing key speaks for them.
    pub node: bool,
    /// The drone of the fleet the client named, which everything it sends is
    /// for.
    pub drone: Option<DroneAddress>,
}

impl Caller {
    /// The router itself.
    pub fn router() -> Self {
        Self {
            origin: ClientOrigin::Trusted,
            link: None,
            node: true,
            drone: None,
        }
    }

    /// The writer `peer` on the MAVLink socket. One that forwards bytes from
    /// off the node or from a plugin, or that declares itself an injector other
    /// than the pilot, is not one of this node's own services.
    pub fn of_ipc(peer: &IpcPeer) -> Self {
        let service = peer
            .injector
            .as_ref()
            .is_none_or(|c| c.client_id == PILOT_INJECTOR);
        Self {
            origin: ClientOrigin::from_ipc_peer(peer),
            link: Some(LinkId::Ipc(peer.conn)),
            node: service && !peer.off_box_source && !peer.plugin_relay,
            drone: None,
        }
    }
}

impl From<ClientOrigin> for Caller {
    fn from(origin: ClientOrigin) -> Self {
        Self {
            origin,
            link: None,
            node: false,
            drone: None,
        }
    }
}

impl From<(ClientOrigin, LinkId)> for Caller {
    fn from((origin, link): (ClientOrigin, LinkId)) -> Self {
        Self {
            origin,
            link: Some(link),
            node: false,
            drone: None,
        }
    }
}

/// The aircraft a stick frame is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Vehicle {
    /// This node's own flight controller, whatever id a client writes.
    Local,
    /// A drone of the fleet.
    Drone(DroneAddress),
    /// A system id no one drone of the fleet is known by.
    System(u8),
}

/// Who holds one vehicle's sticks.
#[derive(Debug, Clone, Copy)]
struct Holder {
    vehicle: Vehicle,
    link: Option<LinkId>,
    heard_at: Instant,
}

impl Holder {
    fn live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard_at) < STICK_LATCH_EXPIRY
    }
}

/// The stick holders and the frames dropped for them.
#[derive(Debug, Default)]
pub(crate) struct StickLatch {
    holders: Mutex<Vec<Holder>>,
    dropped: AtomicU64,
}

impl StickLatch {
    /// The bytes of `link`'s write that may go on: `data` without the stick
    /// frames for a vehicle another connection holds. `vehicle` says which one a
    /// frame that names a system id is for. Bytes that are not whole frames pass
    /// untouched.
    pub(super) fn admit<'a>(
        &self,
        data: &'a [u8],
        link: Option<LinkId>,
        vehicle: impl Fn(u8) -> Vehicle,
        now: Instant,
    ) -> Cow<'a, [u8]> {
        if !Frames::new(data).any(|f| stick_target(f).is_some()) {
            return Cow::Borrowed(data);
        }
        let mut kept = Vec::with_capacity(data.len());
        let mut dropped = 0;
        let mut frames = Frames::new(data);
        for frame in frames.by_ref() {
            match stick_target(frame) {
                Some(t) if !self.hold(vehicle(t), link, now) => dropped += 1,
                _ => kept.extend_from_slice(frame),
            }
        }
        if dropped == 0 {
            return Cow::Borrowed(data);
        }
        kept.extend_from_slice(frames.rest());
        self.dropped.fetch_add(dropped, Ordering::Relaxed);
        tracing::debug!(
            dropped,
            link = ?link.map(LinkId::label),
            "client_stick_frames_dropped_other_source_holds"
        );
        Cow::Owned(kept)
    }

    /// `link` sends sticks to `vehicle` at `now`: whether it holds them.
    fn hold(&self, vehicle: Vehicle, link: Option<LinkId>, now: Instant) -> bool {
        let mut holders = locked(&self.holders);
        holders.retain(|h| h.live(now));
        match holders.iter_mut().find(|h| h.vehicle == vehicle) {
            Some(h) if h.link != link => false,
            Some(h) => {
                h.heard_at = now;
                true
            }
            None => {
                holders.push(Holder {
                    vehicle,
                    link,
                    heard_at: now,
                });
                true
            }
        }
    }

    /// Stick frames dropped because another connection held the vehicle's
    /// sticks. Cumulative.
    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The connections holding sticks at `now`: `{"link", "slot", "system"}`
    /// each. `slot` is the drone's fleet slot, `system` the id of an aircraft
    /// that is known by nothing else, and both are null for the local flight
    /// controller.
    fn holders(&self, now: Instant) -> serde_json::Value {
        locked(&self.holders)
            .iter()
            .filter(|h| h.live(now))
            .map(|h| {
                let (slot, system) = match h.vehicle {
                    Vehicle::Local => (None, None),
                    Vehicle::Drone(d) => (Some(d.slot), None),
                    Vehicle::System(id) => (None, Some(id)),
                };
                serde_json::json!({
                    "link": h.link.map_or_else(|| "router".to_owned(), LinkId::label),
                    "slot": slot,
                    "system": system,
                })
            })
            .collect()
    }
}

impl FcConnection {
    /// Client stick frames dropped because another connection held the
    /// vehicle's sticks. Cumulative.
    pub fn stick_frames_dropped(&self) -> u64 {
        self.sticks.dropped()
    }

    /// The client connections holding sticks now.
    pub fn stick_sources(&self) -> serde_json::Value {
        self.sticks.holders(steady_now())
    }
}

/// The system id a stick frame is addressed to; `None` for any other frame.
fn stick_target(frame: &[u8]) -> Option<u8> {
    let at = match msg_id(frame)? {
        MSG_MANUAL_CONTROL => 10,
        MSG_RC_CHANNELS_OVERRIDE => 16,
        _ => return None,
    };
    // MAVLink 2 trims trailing zero bytes.
    Some(payload(frame)?.get(at).copied().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::mavlink::ardupilotmega::{
        MavMessage, HEARTBEAT_DATA, MANUAL_CONTROL_DATA, RC_CHANNELS_OVERRIDE_DATA,
    };
    use ados_protocol::mavlink::{serialize_v2, MavHeader};

    const A: Option<LinkId> = Some(LinkId::Ws(1));
    const B: Option<LinkId> = Some(LinkId::Ws(2));

    fn own(_: u8) -> Vehicle {
        Vehicle::Local
    }

    fn frame(m: MavMessage) -> Vec<u8> {
        let gcs = MavHeader {
            system_id: 255,
            component_id: 190,
            sequence: 0,
        };
        serialize_v2(gcs, &m).unwrap()
    }

    fn sticks(target: u8) -> Vec<u8> {
        frame(MavMessage::MANUAL_CONTROL(MANUAL_CONTROL_DATA {
            x: 500,
            target,
            ..Default::default()
        }))
    }

    fn rc_override(target_system: u8) -> Vec<u8> {
        frame(MavMessage::RC_CHANNELS_OVERRIDE(
            RC_CHANNELS_OVERRIDE_DATA {
                chan1_raw: 1700,
                target_system,
                ..Default::default()
            },
        ))
    }

    #[test]
    fn the_first_source_holds_the_sticks_until_a_second_of_silence() {
        let l = StickLatch::default();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let s = sticks(1);
        assert_eq!(&*l.admit(&s, A, own, at(0)), &s[..]);
        assert!(l.admit(&s, B, own, at(20)).is_empty());
        // Any stick message and any address: one local flight controller.
        assert!(l.admit(&rc_override(0), B, own, at(40)).is_empty());
        assert_eq!(l.dropped(), 2);
        assert_eq!(
            l.holders(at(40)),
            serde_json::json!([{"link": "ws-1", "slot": null, "system": null}])
        );
        assert_eq!(&*l.admit(&s, A, own, at(900)), &s[..]);
        assert!(
            l.admit(&s, B, own, at(1899)).is_empty(),
            "the holder's own frames keep it, the other's do not end it"
        );
        assert_eq!(l.holders(at(1900)), serde_json::json!([]));
        assert_eq!(&*l.admit(&s, B, own, at(1900)), &s[..]);
        assert!(l.admit(&s, A, own, at(1920)).is_empty());
    }

    #[test]
    fn each_relayed_vehicle_has_its_own_holder() {
        let l = StickLatch::default();
        let now = Instant::now();
        let (one, two) = (sticks(1), sticks(2));
        assert_eq!(&*l.admit(&one, A, Vehicle::System, now), &one[..]);
        assert_eq!(&*l.admit(&two, B, Vehicle::System, now), &two[..]);
        assert!(l.admit(&rc_override(2), A, Vehicle::System, now).is_empty());
        assert!(l.admit(&one, B, Vehicle::System, now).is_empty());
    }

    #[test]
    fn two_drones_on_one_id_have_a_holder_each() {
        let l = StickLatch::default();
        let now = Instant::now();
        let s = sticks(1);
        let drone = |slot| move |_| Vehicle::Drone(DroneAddress::new(slot, "drone-0001"));
        assert_eq!(&*l.admit(&s, A, drone(1), now), &s[..]);
        assert_eq!(&*l.admit(&s, B, drone(2), now), &s[..]);
        assert!(l.admit(&s, B, drone(1), now).is_empty());
    }

    #[test]
    fn a_dropped_stick_frame_takes_nothing_else_with_it() {
        let l = StickLatch::default();
        let now = Instant::now();
        l.admit(&sticks(1), A, own, now);
        let heartbeat = frame(MavMessage::HEARTBEAT(HEARTBEAT_DATA::default()));
        let mut write = heartbeat.clone();
        write.extend(sticks(1));
        write.extend(&heartbeat);
        write.extend([0xFD, 0x01]);
        let mut want = heartbeat.clone();
        want.extend(&heartbeat);
        want.extend([0xFD, 0x01]);
        assert_eq!(&*l.admit(&write, B, own, now), &want[..]);
        // Bytes with no stick frame are never touched.
        assert!(matches!(l.admit(&heartbeat, B, own, now), Cow::Borrowed(_)));
    }
}
