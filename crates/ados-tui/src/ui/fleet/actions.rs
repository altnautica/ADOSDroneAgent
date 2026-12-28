//! What the operator can do to the fleet: the questions each action asks and
//! the request it sends.

use std::time::Duration;

use ados_protocol::radio_groups::MOVE_ANSWERED_WITHIN;
use serde_json::{json, Value};

use super::{FleetTab, ACTION_TIMEOUT, ROUTE};
use crate::api_path::seg;
use crate::app::Core;
use crate::model::fleet::{radio_label, Bearer, Fleet, Member};
use crate::overlay::{ConfirmState, Overlay, OverlayResult, Ret};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Request};

/// The drone restarts its encoder and waits for a picture before it answers.
const RESTART_TIMEOUT: Duration = Duration::from_secs(45);
/// The ground station goes on with a move when nobody waits for its answer.
const MOVE_TIMEOUT: Duration = MOVE_ANSWERED_WITHIN.saturating_add(Duration::from_secs(5));
/// It asks up to 24 drones one after another, 8 s each.
const REBALANCE_TIMEOUT: Duration = Duration::from_secs(200);
/// It waits up to 25 s for the drone to give up the fleet's radio key.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(30);

/// The tiers an operator can fix, most video first. `main` is what focus gives.
const TIERS: [(&str, &str); 3] = [
    ("grid", "grid   848x480, 15 fps, 800 kbps"),
    ("low", "low    640x360, 10 fps, 600 kbps"),
    ("thumb", "thumb  320x180, 1 fps, 50 kbps"),
];

/// A request whose answer [`FleetTab::reply`] handles under `tag`.
fn request(
    method: &'static str,
    path: impl Into<String>,
    tag: &'static str,
    device_id: &str,
) -> Request {
    let data = json!({ "device_id": device_id });
    Request::new(method, path, ROUTE, Purpose::Page { tag, data }).timeout(ACTION_TIMEOUT)
}

fn device_id(ret: &Ret) -> &str {
    ret.data["device_id"].as_str().unwrap_or_default()
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Where `m` could go: every other hotspot and radio group that is up, as a
/// label and the body that asks for it. A drone on the router does not know
/// the hotspots' network, so only the radio groups are left for it.
fn move_targets(fleet: &Fleet, m: &Member) -> Vec<(String, Value)> {
    let here = |bearer, id: &Option<String>, other: &str| {
        m.bearer == bearer && id.as_deref() == Some(other)
    };
    let channel = |c: Option<u16>| c.map_or(String::new(), |c| format!(", channel {c}"));
    let hotspots = fleet
        .hotspots
        .iter()
        .filter(|h| h.up && !m.via_router && !here(Bearer::Wifi, &m.ap_id, &h.id))
        .map(|h| {
            let label = format!("Hotspot {}{}", radio_label(&h.id), channel(h.channel));
            (label, json!({ "ap_id": h.id }))
        });
    let groups = fleet
        .radio_groups
        .iter()
        .filter(|g| g.adapters.iter().any(|a| a.up) && !here(Bearer::Rtl, &m.group, &g.id))
        .map(|g| {
            let label = format!("RTL {}{}", radio_label(&g.id), channel(g.channel));
            (label, json!({ "group": g.id }))
        });
    hotspots.chain(groups).collect()
}

impl FleetTab {
    /// The selected drone, or a toast that there is none.
    fn target(&self, core: &mut Core) -> Option<Member> {
        let m = self.selected_member().cloned();
        if m.is_none() {
            core.toast(ToastKind::Info, "No drone selected");
        }
        m
    }

    /// Refuse `what` on a drone that is changing its radio group, or was last
    /// known to be armed, however old that reading is: a drone that went quiet
    /// may still be in the air.
    fn refuse(core: &mut Core, m: &Member, what: &str) -> bool {
        let why = match m.armed {
            Some(true) => format!("is armed: disarm it before {what}"),
            _ if m.moving => format!("is still moving: wait before {what}"),
            _ => return false,
        };
        core.toast(ToastKind::Error, format!("{} {why}", m.label()));
        true
    }

    /// Whether nothing current says the drone is disarmed.
    fn arm_unknown(&self, core: &Core, m: &Member) -> bool {
        m.armed.is_none() || self.old(core).is_some()
    }

    /// The drone an overlay asked about, checked again: it may have been armed
    /// or removed while the question was open.
    fn still_safe(&self, core: &mut Core, id: &str, what: &str) -> bool {
        match self.fleet.as_ref().and_then(|f| f.member(id)).cloned() {
            Some(m) => !Self::refuse(core, &m, what),
            None => {
                core.toast(ToastKind::Info, "That drone has left the fleet");
                false
            }
        }
    }

    pub(super) fn toggle_focus(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        if self.focus.holds(&m.device_id) {
            self.focus.release(core, &m.device_id);
        } else {
            self.focus.request(core, &m.device_id);
        }
    }

    /// Put the ground station's own cockpit, controller and screen on the
    /// drone under the cursor.
    pub(super) fn controls_here(&mut self, core: &mut Core) {
        if let Some(m) = self.target(core) {
            Self::select_drone(core, &json!(m.device_id), false);
        }
    }

    /// Take them off whichever drone they are on.
    pub(super) fn controls_off(&mut self, core: &mut Core) {
        Self::select_drone(core, &Value::Null, false);
    }

    /// `device_id` null selects no drone. Without `confirm` the ground station
    /// refuses while its controller flies another, armed drone.
    fn select_drone(core: &mut Core, device_id: &Value, confirm: bool) {
        let asked = json!({"device_id": device_id, "confirm": confirm});
        let purpose = Purpose::Page {
            tag: "select",
            data: asked.clone(),
        };
        let path = "/api/v1/ground-station/fleet/select";
        core.submit(Request::new("POST", path, ROUTE, purpose).body(asked));
    }

    /// The controller is flying an armed drone: ask before taking it off.
    pub(super) fn ask_take_sticks(&self, core: &mut Core, device_id: &Value, why: String) {
        let title = match device_id.as_str() {
            Some(id) => format!("Put station controls on {} anyway?", self.name_of(id)),
            None => "Take station controls off anyway?".into(),
        };
        core.open(Overlay::Confirm(ConfirmState {
            title,
            body: vec![why],
            typed: None,
            input: Default::default(),
            danger: true,
            ret: Ret::new(ROUTE, "select").with(json!({ "device_id": device_id })),
        }));
    }

    pub(super) fn pick_tier(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        let mut items = vec!["automatic".to_string()];
        items.extend(TIERS.iter().map(|(_, label)| label.to_string()));
        let current = TIERS
            .iter()
            .position(|(tier, _)| m.fixed_tier() == Some(tier))
            .map_or(0, |i| i + 1);
        let note = if m.tier_pinned { " (now fixed)" } else { "" };
        core.open(Overlay::picker(
            Ret::new(ROUTE, "tier").with(json!({ "device_id": m.device_id })),
            format!("Video tier of {}{note}", m.label()),
            items,
            current,
        ));
    }

    /// Whether the selected drone has somewhere to move to. Only a drone on
    /// the router loses the hint: for the others it depends on what is up.
    pub fn can_move(&self) -> bool {
        match (&self.fleet, self.selected_member()) {
            (Some(fleet), Some(m)) if m.via_router => !move_targets(fleet, m).is_empty(),
            _ => true,
        }
    }

    pub(super) fn pick_radio(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        if Self::refuse(core, &m, "moving it") {
            return;
        }
        let targets = self
            .fleet
            .as_ref()
            .map_or_else(Vec::new, |f| move_targets(f, &m));
        if targets.is_empty() {
            let why = if m.via_router {
                "No other radio group is up, and a router drone takes no hotspot"
            } else {
                "No other hotspot or radio group is up to move it to"
            };
            core.toast(ToastKind::Info, why);
            return;
        }
        let note = if self.arm_unknown(core, &m) {
            " (arm state unknown)"
        } else {
            ""
        };
        let (labels, bodies): (Vec<String>, Vec<Value>) = targets.into_iter().unzip();
        core.open(Overlay::picker(
            Ret::new(ROUTE, "move").with(json!({"device_id": m.device_id, "to": bodies})),
            format!("Move {}{note} to", m.label()),
            labels,
            0,
        ));
    }

    pub(super) fn restart_video(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        if Self::refuse(core, &m, "restarting its video") {
            return;
        }
        let mut body = vec!["Its picture stops for a few seconds.".to_string()];
        if self.arm_unknown(core, &m) {
            body.push("Its arm state is unknown.".into());
        }
        core.open(Overlay::confirm(
            Ret::new(ROUTE, "restart_video").with(json!({ "device_id": m.device_id })),
            format!("Restart the video of {}?", m.label()),
            body,
        ));
    }

    pub(super) fn ask_name(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        let mut input = Overlay::input(
            Ret::new(ROUTE, "rename").with(json!({ "device_id": m.device_id })),
            "Rename the drone",
            format!("New name for the drone on slot {}", m.slot),
            &m.name,
        );
        input.validate = Some(|name| {
            if name.trim().is_empty() {
                Err("Type a name".into())
            } else {
                Ok(())
            }
        });
        core.open(Overlay::Input(input));
    }

    pub(super) fn ask_remove(&mut self, core: &mut Core) {
        let Some(m) = self.target(core) else { return };
        if Self::refuse(core, &m, "removing it") {
            return;
        }
        let mut body = vec![format!(
            "It gives up slot {} and needs a new join file to come back.",
            m.slot
        )];
        if self.arm_unknown(core, &m) {
            body.push("Its arm state is unknown: make sure it is on the ground.".into());
        }
        core.open(Overlay::Confirm(ConfirmState {
            title: format!("Remove {} from the fleet?", m.label()),
            body,
            typed: None,
            input: Default::default(),
            danger: true,
            ret: Ret::new(ROUTE, "remove").with(json!({ "device_id": m.device_id })),
        }));
    }

    /// The ground station cannot ask the drone to leave: ask before removing
    /// it all the same.
    pub(super) fn ask_remove_unheard(&self, core: &mut Core, id: &str, why: String) {
        core.open(Overlay::Confirm(ConfirmState {
            title: format!("Remove {} without its answer?", self.name_of(id)),
            body: vec![
                why,
                "It keeps the fleet's radio key, so its slot stays reserved until you release it."
                    .into(),
            ],
            typed: None,
            input: Default::default(),
            danger: true,
            ret: Ret::new(ROUTE, "remove_unheard").with(json!({ "device_id": id })),
        }));
    }

    pub(super) fn pick_reserved(&mut self, core: &mut Core) {
        let reserved = self.fleet.as_ref().map_or(&[][..], |f| &f.reserved);
        if reserved.is_empty() {
            core.toast(ToastKind::Info, "No slot is reserved");
            return;
        }
        let labels = reserved
            .iter()
            .map(|r| format!("Slot {}, {}", r.slot, r.name));
        let slots: Vec<u8> = reserved.iter().map(|r| r.slot).collect();
        core.open(Overlay::picker(
            Ret::new(ROUTE, "reserved").with(json!({ "slots": slots })),
            "Free which removed drone's slot?",
            labels.collect(),
            0,
        ));
    }

    /// Ask before the slot goes: the operator vouches for the old drone.
    fn ask_release(&self, core: &mut Core, slot: &Value) {
        core.open(Overlay::Confirm(ConfirmState {
            title: format!("Free slot {slot}?"),
            body: vec![
                "The removed drone may still hold the fleet's radio key. If it flies again with \
                 its old settings, one command could reach two drones."
                    .into(),
            ],
            typed: None,
            input: Default::default(),
            danger: true,
            ret: Ret::new(ROUTE, "release_slot").with(json!({ "slot": slot })),
        }));
    }

    pub(super) fn ask_rebalance(&mut self, core: &mut Core) {
        let Some(fleet) = &self.fleet else { return };
        if fleet.hotspots.iter().filter(|h| h.up).count() < 2 {
            core.toast(
                ToastKind::Info,
                "Fewer than two hotspots are up: nothing to rebalance",
            );
            return;
        }
        let armed = fleet
            .members
            .iter()
            .filter(|m| m.armed == Some(true))
            .count();
        if armed > 0 && armed == fleet.members.len() {
            core.toast(
                ToastKind::Error,
                "Every drone is armed: disarm them before rebalancing",
            );
            return;
        }
        let mut body = vec![
            "Drones move between the hotspots until each carries its share. A drone that \
             moves loses its link for a few seconds."
                .to_string(),
        ];
        if armed > 0 {
            body.push(format!(
                "{armed} armed drone{} will not move.",
                plural(armed)
            ));
        }
        if self.old(core).is_some() {
            body.push("These readings are old: the arm states may have changed.".into());
        }
        core.open(Overlay::confirm(
            Ret::new(ROUTE, "rebalance"),
            "Rebalance the hotspots?",
            body,
        ));
    }

    pub(super) fn overlay_result(&mut self, core: &mut Core, ret: Ret, result: OverlayResult) {
        let id = device_id(&ret);
        match (ret.tag, result) {
            ("tier", OverlayResult::Picked(i)) => {
                let tier = i.checked_sub(1).and_then(|i| TIERS.get(i)).map(|t| t.0);
                let asked = json!({"device_id": id, "tier": tier});
                let purpose = Purpose::Page {
                    tag: "tier",
                    data: asked.clone(),
                };
                let path = "/api/v1/ground-station/fleet/tier";
                core.submit(Request::new("POST", path, ROUTE, purpose).body(asked));
            }
            ("select", OverlayResult::Confirmed) => {
                Self::select_drone(core, &ret.data["device_id"], true);
            }
            ("move", OverlayResult::Picked(i)) => {
                let Some(to) = ret.data["to"].get(i) else {
                    return;
                };
                if self.still_safe(core, id, "moving it") {
                    let path = format!("/api/v1/ground-station/fleet/members/{}/move", seg(id));
                    let asked = request("POST", path, "move", id).body(to.clone());
                    core.submit(asked.timeout(MOVE_TIMEOUT));
                }
            }
            ("restart_video", OverlayResult::Confirmed) => {
                if self.still_safe(core, id, "restarting its video") {
                    let path = format!(
                        "/api/v1/ground-station/fleet/members/{}/restart-video",
                        seg(id)
                    );
                    core.submit(
                        request("POST", path, "restart_video", id).timeout(RESTART_TIMEOUT),
                    );
                    core.toast(ToastKind::Info, "Restarting the video…");
                }
            }
            ("rename", OverlayResult::Text(name)) => {
                let path = format!("/api/v1/ground-station/fleet/members/{}", seg(id));
                core.submit(
                    request("PUT", path, "rename", id).body(json!({ "name": name.trim() })),
                );
            }
            (tag @ ("remove" | "remove_unheard"), OverlayResult::Confirmed) => {
                if self.still_safe(core, id, "removing it") {
                    let force = if tag == "remove" { "" } else { "?force=true" };
                    let path = format!("/api/v1/ground-station/fleet/members/{}{force}", seg(id));
                    core.submit(request("DELETE", path, tag, id).timeout(REMOVE_TIMEOUT));
                }
            }
            ("reserved", OverlayResult::Picked(i)) => {
                if let Some(slot) = ret.data["slots"].get(i) {
                    self.ask_release(core, slot);
                }
            }
            ("release_slot", OverlayResult::Confirmed) => {
                let path = format!("/api/v1/ground-station/fleet/reserved/{}", ret.data["slot"]);
                let purpose = Purpose::Page {
                    tag: "release_slot",
                    data: ret.data.clone(),
                };
                core.submit(Request::new("DELETE", path, ROUTE, purpose).timeout(ACTION_TIMEOUT));
            }
            ("rebalance", OverlayResult::Confirmed) => {
                let path = "/api/v1/ground-station/fleet/rebalance";
                core.submit(request("POST", path, "rebalance", "").timeout(REBALANCE_TIMEOUT));
                core.toast(ToastKind::Info, "Rebalancing the hotspots…");
            }
            ("join_path", OverlayResult::Text(path)) => self.make_join_file(core, &path),
            _ => {}
        }
    }
}
