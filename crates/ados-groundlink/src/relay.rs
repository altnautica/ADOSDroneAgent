//! WFB relay: FEC-forward fragments to a receiver over batman-adv.
//!
//! The drone-facing adapters are brought up on the rendezvous channel
//! ([`crate::role_radio`]) and one [`Forwarder`] sends the served drone's video
//! fragments to the receiver; `wfb-relay.json` is written atomically. In forwarder mode `wfb_rx`
//! prints no stats (`vendor/wfb-ng/src/rx.hpp`: `Forwarder::dump_stats` is
//! empty), so the fragment counters are published as `null` — unmeasured, never
//! a fabricated zero; the receiver's combined counters are the measurement.
//!
//! Discovery is Rust-native: the relay browses `_ados-receiver._tcp` on `bat0`
//! each poll via [`crate::mdns::resolve_receiver`] and forwards to the resolved
//! `(ip, port)`, filtering to the mesh `/24` so it never picks a receiver on the
//! shared LAN. On a receiver change the old forwarder is terminated (SIGTERM,
//! 3s grace, SIGKILL) and a fresh one spawned; a forwarder that exits on its own
//! is respawned on the next pass, and the link reads up only once a forwarder has
//! survived its start; a receiver-loss grace window marks the link
//! down, emits `receiver_unreachable` across the cross-process event seam, and
//! tears the forwarder down.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::shutdown::Shutdown;
use serde_json::json;
use tokio::sync::Mutex;

use crate::forwarder::{Forwarder, ForwarderState};
use crate::gs_config::GroundStationConfig;
use crate::mesh_events;
use crate::role_radio::RoleRadio;

/// Receiver-loss grace window: how long the relay tolerates the receiver
/// dropping off mDNS before it marks the link down.
const RECEIVER_LOST_GRACE_MS: i64 = 15_000;
/// Poll cadence for re-resolving the receiver and republishing state.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// mDNS resolve timeout per poll.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);
/// Fixed retry for the drone-facing radio while none is usable. No cap:
/// an adapter plugged in after boot is picked up within one interval.
const ADAPTER_RETRY: Duration = Duration::from_secs(5);
/// The forwarder's stderr log (diagnostics only; a file never fills the way an
/// unread pipe does).
const FORWARDER_LOG: &str = "wfb-gs-forwarder.log";

/// The relay's published state (the `wfb-relay.json` shape, byte-identical to
/// the Python `_write_state`). `Deserialize` round-trips the on-disk file shape
/// for parity assertions and any reader that loads the sidecar back.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RelayState {
    pub role: String,
    pub drone_iface: String,
    /// The channel the drone-facing radio is on. `None`: not up, or unreadable.
    #[serde(default)]
    pub channel: Option<u8>,
    pub receiver_ip: Option<String>,
    pub receiver_port: i64,
    pub receiver_last_seen_ms: i64,
    /// Fragments captured off-air. `None`: the forwarder reports no counters.
    pub fragments_seen: Option<i64>,
    /// Fragments forwarded to the receiver. `None`: unmeasured, as above.
    pub fragments_forwarded: Option<i64>,
    pub up: bool,
    pub mesh_iface: String,
    /// The WFB adapter the role resolver left to the mesh carrier (role
    /// `mesh`), which the mesh manager binds to batman-adv. `None` when no
    /// adapter has that role and the mesh manager keeps its own pick.
    #[serde(default)]
    pub mesh_adapter: Option<String>,
}

impl Default for RelayState {
    fn default() -> Self {
        Self {
            role: "relay".to_string(),
            drone_iface: String::new(),
            channel: None,
            receiver_ip: None,
            receiver_port: 5800,
            receiver_last_seen_ms: 0,
            fragments_seen: None,
            fragments_forwarded: None,
            up: false,
            mesh_iface: "bat0".to_string(),
            mesh_adapter: None,
        }
    }
}

impl RelayState {
    /// Atomically write the state to `wfb-relay.json` (Contract-E path). The
    /// run-dir path resolves via `run_path` (honouring the `ADOS_RUN_DIR`
    /// override); the write itself is delegated to `write_to` so tests can target
    /// an explicit temp path without mutating process-global env.
    pub fn write(&self) -> std::io::Result<()> {
        self.write_to(Path::new(&crate::paths::run_path("wfb-relay.json")))
    }

    /// Atomically write the state to an explicit sidecar path. The path seam that
    /// lets a test write into its own temp dir without touching `ADOS_RUN_DIR`.
    pub fn write_to(&self, path: &Path) -> std::io::Result<()> {
        ados_protocol::sidecar::write_json_atomic(path, self, 0o644)
    }

    /// Write the state file AND ship the same body to the logging store as a
    /// single `gs.relay_state` event. The struct is persisted to disk directly,
    /// so the on-disk sidecar stays byte-identical to `write()`; the JSON value
    /// is built only for the store event. Best-effort: an absent logging daemon
    /// drops the event without disturbing the poll loop, and an I/O error on the
    /// file write is surfaced to the caller exactly as `write()` does.
    pub fn write_and_emit(
        &self,
        ingest: Option<&ados_protocol::logd::emitter::IngestEmitter>,
    ) -> std::io::Result<()> {
        self.write_and_emit_to(Path::new(&crate::paths::run_path("wfb-relay.json")), ingest)
    }

    /// [`write_and_emit`](Self::write_and_emit) against an explicit sidecar path.
    /// The path seam that keeps a test's best-effort write inside its own temp
    /// tree without mutating the process-global `ADOS_RUN_DIR`.
    pub fn write_and_emit_to(
        &self,
        path: &Path,
        ingest: Option<&ados_protocol::logd::emitter::IngestEmitter>,
    ) -> std::io::Result<()> {
        let res = ados_protocol::sidecar::write_json_atomic(path, self, 0o644);
        if let Some(em) = ingest {
            let v = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
            em.emit_event(
                "gs.relay_state",
                ados_protocol::logd::Level::Info,
                crate::wfb_rx::stats::json_object_to_fields(&v),
            );
        }
        res
    }
}

/// True when the receiver should be treated as lost: a previously-seen
/// receiver has gone silent past the grace window while the link was up.
/// A receiver never seen (`last_seen_ms == 0`) is not stale.
fn receiver_is_stale(last_seen_ms: i64, was_up: bool, now_ms: i64) -> bool {
    last_seen_ms > 0 && was_up && (now_ms - last_seen_ms) > RECEIVER_LOST_GRACE_MS
}

/// Run the relay role to completion (until `shutdown` fires).
///
/// Brings the drone-facing adapters up (the last adapter left to the mesh
/// carrier when no roles are configured), then loops: re-resolve the receiver
/// over mDNS on `bat0`; on a receiver change stop the old forwarder and start a
/// fresh one; once it has survived its start mark the link up and emit
/// `relay_connected`; on receiver loss past the grace window mark the link down
/// and emit `receiver_unreachable`; write `wfb-relay.json` every poll. On
/// shutdown the forwarder is stopped gracefully and `up=false` is persisted.
pub async fn run(
    shutdown: Shutdown,
    ingest: Option<ados_protocol::logd::emitter::IngestEmitter>,
    progress: ados_service::progress::MonitorProgress,
) {
    let cfg = GroundStationConfig::load_from(&ados_protocol::paths::config_path());
    let mesh_iface = cfg.mesh.bat_iface.clone();
    let service_type = cfg.wfb_relay.receiver_mdns_service.clone();

    let state = Arc::new(Mutex::new(RelayState {
        mesh_iface: mesh_iface.clone(),
        receiver_port: cfg.wfb_relay.receiver_port as i64,
        ..Default::default()
    }));

    // Bring the drone-facing radio up. While none is usable or the regulatory
    // gate refuses, publish the down state and retry on a fixed interval,
    // stamping progress so a correctly parked relay is not restarted by the
    // systemd watchdog; an adapter plugged in later is picked up.
    let mut reported = false;
    let radio = loop {
        progress.mark();
        if let Some(mut radio) = RoleRadio::resolve("relay", !reported).await {
            {
                // The sidecar names the first drone-facing adapter (the
                // forwarder captures on all of them) and the adapter left to
                // the mesh carrier, which the mesh manager binds to batman-adv.
                let mut s = state.lock().await;
                s.drone_iface = radio.rx_ifaces()[0].clone();
                s.mesh_adapter = radio.mesh_adapter();
            }
            if radio.prepare(!reported).await {
                break radio;
            }
        }
        if !reported {
            tracing::error!("wfb_relay_radio_not_ready");
            reported = true;
        }
        let _ = state.lock().await.write_and_emit(ingest.as_ref());
        tokio::select! {
            _ = shutdown.wait() => return,
            _ = tokio::time::sleep(ADAPTER_RETRY) => {}
        }
    };

    let mut forwarder: Option<Forwarder> = None;
    // The receiver the forwarder feeds and the drone link it forwards. A change
    // in either (a new receiver, or the operator selecting another drone)
    // replaces the forwarder.
    let mut current_target: Option<(Ipv4Addr, u16, u32)> = None;
    let mut reported_no_drone = false;

    loop {
        // One stamp per pass: mDNS resolve, forwarder reconcile, state write.
        progress.mark();
        match forwarder.as_mut().map(|f| f.state(Instant::now())) {
            // Forgotten here, so the receiver reconcile below starts a fresh
            // one on this same pass.
            Some(ForwarderState::Exited) => {
                tracing::warn!("wfb_relay_forwarder_exited_respawning");
                forwarder = None;
                current_target = None;
                state.lock().await.up = false;
            }
            Some(ForwarderState::Up) => {
                let mut s = state.lock().await;
                if !s.up {
                    s.up = true;
                    mesh_events::emit(
                        mesh_events::KIND_RELAY_CONNECTED,
                        json!({ "receiver_ip": s.receiver_ip, "receiver_port": s.receiver_port }),
                    );
                    tracing::info!(target = ?current_target, "wfb_relay_forwarding");
                }
            }
            Some(ForwarderState::Settling) | None => {}
        }
        let resolved =
            crate::mdns::resolve_receiver(&service_type, &mesh_iface, RESOLVE_TIMEOUT).await;
        let now = mesh_events::now_ms();
        let link = crate::selection::shown_video_link().map(|(_, link)| link);
        if link.is_none() && !reported_no_drone {
            tracing::warn!("wfb_relay_no_registered_drone");
        }
        reported_no_drone = link.is_none();
        let receiver = resolved.and_then(|(ip, port)| Some((ip.parse::<Ipv4Addr>().ok()?, port)));

        if let (Some((ip, port)), Some(link_id)) = (receiver, link) {
            state.lock().await.receiver_last_seen_ms = now;
            if current_target != Some((ip, port, link_id)) {
                // Receiver or drone changed (or the forwarder died): stop the
                // old forwarder, start a fresh one.
                if let Some(old) = forwarder.take() {
                    old.stop().await;
                }
                {
                    let mut s = state.lock().await;
                    s.receiver_ip = Some(ip.to_string());
                    s.receiver_port = port as i64;
                    s.up = false;
                }
                match Forwarder::start(radio.rx_ifaces(), ip, port, link_id, FORWARDER_LOG) {
                    Ok(started) => {
                        forwarder = Some(started);
                        current_target = Some((ip, port, link_id));
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "wfb_relay_spawn_failed");
                        current_target = None;
                    }
                }
            }
        } else if link.is_none() {
            // No drone to forward: nothing this relay forwards is real.
            if let Some(old) = forwarder.take() {
                old.stop().await;
            }
            current_target = None;
            if receiver.is_some() {
                state.lock().await.receiver_last_seen_ms = now;
            }
            state.lock().await.up = false;
        } else {
            // No receiver this poll: if we had one and the grace window passed,
            // mark the link down, emit the event, and stop the forwarder.
            let (last_seen, was_up, last_ip) = {
                let s = state.lock().await;
                (s.receiver_last_seen_ms, s.up, s.receiver_ip.clone())
            };
            if receiver_is_stale(last_seen, was_up, now) {
                let stale = now - last_seen;
                state.lock().await.up = false;
                mesh_events::emit(
                    mesh_events::KIND_RECEIVER_UNREACHABLE,
                    json!({ "last_receiver": last_ip, "stale_ms": stale }),
                );
                if let Some(old) = forwarder.take() {
                    old.stop().await;
                }
                current_target = None;
                tracing::warn!(stale_ms = stale, "wfb_relay_receiver_unreachable");
            }
        }

        let channel = radio.live_channel().await;
        {
            let mut s = state.lock().await;
            s.channel = channel;
            if let Err(e) = s.write_and_emit(ingest.as_ref()) {
                tracing::debug!(error = %e, "relay_state_write_failed");
            }
        }

        tokio::select! {
            _ = shutdown.wait() => break,
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }

    // Clean shutdown: stop the forwarder, persist the down state and hand the
    // adapters back to the kernel.
    if let Some(running) = forwarder.take() {
        running.stop().await;
    }
    {
        let mut s = state.lock().await;
        s.up = false;
        s.channel = None;
        let _ = s.write_and_emit(ingest.as_ref());
    }
    radio.release().await;
    tracing::info!("wfb_relay_stopped");
}

#[cfg(test)]
mod tests;
