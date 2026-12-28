//! The once-a-second pass: measure, decide every drone's tier on either link,
//! move one for the sake of the airtime, publish.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ados_config::fleet_policy::{fleet_policy_from, FleetPolicy};
use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};
use ados_link_model::config::WfbConfig;
use ados_link_model::encoder::VideoTier;
use ados_link_model::fleet_members::Bearer;
use ados_protocol::radio_groups::RadioGroupsDoc;
use tokio::time::MissedTickBehavior;

use super::air::AirSampler;
use super::compose::{compose, reserved_slots, Composed, Facts};
use super::identity::{identities, Sources};
use super::poll::Workers;
use super::radio::RadioFacts;
use super::router::OnRouter;
use super::video::{read_paths, VideoSampler};
use super::window::Window;
use super::{neighbours, now_ms, FleetControl};
use crate::linked_peers::now_unix_secs;
use crate::routes::gs_fleet_bearer::air::{self, Cost, RadioDrone};
use crate::routes::gs_fleet_bearer::balance::{Drone, Group, Hotspot, Order};
use crate::routes::gs_fleet_bearer::moves;
use crate::routes::gs_fleet_bearer::radio_tier::RadioTiers;
use crate::routes::gs_fleet_quality::{verdict, Controller, DroneLink, Verdict};

const PASS_EVERY: Duration = Duration::from_secs(1);

/// The policy and what the radio's settings make sending cost, from the config
/// file, read again when the file changes. A policy that cannot be used leaves
/// the last good one in force.
struct Settings {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    policy: FleetPolicy,
    cost: Cost,
}

impl Settings {
    fn new(path: PathBuf) -> Self {
        let mut file = Self {
            path,
            stamp: None,
            policy: FleetPolicy::default(),
            cost: Cost::default(),
        };
        file.load();
        file.stamp = file.stamp_now();
        file
    }

    fn stamp_now(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(&self.path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    fn load(&mut self) {
        match fleet_policy_from(&self.path) {
            Ok(policy) => self.policy = policy,
            Err(error) => tracing::warn!(%error, "fleet_policy_unusable_keeping_last"),
        }
        self.cost = Cost::of(&WfbConfig::load_from(&self.path));
    }

    fn current(&mut self) -> (FleetPolicy, Cost) {
        let stamp = self.stamp_now();
        if stamp != self.stamp {
            self.stamp = stamp;
            self.load();
        }
        (self.policy, self.cost)
    }
}

/// How many detection batches a second each drone sends.
#[derive(Default)]
struct DetectionRates {
    seen: HashMap<String, Window<u64>>,
}

impl DetectionRates {
    /// `totals` holds the drones whose boxes are being received.
    fn observe(&mut self, totals: HashMap<String, u64>, now: Instant) -> HashMap<String, f64> {
        self.seen.retain(|id, _| totals.contains_key(id));
        totals
            .into_iter()
            .filter_map(|(id, total)| {
                let window = self.seen.entry(id.clone()).or_default();
                window.push(now, total);
                Some((id, window.per_second()?))
            })
            .collect()
    }
}

/// Keep the fleet document current until the process exits.
pub async fn run(state: AppState, control: Arc<FleetControl>) {
    let mut settings = Settings::new(state.pairing_paths.config.clone());
    let mut workers = Workers::default();
    let mut radio_tiers = RadioTiers::default();
    let mut air = AirSampler::default();
    let mut video = VideoSampler::default();
    let mut rates = DetectionRates::default();
    let mut controller = Controller::default();
    control.begin(Instant::now());
    let mut tick = tokio::time::interval(PASS_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let run_dir = state.paths.run_dir.clone();
    loop {
        tick.tick().await;
        let leases = run_dir.join(neighbours::LEASES_FILE);
        let groups_dir = run_dir.clone();
        let Some((slots, reserved, groups, radios, macs, router)) = offload(move || {
            let registry = FleetRegistry::load(Path::new(FLEET_REGISTRY_PATH));
            (
                registry.slots().cloned().collect::<Vec<FleetSlot>>(),
                reserved_slots(&registry),
                RadioGroupsDoc::read_fresh(&groups_dir, SystemTime::now()),
                ados_net::managers::read_hotspot().map_or_else(Vec::new, |h| h.radios),
                neighbours::read(Path::new(neighbours::ARP_TABLE), &leases),
                ados_net::fleet_router::current(),
            )
        })
        .await
        else {
            continue;
        };
        let station = router.as_ref().and_then(|r| r.station.as_ref().ok());
        control.set_router_addr(station.map(|station| station.addr));
        workers.reconcile(&slots, &control, &state);
        radio_tiers.reconcile(&slots, &state, &control);
        state
            .lan_links
            .retain(|id| slots.iter().any(|s| s.device_id == id));

        let ifaces = radios
            .iter()
            .filter(|r| r.up)
            .filter_map(|r| r.iface.clone())
            .collect();
        let (figures, paths) = tokio::join!(air.sample(ifaces), read_paths());
        let now = Instant::now();
        video.observe(paths.as_ref(), now);

        let (policy, cost) = settings.current();
        let telemetry = control.telemetry();
        let snapshot = state.state.snapshot();
        let radio = RadioFacts::read(
            &run_dir,
            state
                .swarm
                .published_within(ados_swarm::NEIGHBOR_STALE)
                .as_ref(),
            snapshot.as_ref(),
            &slots,
            now_unix_secs(),
        );
        let ids = identities(&Sources {
            slots: &slots,
            telemetry: &telemetry,
            radio: &radio,
            snapshot: snapshot.as_ref(),
            now_ms: now_ms(),
        });
        let mut measured = compose(&Facts {
            slots: &slots,
            reserved: &reserved,
            radios: &radios,
            router: router.as_ref(),
            air: &figures,
            macs: &macs,
            on_wifi: &|id| state.lan_links.is_live(id),
            telemetry: &telemetry,
            tracks: &control.tracks(),
            radio: &radio,
            ids: &ids,
            groups: groups.as_ref(),
            video: &video,
            detections_hz: &rates.observe(control.detections.totals(), now),
            policy: &policy,
            now,
        });
        control.settle(&policy, &slots, &|id| radio.peers.contains_key(id));
        control.decide_bearers(&state, now);
        decide_tiers(&mut controller, &control, &policy, &mut measured, now);
        control.set_radio(radio_drones(&control, &slots, groups.as_ref()), cost);
        if let Some(order) = balance(&controller, &control, &policy, &measured, now) {
            moves::start(&state, &control, order);
        }
        control.publish(measured);
        control.write_sidecar(&run_dir).await;
    }
}

/// The drones the radio hears, in slot order.
fn radio_drones(
    control: &FleetControl,
    slots: &[FleetSlot],
    groups: Option<&RadioGroupsDoc>,
) -> Vec<RadioDrone> {
    let bearers = control.bearers.lock();
    let measured = |slot: u8| {
        let groups = groups.iter().flat_map(|doc| &doc.groups);
        let mut drones = groups.flat_map(|g| &g.drones);
        drones.find(|d| d.slot == slot)?.mcs
    };
    slots
        .iter()
        .filter(|s| bearers.on_radio(&s.device_id))
        .map(|s| RadioDrone {
            device_id: s.device_id.clone(),
            group: s.group_id().to_string(),
            mcs: measured(s.slot),
            fixed: s.tier,
            ..Default::default()
        })
        .collect()
}

/// The next move for the sake of the airtime, if one is due.
fn balance(
    controller: &Controller,
    control: &FleetControl,
    policy: &FleetPolicy,
    measured: &Composed,
    now: Instant,
) -> Option<Order> {
    let doc = &measured.doc;
    let hotspots: Vec<Hotspot> = doc
        .hotspots
        .iter()
        .map(|h| Hotspot {
            id: h.id.clone(),
            busy_pct: h.busy_pct,
            spent: controller.is_spent(&h.id),
            // Quality comes back before drones do.
            quiet: !controller.is_lowered(&h.id)
                && h.busy_pct
                    .is_some_and(|b| b < f64::from(policy.busy_low_pct)),
        })
        .collect();
    let focused = control.focus.lock().focused(now);
    let bearers = control.bearers.lock();
    let mut balancer = control.balancer.lock();
    control.on_radio(|on_radio, tiers, cost| {
        let groups: Vec<Group> = doc
            .radio_groups
            .iter()
            .map(|g| Group {
                id: g.id.clone(),
                load: air::load(&g.id, on_radio, tiers, cost),
                without_wifi: air::load_without_wifi(&g.id, on_radio, cost),
            })
            .collect();
        let drones: Vec<Drone> = doc
            .members
            .iter()
            .zip(&measured.phases)
            .map(|(m, phase)| {
                let id = m.device_id.as_str();
                let radio = on_radio.iter().find(|d| d.device_id == id);
                let share = |tier| cost.share(tier, radio.and_then(|d| d.mcs));
                Drone {
                    device_id: m.device_id.clone(),
                    slot: m.slot,
                    bearer: bearers.bearer(id),
                    ap: m.ap_id.clone(),
                    signal_dbm: m.signal_dbm,
                    group: m.group.clone().unwrap_or_default(),
                    focus: focused.contains(id),
                    phase: *phase,
                    on_radio: radio.is_some(),
                    parked: bearers.is_parked(id),
                    rested: bearers.rested(id, now),
                    thumb_pct: share(VideoTier::Thumb),
                    low_pct: share(VideoTier::Low),
                }
            })
            .collect();
        balancer.next(now, &hotspots, &groups, &drones)
    })
}

/// Run the quality controller over what was measured, and note in the document
/// what each access point of the router has taken off.
fn decide_tiers(
    controller: &mut Controller,
    control: &FleetControl,
    policy: &FleetPolicy,
    measured: &mut Composed,
    now: Instant,
) {
    let doc = &mut measured.doc;
    let focused = control.focus.lock().focused(now);
    let (mut drones, mut on_router) = (Vec::new(), Vec::new());
    for (member, link) in doc.members.iter().zip(&measured.on_router) {
        let id = member.device_id.as_str();
        let by_wifi = control.bearers.lock().bearer(id) == Bearer::Wifi;
        let Some(OnRouter { track, answers }) = link else {
            drones.push(DroneLink {
                device_id: member.device_id.clone(),
                // One the radio carries stays joined to its hotspot but takes no
                // video there.
                ap_id: member.ap_id.clone().filter(|_| by_wifi),
                verdict: verdict::on_hotspot(member.retry_pct),
                silent: false,
            });
            continue;
        };
        let ap_id = track.ap_id();
        // The worst link gives no answers at all while Wi-Fi still carries it.
        let judged = *answers || (by_wifi && !track.is_gone(now));
        let from = controller.counts_from(id, ap_id.as_deref());
        let sends = by_wifi.then(|| control.wifi_tier(id, focused.contains(id)));
        let age_ms = member.video.last_frame_age_ms;
        let verdict = match verdict::on_router(&track.polls, from, now, sends, age_ms) {
            _ if !judged => Verdict::Neither,
            // Its last answers say nothing about its silence.
            Verdict::Good if !answers => Verdict::Neither,
            verdict => verdict,
        };
        on_router.push(DroneLink {
            device_id: member.device_id.clone(),
            ap_id,
            verdict,
            silent: !judged,
        });
    }
    let mut aps: BTreeMap<String, Verdict> = verdict::access_points(&mut on_router);
    let hotspots = doc.hotspots.iter();
    aps.extend(hotspots.map(|h| (h.id.clone(), verdict::hotspot(h.busy_pct, policy))));
    drones.append(&mut on_router);

    let held: BTreeSet<String> = control.held(now);
    control.set_tiers(controller.tick(now, policy, &aps, &drones, &held));
    for ap in doc.router.iter_mut().flat_map(|router| &mut router.aps) {
        ap.down = controller.down(&ap.id) as u32;
    }
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod pass_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_policy_keeps_the_last_good_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut file = Settings::new(path.clone());
        assert_eq!(file.current().0, FleetPolicy::default());
        std::fs::write(&path, "fleet:\n  policy:\n    max_focus: 2\n").unwrap();
        assert_eq!(file.current().0.max_focus, 2);
        std::fs::write(
            &path,
            "fleet:\n  policy:\n    max_focus: 3\n    busy_low_pct: 99\n",
        )
        .unwrap();
        assert_eq!(file.current().0.max_focus, 2);
    }

    #[test]
    fn a_drone_with_nobody_listening_has_no_detection_rate() {
        let t0 = Instant::now();
        let mut rates = DetectionRates::default();
        let mut last = HashMap::new();
        for s in 0..3 {
            let totals = HashMap::from([
                ("drone-0001".to_string(), s * 10),
                ("drone-0002".to_string(), 0),
            ]);
            last = rates.observe(totals, t0 + Duration::from_secs(s));
        }
        assert_eq!(last["drone-0001"], 10.0);
        assert_eq!(
            last["drone-0002"], 0.0,
            "listening and hearing nothing is zero"
        );
        assert!(rates
            .observe(HashMap::new(), t0 + Duration::from_secs(3))
            .is_empty());
    }
}
