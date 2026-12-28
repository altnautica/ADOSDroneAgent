//! Leaf spawns and teardowns: encoder respawn, wfb tee, vision/SEI taps.

use super::*;

impl VideoOrchestrator {
    /// Respawn ONLY the encoder child against the current capture settings.
    ///
    /// This is what a tier change on a single-encoder drone and an adaptive
    /// bitrate clamp actuate; on a dual-encode drone a tier change respawns the
    /// second output instead ([`Self::restart_second_output`]). mediamtx, the wfb tap, the SEI tap and the
    /// vision tap all keep running: the encoder reconnects to the same
    /// mediamtx `main` publisher slot within its startup grace, so the cost is a
    /// sub-second gap rather than a full pipeline cold start.
    ///
    /// Returns `true` when a new encoder was spawned. On failure the pipeline is
    /// left encoder-less and the run loop's existing health ladder cold-starts
    /// it — the same recovery path an encoder crash takes.
    pub async fn restart_encoder_only(&mut self) -> bool {
        // The same lock the cold start and the health-check restart take, so an
        // tier change can never interleave with a pipeline restart.
        let lock = std::sync::Arc::clone(&self.restart_lock);
        let _guard = lock.lock().await;

        let Some(primary) = self.last_cameras.primary_camera_info() else {
            tracing::warn!("encoder_restart_skipped: no primary camera in the last discovery");
            return false;
        };
        let Some(kind) = self.encoder_type else {
            tracing::warn!("encoder_restart_skipped: no encoder backend detected yet");
            return false;
        };
        let device_path = primary.device_path.clone();
        let cmd = match self.build_primary_encoder_command(&primary, &device_path, kind) {
            Ok(c) => c,
            Err(reason) => {
                // Stamp the cause: without it the sidecar carries whatever the
                // last cold start left behind while the respawn silently failed.
                self.last_start_error = reason;
                return false;
            }
        };
        // A tier change rebuilds the argv, so re-resolve the identity the
        // sidecar publishes from the command actually about to run, and with it
        // whether that command carries the radio fan-out.
        let tokens = cmd.tokens();
        self.encoder_label = Some(crate::encoder::encoder_label(kind, &tokens));
        self.encoder_emits_wfb_rtp = crate::wfb_tee::cmd_emits_wfb_rtp(&tokens);

        // A frame-bus encoder reads a pipe: move the feed onto a fresh one
        // first, so the outgoing encoder gets end-of-file and exits even when
        // its camera has gone silent (blocked on an empty pipe it cannot act
        // on SIGTERM), and the incoming one starts on a frame boundary.
        let source = self.camera_cfg.source.clone();
        self.renew_framebus_for(&source);
        if let Some(enc) = self.encoder.take() {
            crate::recovery::stop_stages(vec![enc]).await;
        }
        // The outgoing encoder held the mediamtx publisher slot; sweep any
        // straggler so the incoming one is not refused the path.
        //
        // PUBLISHER-scoped, and that is the whole point of this call: the radio
        // tap, the vision tap and the SEI tap all read this exact URI, so the
        // raw-pattern sweep this replaces SIGKILLed all three on every
        // tier change and every adaptive-bitrate step — dropping the
        // operator's radio picture and the detection stream
        // to change one encoder parameter, against the contract stated above.
        kill_publisher_orphans(&self.pipe_uri()).await;
        // With the fan-out in force the encoder IS the RTP sender, so this is
        // the one safe window to sweep a stale sender (ours is down, the fresh
        // one is not spawned yet). Sweeping at any other time would SIGKILL the
        // live encoder, whose command line matches the same pattern.
        if self.encoder_emits_wfb_rtp {
            kill_orphans(&orphan_pattern()).await;
        }

        let mut enc = match cmd.spawn("encoder") {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, encoder = ?kind, "encoder_respawn_failed");
                self.last_start_error = StartError::EncoderSpawnFailed;
                return false;
            }
        };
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
        // Count it: this is the event the adaptive ladder can storm on, and the
        // counter is what makes a storm visible on the sidecar rather than
        // inferred from a blinking picture.
        self.encoder_respawns = self.encoder_respawns.saturating_add(1);

        // Re-arm the startup-grace window: the fresh encoder has not published
        // yet, and without this the inbound-flow watchdog reads the respawn gap
        // as a stall and cold-starts the whole pipeline underneath us.
        self.rearm_startup_grace();
        tracing::info!(
            encoder = ?kind,
            encoder_respawns = self.encoder_respawns,
            "encoder_respawned_at_new_settings"
        );
        true
    }

    /// Spawn the wfb radio tap (idempotent). Best-effort: a failure leaves the rest of
    /// the pipeline up.
    ///
    /// A no-op when the encoder emits the radio's RTP itself: there is nothing
    /// to spawn, and the orphan sweep below would match the live encoder's own
    /// command line and kill it.
    pub async fn start_wfb_tee(&mut self) {
        if self.encoder_emits_wfb_rtp {
            tracing::debug!("wfb_tee_not_needed: encoder emits the radio RTP directly");
            return;
        }
        if self.state != PipelineState::Running {
            tracing::warn!("wfb_tee_skipped: pipeline not running");
            return;
        }
        if let Some(p) = self.wfb_tee.as_mut() {
            if p.is_running() {
                return;
            }
        }
        // Sweep stale ffmpegs fighting for UDP 5600 before respawn.
        kill_orphans(&orphan_pattern()).await;
        let feed = self.radio_feed();
        let mut tee = match spawn_wfb_tee(self.mediamtx.rtsp_port(), feed) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "wfb_tee_start_failed");
                return;
            }
        };
        // Fresh tracker so the just-spawned tap gets the full progress window.
        let tracker = ProgressTracker::new();
        if let Some(stderr) = tee.take_stderr() {
            tokio::spawn(drain_wfb_tee_stderr(stderr, tracker.clone()));
        }
        self.wfb_tee_progress = tracker;
        self.wfb_tee = Some(tee);
        self.wfb_tee_feed = feed;
        tracing::info!(
            path = feed.path,
            thinned = feed.is_thinned(),
            sei_latency = self.sei_latency_on(),
            "wfb_tee_started"
        );
    }

    /// Move the radio tap onto what the radio's tier now asks for. The radio
    /// picture resumes at the new path's next keyframe, within half a second; no
    /// encoder is touched. When that path has no publisher yet the tap is left to the
    /// ladder, which starts it on the tick that sees one.
    pub(crate) async fn follow_radio_feed(&mut self) {
        let feed = self.radio_feed();
        if self.wfb_tee.is_none() || self.wfb_tee_feed == feed {
            return;
        }
        tracing::info!(from = ?self.wfb_tee_feed, to = ?feed, "wfb_tee_moving");
        self.stop_wfb_tee().await;
        if self.mediamtx.path_ready(feed.path).await {
            self.start_wfb_tee().await;
        }
    }

    /// Stop the wfb radio tap.
    ///
    /// The belt-and-suspenders orphan sweep is skipped when the encoder emits
    /// the radio RTP itself — the pattern matches the encoder's own command
    /// line, and teardown order is tap-then-encoder, so sweeping here would
    /// kill the encoder out from under the graceful stop.
    pub async fn stop_wfb_tee(&mut self) {
        if let Some(mut p) = self.wfb_tee.take() {
            p.terminate(Duration::from_secs(5)).await;
        }
        if !self.encoder_emits_wfb_rtp {
            kill_orphans(&orphan_pattern()).await;
        }
    }

    /// Bring up the vision frame tap leg (idempotent). Best-effort and strictly
    /// additive: a failure leaves the encode + radio path fully up.
    ///
    /// The serving socket is bound BEFORE anything else: a bind failure logs
    /// and leaves the leg down with nothing spawned, and the ladder retries the
    /// bind on its next tick. The decoder itself is spawned by the leg only
    /// when a vision engine connects (see [`crate::tap_lazy`]).
    #[cfg(unix)]
    pub async fn start_vision_tap(&mut self) {
        if !self.vision_enabled() {
            return;
        }
        if self.state != PipelineState::Running {
            tracing::warn!("vision_tap_skipped: pipeline not running");
            return;
        }
        if self.vision_tap.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let v = &self.config.vision;
        let listener = match tap::bind_vision_tap(&v.sink) {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(
                    error = %e,
                    sink = %v.sink,
                    "vision_tap_bind_failed; no decoder spawned"
                );
                self.vision_tap = None;
                return;
            }
        };
        // Every tier is the whole camera picture scaled into its own frame, so
        // the shape to restore is the camera's, whichever tier is running.
        let camera = (self.main_settings.width, self.main_settings.height);
        let rotation = self.camera_cfg.rotation;
        let (width, height) = tap::tap_size(v.width, camera, rotation);
        let tier = crate::orchestrator::tiers::vision_tier(v, rotation);
        let geometry = TapGeometry {
            format: tap::frame_format_from_str(v.pixel_format()),
            width,
            height,
        };
        let (port, fps) = (self.mediamtx.rtsp_port(), v.fps);
        let pixel_format = v.pixel_format().to_string();
        let spawn = move || spawn_vision_tap(port, fps, width, height, &pixel_format);
        let state = Arc::new(TapLegState::default());
        self.vision_tap = Some(tokio::spawn(run_lazy_vision_tap(
            listener,
            geometry,
            ENGINE_IDLE_STOP,
            spawn,
            state,
            Arc::clone(&self.encoder_control),
            tier,
        )));
        tracing::info!(
            sink = %v.sink,
            fps = v.fps,
            width,
            height,
            format = %v.pixel_format(),
            "vision_tap_listening"
        );
    }

    /// Non-unix twin of the vision tap bring-up: the tap is served on a unix
    /// socket, so the leg stays down and the encode + radio path is untouched.
    #[cfg(not(unix))]
    pub async fn start_vision_tap(&mut self) {
        if self.vision_enabled() {
            tracing::warn!("vision_tap_unavailable: unix sockets are unavailable on this platform");
        }
    }

    /// Stop the vision frame tap leg (and its decoder, if one is running).
    /// Parallels [`stop_wfb_tee`](Self::stop_wfb_tee).
    pub async fn stop_vision_tap(&mut self) {
        if let Some(h) = self.vision_tap.take() {
            // Aborting drops the leg's decoder handle, whose `Drop` kills the
            // decoder's process group.
            h.abort();
            let _ = h.await;
        }
        // Remove the served socket so the next bind starts clean.
        let _ = std::fs::remove_file(&self.config.vision.sink);
    }

    /// Start one headless SEI latency tap session: an `ffmpeg` copying `main`
    /// to Annex-B on its stdout, read by the in-process [`crate::sei_tap::run`]
    /// task until it exits. Gated on the mediamtx path being ready, and one
    /// session per retry tick at most, so the orchestrator owns the restart
    /// cadence and nothing respawns against a dead source.
    pub async fn start_sei_tap(&mut self) {
        if let Some(p) = self.sei_tap.as_mut() {
            if p.is_running() {
                return;
            }
        }
        // Only spawn once a publisher exists; otherwise defer to the health
        // tick (no hot-loop against a dead source).
        if !self.mediamtx.path_ready(MAIN_PATH).await {
            tracing::debug!("sei_tap_deferred: mediamtx path not ready");
            return;
        }
        let args = sei_tap_args(&self.pipe_uri());
        let mut tap =
            match ManagedProcess::spawn_capturing_stdout("sei_tap", self.sei_tap_program, &args) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(error = %e, "headless_sei_tap_spawn_failed");
                    return;
                }
            };
        if let Some(stderr) = tap.take_stderr() {
            tokio::spawn(crate::stderr_drain::drain_plain(stderr, "sei_tap"));
        }
        // On a node following the simulator's clock the tap measures a
        // simulated frame's age on ADOS time; one relay follower serves every
        // session.
        if self.sei_clock.is_none() {
            self.sei_clock = self.config.clock_feed.clone().map(SimFeed::follow_relay);
        }
        if let Some(stdout) = tap.take_stdout() {
            tokio::spawn(crate::sei_tap::run(
                stdout,
                crate::sei_tap::SeiTap::new(self.sei_clock.clone()),
                ados_protocol::paths::lcd_latency_json(),
            ));
        }
        self.sei_tap = Some(tap);
        // Stamped so the supervisor can bound ONE session's wall time: a
        // one-shot that never returns stays `is_running()` forever and the
        // exit-triggered respawn can never fire.
        self.sei_tap_started_at = Some(Instant::now());
        tracing::info!("headless_sei_tap_started");
    }

    /// Tear down the primary's stages after a failed start. The media server
    /// stays up when secondary legs are served from it.
    pub(super) async fn teardown_after_partial_start(&mut self) {
        self.stop_wfb_tee().await;
        self.stop_vision_tap().await;
        if let Some(mut tap) = self.sei_tap.take() {
            tap.terminate(Duration::from_secs(2)).await;
        }
        if let Some(mut enc) = self.encoder.take() {
            enc.terminate(Duration::from_secs(2)).await;
        }
        if !self.has_secondary_legs() {
            self.mediamtx.stop().await;
        }
    }
}
