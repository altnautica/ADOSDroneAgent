//! The fleet key a ground station makes for itself, before any drone.
//!
//! A drone that joins over the hotspot receives the fleet key with its slot, so
//! a station that waited for a radio bind to have one would have nothing to
//! give. It uses the bind's own generator, files and guard: a bind that starts
//! meanwhile waits and then hands out this key, and one already running makes
//! the key itself.

use std::sync::atomic::Ordering;

use ados_link_model::fleet_key::FleetKeypair;
use ados_protocol::first_drone::{awaits_drone, awaits_drone_path};
use ados_protocol::pair_proof::blob_fingerprint;

use super::{BindOrchestrator, InProgressGuard};
use crate::bind::{keys, BindRole, UPSTREAM_DRONE_KEY, UPSTREAM_GS_KEY};

impl BindOrchestrator {
    /// Whether this ground station made its key itself and no drone has it yet.
    pub fn awaits_drone(&self) -> bool {
        let read = |path: &str| self.host.read_file(path).ok();
        awaits_drone(
            read(&awaits_drone_path()).as_deref(),
            read(BindRole::Gs.key_path()).as_deref(),
        )
    }

    /// Record that a drone has this ground station's key.
    pub fn drone_found(&self) {
        if let Err(e) = self.host.remove_file(&awaits_drone_path()) {
            tracing::warn!(error = %e, "fleet_key_note_remove_failed");
        }
    }

    /// Give this ground station a fleet key when it holds none. Whether it did.
    ///
    /// Any key file already there, whole or not, matched or not, is somebody's:
    /// a fleet's, another station's, or what an unpair left on purpose. Only an
    /// operator's bind decides about those.
    pub async fn create_fleet_key(&self) -> Result<bool, String> {
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(false);
        };
        for path in [BindRole::Gs.key_path(), UPSTREAM_GS_KEY, UPSTREAM_DRONE_KEY] {
            if self.read_upstream(path).map_err(|e| e.message)?.is_some() {
                return Ok(false);
            }
        }
        // Keeps the supervisor from restarting the radio while it is stopped.
        self.session_in_progress.store(true, Ordering::SeqCst);
        let _in_progress = InProgressGuard(self.session_in_progress.clone());
        self.save_upstream_pair().map_err(|e| e.message)?;
        let made = self.generate_and_install().await;
        // Takes back a pair that did not become the radio key.
        self.settle_upstream_pair();
        let fingerprint = made?;
        tracing::info!(fingerprint, "fleet_key_created");
        Ok(true)
    }

    async fn generate_and_install(&self) -> Result<String, String> {
        self.host.generate_keypair().await?;
        let read = |path: &str| {
            self.host
                .read_file(path)
                .map_err(|e| format!("cannot read {path}: {e}"))
        };
        let pair = FleetKeypair::matched(&read(UPSTREAM_GS_KEY)?, &read(UPSTREAM_DRONE_KEY)?)
            .ok_or("the generated key files do not belong together")?;
        let fingerprint = blob_fingerprint(&pair.gs).ok_or("the generated key is not whole")?;
        // The note first: a key without it would read as paired with a drone.
        self.host
            .write_key(&awaits_drone_path(), fingerprint.as_bytes())?;
        keys::install_first_key(self.pm.as_ref(), self.host.as_ref(), &pair.gs).await?;
        Ok(fingerprint)
    }
}
