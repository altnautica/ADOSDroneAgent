//! Putting one [`FleetMembers`] together out of what was just measured.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Instant;

use ados_config::fleet_policy::FleetPolicy;
use ados_groundlink::{FleetRegistry, FleetSlot};
use ados_link_model::encoder::VideoTier;
use ados_link_model::fleet_members::{
    Bearer, FleetMember, FleetMembers, FleetSummary, HotspotView, MemberVideo, RadioAdapterView,
    RadioGroupView, ReservedSlot, FLEET_MEMBERS_VERSION,
};
use ados_net::fleet_router::FleetRouter;
use ados_net::managers::RadioStatus;
use ados_protocol::radio_groups::{MoveState, RadioGroupStatus, RadioGroupsDoc};

use super::air::{RadioAir, StationAir};
use super::identity::Identity;
use super::poll::Telemetry;
use super::radio::RadioFacts;
use super::router::{self, OnRouter, Track};
use super::video::VideoSampler;
use crate::routes::gs_fleet_bearer::phase::Phase;

/// Everything one document is built from.
pub struct Facts<'a> {
    pub slots: &'a [FleetSlot],
    /// The slots no drone may get, as [`reserved_slots`] reads them.
    pub reserved: &'a [ReservedSlot],
    /// The hotspot radios as their manager reports them.
    pub radios: &'a [RadioStatus],
    /// The operator's router, `None` while it is switched off.
    pub router: Option<&'a FleetRouter>,
    /// Each radio's figures, by interface.
    pub air: &'a HashMap<String, RadioAir>,
    /// The MAC behind each hotspot address.
    pub macs: &'a HashMap<Ipv4Addr, String>,
    /// Whether a drone answers over Wi-Fi now.
    pub on_wifi: &'a dyn Fn(&str) -> bool,
    /// The last thing each drone said over Wi-Fi, however long ago.
    pub telemetry: &'a HashMap<String, Telemetry>,
    /// How each drone's status polls went.
    pub tracks: &'a HashMap<String, Track>,
    pub radio: &'a RadioFacts,
    /// Each drone's system id, by device id.
    pub ids: &'a HashMap<String, Identity>,
    /// The radio groups the receive plane runs, `None` without a radio.
    pub groups: Option<&'a RadioGroupsDoc>,
    pub video: &'a VideoSampler,
    pub detections_hz: &'a HashMap<String, f64>,
    pub policy: &'a FleetPolicy,
    pub now: Instant,
}

/// One pass's measurements.
#[derive(Debug, Clone, Default)]
pub struct Composed {
    /// The document, with every drone's link, tier and focus left for
    /// [`FleetControl::view`](super::FleetControl::view) to fill in: each drone
    /// carries what was read on its Wi-Fi link.
    pub doc: FleetMembers,
    /// What comes from each drone over the radio, in the order of the document.
    pub by_radio: Vec<MemberVideo>,
    /// What each drone is doing, in the same order.
    pub phases: Vec<Option<Phase>>,
    /// What is known of each drone's link over the operator's router, in the same
    /// order; `None` for one that did not join over it.
    pub on_router: Vec<Option<OnRouter>>,
}

pub fn compose(f: &Facts<'_>) -> Composed {
    let (members, phases): (Vec<FleetMember>, Vec<Option<Phase>>) =
        f.slots.iter().map(|slot| member(f, slot)).unzip();
    let groups = f.groups.iter().flat_map(|doc| &doc.groups);
    let on_router = |slot: &FleetSlot| {
        let track = f.tracks.get(&slot.device_id);
        slot.via_router().then(|| OnRouter {
            track: track.cloned().unwrap_or_default(),
            answers: live(f, slot).is_some(),
        })
    };
    let on_router: Vec<Option<OnRouter>> = f.slots.iter().map(on_router).collect();
    Composed {
        by_radio: f
            .slots
            .iter()
            .map(|slot| f.video.by_radio(slot.slot, f.now))
            .collect(),
        phases,
        doc: FleetMembers {
            hotspots: f.radios.iter().map(|r| hotspot(f, r)).collect(),
            radio_groups: groups.map(radio_group).collect(),
            reserved: f.reserved.to_vec(),
            router: f.router.map(|r| router::view(r, &on_router)),
            selected: None,
            summary: FleetSummary {
                drones: members.len() as u32,
                focus_max: f.policy.max_focus,
                ..Default::default()
            },
            v: FLEET_MEMBERS_VERSION,
            members,
        },
        on_router,
    }
}

/// What the drone on `slot` last said, while it answers over Wi-Fi: it is not
/// current any more afterwards.
fn live<'a>(f: &Facts<'a>, slot: &FleetSlot) -> Option<&'a Telemetry> {
    let said = f.telemetry.get(&slot.device_id);
    said.filter(|_| (f.on_wifi)(&slot.device_id))
}

fn radio_group(group: &RadioGroupStatus) -> RadioGroupView {
    let adapters = group.adapters.iter().map(|a| RadioAdapterView {
        id: a.id.clone(),
        role: a.role.clone(),
        up: a.up,
    });
    RadioGroupView {
        adapters: adapters.collect(),
        busy_pct: group.busy_pct,
        channel: u16::from(group.channel),
        drones: group.drones.len() as u32,
        id: group.id.clone(),
        loss_pct: group.loss_pct,
    }
}

/// How long a stream has to have stopped before another one is named instead:
/// the readings are a second apart, and so are the pictures of the lowest tier.
const STOPPED_MS: u64 = 3000;

/// Make `video`, read on a drone's Wi-Fi link, name what plays now: the stream
/// of the link that carries it, or the other one while only that has pictures.
/// A viewer therefore keeps a picture until the next link's is there.
pub fn pick_video(video: &mut MemberVideo, by_radio: &MemberVideo, bearer: Bearer) {
    let plays = |v: &MemberVideo| v.last_frame_age_ms.is_some_and(|age| age < STOPPED_MS);
    let radio = match bearer {
        Bearer::Rtl => plays(by_radio) || !plays(video),
        Bearer::Wifi | Bearer::None => plays(by_radio) && !plays(video),
    };
    if radio && by_radio.grid_path.is_some() {
        video.clone_from(by_radio);
    }
}

/// A registered drone nothing is known about yet.
pub fn unheard(slot: &FleetSlot) -> FleetMember {
    FleetMember {
        ap_id: None,
        armed: None,
        battery_pct: None,
        bearer: Bearer::None,
        detections_hz: None,
        device_id: slot.device_id.clone(),
        focus: false,
        group: None,
        last_seen_ms: None,
        link_note: None,
        moving: false,
        name: display_name(slot),
        retry_pct: None,
        rx_mbps: None,
        signal_dbm: None,
        slot: slot.slot,
        system_id: None,
        system_id_conflict: false,
        tier: VideoTier::default(),
        tier_pinned: false,
        via_router: slot.via_router(),
        video: Default::default(),
    }
}

/// Whether a group move in `state` still goes on.
fn under_way(state: MoveState) -> bool {
    match state {
        MoveState::Preparing | MoveState::Ready => true,
        MoveState::Arrived | MoveState::Returned => false,
    }
}

/// The slots kept back for removed drones that did not confirm.
pub fn reserved_slots(registry: &FleetRegistry) -> Vec<ReservedSlot> {
    registry
        .reserved()
        .map(|(slot, removed)| ReservedSlot {
            device_id: slot.device_id.clone(),
            name: display_name(slot),
            reason: removed.reason.clone(),
            removed_at_ms: removed.at_ms,
            slot: slot.slot,
        })
        .collect()
}

fn display_name(slot: &FleetSlot) -> String {
    slot.name.clone().unwrap_or_else(|| slot.device_id.clone())
}

/// The hotspot radio a drone's address is associated to, and its figures there.
fn station<'a>(f: &Facts<'a>, slot: &FleetSlot) -> Option<(&'a str, StationAir)> {
    let mac = f.macs.get(&slot.lan.as_ref()?.addr)?;
    f.radios.iter().find_map(|radio| {
        let stations = f.air.get(radio.iface.as_ref()?)?.stations.as_ref()?;
        Some((radio.id.as_str(), *stations.get(mac)?))
    })
}

/// The note of a drone that ignores what this station sends it over the radio.
const OUTDATED_NOTE: &str =
    "Update this drone: its software is too old to take commands over the radio.";

fn member(f: &Facts<'_>, slot: &FleetSlot) -> (FleetMember, Option<Phase>) {
    let id = &slot.device_id;
    let said = f.telemetry.get(id);
    let heard = f.radio.peers.get(id);
    let live = live(f, slot);
    let identity = f.ids.get(id).copied().unwrap_or_default();
    let relayed = f.radio.vehicles.get(&slot.slot);
    let armed = live
        .and_then(|t| t.armed)
        .or(heard.and_then(|p| p.armed))
        .or(relayed.and_then(|v| v.armed));
    // This station has no radio on the router, so there the drone's own figures
    // stand in.
    let (ap_id, air) = match live {
        None => (None, StationAir::default()),
        Some(said) if slot.via_router() => (None, router::air(&said.wifi)),
        Some(_) => station(f, slot).map_or_else(Default::default, |(id, air)| (Some(id), air)),
    };
    let phase = live
        .map(|t| t.phase)
        .unwrap_or_else(|| relayed.and_then(|v| v.phase));
    let member = FleetMember {
        ap_id: ap_id.map(str::to_string),
        armed,
        battery_pct: live
            .and_then(|t| t.battery_pct)
            .or(relayed.and_then(|v| v.battery_pct)),
        detections_hz: f.detections_hz.get(id).copied(),
        group: f
            .groups
            .filter(|doc| !doc.groups.is_empty())
            .map(|_| slot.group_id().to_string()),
        moving: f
            .groups
            .iter()
            .flat_map(|doc| &doc.moves)
            .any(|m| m.slot == slot.slot && under_way(m.state)),
        // The link's own note is laid over this one.
        link_note: live.and_then(|t| t.system_id_note.clone()).or_else(|| {
            let outdated = heard.is_some_and(|p| p.outdated);
            outdated.then(|| OUTDATED_NOTE.to_owned())
        }),
        last_seen_ms: said.map(|t| t.at_ms).max(heard.map(|p| p.last_seen_ms)),
        retry_pct: air.retry_pct,
        rx_mbps: air.rx_mbps,
        signal_dbm: air.signal_dbm,
        system_id: identity.system_id,
        system_id_conflict: identity.shared,
        video: f.video.member(slot.slot, f.now),
        ..unheard(slot)
    };
    (member, phase)
}

fn hotspot(f: &Facts<'_>, radio: &RadioStatus) -> HotspotView {
    let air = radio.iface.as_ref().and_then(|iface| f.air.get(iface));
    HotspotView {
        bssid: radio.bssid.clone(),
        busy_pct: air.and_then(|a| a.busy_pct),
        channel: radio.channel,
        error: radio.error.clone(),
        id: radio.id.clone(),
        iface: radio.iface.clone(),
        max_stations: radio.max_stations,
        standard: radio.standard.clone(),
        stations: air
            .and_then(|a| a.stations.as_ref())
            .map(|s| s.len() as u32),
        up: radio.up,
        width_mhz: radio.width_mhz,
    }
}
