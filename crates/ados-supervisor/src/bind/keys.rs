//! WFB key-apply + persisted pair-state. The key fingerprint is the shared
//! `ados_protocol::pair_proof` reader.
//!
//! Parity-critical, called once at `RESTARTING_SERVICES`:
//!   1. validate the inbound blob is exactly 64 bytes (libsodium crypto_box);
//!   2. atomic 0600 write to the role's canonical key (`tx.key`/`rx.key`),
//!      unless the rig already runs on that key;
//!   3. blake2b-8 fingerprint of the peer-public half (16 hex chars);
//!   4. persist `video.wfb.{paired_with_device_id,paired_at,auto_pair_enabled}`
//!      (+ the `ground_station.*` mirror on GS) through `ados_config::store`;
//!   5. drop the setup-complete sentinel; bring the normal wfb unit up on it.
//!
//! Three invariants the Python comments call out, preserved here:
//!   - `auto_pair_enabled` is disarmed **unconditionally** on a real key write,
//!     never gated on `peer_device_id` (a local bind carries no device-id;
//!     gating left every local bind armed → the next boot re-bound and wiped the
//!     fresh key → pairings evaporated across reboot);
//!   - the config rewrite goes through the shared config writer
//!     (`ados_config::store`), so racing another writer never loses a write;
//!   - the key write is atomic (unique temp + fsync + chmod + rename + dir fsync).

use std::path::Path;
use std::sync::Arc;

use ados_config::store::{section, section_path, update_config};
use ados_link_model::config::{
    apply_fleet_fields, unissued_drone_fleet, FleetIdentity, WfbConfig, CONFIG_POINTER,
};

use serde_norway::{Mapping, Value};

use crate::process_manager::ProcessManager;

use super::fsm::iso_now;
use super::orchestrator::BindHost;
use super::BindRole;

mod cameras;
pub use cameras::{apply_video_cameras, persist_video_cameras, CamerasPersist, OPERATOR_OWNER};

/// libsodium crypto_box key-file size: 32-byte secret + 32-byte peer-public.
pub const WFB_KEY_FILE_BYTES: usize = 64;

/// Outcome of a successful [`apply_keypair`].
#[derive(Debug, Clone)]
pub struct PairResult {
    pub paired: bool,
    pub peer_device_id: Option<String>,
    pub paired_at: String,
    pub fingerprint: Option<String>,
    pub role: BindRole,
}

/// Reject anything that is not exactly a 64-byte key file: wfb-ng silently
/// fails decryption on a wrong-shaped key.
pub fn validate_blob(blob: &[u8]) -> Result<(), String> {
    if blob.len() != WFB_KEY_FILE_BYTES {
        return Err(format!(
            "key blob is {} bytes, expected {WFB_KEY_FILE_BYTES}",
            blob.len()
        ));
    }
    Ok(())
}

/// The key file's fingerprint (`ados_protocol::pair_proof::blob_fingerprint`),
/// with the reason when there is none: the bind stages report it.
pub fn read_public_fingerprint(path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    ados_protocol::pair_proof::blob_fingerprint(&data).ok_or_else(|| {
        format!(
            "key file at {} is {} bytes, expected {WFB_KEY_FILE_BYTES}",
            path.display(),
            data.len()
        )
    })
}

fn set_str(map: &mut Mapping, key: &str, val: &str) {
    map.insert(
        Value::String(key.to_string()),
        Value::String(val.to_string()),
    );
}

/// Apply the pair fields to an in-memory config mapping. Pure — split out from
/// the I/O so it is unit-testable without root / a real config path. Sets or
/// pops each pair field, mirrors it onto the ground-station keys on a GS, and
/// writes the fleet addressing the bind assigned.
///
/// `fleet` is `None` when the caller has no assignment to write, and the
/// existing `video.wfb.fleet_id` / `fleet_slot` are then left untouched rather
/// than cleared: a re-pair that carries no assignment must not silently strip a
/// flying drone's slot, which would park its radio on the next restart.
///
/// The one exception is a drone recording a pair (`paired_at` set) that holds
/// no addressing its radio accepts: see [`unissued_drone_fleet`].
pub fn apply_pair_fields(
    root: &mut Mapping,
    role: BindRole,
    peer_device_id: Option<&str>,
    paired_at: Option<&str>,
    auto_pair_enabled: Option<bool>,
    fleet: Option<FleetIdentity>,
    fleet_channel: Option<u8>,
) {
    let fleet = fleet.or_else(|| {
        (role == BindRole::Drone && paired_at.is_some())
            .then(|| unissued_drone_fleet(root))
            .flatten()
    });
    {
        let wfb = section_path(root, &["video", "wfb"]);
        match peer_device_id {
            Some(id) => set_str(wfb, "paired_with_device_id", id),
            None => {
                wfb.remove("paired_with_device_id");
            }
        }
        match paired_at {
            Some(p) => set_str(wfb, "paired_at", p),
            None => {
                wfb.remove("paired_at");
            }
        }
        if let Some(b) = auto_pair_enabled {
            wfb.insert(
                Value::String("auto_pair_enabled".to_string()),
                Value::Bool(b),
            );
        }
        match fleet_channel {
            Some(c) => {
                wfb.insert("fleet_channel".into(), Value::Number(c.into()));
            }
            None => {
                wfb.remove("fleet_channel");
            }
        }
    }
    if let Some(f) = fleet {
        apply_fleet_fields(root, f);
    }

    if role == BindRole::Gs {
        let gs = section(root, "ground_station");
        match peer_device_id {
            Some(id) => {
                set_str(gs, "paired_drone_id", id);
                match paired_at {
                    Some(p) => set_str(gs, "paired_at", p),
                    None => {
                        gs.insert(Value::String("paired_at".to_string()), Value::Null);
                    }
                }
            }
            None => {
                gs.remove("paired_drone_id");
                gs.remove("paired_at");
            }
        }
    }
}

/// Merge the pair state into the config document. False when nothing could be
/// written (the reason is logged).
pub fn persist_pair_state(
    config_path: &Path,
    role: BindRole,
    peer_device_id: Option<&str>,
    paired_at: Option<&str>,
    auto_pair_enabled: Option<bool>,
    fleet: Option<FleetIdentity>,
    fleet_channel: Option<u8>,
) -> bool {
    rewrite_config(config_path, |root| {
        apply_pair_fields(
            root,
            role,
            peer_device_id,
            paired_at,
            auto_pair_enabled,
            fleet,
            fleet_channel,
        )
    })
}

/// What the agent config records about the pair a rig holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPair {
    pub peer_device_id: Option<String>,
    /// The fleet addressing the radio comes up on.
    pub fleet: FleetIdentity,
    /// The channel the ground station put this drone on, `None` for its own home.
    pub fleet_channel: Option<u8>,
    /// The channel the radio comes up on.
    pub home_channel: u8,
}

/// Read the [`RecordedPair`]; the radio's own defaults for a config that is
/// absent or cannot be read (logged by the reader).
pub fn recorded_pair(config_path: &Path) -> RecordedPair {
    let cfg = ados_config::schema::load_slice::<WfbConfig>(config_path, CONFIG_POINTER)
        .unwrap_or_default();
    RecordedPair {
        fleet: FleetIdentity {
            fleet_id: cfg.fleet_id,
            fleet_slot: cfg.fleet_slot,
        },
        fleet_channel: cfg.fleet_channel,
        home_channel: cfg.rendezvous_channel(),
        peer_device_id: cfg.paired_with_device_id,
    }
}

/// Persist only the fleet addressing, the way [`persist_pair_state`] does.
pub fn persist_fleet(config_path: &Path, fleet: FleetIdentity) -> bool {
    rewrite_config(config_path, |root| apply_fleet_fields(root, fleet))
}

/// Apply `mutate` through the shared config writer. False (logged, nothing
/// written) when the document cannot be locked, read, parsed or written.
fn rewrite_config(config_path: &Path, mutate: impl FnOnce(&mut Mapping)) -> bool {
    let written = update_config(config_path, |root| {
        mutate(root);
        Ok(())
    });
    if let Err(e) = &written {
        tracing::error!(error = %e, "config_write_failed");
    }
    written.is_ok()
}

/// Persist an inbound 64-byte key file + pair state and bring the normal wfb
/// unit up on it. The async surface mirrors `PairManager.apply_keypair`;
/// the `Err(String)` path is what the orchestrator wraps into a phase-tagged
/// `BindError` at `RESTARTING_SERVICES`.
///
/// A rig that already runs on this key and addressing keeps its processes: the
/// ground station's radio serves the whole fleet, and restarting it for a drone
/// that joins on the same key would blink every other drone's link and make
/// each of them open a new session. Its radio is only started if the bind left
/// it stopped, and the peer it had stays recorded unless this pair names one.
///
/// `fleet` is the addressing the ground station issued for this pair — slot 0
/// on a GS, the registry-allocated drone slot on a drone. `None` leaves any
/// existing `video.wfb.fleet_id` / `fleet_slot` alone, so a bind that carries
/// no assignment never strips a drone's slot; a drone that holds no usable
/// addressing takes the provisional first slot ([`unissued_drone_fleet`]).
///
/// `fleet_channel` is the channel a ground station with several gave this drone
/// with the key. A radio bind names none, and the pair then meets on each side's
/// own home channel.
///
/// The stop → confirm-inactive → write → start sequence runs inside a spawned
/// task that this function JOINS rather than awaiting inline. A `JoinHandle`
/// await is cancellation-safe: if the caller's future is dropped mid-apply (a
/// bind cancel / watchdog firing on the outer select), the spawned task keeps
/// running to completion on the runtime, so the key is never left half-applied
/// with the unit stopped. Once the blob has arrived here the apply is atomic.
pub async fn apply_keypair(
    pm: Arc<dyn ProcessManager>,
    host: Arc<dyn BindHost>,
    blob: &[u8],
    role: BindRole,
    peer_device_id: Option<&str>,
    fleet: Option<FleetIdentity>,
    fleet_channel: Option<u8>,
) -> Result<PairResult, String> {
    validate_blob(blob)?;

    // Own the inputs so the apply task is self-contained (no borrow can be
    // invalidated by a dropped caller future). The process-manager backend and
    // the host are `Arc`s, cheap to move into the task.
    let blob = blob.to_vec();
    let peer_device_id = peer_device_id.map(|s| s.to_string());
    let handle = tokio::spawn(async move {
        let peer = peer_device_id.as_deref();
        apply_keypair_inner(pm, host, &blob, role, peer, fleet, fleet_channel).await
    });
    // Joining propagates the inner result; a JoinError (the task panicked) is the
    // only way to land here without a result, surfaced as a write failure.
    match handle.await {
        Ok(inner) => inner,
        Err(e) => Err(format!("key apply task failed: {e}")),
    }
}

/// The atomic stop → confirm-inactive → write → start body of [`apply_keypair`],
/// run inside the spawned, joined task so a dropped caller cannot interrupt it
/// mid-sequence.
async fn apply_keypair_inner(
    pm: Arc<dyn ProcessManager>,
    host: Arc<dyn BindHost>,
    blob: &[u8],
    role: BindRole,
    peer_device_id: Option<&str>,
    fleet: Option<FleetIdentity>,
    fleet_channel: Option<u8>,
) -> Result<PairResult, String> {
    let unit = role.normal_unit();
    let target = role.key_path();
    let recorded = host.recorded_pair();
    let key_held = host.read_file(target).is_ok_and(|held| held == blob);
    let settled = key_held
        && fleet.is_none_or(|f| f == recorded.fleet)
        && fleet_channel == recorded.fleet_channel;
    let radio_kept = settled && pm.is_active(unit).await == Some(true);
    // Stop the consumer unit BEFORE writing the key, and confirm it actually
    // went inactive. The prior write-then-restart order raced the supervisor's
    // own service-recovery loop: a `systemctl restart` issued while a start job
    // is already in flight coalesces into it, leaving a process that loaded the
    // OLD key running — bench-observed as a ground station whose wfb_rx started
    // one second before the new rx.key landed and silently decoded nothing.
    // stop → confirm-inactive → write → start guarantees any process running
    // after the start read the new key.
    if !settled {
        stop_confirmed(pm.as_ref(), unit).await;
    }
    if !key_held {
        host.write_key(target, blob)
            .map_err(|e| format!("key write failed: {e}"))?;
    }
    let fingerprint = host.read_public_fingerprint(target).ok();
    let paired_at = iso_now();
    let peer_device_id = peer_device_id.or(recorded.peer_device_id.as_deref().filter(|_| key_held));

    // Disarm auto_pair UNCONDITIONALLY (see module doc) — never gate on peer id.
    // Safe now that the orchestrator's peer-evidence gate keeps an unverified
    // (solo/phantom) bind from ever reaching this apply.
    host.persist_pair_state(
        role,
        peer_device_id,
        Some(&paired_at),
        Some(false),
        fleet,
        fleet_channel,
    );

    // The station's key is a drone's now, whoever made it.
    if role == BindRole::Gs {
        if let Err(e) = host.remove_file(&ados_protocol::first_drone::awaits_drone_path()) {
            tracing::warn!(error = %e, "fleet_key_note_remove_failed");
        }
    }

    // Best-effort setup-complete sentinel (the captive portal stands down).
    let body = format!("{paired_at}\n");
    if let Err(e) = host.write_setup_complete(body.as_bytes()) {
        tracing::warn!(error = %e, "setup_complete_sentinel_failed");
    }

    // Start (not restart): a unit stopped for the bind or above spawns a fresh
    // process tree on the key and addressing on disk, and one that never stopped
    // stays as it is. Issued either way, so a stop job still in flight is
    // replaced instead of taking the radio down after this returns.
    if !pm.start(unit).await {
        tracing::info!(
            unit,
            "wfb_unit_start_skipped (unit may not be installed yet)"
        );
    }
    if !radio_kept {
        nudge_radio_followers(pm.as_ref(), role).await;
    }

    Ok(PairResult {
        paired: true,
        peer_device_id: peer_device_id.map(|s| s.to_string()),
        paired_at,
        fingerprint,
        role,
    })
}

/// Install the key a ground station made for itself. It pairs the station with
/// nobody, so the pair state, auto-pair and the captive portal stay as they
/// are. A receive unit that is running comes up again on the key; one that is
/// not is left to whoever starts it.
pub(super) async fn install_first_key(
    pm: &dyn ProcessManager,
    host: &dyn BindHost,
    blob: &[u8],
) -> Result<(), String> {
    let unit = BindRole::Gs.normal_unit();
    let running = pm.is_active(unit).await != Some(false);
    if running {
        stop_confirmed(pm, unit).await;
    }
    let written = host.write_key(BindRole::Gs.key_path(), blob);
    if running {
        pm.start(unit).await;
        nudge_radio_followers(pm, BindRole::Gs).await;
    }
    written.map_err(|e| format!("key write failed: {e}"))
}

/// Stop `unit` and wait up to 5 s for the service manager to report it gone.
async fn stop_confirmed(pm: &dyn ProcessManager, unit: &str) {
    let _ = pm.stop(unit).await;
    for _ in 0..10 {
        // Only a definite answer confirms the stop; an unanswered probe is not
        // evidence the old process is gone.
        if pm.is_active(unit).await == Some(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    tracing::warn!(unit, "wfb_unit_still_active_before_key_write");
}

/// Restart what does not follow a restarted radio on its own.
async fn nudge_radio_followers(pm: &dyn ProcessManager, role: BindRole) {
    // The drone's video pipeline (camera → mediamtx → tee → UDP 5600 → wfb_tx)
    // does not re-attach to a freshly started wfb_tx on its own — it recovers
    // only via its slow backoff FSM, so video can be silent for many seconds
    // after a bind. Restart it too so the feed re-establishes promptly without
    // a drone reboot. `try_restart`: only a pipeline that is running is cycled;
    // one the supervisor never started (video off, no camera) stays stopped.
    if role == BindRole::Drone && !pm.try_restart("ados-video.service").await {
        tracing::info!("ados_video_restart_failed");
    }
    // The swarm bus derives its beacon key from the shared key file, on both
    // roles. It also re-reads that file on its own cadence; the restart makes a
    // new key take effect now rather than within the next poll, and re-attaches
    // it to the freshly re-brought-up adapter.
    if !pm
        .try_restart(ados_link_model::roles::ADOS_SWARMBUS_UNIT)
        .await
    {
        tracing::info!("ados_swarmbus_restart_failed");
    }
}

#[cfg(test)]
mod tests;
