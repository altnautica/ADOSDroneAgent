//! Cold start: `start_stream`, its failure exits and the camera-state stamp.

use ados_protocol::camera_state::PipelineOutcome;

use super::*;

/// How long a pipeline start may take before the unit counts as stuck. It walks
/// discovery, the orphan sweeps, the media server and the legs in turn, tens of
/// seconds on a cold board.
const START_BUDGET: Duration = Duration::from_secs(120);

impl VideoOrchestrator {
    /// Re-persist `camera-state.json` with the pipeline's outcome stamped on it.
    ///
    /// Discovery and streaming are sequential but independent steps of one
    /// `start_stream`, so without this the sidecar keeps saying `state: "ready"`
    /// with a live model name for a pipeline sitting in `Error`, which is exactly
    /// how a node ends up showing a confident camera card and no video. This is
    /// the ONLY writer of the file — every exit of `start_stream`,
    /// `stop_stream`, and every health tick through
    /// [`VideoOrchestrator::refresh_camera_state`] — so the two facts can never
    /// disagree and no caller can silently reset the outcome to `unknown`.
    ///
    /// Honors [`VideoOrchestrator::camera_state_path`] (the canonical contract
    /// path when `None`), so a test can observe the stamp without writing to the
    /// developer's real `/run/ados/camera-state.json`.
    pub(crate) async fn persist_pipeline_outcome(&self, outcome: PipelineOutcome) {
        // A retry is not a fresh start. The health loop re-enters `start_stream`
        // on every retry tick, and stamping `starting` there erased the standing
        // failure: on a node with no usable encoder the surface flapped between
        // `error` with its reason and `connecting` with none, every few seconds,
        // for a pipeline that had not recovered at all. The last failure stands
        // until this attempt resolves it — success stamps `streaming`, another
        // failure stamps its own reason.
        let outcome = match outcome {
            PipelineOutcome::Starting if self.last_start_error != StartError::None => {
                PipelineOutcome::Error
            }
            other => other,
        };
        // A reason belongs to a failure. Carrying the previous cycle's
        // StartError onto a `starting` or `stopped` stamp points the operator at
        // a subsystem that is not the one holding this pipeline back.
        let reason = match outcome {
            PipelineOutcome::Error if self.source_wait.is_some() => {
                StartError::CameraSourceUnreachable.reason()
            }
            PipelineOutcome::Error => self.last_start_error.reason(),
            _ => None,
        }
        .map(str::to_string);
        let encoder = self.encoder_label.clone();
        let encoder_hw = encoder
            .as_deref()
            .map(|label| crate::encoder::encoder_is_hardware(label, self.env.pi5_class));
        let discovered = self.last_cameras.camera_state_snapshot();
        // Each local camera's own presence, re-read on every persist (every
        // health tick), so a captured or secondary camera that drops off the
        // bus reads `missing` for the USB recovery to act on.
        let presence = crate::camera_presence::assess(
            &self.config.cameras,
            &crate::camera_presence::DiscoveredPrimary {
                state: discovered.state,
                device_path: discovered.primary_path.clone(),
            },
            &self.presence_sources,
        );
        let snapshot = discovered
            .with_pipeline(outcome, reason, encoder, encoder_hw)
            .with_forced_software(self.force_software)
            .with_framebus(self.framebus_feeds.stats())
            .with_cameras(presence);
        let path = self
            .camera_state_path
            .clone()
            .unwrap_or_else(ados_protocol::paths::camera_state_json);
        if let Err(e) = snapshot.write_to_async(path).await {
            tracing::warn!(error = %e, "camera_state_pipeline_persist_failed");
        }
    }

    /// Start the encoding + streaming pipeline. Returns `true` on success.
    ///
    /// Order: reap stale encoder → discover + persist camera-state → orphan
    /// sweeps → secondary legs → bail on no-primary → detect encoder → build
    /// command → optional SEI split → mediamtx → spawn encoder + encoder-error
    /// stderr drain → latch Running → best-effort wfb-tee → optional SEI tap.
    ///
    /// The secondary legs (and the media server they need) come up before
    /// anything that can fail on the primary, and stay up when it does: a node
    /// that lost its front camera still serves the belly one.
    pub async fn start_stream(&mut self) -> bool {
        if self.state == PipelineState::Running {
            tracing::warn!("pipeline_already_running");
            return true;
        }

        let _slow = self.watchdog.slow_stage(START_BUDGET);

        // Cold-start from the CURRENTLY DESIRED tier, not from whatever the last
        // run left in `camera_cfg`. A change that arrived while the pipeline was
        // down (or during startup, before the run loop began watching) is
        // honoured by the very first encoder command rather than silently
        // deferred to the next one.
        let target = self.encoder_target();
        crate::orchestrator::tiers::apply_settings_to(&mut self.camera_cfg, target.primary);
        self.apply_second_output(&target).await;

        // Reap any stale encoder from a prior cycle by process group.
        if let Some(mut enc) = self.encoder.take() {
            if enc.is_running() {
                tracing::info!(pid = enc.pid(), "killing_stale_encoder");
                enc.terminate(Duration::from_secs(5)).await;
            }
        }

        self.state = PipelineState::Starting;
        // The previous cycle's encoder was reaped above, so the identity it
        // published is no longer true. Stamp the transition: a cold start can
        // take tens of seconds (discovery, orphan sweeps, the mediamtx gate),
        // and for that whole window the sidecar otherwise still reads
        // `streaming` for a pipeline that has no encoder at all.
        self.encoder_label = None;
        self.persist_pipeline_outcome(PipelineOutcome::Starting)
            .await;

        // Resolve the capture source. An explicit network source
        // (`video.camera.source: rtsp://…` / `http://…`) streams from that URL
        // directly — the IP-camera mode — so no local camera probe runs; the
        // synthetic single-camera result flows through the exact same start
        // sequence (primary → encoder detect → command build) as a discovered
        // camera. Otherwise probe for a local V4L2/CSI camera as before.
        //
        // /!\ While a camera is present this re-probe is LOAD-BEARING for
        // camera format renegotiation and must never be cached across
        // restarts. `select_input_format` (`encoder.rs`) resolves MJPEG-vs-YUYV
        // from `CameraInfo::capabilities` at argv-build time, so a UVC camera
        // that renegotiates or enumerates differently after a replug would
        // otherwise be driven with the stale `-input_format` forever. Only a
        // camera-less node skips it, and only while the sysfs fingerprint is
        // unchanged, no hotplug arrived and the last probe is under a minute
        // old (see `crate::sysfs_fingerprint`).
        self.refresh_discovery(false).await;
        // Publish the fresh discovery through the one writer.
        self.persist_pipeline_outcome(PipelineOutcome::Starting)
            .await;

        let primary = self.last_cameras.primary_camera_info();
        self.sweep_orphans(primary.as_ref()).await;
        self.start_secondary_legs().await;

        let Some(primary) = primary else {
            let reason = self.no_primary_reason();
            tracing::error!(reason = ?reason, "no_primary_camera");
            return self.fail_start(reason).await;
        };
        let device_path = primary.device_path.clone();

        // Detect the encoder backend for the primary camera.
        let Some(kind) = detect_encoder_for_camera(
            primary.camera_type,
            binary_present("rpicam-vid"),
            binary_present("ffmpeg"),
            binary_present("gst-launch-1.0"),
        ) else {
            tracing::error!("no_encoder_available");
            return self.fail_start(StartError::NoEncoder).await;
        };
        self.encoder_type = Some(kind);

        // Build the encoder command. Shared with the encoder-only respawn, so a
        // tier change produces byte-identical argv to a cold start at the same
        // settings.
        let cmd = match self.build_primary_encoder_command(&primary, &device_path, kind) {
            Ok(c) => c,
            // Distinct from the spawn and mediamtx failures, and the builder's
            // own distinction between "bad geometry/source" and "codec this
            // pipeline cannot frame" is carried through: without it this bail
            // points the operator at the wrong config key.
            Err(reason) => return self.fail_start(reason).await,
        };
        let tokens = cmd.tokens();
        self.encoder_label = Some(crate::encoder::encoder_label(kind, &tokens));
        // Read the radio fan-out back off the argv that is about to run, so the
        // wfb-tap branches below (spawn, orphan sweep, health) key off what the
        // encoder actually does rather than re-deriving the decision.
        self.encoder_emits_wfb_rtp = crate::wfb_tee::cmd_emits_wfb_rtp(&tokens);

        if !self.ensure_media_server().await {
            return self.fail_start(StartError::MediamtxFailed).await;
        }
        // A captured camera's frames reach the encoder through its frame-bus
        // pipe; the pump has to exist before the encoder opens it.
        self.reconcile_framebus_feeds();
        let source = self.camera_cfg.source.clone();
        self.renew_framebus_for(&source);

        // Spawn the encoder. A PLAIN rate-limited stderr drain (no progress
        // tracker — the encoder is the source, not the wfb tap).
        let mut enc = match cmd.spawn("encoder") {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, encoder = ?kind, "encoder_spawn_failed");
                self.teardown_after_partial_start().await;
                return self.fail_start(StartError::EncoderSpawnFailed).await;
            }
        };
        // A fresh run starts its encoder-error count from zero.
        self.encoder_errors
            .store(0, std::sync::atomic::Ordering::Release);
        if let Some(stderr) = enc.take_stderr() {
            tokio::spawn(crate::stderr_drain::drain_encoder(
                stderr,
                "encoder",
                Arc::clone(&self.encoder_errors),
            ));
        }
        self.encoder = Some(enc);

        // Latch Running + reset all health counters for a clean cold-start
        // window.
        self.state = PipelineState::Running;
        self.rearm_startup_grace();
        self.input_respawn_unproven = false;
        self.last_start_error = StartError::None;
        tracing::info!(encoder = ?kind, "pipeline_started");
        // The encoder is spawned, but nothing is published on `main` yet: the
        // encoder still has to open its source (a network camera's RTSP
        // handshake, a UVC format negotiation) and reach mediamtx. `streaming`
        // is stamped by the health tick that first sees the publisher (see
        // `refresh_camera_state`), so a source that never produces a frame never
        // reads as a stream.
        self.persist_pipeline_outcome(PipelineOutcome::Starting)
            .await;

        // Publish the resolved leg list so the status surfaces + the GCS stream
        // switcher can advertise each `:8889/<id>/whep` leg.
        self.refresh_video_streams().await;

        // Publish the state the encoder actually cold-started with, so the swarm
        // beacon's full-video bit and the adaptive ladder's self-heal check read truth
        // from the first frame onward. A cold start applies the clamp in full (it
        // costs no extra respawn); only a copied stream, whose bitrate is the
        // camera's own, holds it.
        if self.dual() && self.tap_can_thin.is_none() {
            self.tap_can_thin = Some(crate::wfb_tee::can_thin().await);
        }
        self.acknowledge(&target, true, false).await;

        // Radio RTP: on the ffmpeg family the encoder emits it itself (one
        // encode, two muxers) and there is nothing to spawn. On the `bash -c`
        // pipeline arms the separate tap is still the path — and it may only be
        // spawned once the encoder's RTSP publisher exists, otherwise its first
        // DESCRIBE runs against a missing path and ffmpeg exits in ~1-2 s. The
        // run-loop ladder brings it up when the path is ready.
        if self.encoder_emits_wfb_rtp {
            tracing::info!("wfb_rtp_from_encoder: separate re-read tap not spawned");
        } else if self.mediamtx.path_ready(self.radio_feed().path).await {
            self.start_wfb_tee().await;
        } else {
            tracing::debug!("wfb_tee_deferred: mediamtx path not ready at stream start");
        }
        if self.sei_latency_on() {
            self.start_sei_tap().await;
        }
        // Optional additive vision frame tap: the socket is bound now and the
        // decoder starts when the vision engine connects. Like the wfb tee
        // above, only once the encoder's RTSP publisher exists; the
        // health-check ladder brings it up when the path is ready.
        if self.vision_enabled() {
            if self.mediamtx.path_ready(MAIN_PATH).await {
                self.start_vision_tap().await;
            } else {
                tracing::debug!("vision_tap_deferred: mediamtx path not ready at stream start");
            }
        }
        true
    }

    /// End a start attempt that has no primary stream: record why, publish it
    /// and leave the retry to the health tick. A node with no encoder running
    /// has no encoder identity either, so none is published. The secondary legs
    /// and the media server stay as they are. Always `false`.
    async fn fail_start(&mut self, reason: StartError) -> bool {
        self.encoder_type = None;
        self.encoder_label = None;
        self.last_start_error = reason;
        self.state = PipelineState::Error;
        self.persist_pipeline_outcome(PipelineOutcome::Error).await;
        false
    }

    /// Sweep what a crashed run left behind, in order: an encoder holding the
    /// camera node, `rpicam-vid`, the bridge publisher to `/main`, an RTP
    /// sender on the radio port.
    ///
    /// The stale encoder of this run was already reaped, so this is also the one
    /// window in which the RTP-sender sweep is safe: with the fan-out in force
    /// the live encoder's own command line matches that pattern, so it can never
    /// be swept from the tap's start/stop paths.
    ///
    /// The `/main` sweep is PUBLISHER-scoped: every tap reads that same URI, so
    /// a plain pattern sweep would kill an SEI tap that a partial teardown
    /// legitimately left running. The `rpicam-vid` sweep cannot tell cameras
    /// apart, so it is skipped while a secondary encoder of this run is up (the
    /// first start, which is the one that can find a crashed run, has none) and
    /// on a node where the vision engine captures a camera: it runs a ribbon
    /// camera's `rpicam-vid` itself, and the sweep would kill it.
    async fn sweep_orphans(&mut self, primary: Option<&CameraInfo>) {
        let secondary_up = self
            .secondary_encoders
            .iter_mut()
            .any(|(_, p)| p.is_running());
        let captured = self.legs.iter().any(|l| l.framebus_input.is_some());
        if (primary.is_some() || self.has_secondary_legs()) && !secondary_up && !captured {
            kill_orphans("rpicam-vid").await;
        }
        let Some(primary) = primary else {
            return;
        };
        kill_input_orphans(&crate::encoder::input_locator(&primary.device_path)).await;
        kill_publisher_orphans(&self.pipe_uri()).await;
        kill_orphans(&orphan_pattern()).await;
    }

    /// Configure and start mediamtx (which gates on its RTSP port), unless it is
    /// already up: the primary publishes into `main`, and every secondary leg is
    /// its own path, so mediamtx serves each at `:8889/<id>/whep` independently.
    /// The legs are fixed at startup, so a running mediamtx needs no new config.
    pub(crate) async fn ensure_media_server(&mut self) -> bool {
        if self.mediamtx.is_running() {
            return true;
        }
        if let Err(e) = self.mediamtx.write_config(&self.legs_to_streams()).await {
            tracing::error!(error = %e, "mediamtx_config_write_failed");
            return false;
        }
        match self.mediamtx.start().await {
            Ok(true) => true,
            Ok(false) => {
                tracing::error!("mediamtx_start_failed; cannot stream without mediamtx");
                false
            }
            Err(e) => {
                tracing::error!(error = %e, "mediamtx_start_failed; cannot stream without mediamtx");
                false
            }
        }
    }
}
