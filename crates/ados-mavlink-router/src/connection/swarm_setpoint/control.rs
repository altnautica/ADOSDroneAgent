//! The swarm socket reader, the control loop and the setpoint send. The loop
//! ticks, and the payload and own-fix stamps age, on ADOS time
//! ([`crate::clock`]); only the socket reconnect backoff is wall time.

use super::*;

/// How hard the vehicle brakes when its velocity goes through the pilot, m/s². The
/// pilot shapes a velocity goal more gently than the autopilot would alone.
const PILOT_BRAKE_MPS2: f64 = 1.5;

/// The braking to plan with: what the autopilot's parameters say, the default when
/// they are not known, and never more than the pilot gives while it owns motion.
async fn brake_limit(fc: &FcConnection) -> f64 {
    let known = {
        let params = fc.params.lock().await;
        payload::brake_mps2(|name| params.get(name))
    };
    let brake = known.unwrap_or(ados_swarm::DEFAULT_BRAKE_MPS2);
    let gated = crate::pilot_link::global().is_some_and(|l| l.gating());
    if gated {
        brake.min(PILOT_BRAKE_MPS2)
    } else {
        brake
    }
}

/// Feed the newest swarm payload into a watch channel.
///
/// A watch rather than an mpsc on purpose: the control loop wants the NEWEST
/// table, never a backlog, so a loop that fell behind must skip stale frames
/// rather than work through them. Reading in its own task also keeps the byte
/// reader out of the control loop's `select!`, where a cancelled read would drop
/// buffered bytes and mis-frame the next line. Each payload is stamped on
/// `clock`, the loop's ADOS time.
pub(super) async fn read_swarm_socket(
    path: String,
    tx: watch::Sender<Option<(SwarmTable, Instant)>>,
    clock: RouterClock,
    cancel: Shutdown,
) {
    loop {
        let Ok(mut stream) = connect_with_retry(&path, 1, SWARM_RECONNECT).await else {
            tokio::select! {
                _ = cancel.wait() => return,
                _ = tokio::time::sleep(SWARM_RECONNECT) => continue,
            }
        };
        loop {
            let line = tokio::select! {
                _ = cancel.wait() => return,
                r = read_newline_line(&mut stream, MAX_SWARM_LINE) => r,
            };
            match line {
                Ok(Some(buf)) => match serde_json::from_slice::<SwarmTable>(&buf) {
                    Ok(v) => {
                        // A send failure means the control loop is gone; so is the
                        // reason to keep reading.
                        if tx.send(Some((v, clock.now()))).is_err() {
                            return;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "swarm_payload_parse_failed"),
                },
                // EOF or an IO error: the publisher restarted. Reconnect rather
                // than giving up, and do NOT clear the last payload — the
                // controller's own staleness gate decides when it has gone off,
                // and it is the only place that decision belongs.
                Ok(None) | Err(_) => break,
            }
        }
        tokio::select! {
            _ = cancel.wait() => return,
            _ = tokio::time::sleep(SWARM_RECONNECT) => {}
        }
    }
}

/// Tick the controller and send what it asks for, re-reading the block every
/// [`CONFIG_POLL`]. Both timers run on the connection's ADOS time; under
/// lockstep the loop is a barrier lane, done until the sooner of its next
/// two ticks once the previous one's setpoint is sent.
pub(super) async fn control_loop(
    fc: Arc<FcConnection>,
    state: Arc<Mutex<VehicleState>>,
    mut live: LiveSwarm,
    source: &mut SwarmConfigSource,
    rx: watch::Receiver<Option<(SwarmTable, Instant)>>,
    status: Arc<SwarmSetpointStatus>,
    cancel: Shutdown,
) -> LoopExit {
    let clock = fc.clock().clone();
    status.set_return_layer(live.cfg.return_heights.for_slot(live.cfg.fleet_slot));
    let mut brake_mps2 = brake_limit(&fc).await;
    let mut tick = clock.interval(CONTROL_PERIOD);
    let mut reload = clock.interval(CONFIG_POLL);
    let lane = clock.lane();

    loop {
        if let (Some(l), Some(a), Some(b)) = (&lane, tick.next_due_ns(), reload.next_due_ns()) {
            l.done(a.min(b));
        }
        tokio::select! {
            _ = cancel.wait() => return LoopExit::Cancelled,
            _ = reload.tick() => {
                if let Some(cfg) = source.poll() {
                    if !eligible(&cfg) {
                        return LoopExit::Ineligible(cfg);
                    }
                    live.reconfigure(cfg);
                    let heights = &live.cfg.return_heights;
                    status.set_return_layer(heights.for_slot(live.cfg.fleet_slot));
                }
                brake_mps2 = brake_limit(&fc).await;
                if signing_holds(&fc, &status) {
                    return LoopExit::Ineligible(live.cfg.clone());
                }
                continue;
            }
            _ = tick.tick() => {}
        }
        let now = clock.now();

        let own = {
            let s = state.lock().await;
            OwnState {
                slot: live.cfg.fleet_slot,
                lat_deg: s.lat,
                lon_deg: s.lon,
                alt_rel_m: s.alt_rel,
                alt_msl_m: s.alt_msl,
                vn: s.vx,
                ve: s.vy,
                vd: s.vz,
                armed: s.armed,
                airborne: airborne(&s, now),
                brake_mps2,
                // The FC's OWN report, never what this layer asked for. A
                // setpoint sent in a mode that does not accept one is either
                // ignored or, worse, latched. Which mode that is depends on the
                // firmware, so the name is checked against every commandable
                // one rather than against ArduPilot's alone -- comparing to
                // "GUIDED" meant a PX4 vehicle could never be commanded, since
                // PX4 has no mode by that name.
                guided: ados_protocol::accepts_offboard_setpoints(&s.mode),
                // How stale our OWN fix is. Read from the position stamp
                // specifically, never from `last_update`, which every frame
                // refreshes: a heartbeat arriving while the position has frozen
                // is precisely the case the controller has to refuse, and
                // `last_update` reports it as healthy. Aged on the clock the
                // state stamped it on.
                fix_age: s.position_at.map(|t| s.clock.since(t)),
            }
        };

        // The fleet gives each aircraft its own system id, so the target comes
        // from the autopilot's own HEARTBEAT. Before one has latched there is no
        // address to command and the layer does not run: ticking anyway would
        // count setpoints that went nowhere.
        let Some(target) = fc.learned_fc_identity() else {
            status.stand_down();
            continue;
        };
        // A visor's flight controller is a sensor hub, never a vehicle: the
        // layer holds every tick, with nothing sent and nothing counted (no
        // client asked for anything).
        if fc.is_visor() {
            status.stand_down();
            continue;
        }
        // A human holds PIC on the arbiter: stand down and say so.
        if fc.swarm_refused_by_pic() {
            status.stand_down_for_operator();
            continue;
        }
        let out = {
            let table = rx.borrow();
            let table = table
                .as_ref()
                .map(|(t, at)| (t, now.saturating_duration_since(*at)));
            live.tick(own, table, now)
        };
        status.publish(out.precedence, out.emergency, live.controller.counters());
        match crate::pilot_link::global().and_then(|l| l.swarm_refusal()) {
            Some(why) => status.refused(why),
            None => status.set_membership(live.controller.membership()),
        }
        if let Some(setpoint) = out.setpoint {
            send_setpoint(&fc, target, &setpoint).await;
        }
    }
}

/// Whether the vehicle is off the ground at `now`.
fn airborne(s: &VehicleState, now: Instant) -> bool {
    use ados_protocol::mavlink::ardupilotmega::MavLandedState;
    let landed = match s.landed_state_at(now) {
        None | Some(MavLandedState::MAV_LANDED_STATE_UNDEFINED) => None,
        Some(state) => Some(state == MavLandedState::MAV_LANDED_STATE_ON_GROUND),
    };
    ados_swarm::status::airborne(s.armed, landed, s.alt_rel)
}

/// Turn a control-layer setpoint into MAVLink 86 and send it to `target`, the
/// autopilot's latched `(system, component)` id.
///
/// The message is built through `ados_protocol::mavlink::GuidedSetpoint`, which
/// validates the `type_mask` and the coordinate frame and refuses a NaN on an
/// active axis. That validation is the reason this goes through the shared builder
/// instead of constructing the payload here: a malformed setpoint must be refused
/// on this side of the wire, not diagnosed from the vehicle's behaviour.
pub(super) async fn send_setpoint(fc: &Arc<FcConnection>, target: (u8, u8), setpoint: &Setpoint) {
    // A visor's flight controller is a sensor hub, never a vehicle; the loop
    // already holds there, so this only keeps the send itself honest.
    if fc.is_visor() {
        return;
    }
    // With the pilot owning motion, the velocity goes to it as a swarm goal
    // so its obstacle limits and arbitration apply.
    if let Some(link) = crate::pilot_link::global().filter(|l| l.gating()) {
        link.send_swarm([setpoint.vn, setpoint.ve, setpoint.vd], None);
        return;
    }
    let msg = match setpoint_message(target, setpoint) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, kind = ?setpoint.kind, "swarm_setpoint_rejected");
            return;
        }
    };
    fc.send_msg(&msg).await;
}

/// The validated `SET_POSITION_TARGET_GLOBAL_INT` for `setpoint`, addressed to
/// `target`.
pub(super) fn setpoint_message(
    target: (u8, u8),
    setpoint: &Setpoint,
) -> Result<ados_protocol::mavlink::MavMessage, ados_protocol::mavlink::SetpointError> {
    let wire = GuidedSetpoint {
        kind: WireSetpointKind::GlobalInt,
        coordinate_frame: setpoint.coordinate_frame(),
        type_mask: setpoint.type_mask(),
        // The global message carries lat/lon already scaled by 1e7.
        x: setpoint.lat_e7 as f64,
        y: setpoint.lon_e7 as f64,
        z: setpoint.alt_m as f64,
        vx: setpoint.vn,
        vy: setpoint.ve,
        vz: setpoint.vd,
        afx: 0.0,
        afy: 0.0,
        afz: 0.0,
        yaw: 0.0,
        yaw_rate: 0.0,
    };
    // Target ids are the autopilot's, not ours: the router's own identity goes
    // in the header `send_msg` builds.
    wire.build_message(target.0, target.1)
}
