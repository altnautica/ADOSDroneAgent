//! The long-running FC-side tasks: the link itself, routing, signing,
//! cadence reporting, the heartbeat and the stream/param ticks.

use std::sync::Arc;
use std::time::Duration;

use ados_protocol::service_notify::LoopWatchdog;
use ados_protocol::shutdown::Shutdown;

use super::startup::{demo_enabled, CADENCE_REPORT_INTERVAL};
use super::Tasks;
use crate::config::MavlinkConfig;
use crate::connection::FcConnection;
use crate::{routing, signing};

/// Spawn the FC link and its periodic companions.
pub(super) fn spawn_core(
    cfg: &MavlinkConfig,
    fc: &Arc<FcConnection>,
    cancel: &Shutdown,
    dir: &str,
    watchdog: &LoopWatchdog,
    tasks: &mut Tasks,
) {
    // The command-authority link (drone only): the pilot daemon owns motion
    // while control.mode is `ados` and it is alive.
    if cfg.is_drone() {
        crate::pilot_link::start(
            control_mode(),
            std::path::Path::new(dir).join(ados_protocol::paths::PILOT_SOCK),
            fc.clock().clone(),
        );
        // The operator's shared phone position, onto the plugin bus.
        crate::follow_beacon::start(crate::follow_beacon::export::events_socket());
        // Pilot death while it flies: the router commands the FC mode for
        // `pilot.link_loss_action` within DEATH_MS (of ADOS time) plus one
        // check period, and again until the vehicle is in it.
        let fc = fc.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let Some(link) = crate::pilot_link::global() else { continue };
                        let Some(seen) = fc.heartbeat_view().await else { continue };
                        if let Some(mode) = link.death_mode(seen, link_loss_action) {
                            if fc.send_set_mode(mode).await {
                                link.death_mode_sent();
                            }
                        }
                    }
                    _ = cancel.wait() => break,
                }
            }
        }));
    }
    // FC connect + read loop. In demo mode a synthetic source feeds the same
    // fan-out, state, and proxy paths a serial FC would; the serial path is
    // untouched when demo mode is off (the default).
    let demo = demo_enabled();
    {
        let fc = fc.clone();
        let cancel = cancel.clone();
        if demo {
            tracing::info!("mavlink_router_demo_mode");
            tasks.push(tokio::spawn(async move { fc.run_demo(cancel).await }));
        } else {
            tasks.push(tokio::spawn(async move { fc.run(cancel).await }));
        }
    }

    // Route-aware forwarding: one classifier decodes each FC frame once and
    // picks its audience. Off (the default), it does not run and every
    // consumer reads the flat fan-out. The router sidecar (route table plus
    // the requested FC sensor-stream rates) is published every 2 s when it
    // changed, either way.
    if fc.routes().enabled() {
        tracing::info!("mavlink_route_aware_enabled");
        let hub = fc.routes().clone();
        let frames = fc.subscribe();
        let c = cancel.clone();
        tasks.push(tokio::spawn(routing::run_classifier(
            hub,
            frames,
            fc.lagged().clone(),
            c,
        )));
    }
    {
        let path = std::path::Path::new(dir).join(routing::SIDECAR_NAME);
        let c = cancel.clone();
        tasks.push(tokio::spawn(routing::run_sidecar(fc.clone(), path, c)));
    }

    // The FC sensor lane on the sensor bus: IMU / baro / camera feedback /
    // TIMESYNC out through one publisher, RTCM corrections in. Both degrade to
    // idle when the bus is absent (the publisher drops, the subscriber
    // retries).
    {
        let publisher = ados_sensorbus::Publisher::spawn(
            ados_sensorbus::socket_path(),
            ados_sensorbus::Origin::Fc,
        );
        // `/run/ados/capture/active`: created by the capture recorder while a
        // session records (the dir is setgid and writable by the capture group).
        let marker = ados_protocol::paths::run_dir()
            .join("capture")
            .join("active");
        let lane = crate::fc_sensors::task::run(fc.clone(), publisher, marker, cancel.clone());
        tasks.push(tokio::spawn(lane));
        let rtcm =
            crate::fc_sensors::rtcm::run(fc.clone(), ados_sensorbus::socket_path(), cancel.clone());
        tasks.push(tokio::spawn(rtcm));
    }

    // Where this node's own cameras point, for everything that places a pixel
    // in the world. A ground station's vehicles publish their own.
    if !cfg.is_ground_station() {
        tasks.push(crate::camera_pose::spawn(
            fc,
            std::path::Path::new(dir),
            cancel,
        ));
    }

    // Agent-held signing: load the key before the first heartbeat, then
    // re-read it and persist the signing timestamp every 10 s and at shutdown,
    // so an enrolment or a disable reaches this process without a restart.
    fc.agent_signing().refresh(std::time::SystemTime::now());
    tracing::info!(
        agent_signing = fc.agent_signing().state(),
        "mavlink_agent_signing"
    );
    if cfg.agent_signing {
        let fc = fc.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(signing::PERSIST_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        fc.agent_signing().persist();
                        fc.agent_signing().refresh(std::time::SystemTime::now());
                    }
                    _ = cancel.wait() => {
                        fc.agent_signing().persist();
                        break;
                    }
                }
            }
        }));
    }

    // Ship the attitude-cadence distribution to the logging store.
    //
    // The measurement lives in memory in the read loop, which answers the
    // question only for whoever is holding the process open at the time. A
    // decision about closing a control loop over this link needs the tail
    // across a whole bench run, and needs it to survive the run -- so the
    // percentiles go where they can be queried afterwards rather than only
    // observed live.
    //
    // Every ten seconds, not every arrival: the samples are already summarised
    // by then, and emitting per-message would put a few hundred writes a second
    // onto a store this measurement is not supposed to disturb.
    {
        let fc = fc.clone();
        let cancel = cancel.clone();
        let metrics = ados_protocol::logd::emitter::IngestEmitter::new("ados-mavlink");
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(CADENCE_REPORT_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let s = fc.attitude_cadence();
                        // Nothing to say before the first gap exists. An empty
                        // window emitting zeros would put a fabricated 0 Hz into
                        // the series and make a link that has not started look
                        // like one that stopped.
                        let (Some(hz), Some(p50), Some(p95), Some(p99)) =
                            (s.achieved_hz, s.p50, s.p95, s.p99)
                        else {
                            continue;
                        };
                        use ados_protocol::logd::{Fields, Value};
                        let mut tags = Fields::new();
                        tags.insert("message".to_string(), Value::from("attitude"));
                        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
                        metrics.emit_metric("fc.attitude.achieved_hz", hz, tags.clone());
                        metrics.emit_metric("fc.attitude.period_p50_ms", ms(p50), tags.clone());
                        metrics.emit_metric("fc.attitude.period_p95_ms", ms(p95), tags.clone());
                        metrics.emit_metric("fc.attitude.period_p99_ms", ms(p99), tags.clone());
                        metrics.emit_metric(
                            "fc.attitude.deadline_misses",
                            s.missed_deadline as f64,
                            tags,
                        );
                    }
                    _ = cancel.wait() => break,
                }
            }
        }));
    }

    // 1 Hz companion heartbeat, plus the TX-liveness watchdog that judges it.
    //
    // Deliberately the same task and the same tick: the heartbeat is the demand
    // the watchdog measures against. A writer that exists and a future that has
    // not returned prove nothing about whether bytes are leaving; the heartbeat
    // guarantees the TX byte counter advances at least once a second on any live
    // link, so a flat counter is a dead writer rather than a quiet one. Ordered
    // heartbeat-then-watchdog so the watchdog reads a counter this tick already
    // had its chance to move.
    {
        let fc = fc.clone();
        let cancel = cancel.clone();
        let watchdog = watchdog.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        fc.send_heartbeat().await;
                        fc.tick_tx_watchdog().await;
                        watchdog.beat(super::HEARTBEAT_LOOP);
                    }
                    _ = cancel.wait() => break,
                }
            }
        }));
    }

    // Adaptive stream cadence + parameter sweep (evaluated every second of
    // ADOS time).
    {
        let fc = fc.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(
            async move { fc.run_request_ticks(cancel).await },
        ));
    }
}

/// The PIC sidecar and pairing feed the injector gate and the swarm loop
/// read, so neither ever reads those files on a command path.
pub(super) fn spawn_gate_feed(fc: &Arc<FcConnection>, cancel: &Shutdown, tasks: &mut Tasks) {
    {
        let fc = fc.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move { fc.run_gate_feed(cancel).await }));
    }
    tracing::info!(
        injector_arbitration = fc.injector_arbitration_state(),
        "mavlink_injector_arbitration"
    );
}

/// `control.mode` from the agent config (schema default `ados`).
fn control_mode() -> ados_protocol::pilot::ControlMode {
    let path = ados_protocol::paths::config_path();
    ados_config::schema::load_slice::<String>(&path, "/control/mode")
        .ok()
        .and_then(|m| ados_protocol::pilot::ControlMode::parse(&m))
        .unwrap_or_default()
}

/// `pilot.link_loss_action` from the agent config (schema default `rth`),
/// read when the pilot dies so an operator's change applies without a
/// router restart.
fn link_loss_action() -> crate::pilot_link::LossAction {
    let path = ados_protocol::paths::config_path();
    ados_config::schema::load_slice::<String>(&path, "/pilot/link_loss_action")
        .ok()
        .and_then(|a| crate::pilot_link::LossAction::parse(&a))
        .unwrap_or_default()
}
