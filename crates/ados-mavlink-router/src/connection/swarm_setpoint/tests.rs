use super::*;
use ados_swarm::geo::Ned;
use ados_swarmbus::neighbors::NeighborTable;
use ados_swarmbus::publish::neighbors_payload;

mod config_block;

#[test]
fn a_setpoint_is_addressed_to_the_latched_autopilot_not_system_one() {
    // A fleet drone on slot 3 flies with system id 3; a setpoint for system
    // 1 is dropped by its autopilot while the counters say it was sent.
    use ados_protocol::mavlink::Message as _;
    let sp = Setpoint::velocity(Ned::new(1.0, 0.0, 0.0));
    let msg = setpoint_message((3, 1), &sp).expect("builds");
    assert_eq!(msg.target_system_id(), Some(3));
    assert_eq!(msg.target_component_id(), Some(1));
}

#[test]
fn no_autopilot_identity_is_known_before_its_heartbeat() {
    let state = Arc::new(Mutex::new(VehicleState::default()));
    let params = Arc::new(Mutex::new(crate::param_cache::ParamCache::new(
        "/tmp/ados-swarm-setpoint-test-params.json",
    )));
    let fc = FcConnection::new(crate::config::MavlinkConfig::default(), state, params);
    assert_eq!(fc.learned_fc_identity(), None);
    fc.latch_fc_identity(3, 1);
    assert_eq!(fc.learned_fc_identity(), Some((3, 1)));
}

#[test]
fn the_status_block_round_trips_every_precedence_level() {
    let s = SwarmSetpointStatus::default();
    // The default must be honest, since the snapshot is published from tick zero.
    assert_eq!(s.precedence_wire(), "hold");
    assert!(!s.emergency());
    for level in ModePrecedence::ARBITRATION_ORDER {
        s.publish(
            level,
            level == ModePrecedence::HardSeparation,
            Default::default(),
        );
        assert_eq!(s.precedence_wire(), level.as_wire(), "{level:?}");
    }
    assert_eq!(
        ModePrecedence::from_wire(s.precedence_wire()),
        ModePrecedence::Hold
    );
}

#[test]
fn the_status_block_publishes_the_controller_counters() {
    let s = SwarmSetpointStatus::default();
    s.publish(
        ModePrecedence::Flocking,
        true,
        ados_swarm::SwarmControlCounters {
            setpoints_emitted: 7,
            ticks_suppressed: 3,
            hard_engagements: 2,
        },
    );
    assert_eq!(s.setpoints_emitted(), 7);
    assert_eq!(s.ticks_suppressed(), 3);
    assert_eq!(s.hard_engagements(), 2);
    assert!(s.emergency());
}

/// While the pilot refuses the layer's goals the beacon never says the swarm
/// flies the vehicle; the next tick it accepts, it does again.
#[test]
fn a_refusing_pilot_stands_the_beacon_down_until_it_accepts() {
    let s = SwarmSetpointStatus::default();
    let member = (SwarmMode::Formation, 7);
    let flying = || {
        s.publish(ModePrecedence::Formation, true, Default::default());
        s.set_membership(member);
    };
    for (why, level) in [
        (SwarmRefusal::Operator, ModePrecedence::Operator),
        (SwarmRefusal::Held, ModePrecedence::Hold),
    ] {
        flying();
        s.refused(why);
        assert_eq!(s.precedence_wire(), level.as_wire());
        assert!(!s.emergency());
        assert_eq!(s.membership(), (SwarmMode::Hold, 0));
    }
    flying();
    assert_eq!(s.precedence_wire(), ModePrecedence::Formation.as_wire());
    assert_eq!(s.membership(), member);
}

#[test]
fn a_velocity_setpoint_builds_a_valid_global_int_message() {
    let sp = Setpoint::velocity(Ned::new(1.5, -2.5, -1.0));
    let wire = GuidedSetpoint {
        kind: WireSetpointKind::GlobalInt,
        coordinate_frame: sp.coordinate_frame(),
        type_mask: sp.type_mask(),
        x: sp.lat_e7 as f64,
        y: sp.lon_e7 as f64,
        z: sp.alt_m as f64,
        vx: sp.vn,
        vy: sp.ve,
        vz: sp.vd,
        afx: 0.0,
        afy: 0.0,
        afz: 0.0,
        yaw: 0.0,
        yaw_rate: 0.0,
    };
    wire.validate()
        .expect("the control layer must not emit an invalid setpoint");
    // The plan's message: SET_POSITION_TARGET_GLOBAL_INT, id 86.
    let msg = wire.build_message(1, 1).expect("builds");
    let bytes = ados_protocol::mavlink::serialize_v2(
        ados_protocol::mavlink::MavHeader {
            system_id: 1,
            component_id: 1,
            sequence: 0,
        },
        &msg,
    )
    .expect("serializes");
    assert_eq!(ados_protocol::mavlink::msg_id(&bytes), Some(86));
}

#[test]
fn a_position_setpoint_also_builds_and_validates() {
    let sp = Setpoint::position(12.9716, 77.5946, 30.0);
    let wire = GuidedSetpoint {
        kind: WireSetpointKind::GlobalInt,
        coordinate_frame: sp.coordinate_frame(),
        type_mask: sp.type_mask(),
        x: sp.lat_e7 as f64,
        y: sp.lon_e7 as f64,
        z: sp.alt_m as f64,
        vx: sp.vn,
        vy: sp.ve,
        vz: sp.vd,
        afx: 0.0,
        afy: 0.0,
        afz: 0.0,
        yaw: 0.0,
        yaw_rate: 0.0,
    };
    wire.validate().expect("valid");
    assert!(wire.build_message(1, 1).is_ok());
}

/// Replace the file the way every config writer does: a temp file renamed
/// over the original.
fn replace(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

/// Latitude, longitude and altitude above mean sea level.
const HOME: (f64, f64, f64) = (12.9716, 77.5946, 930.0);

fn own_fresh() -> OwnState {
    OwnState {
        lat_deg: HOME.0,
        lon_deg: HOME.1,
        alt_rel_m: 30.0,
        alt_msl_m: HOME.2,
        armed: true,
        airborne: true,
        guided: true,
        fix_age: Some(Duration::ZERO),
        ..OwnState::default()
    }
}

/// The table a real bus on slot 1 publishes: slot 2 airborne `north_m` metres north
/// of `own_fresh` at the same altitude, with whatever orders `issue` gave.
fn table_with(north_m: f64, issue: impl FnOnce(&mut NeighborTable, Instant)) -> SwarmTable {
    use ados_swarm::{STATUS_ARMED, STATUS_GPS_OK, STATUS_GUIDED};
    use ados_swarmbus::crypto::SenderNonce;
    let (lat, lon, alt) =
        ados_swarm::GeoOrigin::new(HOME.0, HOME.1, HOME.2).to_geo(Ned::new(north_m, 0.0, 0.0));
    let now = Instant::now();
    let mut table = NeighborTable::new(1);
    table.set_fleet_key_bound(true);
    let beacon = ados_swarmbus::SwarmBeacon {
        slot: 2,
        lat: (lat * 1e7) as i32,
        lon: (lon * 1e7) as i32,
        alt_msl_dm: (alt * 10.0) as i32,
        status: STATUS_ARMED | STATUS_GUIDED | STATUS_GPS_OK,
        airborne: true,
        ..Default::default()
    };
    let sender = SenderNonce {
        prefix: [2; 8],
        counter: 0,
    };
    table.record(beacon, sender, None, now);
    issue(&mut table, now);
    let ids = std::collections::BTreeMap::new();
    serde_json::from_value(neighbors_payload(1, &table, &ids, now)).expect("the shared record")
}

/// The live controller for a config text.
fn live(text: &str) -> LiveSwarm {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    replace(&path, text);
    LiveSwarm::new(load_swarm_config(&path))
}

const ENABLED_SLOT_1: &str = "swarm:\n  enabled: true\nvideo:\n  wfb:\n    fleet_slot: 1\n";

#[test]
fn a_raised_separation_envelope_reaches_the_running_controller() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    replace(&path, ENABLED_SLOT_1);
    let mut source = SwarmConfigSource::new(path.clone());
    let mut live = LiveSwarm::new(source.poll().expect("first poll reads"));
    let near = table_with(6.0, |_, _| {});
    let near = Some((&near, Duration::ZERO));

    // 6 m is outside the default 4 m hard floor.
    let before = live.tick(own_fresh(), near, Instant::now());
    assert!(!before.emergency, "{before:?}");

    // The operator raises the envelope past the neighbour's distance.
    replace(
        &path,
        "swarm:\n  enabled: true\n  separation:\n    radius_m: 20\n    hard_m: 10\n\
             video:\n  wfb:\n    fleet_slot: 1\n",
    );
    live.reconfigure(source.poll().expect("a rewritten file is re-read"));

    let after = live.tick(own_fresh(), near, Instant::now());
    assert!(after.emergency, "{after:?}");
    assert_eq!(after.precedence, ModePrecedence::HardSeparation);
}

/// The stop reaches the aircraft through the same table as the neighbours: it is
/// told to stop, then nothing more is sent, and it holds however old the table is.
#[test]
fn a_fleet_stop_brakes_the_aircraft_and_then_silences_the_layer() {
    let mut live = live(ENABLED_SLOT_1);
    let stopped = table_with(60.0, |t, now| {
        t.latch(true, 9, now);
    });
    let t0 = Instant::now();
    let first = live.tick(own_fresh(), Some((&stopped, Duration::ZERO)), t0);
    let sent = first.setpoint.expect("told to stop");
    assert_eq!((sent.vn, sent.ve, sent.vd), (0.0, 0.0, 0.0));
    let held = Duration::from_secs(60);
    let later = live.tick(own_fresh(), Some((&stopped, held)), t0 + held);
    assert_eq!(later.setpoint, None);
    assert_eq!(later.suppressed, Some(ados_swarm::Suppression::Stopped));
}

/// A directive is flown by a node it names, and the beacon says which table.
#[test]
fn a_directive_off_the_bus_decides_what_the_node_takes_part_in() {
    let mut live = live(
        "swarm:\n  enabled: true\n  experimental_motion: true\n\
             video:\n  wfb:\n    fleet_slot: 1\n",
    );
    let directed = |slots: &'static [u8]| {
        table_with(60.0, move |t, now| {
            let d = ados_swarm::Directive {
                mode: SwarmMode::Formation,
                formation: ados_swarm::FormationName::Line,
                spacing_m: 12.0,
                goal: None,
                slots: slots.iter().copied().collect(),
            };
            t.direct(d, Duration::from_secs(60), 0, now).unwrap();
        })
    };
    let status = SwarmSetpointStatus::default();
    let now = Instant::now();
    let table = directed(&[1, 2]);
    live.tick(own_fresh(), Some((&table, Duration::ZERO)), now);
    status.set_membership(live.controller.membership());
    let (mode, hash) = status.membership();
    assert_eq!(mode, SwarmMode::Formation);
    assert_ne!(hash, 0);

    let table = directed(&[2, 3]);
    live.tick(own_fresh(), Some((&table, Duration::ZERO)), now);
    assert_eq!(live.controller.membership(), (SwarmMode::Hold, 0));
    // And a node standing down takes part in nothing.
    status.stand_down_for_operator();
    assert_eq!(status.membership(), (SwarmMode::Hold, 0));
}

#[test]
fn turning_participation_on_is_picked_up_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    replace(
        &path,
        "swarm:\n  enabled: false\nvideo:\n  wfb:\n    fleet_slot: 1\n",
    );
    let mut source = SwarmConfigSource::new(path.clone());
    assert!(!eligible(&source.poll().expect("first poll reads")));

    replace(&path, ENABLED_SLOT_1);
    let next = source.poll().expect("a rewritten file is re-read");
    assert!(eligible(&next));

    // And off again: the running loop stands down on the next poll.
    replace(
        &path,
        "swarm:\n  enabled: false\nvideo:\n  wfb:\n    fleet_slot: 1\n",
    );
    assert!(!eligible(
        &source.poll().expect("a rewritten file is re-read")
    ));
}

#[test]
fn an_unchanged_file_is_not_reparsed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    replace(&path, ENABLED_SLOT_1);
    let mut source = SwarmConfigSource::new(path.clone());
    assert!(source.poll().is_some());
    assert!(source.poll().is_none());
    // An absent file reads as the default block once, then stays quiet.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(source.poll(), Some(SwarmControlConfig::default()));
    assert!(source.poll().is_none());
}

#[test]
fn standing_down_clears_the_advertised_level() {
    let s = SwarmSetpointStatus::default();
    s.publish(ModePrecedence::HardSeparation, true, Default::default());
    s.set_membership((SwarmMode::Flocking, 7));
    s.stand_down();
    assert_eq!(s.membership(), (SwarmMode::Hold, 0));
    assert_eq!(s.precedence_wire(), "hold");
    assert!(!s.emergency());
}

/// A fresh sidecar claimed by an operator holds the layer off, and the
/// beacon says the operator is flying.
#[test]
fn a_fresh_operator_claim_stands_the_layer_down() {
    use super::super::link_state::pic_refuses_swarm;
    use ados_hid::pic_view::PicView;
    let held = PicView {
        claimed: true,
        holder: Some("op-a".into()),
    };
    assert!(pic_refuses_swarm(Some(&held)));
    let s = SwarmSetpointStatus::default();
    s.publish(ModePrecedence::Formation, false, Default::default());
    s.stand_down_for_operator();
    assert_eq!(s.precedence_wire(), "operator");
    // Unclaimed, or no sidecar at all, keeps today's behaviour.
    assert!(!pic_refuses_swarm(Some(&PicView::default())));
    assert!(!pic_refuses_swarm(None));
}

#[tokio::test]
async fn the_unsigned_command_risk_holds_the_layer_off_once() {
    let fc = FcConnection::new(
        crate::config::MavlinkConfig::default(),
        Arc::new(Mutex::new(VehicleState::default())),
        Arc::new(Mutex::new(crate::param_cache::ParamCache::new(
            std::env::temp_dir().join("ados-swarm-signing-test-params.json"),
        ))),
    );
    let s = SwarmSetpointStatus::default();
    // No open link: unmeasured, so no hold.
    assert!(!signing_holds(&fc, &s));
    assert!(!s.signing_hold_logged.load(Ordering::Relaxed));
    // A signing FC on a UART: the layer is not eligible.
    fc.connected.store(true, Ordering::Relaxed);
    fc.identity
        .send_modify(|id| id.fc_device = Some("/dev/ttyAMA0".into()));
    fc.note_vehicle_frame(&[0xFD, 9, 0x01, 0]);
    assert!(signing_holds(&fc, &s));
    assert!(s.signing_hold_logged.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_visor_sends_no_setpoint_and_counts_no_client_refusal() {
    use tokio::io::AsyncReadExt;
    for (profile, sends) in [("visor", false), ("drone", true)] {
        let cfg = crate::config::MavlinkConfig {
            profile: profile.into(),
            ..crate::config::MavlinkConfig::default()
        };
        let fc = FcConnection::new(
            cfg,
            Arc::new(Mutex::new(VehicleState::default())),
            Arc::new(Mutex::new(crate::param_cache::ParamCache::new(
                std::env::temp_dir().join("ados-swarm-visor-test-params.json"),
            ))),
        );
        let (fc_side, mut far) = tokio::io::duplex(4096);
        fc.connected.store(true, Ordering::Relaxed);
        *fc.io.writer.lock().await = Some(Box::pin(fc_side));
        let sp = Setpoint::velocity(Ned::new(1.0, 0.0, 0.0));
        send_setpoint(&fc, (1, 1), &sp).await;
        let mut buf = [0u8; 64];
        let wait = std::time::Duration::from_millis(50);
        let read = tokio::time::timeout(wait, far.read(&mut buf)).await;
        assert_eq!(read.is_ok(), sends, "{profile}");
        assert_eq!(fc.visor_flight_frames_dropped(), 0, "{profile}");
    }
}

/// Every controller tick lands in one of the two published counters.
fn ticks(s: &SwarmSetpointStatus) -> u64 {
    s.ticks_suppressed() + s.setpoints_emitted()
}

/// Wait (wall time, bounded) until the loop has ticked `n` times.
async fn ticked(s: &SwarmSetpointStatus, n: u64) {
    let reached = tokio::time::timeout(Duration::from_secs(5), async {
        while ticks(s) < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(reached.is_ok(), "{} ticks, waited for {n}", ticks(s));
}

/// Spawn the control loop on `clock` for an eligible slot-1 node whose FC
/// identity is latched.
fn spawn_lane(
    clock: crate::clock::RouterClock,
    dir: &Path,
) -> (Arc<SwarmSetpointStatus>, Shutdown) {
    let path = dir.join("config.yaml");
    replace(&path, ENABLED_SLOT_1);
    let mut source = SwarmConfigSource::new(path);
    let live = LiveSwarm::new(source.poll().expect("first poll reads"));
    let state = Arc::new(Mutex::new(VehicleState {
        clock: clock.clone(),
        ..VehicleState::default()
    }));
    let fc = FcConnection::with_clock(
        crate::config::MavlinkConfig::default(),
        state.clone(),
        Arc::new(Mutex::new(crate::param_cache::ParamCache::new(
            dir.join("params.json"),
        ))),
        clock,
    );
    fc.latch_fc_identity(1, 1);
    let status = Arc::new(SwarmSetpointStatus::default());
    let cancel = Shutdown::new();
    let (tx, rx) = watch::channel(None);
    {
        let (status, cancel) = (status.clone(), cancel.clone());
        tokio::spawn(async move {
            // Held so the payload channel stays open while the loop runs.
            let _tx = tx;
            control_loop(fc, state, live, &mut source, rx, status, cancel).await;
        });
    }
    (status, cancel)
}

#[tokio::test]
async fn the_control_lane_ticks_on_sim_time_not_wall_time() {
    use crate::clock::tests::{advance, sim_clock};
    let period = CONTROL_PERIOD.as_millis() as u64;
    let dir = tempfile::tempdir().unwrap();
    let (clock, feed) = sim_clock();
    let (status, cancel) = spawn_lane(clock, dir.path());
    // No sim time yet: several wall control periods pass and nothing ticks.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ticks(&status), 0);

    advance(&feed, 1, 0);
    ticked(&status, 1).await;
    // Wall time alone never ticks the lane.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ticks(&status), 1);
    // Half a control period of sim time is not a tick; a full one is.
    advance(&feed, 2, period / 2);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ticks(&status), 1);
    advance(&feed, 3, period);
    ticked(&status, 2).await;
    // A sim jump of several periods is one tick: missed ticks are skipped.
    advance(&feed, 4, period * 5);
    ticked(&status, 3).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ticks(&status), 3);
    cancel.trigger();
}

#[tokio::test]
async fn the_control_lane_on_wall_time_ticks_at_the_control_period() {
    let dir = tempfile::tempdir().unwrap();
    let (status, cancel) = spawn_lane(crate::clock::RouterClock::wall(), dir.path());
    // The first tick is immediate, then one per CONTROL_PERIOD of wall time.
    ticked(&status, 3).await;
    cancel.trigger();
}
