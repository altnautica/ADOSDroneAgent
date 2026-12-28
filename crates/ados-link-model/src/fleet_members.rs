//! The ground station's view of its fleet: every hotspot, every radio group and
//! every drone, with how each drone is reached right now.
//!
//! `ados-control` builds one [`FleetMembers`] a second, serves it at `GET
//! /api/v1/ground-station/fleet/members` and publishes it as the
//! `fleet-members` sidecar, which every other process on the box reads for a
//! drone's bearer. A value that could not be read is `null`, never zero.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::encoder::VideoTier;

/// The document's version, as `v` and as the sidecar's.
pub const FLEET_MEMBERS_VERSION: u8 = 1;

/// The link that carries a drone's traffic to the ground station.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Bearer {
    /// The ground station's own hotspot, or the operator's router.
    Wifi,
    /// The long-range radio.
    Rtl,
    /// Not heard on either.
    #[default]
    None,
}

/// The whole document. Fields in sorted wire order.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FleetMembers {
    pub hotspots: Vec<HotspotView>,
    /// Every registered drone, in slot order.
    pub members: Vec<FleetMember>,
    /// The long-range radio's channel groups; empty without one.
    pub radio_groups: Vec<RadioGroupView>,
    /// The slots of removed drones that did not confirm, in slot order. No new
    /// drone gets one.
    pub reserved: Vec<ReservedSlot>,
    /// The operator's Wi-Fi router, `null` while the fleet does not use one.
    pub router: Option<RouterView>,
    /// The drone the ground station's own cockpit, controller and screens are
    /// about: the operator's choice, else the only drone. `null` with several
    /// and none chosen.
    pub selected: Option<String>,
    pub summary: FleetSummary,
    pub v: u8,
}

/// The slot of a drone that was removed and did not confirm: it may still hold
/// the fleet's radio key and answer on the slot. Fields in sorted wire order.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReservedSlot {
    pub device_id: String,
    pub name: String,
    /// Why it did not confirm, in words for the operator.
    pub reason: String,
    pub removed_at_ms: u64,
    pub slot: u8,
}

/// The counts a header shows.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FleetSummary {
    pub drones: u32,
    /// The most drones that can be in focus at once.
    pub focus_max: u8,
    pub focus_used: u8,
    pub offline: u32,
    pub rtl: u32,
    pub wifi: u32,
}

/// One hotspot radio.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct HotspotView {
    pub bssid: Option<String>,
    /// Share of the last two seconds the channel was busy, 0-100.
    pub busy_pct: Option<f64>,
    pub channel: u16,
    /// Why the radio is not up, in words an operator can act on.
    pub error: Option<String>,
    /// The id of its entry in `network.hotspot.radios`.
    pub id: String,
    pub iface: Option<String>,
    pub max_stations: u32,
    pub standard: String,
    pub stations: Option<u32>,
    pub up: bool,
    pub width_mhz: u16,
}

/// The operator's Wi-Fi router and what its access points carry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RouterView {
    /// This ground station's address on it, `null` while it has none.
    pub addr: Option<Ipv4Addr>,
    /// The access points its drones say they are on, by id.
    pub aps: Vec<RouterApView>,
    /// Why drones cannot use it, in words an operator can act on.
    pub problem: Option<String>,
    pub ssid: String,
}

/// One access point of the router, as its drones report it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RouterApView {
    pub bssid: String,
    /// How many quality steps its drones send less because of it.
    pub down: u32,
    pub drones: u32,
    /// `router-` and the BSSID without its colons.
    pub id: String,
}

/// One channel of the long-range radio and the adapters on it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RadioGroupView {
    pub adapters: Vec<RadioAdapterView>,
    pub busy_pct: Option<f64>,
    pub channel: u16,
    pub drones: u32,
    pub id: String,
    pub loss_pct: Option<f64>,
}

/// One long-range radio adapter.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RadioAdapterView {
    pub id: String,
    /// `rxtx` or `rx`.
    pub role: String,
    pub up: bool,
}

/// One drone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FleetMember {
    /// The id of the hotspot radio it is on; `null` on the operator's router.
    pub ap_id: Option<String>,
    pub armed: Option<bool>,
    /// Charge left, 0-100.
    pub battery_pct: Option<f64>,
    pub bearer: Bearer,
    /// Detection batches a second arriving from it.
    pub detections_hz: Option<f64>,
    pub device_id: String,
    pub focus: bool,
    /// The long-range radio group it is on.
    pub group: Option<String>,
    /// When it was last heard on any link, in unix milliseconds.
    pub last_seen_ms: Option<u64>,
    /// What an operator should know about its link: why it is on the radio, or
    /// that it has no second link. `null` when there is nothing to say.
    pub link_note: Option<String>,
    /// It is changing its long-range radio group.
    pub moving: bool,
    pub name: String,
    /// Share of the last two seconds' transmissions to it that were retries,
    /// 0-100.
    pub retry_pct: Option<f64>,
    /// The rate its transmitter last used, in Mbps.
    pub rx_mbps: Option<f64>,
    pub signal_dbm: Option<i32>,
    pub slot: u8,
    /// Its autopilot's MAVLink system id, once a heartbeat was heard.
    pub system_id: Option<u8>,
    /// Another drone's autopilot uses the same system id. This station and
    /// Mission Control name drones by device id and are not affected; a program
    /// that addresses one by that id is refused.
    pub system_id_conflict: bool,
    /// What it streams on the link that carries it: `main` in focus, and over
    /// the long-range radio only while its channel has the room.
    pub tier: VideoTier,
    /// An operator fixed the tier; the quality controller leaves it alone.
    pub tier_pinned: bool,
    /// It joined over the operator's router. Its signal, rate and retries are
    /// then its own figures, for what it receives from and sends to the router.
    pub via_router: bool,
    pub video: MemberVideo,
}

/// What of a drone's video reaches the ground station.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MemberVideo {
    pub grid_kbps: Option<f64>,
    /// The camera name `/whep` plays the always-on stream by now, `null` while
    /// the drone has none. Over the long-range radio there is one stream, and
    /// both names are its.
    pub grid_path: Option<String>,
    pub last_frame_age_ms: Option<u64>,
    pub main_kbps: Option<f64>,
    /// The camera name `/whep` plays the full-quality stream by.
    pub main_path: Option<String>,
}

/// The media path that carries `slot`'s always-on stream.
pub fn grid_path(slot: u8) -> String {
    format!("d{slot:02}-grid")
}

/// The media path that carries `slot`'s full-quality stream, pulled while
/// somebody watches it.
pub fn main_path(slot: u8) -> String {
    format!("d{slot:02}-main")
}

/// The media path that carries what `slot` sends over the long-range radio.
pub fn rtl_path(slot: u8) -> String {
    format!("d{slot:02}-rtl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_its_slot_and_holds_no_dot() {
        assert_eq!(grid_path(3), "d03-grid");
        assert_eq!(main_path(24), "d24-main");
        assert_eq!(rtl_path(1), "d01-rtl");
    }

    #[test]
    fn the_document_round_trips_and_unknowns_are_null() {
        let member = FleetMember {
            ap_id: None,
            armed: None,
            battery_pct: None,
            bearer: Bearer::Wifi,
            detections_hz: None,
            device_id: "drone-0001".into(),
            focus: false,
            group: None,
            last_seen_ms: None,
            link_note: None,
            moving: false,
            name: "ados-0001".into(),
            retry_pct: None,
            rx_mbps: None,
            signal_dbm: None,
            slot: 1,
            system_id: None,
            system_id_conflict: false,
            tier: VideoTier::Grid,
            tier_pinned: false,
            via_router: false,
            video: MemberVideo::default(),
        };
        let doc = FleetMembers {
            members: vec![member],
            v: FLEET_MEMBERS_VERSION,
            ..Default::default()
        };
        let wire = serde_json::to_value(&doc).unwrap();
        assert_eq!(wire["members"][0]["bearer"], "wifi");
        assert_eq!(wire["members"][0]["tier"], "grid");
        assert!(wire["members"][0]["signal_dbm"].is_null());
        assert_eq!(serde_json::from_value::<FleetMembers>(wire).unwrap(), doc);
    }
}
