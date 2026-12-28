//! Camera state, leg liveness, the stream list and the media paths.

use super::{leg_counter_moved, liveness_on_flat};
use crate::health::PipelineState;
use std::time::Instant;

use super::VideoOrchestrator;

impl VideoOrchestrator {
    /// Re-persist the camera-state sidecar from the last-known discovery
    /// snapshot, stamped with the CURRENT pipeline outcome. Run on every health
    /// tick, healthy or not, so the file never keeps an outcome that is over.
    ///
    /// It goes through [`Self::persist_pipeline_outcome`]: rebuilding the
    /// snapshot from discovery alone yields `pipeline_state: unknown`, which has
    /// no playable endpoint to any status consumer.
    ///
    /// A running pipeline is `streaming` only once the first packet reached
    /// mediamtx's `main` path (`first_packet_seen`, latched by the health
    /// check). Before that the encoder exists but publishes nothing: a network
    /// source that never answers, or a respawned encoder that has not
    /// reconnected yet, reads `starting`, never as a stream a consumer could
    /// pull. A held encoder (`source_wait`) is an `error`: its network camera is
    /// not there.
    pub(super) async fn refresh_camera_state(&self) {
        self.persist_pipeline_outcome(match self.state {
            PipelineState::Running if self.source_wait.is_some() => {
                ados_protocol::camera_state::PipelineOutcome::Error
            }
            PipelineState::Running if self.first_packet_seen => {
                ados_protocol::camera_state::PipelineOutcome::Streaming
            }
            PipelineState::Running | PipelineState::Starting => {
                ados_protocol::camera_state::PipelineOutcome::Starting
            }
            PipelineState::Error => ados_protocol::camera_state::PipelineOutcome::Error,
            PipelineState::Stopped => ados_protocol::camera_state::PipelineOutcome::Stopped,
        })
        .await;
    }

    /// Sample each leg's mediamtx inbound-byte counter and derive per-leg
    /// liveness (`leg_live`): a leg whose counter moved is live; a leg flat
    /// for `LEG_FLAT_SECS` is stalled. Surfaces a dead secondary leg in the
    /// sidecar. mediamtx owns per-path re-establishment for a
    /// `sourceOnDemand` pull when a reader re-attaches; this is the detection.
    pub(crate) async fn sample_leg_liveness(&mut self) {
        const LEG_FLAT_SECS: u64 = 30;
        let now = Instant::now();
        // Only the extra legs need sampling here — the primary "main" leg's flow
        // is already watched by `check_inbound_flow_healthy`; sample it too for a
        // uniform per-leg surface.
        let legs: Vec<(String, bool)> = self
            .legs
            .iter()
            .map(|l| (l.id.clone(), l.is_network_pull))
            .collect();
        for (id, is_network_pull) in legs {
            let Some(cur) = self.mediamtx.inbound_bytes(&id).await else {
                // No sample (path not up yet) → leave prior liveness untouched.
                continue;
            };
            let entry = self.leg_inbound.entry(id.clone()).or_insert((cur, now));
            if leg_counter_moved(entry.0, cur) {
                entry.0 = cur;
                entry.1 = now;
                self.leg_live.insert(id, true);
            } else if now.saturating_duration_since(entry.1).as_secs() >= LEG_FLAT_SECS {
                match liveness_on_flat(is_network_pull) {
                    Some(v) => {
                        self.leg_live.insert(id, v);
                    }
                    None => {
                        self.leg_live.remove(&id);
                    }
                }
            }
        }
        // Drop liveness for legs that no longer exist (a config change).
        let present: std::collections::HashSet<&str> =
            self.legs.iter().map(|l| l.id.as_str()).collect();
        self.leg_inbound.retain(|k, _| present.contains(k.as_str()));
        self.leg_live.retain(|k, _| present.contains(k.as_str()));
    }

    /// Write the video-streams sidecar (the resolved leg list: id/role/codec)
    /// so the out-of-process status surfaces can advertise each leg + the GCS
    /// can populate its stream switcher. Best-effort — a write failure is
    /// logged, never fatal. Honors [`Self::video_streams_path`].
    pub(crate) async fn refresh_video_streams(&self) {
        let snap =
            crate::video_streams::VideoStreamsSnapshot::from_legs(&self.legs, &self.leg_live);
        let path = self
            .video_streams_path
            .clone()
            .unwrap_or_else(ados_protocol::paths::video_streams_json);
        if let Err(e) = snap.write_to_async(path).await {
            tracing::warn!(error = %e, "video_streams_sidecar_write_failed");
        }
    }

    /// Current FSM state.
    pub fn state(&self) -> PipelineState {
        self.state
    }

    /// Most recent inbound video throughput in bytes/s (observability).
    pub fn video_inbound_bytes_per_s(&self) -> f64 {
        (self.video_inbound_bytes_per_s * 10.0).round() / 10.0
    }

    pub(crate) fn pipe_uri(&self) -> String {
        format!("rtsp://localhost:{}/main", self.mediamtx.rtsp_port())
    }

    /// The `(path, source)` pairs to feed [`MediamtxManager::write_config`]: an
    /// owned-encoder leg (the primary always, or a local secondary) is a
    /// `"publisher"` (its encoder publishes into the path), and a secondary
    /// network leg is its RTSP source (a mediamtx `sourceOnDemand` pull). Back-
    /// compat: a single `main` leg yields exactly `[("main","publisher")]`.
    pub(crate) fn legs_to_streams(&self) -> Vec<(String, String)> {
        self.legs
            .iter()
            .map(|leg| {
                if leg.is_network_pull {
                    (leg.id.clone(), leg.source.clone())
                } else {
                    (leg.id.clone(), "publisher".to_string())
                }
            })
            .collect()
    }

    pub(crate) fn sei_latency_on(&self) -> bool {
        self.config.wfb.sei_latency
    }

    /// True when the additive vision frame tap is configured to run on this
    /// node: enabled in config AND this is not a ground-station profile (the
    /// air-side pipeline never runs on a ground station, so neither does the
    /// tap). Not on a drone whose primary camera the vision engine captures
    /// either: the engine has the raw frames before the encoder does, so a tap
    /// would decode the engine's own picture for nobody. This is the single gate
    /// the tap consults.
    pub(crate) fn vision_enabled(&self) -> bool {
        self.config.vision.enabled && !self.config.is_ground_station() && !self.dual()
    }
}
