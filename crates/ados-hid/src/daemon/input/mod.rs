//! `ados-input` daemon.
//!
//! Owns the input-device lifecycle for the ground-station profile: a 1 Hz
//! hotplug poll of the attached gamepads, primary-device persistence, and the
//! auto-claim feed into the PIC arbiter. On a gamepad connect it forwards a
//! `gamepad_connected` op to the `ados-pic` daemon over the PIC control socket
//! (the IPC seam) so the arbiter both auto-claims and records the device as the
//! PIC-bound primary, rather than holding its own arbiter, keeping a single
//! owner of PIC state.
//!
//! On a gamepad DISCONNECT it asks the arbiter which device is the PIC-bound
//! primary (`get_state` -> `primary_gamepad_id`) and, when the removed device is
//! that primary, forwards a `disconnect` op so the arbiter drops PIC. Pulling
//! the primary stick must release control; the arbiter is the single source of
//! truth for which gamepad is bound, so the daemon reads it rather than tracking
//! a separate copy.
//!
//! While the pad stays connected it heartbeats the claim it holds.
//!
//! On a host with no `/dev/input` gamepads the poll simply reports an empty set;
//! the daemon stays up so a later hotplug is caught. Modelled on the supervisor
//! main loop.

use std::path::Path;
use std::time::Duration;

use std::sync::Arc;

use ados_protocol::shutdown::Shutdown;
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Mutex;

use crate::hid_cmd::{self, CmdState};
use crate::input::{HotplugKind, HotplugTracker, PollOutcome, Snapshot};
use crate::paths::hid_cmd_sock;
use crate::sidecar::GS_INPUT_JSON;

/// Client id the auto-claim runs under, matching the kiosk hint the arbiter's
/// hotplug integration uses.
const CLIENT_HINT: &str = "hdmi-kiosk";

/// How often a connected pad's claim is heartbeated: three beats fit in the
/// arbiter's 30 s timeout.
const PIC_HEARTBEAT_EVERY: Duration = Duration::from_secs(10);

fn init_logging() {
    use ados_protocol::logd::layer::LogdLayer;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;

    let filter = ados_protocol::log_filter::directives();

    // The logd layer ships records to the logging daemon's ingest socket
    // alongside the primary sink; it is best-effort and never blocks the service.
    #[cfg(target_os = "linux")]
    {
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(LogdLayer::new("ados-input"))
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-input"))
        .try_init();
}

#[cfg(target_os = "linux")]
fn sd_ready() {
    if let Err(e) = sd_notify::notify(&[sd_notify::NotifyState::Ready]) {
        tracing::debug!(error = %e, "sd_notify READY failed");
    }
}

#[cfg(not(target_os = "linux"))]
fn sd_ready() {}

#[cfg(target_os = "linux")]
fn sd_watchdog() {
    let _ = sd_notify::notify(&[sd_notify::NotifyState::Watchdog]);
}

#[cfg(not(target_os = "linux"))]
fn sd_watchdog() {}

/// Enumerate the current gamepad set. On Linux this reads evdev; elsewhere it is
/// always empty (the dev host has no joystick subsystem), so the diff engine and
/// the daemon loop still run.
fn enumerate() -> Snapshot {
    #[cfg(target_os = "linux")]
    {
        crate::input::enumerate_gamepads()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Snapshot::new()
    }
}

/// The `ados-input` binary's entry point.
pub fn run() -> std::process::ExitCode {
    super::exit_code(serve())
}

#[tokio::main]
async fn serve() -> Result<()> {
    init_logging();
    tracing::info!("ados-input starting");

    let state_path = Path::new(GS_INPUT_JSON);
    // The running hotplug tracker, shared behind a mutex with the operator command
    // socket: the poll loop locks it to diff the device set, and the command socket
    // locks it to apply a `set_primary` selection on the running state so a later
    // poll does not re-promote a different device. Single owner, two callers.
    let tracker = Arc::new(Mutex::new(HotplugTracker::from_sidecar(state_path)));
    tracing::info!(primary = ?tracker.lock().await.primary(), "input primary loaded");

    // The operator command socket (`/run/ados/hid-cmd.sock`): the native front
    // forwards the primary-gamepad selection here so it lands on the running
    // tracker (the single owner of the live primary) and persists the sidecar in
    // lockstep, rather than touching only the on-disk record. Always served — the
    // primary selection is a ground-station write the GCS Hardware tab drives.
    // The binding document (Settings › Controls) and the present primary pad,
    // shared with the native controller loop.
    let saved = crate::sidecar::GroundStationInput::load(state_path);
    let (saved_bindings, saved_rc) = saved.map_or((None, None), |g| (g.bindings, g.rc));
    let (bindings_tx, bindings_rx) = tokio::sync::watch::channel(
        saved_bindings.unwrap_or_else(crate::pilot_input::bindings::ControlsDoc::ados_default),
    );
    let (rc_tx, rc_rx) = tokio::sync::watch::channel(saved_rc.unwrap_or_default());
    let (primary_tx, primary_rx) = tokio::sync::watch::channel::<Option<String>>(None);
    #[cfg(target_os = "linux")]
    tokio::spawn(crate::pilot_input::runner::run(
        crate::pilot_input::runner::RunnerConfig {
            pilot_sock: crate::paths::pilot_sock(),
            state_path: crate::paths::gs_input_state_json(),
            bindings: bindings_rx,
            primary: primary_rx,
            rc: rc_rx,
        },
    ));
    #[cfg(not(target_os = "linux"))]
    drop((bindings_rx, primary_rx, rc_rx));

    {
        let cmd_state = CmdState {
            tracker: tracker.clone(),
            sidecar_path: state_path.to_path_buf(),
            bindings: bindings_tx,
            rc: rc_tx,
        };
        tokio::spawn(async move {
            // Serves until the process exits.
            hid_cmd::serve(cmd_state, &hid_cmd_sock(), Shutdown::new()).await;
        });
    }

    sd_ready();

    let mut tick =
        tokio::time::interval(Duration::from_secs_f64(crate::input::HOTPLUG_POLL_SECONDS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The systemd keep-alive: fed from this loop, so a hung device scan
    // withholds it, and only while the command socket answers a read, which also
    // proves the tracker is not locked up.
    let mut keepalive = super::keepalive_interval();
    let command_sock = hid_cmd_sock();

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    // Due at once, so a restart picks up a claim that is already ageing.
    let mut beat_at: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            _ = tick.tick() => {
                let snapshot = enumerate();
                let outcome = {
                    let mut t = tracker.lock().await;
                    let present = t.primary().filter(|p| snapshot.contains_key(*p)).map(str::to_string);
                    primary_tx.send_if_modified(|cur| {
                        let changed = *cur != present;
                        *cur = present;
                        changed
                    });
                    t.poll(snapshot)
                };
                handle_outcome(&outcome, state_path).await;
                if beat_at.is_none_or(|t| t.elapsed() >= PIC_HEARTBEAT_EVERY) {
                    beat_at = Some(tokio::time::Instant::now());
                    let attached = tracker.lock().await.attached().clone();
                    let beat = heartbeat_claim(&attached);
                    match tokio::time::timeout(super::PROBE_BOUND, beat).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => tracing::debug!(error = %e, "pic heartbeat failed"),
                        Err(_) => tracing::debug!("pic heartbeat timed out"),
                    }
                }
            }
            _ = keepalive.tick() => {
                if super::socket_answers(&command_sock, br#"{"op":"get_primary"}"#).await {
                    sd_watchdog();
                } else {
                    tracing::warn!(
                        sock = %command_sock.display(),
                        "input command socket is not answering; withholding the watchdog"
                    );
                }
            }
            _ = sigterm.recv() => {
                tracing::info!("received SIGTERM");
                break;
            }
            _ = sigint.recv() => {
                tracing::info!("received SIGINT");
                break;
            }
        }
    }

    tracing::info!("ados-input stopped");
    Ok(())
}

/// Act on one poll: persist a newly auto-promoted primary, and forward each
/// connect to the PIC arbiter's auto-claim over the IPC seam.
async fn handle_outcome(outcome: &PollOutcome, state_path: &Path) {
    if let Some(primary) = &outcome.auto_primary {
        tracing::info!(device_id = %primary, "input primary auto-assigned");
        // The tracker already holds the new primary; persist it.
        if let Err(e) =
            crate::sidecar::GroundStationInput::save_primary(state_path, Some(primary.clone()))
        {
            tracing::error!(error = %e, "failed to persist input primary");
        }
    }
    for ev in &outcome.events {
        match ev.kind {
            HotplugKind::Connected => {
                tracing::info!(device_id = %ev.device_id, name = %ev.name, "gamepad connected");
                // Auto-claim PIC for the kiosk and bind this gamepad as the
                // PIC-bound primary. The arbiter is a no-op when PIC is held.
                if let Err(e) = forward_gamepad_connected(&ev.device_id).await {
                    tracing::debug!(error = %e, "pic auto-claim forward failed");
                }
            }
            HotplugKind::Disconnected => {
                tracing::info!(device_id = %ev.device_id, "gamepad disconnected");
                // Drop PIC when the removed device is the arbiter's PIC-bound
                // primary. Pulling the primary stick must release control.
                match forward_primary_disconnect(&ev.device_id).await {
                    Ok(true) => tracing::warn!(
                        device_id = %ev.device_id,
                        "primary gamepad removed; dropped PIC"
                    ),
                    Ok(false) => {}
                    Err(e) => tracing::debug!(error = %e, "pic disconnect forward failed"),
                }
            }
        }
    }
}

/// One newline-JSON request -> the one-line reply, parsed as JSON. Used for the
/// request/response ops on the PIC control socket.
async fn pic_request(req: &serde_json::Value) -> std::io::Result<serde_json::Value> {
    let mut stream = UnixStream::connect(crate::paths::pic_sock()).await?;
    let mut body = serde_json::to_vec(req)?;
    body.push(b'\n');
    stream.write_all(&body).await?;
    stream.flush().await?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\n') {
            break;
        }
    }
    let line = match buf.iter().position(|&b| b == b'\n') {
        Some(i) => &buf[..i],
        None => &buf[..],
    };
    serde_json::from_slice(line)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Forward a gamepad connect to the `ados-pic` daemon over the control socket.
/// The arbiter records the device as the PIC-bound primary and auto-claims for
/// the kiosk hint when nobody holds PIC; it is a no-op when PIC is already held.
async fn forward_gamepad_connected(device_id: &str) -> std::io::Result<()> {
    let req = serde_json::json!({
        "op": "gamepad_connected",
        "device_id": device_id,
        "client_id_hint": CLIENT_HINT,
    });
    let _ = pic_request(&req).await?;
    Ok(())
}

/// When `device_id` is the arbiter's PIC-bound primary, forward a `disconnect`
/// op carrying the holder read in the same `get_state`, and return `true` when
/// the arbiter dropped PIC. Returns `false` when the removed device is not the
/// primary or the claim has since moved to another holder (the arbiter answers
/// `E_NOT_HOLDER`). The arbiter owns `primary_gamepad_id`, so this reads it
/// from `get_state` rather than keeping a local copy that could drift across the
/// process boundary.
async fn forward_primary_disconnect(device_id: &str) -> std::io::Result<bool> {
    let state = pic_request(&serde_json::json!({"op": "get_state"})).await?;
    let Some(req) = primary_disconnect_request(&state, device_id) else {
        return Ok(false);
    };
    let reply = pic_request(&req).await?;
    Ok(reply.get("ok").and_then(|v| v.as_bool()) == Some(true))
}

/// Keep the pad's claim alive: the arbiter drops a claim nobody heartbeats
/// for 30 s, which would hand the lane to an autonomous injector while the
/// operator flies.
async fn heartbeat_claim(attached: &Snapshot) -> std::io::Result<()> {
    if attached.is_empty() {
        return Ok(());
    }
    let state = pic_request(&serde_json::json!({"op": "get_state"})).await?;
    if let Some(req) = claim_heartbeat(&state, attached) {
        pic_request(&req).await?;
    }
    Ok(())
}

/// The `heartbeat` op for the claim a connected pad holds, or `None` when
/// someone else holds it or the pad it is bound to is gone.
fn claim_heartbeat(state: &serde_json::Value, attached: &Snapshot) -> Option<serde_json::Value> {
    if state.get("claimed_by").and_then(|v| v.as_str()) != Some(CLIENT_HINT) {
        return None;
    }
    let bound = state.get("primary_gamepad_id").and_then(|v| v.as_str());
    bound
        .map_or(!attached.is_empty(), |id| attached.contains_key(id))
        .then(|| serde_json::json!({"op": "heartbeat", "client_id": CLIENT_HINT}))
}

/// The `disconnect` op for a removed gamepad, or `None` when the device is not
/// the primary bound to a live claim.
fn primary_disconnect_request(
    state: &serde_json::Value,
    device_id: &str,
) -> Option<serde_json::Value> {
    let primary = state.get("primary_gamepad_id").and_then(|v| v.as_str());
    if primary != Some(device_id) {
        return None;
    }
    let holder = state.get("claimed_by").and_then(|v| v.as_str())?;
    Some(serde_json::json!({"op": "disconnect", "client_id": holder}))
}

#[cfg(test)]
mod tests;
