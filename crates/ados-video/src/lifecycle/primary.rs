//! The primary leg's camera and encoder command: discovery refresh and the
//! argv composition the cold start and the encoder-only respawn share.

use ados_config::camera_source::redact_userinfo;

use super::*;
use crate::config::primary_leg_index;
use crate::encoder::EncoderError;

impl VideoOrchestrator {
    /// Build the primary leg's encoder pipeline from the CURRENT capture
    /// settings.
    ///
    /// Factored out of [`Self::start_stream`] so the tier-change respawn
    /// ([`Self::restart_encoder_only`]) reuses the identical composition, the
    /// optional SEI split included. `Err(StartError)` on any build failure
    /// (already logged), tagged so the camera-state sidecar names the real
    /// cause rather than the generic "command could not be built".
    pub(super) fn build_primary_encoder_command(
        &self,
        primary: &CameraInfo,
        device_path: &str,
        kind: crate::encoder::EncoderKind,
    ) -> Result<EncoderCommandLine, StartError> {
        let pipe_uri = self.pipe_uri();
        let mut params = EncoderParams::from_camera_config(kind, &self.camera_cfg);
        params.passthrough = self.primary_passthrough(self.encoder_control.desired().tier);
        params.framebus_input = self
            .legs
            .iter()
            .find(|l| l.is_primary)
            .and_then(|l| l.framebus_input);
        if self.force_software {
            // The hardware / GStreamer encoder failed to produce video; force
            // the always-runnable software path (ffmpeg libx264) so video keeps
            // flowing instead of crash-looping. Cleared on hotplug and after a
            // healthy stretch on software (see the health tick).
            params.encoder = "software".to_string();
        }
        // Ask the builder for the radio's RTP copy as a second branch of this
        // encoder's own output, which is what retires the separate re-read tap
        // (`wfb_tee`) on the ffmpeg family. The builder ignores the request on
        // the `bash -c` pipeline arms (rpicam / GStreamer), and the caller
        // decides whether to spawn the tap by reading the built argv back
        // through `cmd_emits_wfb_rtp`, so there is no second source of truth.
        //
        // Not on a dual-encode drone: the radio carries `main` or the second
        // output by tier, and an encoder can only stop sending by restarting.
        params.rtp_fanout = !self.dual();
        let cmd = match build_encoder_command(
            &params,
            device_path,
            &pipe_uri,
            Some(primary),
            &self.env,
        ) {
            Ok(c) if !c.is_empty() => c,
            Ok(_) => {
                tracing::error!("encoder_command_empty");
                return Err(StartError::EncoderCommandFailed);
            }
            Err(e) => {
                tracing::error!(error = %e, "encoder_command_build_failed");
                return Err(match e {
                    EncoderError::UnsupportedCodec(_) => StartError::UnsupportedCodec,
                    EncoderError::UnsupportedRotation(_) => StartError::UnsupportedRotation,
                    EncoderError::InvalidSource { .. } | EncoderError::MissingFramebusFormat(_) => {
                        StartError::EncoderCommandFailed
                    }
                });
            }
        };

        Ok(self.with_sei_split(cmd, &pipe_uri))
    }

    /// `cmd`, with the optional SEI split upstream of mediamtx so every consumer
    /// of `output` sees the same wall-clock marker on the same frame. Both
    /// outputs of a dual-encode drone carry it: a latency reading follows the
    /// picture on screen, whichever path that is.
    pub(super) fn with_sei_split(&self, cmd: Vec<String>, output: &str) -> EncoderCommandLine {
        if self.sei_latency_on() {
            if let Some(split) = wrap_with_sei_inject(&cmd, output) {
                tracing::info!(output, "sei_inject_upstream_of_mediamtx");
                return EncoderCommandLine::Sei(split);
            }
        }
        EncoderCommandLine::Single(cmd)
    }

    /// Why there is no primary camera: a declared leg whose device is absent,
    /// or a node on which nothing was discovered.
    pub(super) fn no_primary_reason(&self) -> StartError {
        let declared = primary_leg_index(&self.config.cameras).is_some();
        if declared && discover::names_device(&self.camera_cfg.source) {
            StartError::PrimaryCameraMissing
        } else {
            StartError::NoPrimaryCamera
        }
    }

    /// Resolve the capture source into `last_cameras`.
    ///
    /// An explicit network source yields the synthetic single-camera result
    /// with no probe. A local probe runs per
    /// [`crate::sysfs_fingerprint::should_rediscover`]; `force` (and a pending
    /// hotplug) always runs it.
    pub(crate) async fn refresh_discovery(&mut self, force: bool) {
        if let Some(url) = self.camera_cfg.network_source().map(str::to_string) {
            tracing::info!(
                source = %redact_userinfo(&url),
                "video_streaming_from_network_source"
            );
            self.last_cameras = discover::DiscoveryResult::for_network_source(&url);
            return;
        }
        if let Some(id) = self.camera_cfg.framebus_camera().map(str::to_string) {
            // The vision engine owns this camera; there is nothing to probe for
            // the primary. A secondary leg encoded straight off its device still
            // needs the capture formats that device offers, so its cameras are
            // probed and listed behind the frame-bus primary.
            tracing::info!(camera = %id, "video_streaming_from_framebus");
            let mut result = discover::DiscoveryResult::for_framebus_source(&id);
            let direct_secondary = self
                .legs
                .iter()
                .any(|l| !l.is_primary && !l.is_network_pull && l.framebus_input.is_none());
            if direct_secondary {
                let found =
                    discover::discover(self.camera_probe, discover::DISCOVERY_TIMEOUT).await;
                result.cameras.extend(found.cameras);
            }
            self.last_cameras = result;
            return;
        }
        let fingerprint = crate::sysfs_fingerprint::fingerprint();
        let hotplug = std::mem::take(&mut self.rediscover_requested);
        let run = force
            || crate::sysfs_fingerprint::should_rediscover(
                self.last_cameras.primary_camera_info().is_some(),
                self.last_fingerprint.as_deref(),
                &fingerprint,
                hotplug,
                self.last_discovery_at.map(|at| at.elapsed()),
            );
        if !run {
            tracing::debug!("camera_discovery_skipped: no video device change");
            return;
        }
        self.last_fingerprint = Some(fingerprint);
        self.last_discovery_at = Some(Instant::now());
        let mut found = discover::discover(self.camera_probe, discover::DISCOVERY_TIMEOUT).await;
        // The probe knows nothing of the roster: honour the primary leg's own
        // device and never pick one another leg names.
        let primary = primary_leg_index(&self.config.cameras);
        let taken: Vec<&str> = self
            .config
            .cameras
            .iter()
            .enumerate()
            .filter(|(i, c)| Some(*i) != primary && c.enabled)
            .map(|(_, c)| c.source.trim())
            .collect();
        found.assign_primary(&self.camera_cfg.source, &taken, primary.is_some());
        self.last_cameras = found;
    }
}
