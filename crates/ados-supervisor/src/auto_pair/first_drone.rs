//! A ground station with a radio and no drone: it makes its fleet key, then
//! keeps looking for the first drone until one has that key.

use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use crate::bind::orchestrator::BindOrchestrator;
use crate::bind::BindRole;

/// How long the station listens on its radio after a bind that heard a drone
/// and still failed. That drone may have taken the key as the bind broke off,
/// and another window straight away would keep the station from hearing it.
pub const LISTEN_AFTER_CONTACT: Duration = Duration::from_secs(60);

/// What the auto-pair loop keeps about the search.
#[derive(Default)]
pub struct FirstDrone {
    listen_until: Option<Instant>,
    /// Why no key could be made, as last logged.
    failure: Option<String>,
}

impl FirstDrone {
    /// Make the station's fleet key when it holds none; tried again on every
    /// call that finds none.
    pub async fn make_key(&mut self, orch: &BindOrchestrator) {
        let failure = orch.create_fleet_key().await.err();
        if failure != self.failure {
            if let Some(error) = &failure {
                tracing::warn!(error, "fleet_key_create_failed");
            }
            self.failure = failure;
        }
    }

    /// Whether the station still has no drone. `link_carries`: its receivers
    /// decode something, which only a drone holding its key can send.
    pub fn searching(&self, orch: &BindOrchestrator, link_carries: impl FnOnce() -> bool) -> bool {
        if !orch.awaits_drone() {
            return false;
        }
        let found = link_carries();
        if found {
            tracing::info!("fleet_first_drone_heard");
            orch.drone_found();
        }
        !found
    }

    /// Whether a bind window may open now.
    pub fn may_look(&self) -> bool {
        self.listen_until
            .is_none_or(|until| Instant::now() >= until)
    }

    /// Take the result of a bind this station ran.
    pub fn after_bind(&mut self, session: &Value) {
        let contact = !session["last_frame_at_s"].is_null();
        self.listen_until = (contact && session["state"] != "paired")
            .then(|| Instant::now() + LISTEN_AFTER_CONTACT);
    }
}

/// Whether the ground station's receivers decode a drone right now.
pub(super) fn link_carries() -> bool {
    let fresh = crate::pair_proof::PairRearmConfig::default().stats_fresh_ceiling;
    crate::pair_proof::read_signals_default(BindRole::Gs, fresh).is_some_and(|s| s.proven)
}

/// Whether this ground station's own radio plane reads the key: a relay or a
/// receiver works for a mesh, whose key it is given.
pub(super) fn runs_its_own_radio() -> bool {
    crate::config::read_current_role(&ados_config::mesh_role_path()) == "direct"
}
