//! What the pass, the routes and the per-drone tasks share, and the document as
//! it stands between two passes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ados_config::fleet_policy::FleetPolicy;
use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_groundlink::FleetSlot;
use ados_link_model::encoder::VideoTier;
use ados_link_model::fleet_members::{Bearer, FleetMember, FleetMembers, MemberVideo};
use ados_link_model::link_choice::Why;
use ados_link_model::selection;
use ados_protocol::armed::judgement::LOST_ARMED_HOLD;
use parking_lot::{Mutex, RwLock};
use tokio::sync::watch;

use super::compose::{self, Composed};
use super::lane::DroneHttp;
use super::poll::Telemetry;
use super::router::Track;
use crate::routes::gs_fleet_bearer::air::{self, Cost, RadioDrone};
use crate::routes::gs_fleet_bearer::balance::Balancer;
use crate::routes::gs_fleet_bearer::{router_links, Board, Reading};
use crate::routes::gs_fleet_detections::DetectionHub;
use crate::routes::gs_fleet_focus::FocusTable;

/// Said of a drone on Wi-Fi that takes only signed writes.
const SIGNS_NOTE: &str =
    "This drone accepts only signed changes, so its video quality cannot be changed from here.";

/// What the operator reads about a drone whose system id another one uses too.
const SHARED_ID_NOTE: &str = "Another drone uses the same MAVLink system id. Here and in \
     Mission Control each is still controlled on its own; other programs cannot command either.";
/// Beside it while the drone itself says nothing of taking its own.
const RESTART_NOTE: &str = "Switch it off and on: it then takes the number of its slot.";

/// How long after a start a drone that has not answered yet counts as armed. A
/// drone that is there answers within seconds, and one that faded in flight
/// before the start is still in the MAVLink router's snapshot.
const UNASKED_FOR: Duration = Duration::from_secs(15);

/// `note` before what is said about the link.
fn with_note(note: &str, link: Option<String>) -> String {
    match link {
        Some(link) => format!("{note} {link}"),
        None => note.into(),
    }
}

/// A registered drone, and whether the receive plane hears its agent.
pub(super) struct Listed {
    pub device_id: String,
    pub on_radio: bool,
    /// Whether it joined over Wi-Fi, so its agent can be asked.
    pub on_hotspot: bool,
}

/// The drones on the long-range radio and what each may send there.
#[derive(Default)]
struct RadioPlan {
    drones: Vec<RadioDrone>,
    cost: Cost,
    tiers: BTreeMap<String, VideoTier>,
    /// What each drone said its radio sends.
    says: HashMap<String, VideoTier>,
}

/// Several of these locks are held at once only in the order they are listed.
#[derive(Default)]
pub struct FleetControl {
    pub(crate) http: DroneHttp,
    pub(crate) detections: DetectionHub,
    /// The document's file has one writer at a time.
    writing: tokio::sync::Mutex<()>,
    roster: RwLock<Vec<Listed>>,
    measured: RwLock<Option<Composed>>,
    pub(crate) focus: Mutex<FocusTable>,
    pub(crate) bearers: Mutex<Board>,
    pub(crate) balancer: Mutex<Balancer>,
    radio: RwLock<RadioPlan>,
    policy: RwLock<FleetPolicy>,
    /// The tiers an operator fixed, as the registry holds them.
    pins: RwLock<BTreeMap<String, VideoTier>>,
    /// The quality controller's tiers.
    tiers: RwLock<BTreeMap<String, VideoTier>>,
    telemetry: RwLock<HashMap<String, Telemetry>>,
    /// How each drone's status polls went, also while it does not answer.
    tracks: RwLock<HashMap<String, Track>>,
    /// This station's address on the operator's router.
    router_addr: watch::Sender<Option<Ipv4Addr>>,
    /// When this process began to follow the fleet.
    began: OnceLock<Instant>,
    /// When each hotspot drone last said it was armed. One that says it is
    /// disarmed has no entry.
    armed_at: RwLock<HashMap<String, Instant>>,
    /// When each drone was last known to be armed, on either link. One known to
    /// be disarmed has no entry.
    flew_at: RwLock<HashMap<String, Instant>>,
}

impl FleetControl {
    pub(super) fn record_telemetry(&self, device_id: &str, said: Telemetry) {
        let id = device_id.to_string();
        // A drone that stops hearing its autopilot has not said it landed.
        match said.armed {
            Some(true) => drop(self.armed_at.write().insert(id.clone(), Instant::now())),
            Some(false) => drop(self.armed_at.write().remove(&id)),
            None => {}
        }
        self.telemetry.write().insert(id, said);
    }

    /// Have `note` add a poll to what is known of `device_id`'s link.
    pub(super) fn track(&self, device_id: &str, note: impl FnOnce(&mut Track)) {
        note(self.tracks.write().entry(device_id.into()).or_default());
    }

    pub(super) fn tracks(&self) -> HashMap<String, Track> {
        self.tracks.read().clone()
    }

    /// This station has `addr` on the operator's router; `None` while it has none.
    pub(super) fn set_router_addr(&self, addr: Option<Ipv4Addr>) {
        self.router_addr
            .send_if_modified(|held| std::mem::replace(held, addr) != addr);
    }

    /// This station's address on the operator's router, and every change of it.
    pub(super) fn router_addr(&self) -> watch::Receiver<Option<Ipv4Addr>> {
        self.router_addr.subscribe()
    }

    /// The fleet is followed from `now` on.
    pub(super) fn begin(&self, now: Instant) {
        self.began.get_or_init(|| now);
    }

    /// Whether a hotspot drone counts as armed at `now`: its last word on it was
    /// armed, no longer than [`LOST_ARMED_HOLD`] ago, so one that fades in
    /// flight still counts. So does one that has not said anything since this
    /// process started, for [`UNASKED_FOR`]: a restart does not land it.
    pub(super) fn any_armed(&self, now: Instant) -> bool {
        let since = |at: &Instant| now.saturating_duration_since(*at);
        let armed = |at: &Instant| since(at) < LOST_ARMED_HOLD;
        if self.armed_at.read().values().any(armed) {
            return true;
        }
        if self.began.get().is_none_or(|at| since(at) >= UNASKED_FOR) {
            return false;
        }
        let roster = self.roster.read();
        let telemetry = self.telemetry.read();
        let silent = |d: &Listed| {
            let said = telemetry.get(&d.device_id).and_then(|t| t.armed);
            d.on_hotspot && said.is_none()
        };
        self.measured.read().is_none() || roster.iter().any(silent)
    }

    /// Whether `device_id` was armed when that was last known, no longer than
    /// [`LOST_ARMED_HOLD`] before `now`.
    pub(super) fn armed_lately(&self, device_id: &str, now: Instant) -> bool {
        let flew = self.flew_at.read();
        flew.get(device_id)
            .is_some_and(|at| now.saturating_duration_since(*at) < LOST_ARMED_HOLD)
    }

    pub(super) fn telemetry(&self) -> HashMap<String, Telemetry> {
        self.telemetry.read().clone()
    }

    pub(crate) fn max_focus(&self) -> usize {
        usize::from(self.policy.read().max_focus)
    }

    /// Take the registered drones: those heard on the radio, the tiers fixed for
    /// them, and forget every other drone.
    pub(super) fn settle(
        &self,
        policy: &FleetPolicy,
        slots: &[FleetSlot],
        on_radio: &dyn Fn(&str) -> bool,
    ) {
        *self.policy.write() = *policy;
        let listed = |id: &str| slots.iter().any(|s| s.device_id == id);
        *self.roster.write() = slots
            .iter()
            .map(|s| Listed {
                device_id: s.device_id.clone(),
                on_radio: on_radio(&s.device_id),
                on_hotspot: s.lan.is_some(),
            })
            .collect();
        self.focus
            .lock()
            .settle(usize::from(policy.max_focus), listed);
        {
            let mut bearers = self.bearers.lock();
            bearers.retain(listed);
            // One that was moved off a hotspot and joined the router since has no
            // hotspot to wait for.
            for slot in slots.iter().filter(|s| s.via_router()) {
                bearers.unpark(&slot.device_id);
            }
        }
        self.http.retain(listed);
        self.radio.write().says.retain(|id, _| listed(id));
        *self.pins.write() = slots
            .iter()
            .filter_map(|s| Some((s.device_id.clone(), s.tier?)))
            .collect();
        self.telemetry.write().retain(|id, _| listed(id));
        self.tracks.write().retain(|id, _| listed(id));
        self.armed_at.write().retain(|id, _| listed(id));
        self.flew_at.write().retain(|id, _| listed(id));
    }

    /// Whether the receive plane hears `device_id`'s agent on the radio.
    pub(crate) fn heard_on_radio(&self, device_id: &str) -> bool {
        let roster = self.roster.read();
        roster
            .iter()
            .any(|d| d.on_radio && d.device_id == device_id)
    }

    /// Whether nothing on `device_id` can be changed from here: it takes only
    /// signed writes, and the radio, which needs none, does not hear it.
    pub(crate) fn refuses_writes(&self, device_id: &str) -> bool {
        self.http.signs(device_id) && !self.heard_on_radio(device_id)
    }

    /// Settle every drone's link; whether one changed.
    pub(crate) fn decide_bearers(&self, state: &AppState, now: Instant) -> bool {
        let links = state.state.with_snapshot(router_links).unwrap_or_default();
        let answered = |id: &str| state.lan_links.age(id);
        let mut changed = false;
        {
            let roster = self.roster.read();
            let mut bearers = self.bearers.lock();
            for drone in roster.iter() {
                let id = drone.device_id.as_str();
                let reading = Reading {
                    router: links.get(id).copied(),
                    answered: answered(id),
                    on_radio: drone.on_radio,
                };
                let before = bearers.bearer(id);
                let why = bearers.decide(now, id, &reading);
                let bearer = bearers.bearer(id);
                if let Some(why) = why {
                    tracing::info!(device_id = id, ?bearer, ?why, "fleet_drone_changed_link");
                }
                if why == Some(Why::WifiLost) {
                    // Requests take the radio from now on, not only once the
                    // last answer is old.
                    state.lan_links.retain(|other| other != id);
                }
                changed |= bearer != before;
            }
        }
        if changed {
            self.plan_radio();
        }
        changed
    }

    /// Take the drones on the radio and what sending costs, and plan again.
    pub(super) fn set_radio(&self, mut drones: Vec<RadioDrone>, cost: Cost) {
        {
            let mut radio = self.radio.write();
            for drone in &mut drones {
                drone.says = radio.says.get(&drone.device_id).copied();
            }
            radio.drones = drones;
            radio.cost = cost;
        }
        self.plan_radio();
    }

    /// Give every drone on the radio its tier there.
    pub(crate) fn plan_radio(&self) {
        let focused = self.focus.lock().focused(Instant::now());
        let bearers = self.bearers.lock();
        let radio = &mut *self.radio.write();
        for drone in &mut radio.drones {
            drone.carried = bearers.bearer(&drone.device_id) == Bearer::Rtl;
        }
        radio.tiers = air::plan(&radio.drones, &focused, &radio.tiers, &radio.cost);
    }

    /// Whether the channel `device_id` is on takes its full quality now.
    pub(crate) fn radio_room(&self, device_id: &str) -> bool {
        let mut focused = self.focus.lock().focused(Instant::now());
        focused.insert(device_id.to_string());
        let radio = self.radio.read();
        let plan = air::plan(&radio.drones, &focused, &radio.tiers, &radio.cost);
        plan.get(device_id) == Some(&VideoTier::Main)
    }

    /// What `device_id` is to send on the radio; `None` while it is not heard
    /// there.
    pub(crate) fn radio_tier(&self, device_id: &str) -> Option<VideoTier> {
        self.radio.read().tiers.get(device_id).copied()
    }

    /// What `device_id` says its radio sends.
    pub(crate) fn note_radio_sends(&self, device_id: &str, tier: Option<VideoTier>) {
        let says = &mut self.radio.write().says;
        match tier {
            Some(tier) => says.insert(device_id.to_string(), tier),
            None => says.remove(device_id),
        };
    }

    /// `read` over the drones on the radio, their tiers and what those cost.
    pub(super) fn on_radio<T>(
        &self,
        read: impl FnOnce(&[RadioDrone], &BTreeMap<String, VideoTier>, &Cost) -> T,
    ) -> T {
        let radio = self.radio.read();
        read(&radio.drones, &radio.tiers, &radio.cost)
    }

    /// The drones the quality controller leaves alone.
    pub(super) fn held(&self, now: Instant) -> BTreeSet<String> {
        let mut held = self.focus.lock().focused(now);
        held.extend(self.pins.read().keys().cloned());
        held
    }

    pub(super) fn set_tiers(&self, tiers: &BTreeMap<String, VideoTier>) {
        self.tiers.write().clone_from(tiers);
    }

    /// Show the tier just fixed for `device_id`, ahead of the next read of the
    /// registry.
    pub(super) fn pin(&self, device_id: &str, tier: Option<VideoTier>) {
        let mut pins = self.pins.write();
        match tier {
            Some(tier) => pins.insert(device_id.to_string(), tier),
            None => pins.remove(device_id),
        };
    }

    /// What `device_id` streams while nobody is focused on it; `None` until
    /// the first pass has seen it.
    pub(super) fn unfocused_tier(&self, device_id: &str) -> Option<VideoTier> {
        let pinned = self.pins.read().get(device_id).copied();
        pinned.or_else(|| self.tiers.read().get(device_id).copied())
    }

    /// What `device_id` streams over Wi-Fi.
    pub(super) fn wifi_tier(&self, device_id: &str, focused: bool) -> VideoTier {
        if self.refuses_writes(device_id) {
            // It goes on sending what it chose itself.
            if let Some(sends) = self.http.sends(device_id) {
                let watched = focused && sends.dual;
                return if watched { VideoTier::Main } else { sends.tier };
            }
        }
        match focused {
            true => VideoTier::Main,
            false => self.unfocused_tier(device_id).unwrap_or_default(),
        }
    }

    pub(super) fn is_focused(&self, device_id: &str) -> bool {
        self.focus
            .lock()
            .focused(Instant::now())
            .contains(device_id)
    }

    pub(super) fn publish(&self, measured: Composed) {
        {
            let mut flew = self.flew_at.write();
            for member in &measured.doc.members {
                match member.armed {
                    Some(true) => drop(flew.insert(member.device_id.clone(), Instant::now())),
                    Some(false) => drop(flew.remove(&member.device_id)),
                    None => {}
                }
            }
        }
        *self.measured.write() = Some(measured);
    }

    /// Lay what is decided about a measured drone over it: its link, its tier
    /// and its focus.
    fn lay_over(
        &self,
        member: &mut FleetMember,
        by_radio: Option<&MemberVideo>,
        has_radio: bool,
        focused: &BTreeSet<String>,
    ) {
        let id = member.device_id.as_str();
        {
            let bearers = self.bearers.lock();
            member.bearer = bearers.bearer(id);
            let link = bearers.note(id, has_radio);
            let taking = member.link_note.take();
            member.link_note = match (member.system_id_conflict, taking) {
                (true, taking) => {
                    let taking = taking.as_deref().unwrap_or(RESTART_NOTE);
                    Some(with_note(&format!("{SHARED_ID_NOTE} {taking}"), link))
                }
                (false, Some(taking)) => Some(with_note(&taking, link)),
                (false, None) => link,
            };
        }
        if member.bearer != Bearer::Wifi {
            // These describe the Wi-Fi link.
            member.ap_id = None;
            member.signal_dbm = None;
            member.rx_mbps = None;
            member.retry_pct = None;
        }
        if let Some(by_radio) = by_radio {
            compose::pick_video(&mut member.video, by_radio, member.bearer);
        }
        member.focus = focused.contains(id);
        member.tier_pinned = self.pins.read().contains_key(id);
        member.tier = match member.bearer {
            Bearer::Wifi => self.wifi_tier(id, member.focus),
            Bearer::Rtl => self.radio_tier(id).unwrap_or(VideoTier::Thumb),
            Bearer::None => self.unfocused_tier(id).unwrap_or_default(),
        };
        if member.bearer == Bearer::Wifi && self.refuses_writes(id) {
            let link = member.link_note.take();
            member.link_note = Some(with_note(SIGNS_NOTE, link));
        }
    }

    /// The document as it stands now; `None` before the first pass.
    pub(crate) fn view(&self) -> Option<FleetMembers> {
        let (mut doc, by_radio) = {
            let measured = self.measured.read();
            let measured = measured.as_ref()?;
            (measured.doc.clone(), measured.by_radio.clone())
        };
        let focused = self.focus.lock().focused(Instant::now());
        let has_radio = !doc.radio_groups.is_empty();
        for (member, by_radio) in doc.members.iter_mut().zip(&by_radio) {
            self.lay_over(member, Some(by_radio), has_radio, &focused);
        }
        let on = |bearer| doc.members.iter().filter(|m| m.bearer == bearer).count() as u32;
        let (wifi, rtl, offline) = (on(Bearer::Wifi), on(Bearer::Rtl), on(Bearer::None));
        let summary = &mut doc.summary;
        (summary.wifi, summary.rtl, summary.offline) = (wifi, rtl, offline);
        summary.focus_used = focused.len().min(usize::from(u8::MAX)) as u8;
        // Read each time, so that a selection shows at once.
        let kept = selection::load(Path::new(selection::SELECTION_FILE));
        doc.selected = selection::chosen(&doc.members, kept.as_deref(), |m| &m.device_id)
            .map(|m| m.device_id.clone());
        Some(doc)
    }

    /// `slot` as the document shows it, under the name it has now.
    pub(crate) fn member(&self, slot: &FleetSlot) -> FleetMember {
        let mut member = compose::unheard(slot);
        let (mut by_radio, mut has_radio) = (None, false);
        if let Some(measured) = self.measured.read().as_ref() {
            let mut known = measured.doc.members.iter().zip(&measured.by_radio);
            if let Some((known, video)) = known.find(|(m, _)| m.device_id == slot.device_id) {
                member = FleetMember {
                    name: member.name,
                    slot: slot.slot,
                    ..known.clone()
                };
                by_radio = Some(video.clone());
            }
            has_radio = !measured.doc.radio_groups.is_empty();
        }
        let focused = self.focus.lock().focused(Instant::now());
        self.lay_over(&mut member, by_radio.as_ref(), has_radio, &focused);
        member
    }

    /// Publish the document as it stands now for the other processes.
    pub(crate) async fn write_sidecar(&self, run_dir: &Path) {
        let _one_writer = self.writing.lock().await;
        let Some(view) = self.view() else {
            return;
        };
        let path = run_dir.join(ados_protocol::paths::FLEET_MEMBERS_JSON);
        let written =
            offload(move || ados_protocol::sidecar::write_json_atomic(&path, &view, 0o644));
        if let Some(Err(error)) = written.await {
            tracing::debug!(%error, "fleet_members_sidecar_write_failed");
        }
    }
}
