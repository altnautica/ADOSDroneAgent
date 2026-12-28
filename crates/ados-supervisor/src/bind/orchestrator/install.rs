//! The fleet key a ground station handed this drone over its own hotspot,
//! installed without a radio bind.
//!
//! It goes through the same single-flight guard and key apply as a bind, so
//! the two can never write the key at once, and ends in the same state: the
//! drone half in `/etc/drone.key` (the secret the hop, presence and swarm keys
//! derive from) and in `tx.key`, the fleet addressing recorded, auto-pair
//! disarmed.

use std::sync::atomic::Ordering;

use ados_link_model::config::FleetIdentity;

use super::{BindOrchestrator, InProgressGuard};
use crate::bind::{keys, BindRole, LOCK_RECLAIM_TIMEOUT, UPSTREAM_DRONE_KEY};

impl BindOrchestrator {
    /// Whether this drone's radio is set up on `key` at `fleet` already, and on
    /// `channel` when one is given.
    pub fn holds_fleet_key(&self, key: &[u8], fleet: FleetIdentity, channel: Option<u8>) -> bool {
        let recorded = self.host.recorded_pair();
        [BindRole::Drone.key_path(), UPSTREAM_DRONE_KEY]
            .iter()
            .all(|path| self.host.read_file(path).is_ok_and(|held| held == key))
            && recorded.fleet == fleet
            && channel.is_none_or(|c| c == recorded.home_channel)
    }

    /// Whether this drone holds a radio key at all, so replacing it can drop a
    /// link that works.
    pub fn holds_radio_key(&self) -> bool {
        self.host
            .read_public_fingerprint(BindRole::Drone.key_path())
            .is_ok()
    }

    /// Install `key`, the drone half of the fleet keypair of the ground station
    /// `gs_device_id`, at the addressing it issued and on the channel it put the
    /// drone on (`None` leaves the drone on the one it is on). Restarts the radio on it; a
    /// drone that already holds it is left alone.
    ///
    /// A bind in flight is cancelled first: an unpaired drone runs one almost
    /// without pause, looking for the key this call brings. One that is already
    /// applying its key finishes, and the error asks the caller to try again.
    pub async fn install_fleet_key(
        &self,
        key: &[u8],
        gs_device_id: &str,
        fleet: FleetIdentity,
        channel: Option<u8>,
    ) -> Result<(), String> {
        keys::validate_blob(key)?;
        if self.holds_fleet_key(key, fleet, channel) {
            return Ok(());
        }
        let _guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                self.cancel_current();
                tokio::time::timeout(LOCK_RECLAIM_TIMEOUT, self.lock.lock())
                    .await
                    .map_err(|_| "a radio bind is still in progress".to_string())?
            }
        };
        // Keeps the supervisor from restarting the radio while it is stopped.
        self.session_in_progress.store(true, Ordering::SeqCst);
        let _in_progress = InProgressGuard(self.session_in_progress.clone());
        self.host.write_key(UPSTREAM_DRONE_KEY, key)?;
        let applied = keys::apply_keypair(
            self.pm.clone(),
            self.host.clone(),
            key,
            BindRole::Drone,
            Some(gs_device_id),
            Some(fleet),
            channel.or(self.host.recorded_pair().fleet_channel),
        )
        .await?;
        tracing::info!(
            gs_device_id,
            fingerprint = applied.fingerprint,
            slot = fleet.fleet_slot,
            "fleet_radio_key_installed"
        );
        Ok(())
    }
}
