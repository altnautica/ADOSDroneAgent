//! The second output of a dual-encode drone: respawning it at a new tier.
//!
//! It is one of the secondary legs (see [`super::secondary`]), which start it,
//! watch its byte counter and bring it back when it dies. This is the one thing
//! no other secondary does: change settings while it runs.

use ados_link_model::encoder::{EncoderSettings, GRID_PATH};

use super::*;

impl VideoOrchestrator {
    /// Whether the second output's encoder is up.
    pub(crate) fn second_output_running(&mut self) -> bool {
        self.secondary_encoders
            .iter_mut()
            .any(|(id, p)| id == GRID_PATH && p.is_running())
    }

    /// Run the second output at `settings` from now on, respawning its encoder.
    /// `main` keeps running throughout. `false` when no encoder came up (no
    /// media server yet, or a spawn that failed): the settings are kept and the
    /// next start of the leg uses them.
    pub(crate) async fn restart_second_output(&mut self, settings: EncoderSettings) -> bool {
        let Some(leg) = self
            .legs
            .iter_mut()
            .find(|l| !l.is_primary && l.id == GRID_PATH)
        else {
            return false;
        };
        leg.set_settings(settings);
        let source = leg.source.clone();
        // A fresh pipe first: the outgoing encoder reads end-of-file and exits
        // even when its camera has gone silent.
        self.renew_framebus_for(&source);
        let (outgoing, kept) = std::mem::take(&mut self.secondary_encoders)
            .into_iter()
            .partition::<Vec<_>, _>(|(id, _)| id == GRID_PATH);
        self.secondary_encoders = kept;
        crate::recovery::stop_stages(outgoing.into_iter().map(|(_, p)| p).collect()).await;
        self.start_secondary_encoders().await;
        self.second_output_running()
    }
}
