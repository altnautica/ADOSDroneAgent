//! Applying the requested video tier and bitrate ceiling to the encoders.
//!
//! See [`crate::tier`] for what a tier is and who asks for one. A drone runs
//! either one encoder, which moves with the tier, or two ([`dual`]): `main`,
//! which no tier change touches, and the second output, which moves instead.
//!
//! [`dual`]: VideoOrchestrator::dual

use ados_link_model::encoder::{EncoderSettings, EncoderState, VideoTier, GRID_PATH};

use super::VideoOrchestrator;
#[cfg(any(unix, test))]
use crate::config::VisionTapConfig;
use crate::config::{CameraConfig, ResolvedLeg};
use crate::health::PipelineState;
use crate::mediamtx::MAIN_PATH;
use crate::tier::{boot_tier, has_radio, resolve, Desired, Hotspot};
use crate::wfb_tee::RadioFeed;

/// Write resolved settings into the live capture config the encoder command
/// builder reads. Only the four encode knobs move; source and codec are the
/// operator's and never touched by a tier change.
pub(crate) fn apply_settings_to(cfg: &mut CameraConfig, s: EncoderSettings) {
    cfg.width = s.width;
    cfg.height = s.height;
    cfg.fps = s.fps;
    cfg.bitrate_kbps = s.bitrate_kbps;
}

/// How far a ceiling-only change has to move the bitrate, as a percentage of
/// what the encoder is currently running, before it is worth a respawn.
///
/// Below this the change is held: an encoder respawn costs a fresh SPS/PPS, a
/// decoder reset and a ~1-2 s visible gap, and the radio's own FEC ladder —
/// which retunes through the `wfb_tx` management socket at no video cost —
/// absorbs a sub-threshold overshoot. At or above it the clamp is real enough
/// that continuing to transmit the higher rate would put surplus bits into the
/// FEC block, where they do not become quality, they become queue depth and
/// then loss.
pub const CEILING_DEFER_PERCENT: u32 = 25;

/// Whether a desired-vs-live difference is a ceiling-only change small enough
/// to hold on the encoder (see [`CEILING_DEFER_PERCENT`]).
///
/// A tier change is NEVER deferrable: it moves geometry and frame rate, is
/// somebody's explicit request, and cannot be expressed as a rate nudge. Only
/// the bitrate may be held.
pub fn ceiling_change_is_deferrable(live: EncoderSettings, target: EncoderSettings) -> bool {
    if live.width != target.width || live.height != target.height || live.fps != target.fps {
        return false;
    }
    if target.bitrate_kbps == live.bitrate_kbps || live.bitrate_kbps == 0 {
        return false;
    }
    // Integer comparison of |delta| / live < percent / 100, cross-multiplied so
    // there is no rounding step to argue about at the boundary: a change of
    // exactly the threshold applies.
    live.bitrate_kbps.abs_diff(target.bitrate_kbps) * 100
        < live.bitrate_kbps * CEILING_DEFER_PERCENT
}

/// The tier the vision tap leases while an engine is attached: the smallest one
/// that gives the detector the frames it is configured for.
///
/// The tap decodes `main`, so a `thumb` stream would feed a 10 Hz detector one
/// frame a second. It does not need the operator's picture either: asking for
/// `main` pinned a drone to 4 Mbps for as long as its engine ran, focused or
/// not. So the lease names the lowest tier whose frame rate and picture width
/// reach the tap's own (`low` for the default 640 wide at 10 Hz), and `main`
/// only for a detector that outgrows every other tier. A higher claim by a
/// viewer still wins, and the tap is served from that.
///
/// `rotation` turns the picture before it is encoded into the tier's frame and
/// the tap's width is that of the turned picture.
#[cfg(any(unix, test))]
pub(crate) fn vision_tier(vision: &VisionTapConfig, rotation: u32) -> VideoTier {
    let serves = |tier: &VideoTier| {
        let s = tier.settings();
        let width = match rotation {
            90 | 270 => s.height,
            _ => s.width,
        };
        s.fps >= vision.fps && width >= vision.width
    };
    VideoTier::ALL
        .into_iter()
        .find(serves)
        .unwrap_or(VideoTier::Main)
}

/// What the encoders should run for the requested tier and ceiling.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EncoderTarget {
    pub(crate) desired: Desired,
    /// The encoder publishing `main`.
    pub(crate) primary: EncoderSettings,
    /// The second output, on a dual-encode drone.
    pub(crate) second: Option<EncoderSettings>,
    /// The ceiling cannot reach the primary because it copies its camera's own
    /// stream; it is published as held.
    pub(crate) ceiling_held: bool,
}

/// What applying a target to one output did.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Change {
    pub(crate) restarted: bool,
    /// A bitrate step was accepted but held back from the encoder.
    pub(crate) deferred: bool,
}

impl VideoOrchestrator {
    /// Whether this drone runs two encodes: the vision engine captures the
    /// primary camera, so its raw frames can be read twice. A fact of the
    /// configuration, the same whether or not an encoder is up right now.
    pub(crate) fn dual(&self) -> bool {
        self.second_output().is_some()
    }

    /// The second output's leg, on a dual-encode drone.
    pub(crate) fn second_output(&self) -> Option<&ResolvedLeg> {
        let captured = self
            .legs
            .iter()
            .any(|l| l.is_primary && l.framebus_input.is_some());
        self.legs.iter().find(|l| captured && l.id == GRID_PATH)
    }

    /// What the radio's tap reads: `main`, except on a dual-encode drone below a
    /// radio tier of `main`, where it is the second output. `main` runs at its
    /// full rate there whatever the tier, and a fleet's shared channel has no
    /// room for that. Nor has it for a second output that runs higher than the
    /// radio's `thumb` because the hotspot pulls it: of that one the tap passes
    /// on keyframes alone.
    pub(crate) fn radio_feed(&self) -> RadioFeed {
        let desired = self.encoder_control.desired();
        let second = match self.second_output() {
            Some(leg) if desired.radio != VideoTier::Main => leg.settings(),
            _ => return RadioFeed::whole(MAIN_PATH),
        };
        let too_much =
            desired.radio == VideoTier::Thumb && desired.second_output > VideoTier::Thumb;
        if too_much && self.tap_can_thin != Some(false) {
            RadioFeed::keyframes(GRID_PATH, second.fps)
        } else {
            RadioFeed::whole(GRID_PATH)
        }
    }

    /// The tier the radio carries, `None` on a node that sends no video over
    /// one.
    pub(crate) fn radio_tier(&self) -> Option<VideoTier> {
        let desired = self.encoder_control.desired();
        has_radio(&self.config.mode).then(|| match self.radio_feed() {
            feed if feed.is_thinned() => VideoTier::Thumb,
            feed if feed.path == GRID_PATH => desired.second_output,
            _ if self.dual() => VideoTier::Main,
            _ => desired.tier,
        })
    }

    /// Follow the drone onto a ground station's hotspot, off it when it flies out
    /// of range, and away from it when it is unpaired: each has its own boot
    /// tier, and its own answer to what the radio carries.
    pub(crate) fn follow_hotspot(&self) {
        self.on_hotspot(Hotspot::read(&self.membership_path));
    }

    pub(crate) fn on_hotspot(&self, hotspot: Hotspot) {
        let tier = boot_tier(&self.config.mode, hotspot);
        if self
            .encoder_control
            .follow_hotspot(hotspot == Hotspot::On, tier)
        {
            tracing::info!(%tier, ?hotspot, "video_hotspot_changed");
        }
    }

    /// Publish the encoder state so the out-of-process readers (the state
    /// snapshot that feeds the swarm beacon's full-video bit, the adaptive ladder's
    /// self-heal check) see what the encoder is actually running.
    async fn publish_encoder_state(&self, state: &EncoderState) {
        let path = self
            .video_tier_path
            .clone()
            .unwrap_or_else(ados_protocol::paths::video_tier_json);
        if let Err(e) = crate::tier::write_sidecar_async(path, state.clone()).await {
            tracing::warn!(error = %e, "video_tier_sidecar_write_failed");
        }
    }

    /// The settings the currently requested tier and ceiling resolve to.
    ///
    /// On a dual-encode drone `main` always runs the `main` tier and the ceiling
    /// clamps both outputs whatever the tier. Clamping `main` only while the
    /// radio carries it would respawn it on every focus on a degraded link.
    ///
    /// A copied stream has the bitrate its camera gives it, so a ceiling cannot
    /// be applied to it and must not respawn it: the settings stay the tier's,
    /// and the held ceiling is published as such.
    pub(crate) fn encoder_target(&self) -> EncoderTarget {
        let desired = self.encoder_control.desired();
        let dual = self.dual();
        let tier = if dual { VideoTier::Main } else { desired.tier };
        let nominal = resolve(tier, None, self.main_settings);
        let clamped = resolve(tier, desired.ceiling_kbps, self.main_settings);
        let ceiling_held = clamped != nominal && self.primary_passthrough(tier);
        EncoderTarget {
            desired,
            primary: if ceiling_held { nominal } else { clamped },
            second: dual.then(|| {
                resolve(
                    desired.second_output,
                    desired.ceiling_kbps,
                    self.main_settings,
                )
            }),
            ceiling_held,
        }
    }

    /// Whether the primary copies its network camera's own stream at `tier`
    /// instead of re-encoding it (`video.camera.passthrough`). Only `main` is
    /// ever copied: a lower tier exists to send less, and a copied one would
    /// send the camera's full stream.
    pub(crate) fn primary_passthrough(&self, tier: VideoTier) -> bool {
        self.camera_cfg.passthrough
            && self.camera_cfg.network_source().is_some()
            && tier == VideoTier::Main
    }

    /// The settings the primary encoder runs, or starts at next.
    pub(crate) fn live_encoder_settings(&self) -> EncoderSettings {
        crate::tier::main_settings(&self.camera_cfg)
    }

    /// Acknowledge `target` as applied and publish the state: the settings of
    /// the output that carries the tier, plus the orchestrator-owned
    /// observability fields, so no call site can publish a sidecar that drops
    /// the respawn counter.
    pub(crate) async fn acknowledge(
        &self,
        target: &EncoderTarget,
        restarted: bool,
        deferred: bool,
    ) {
        let tier = target.desired.tier;
        let second = self.second_output().filter(|_| tier != VideoTier::Main);
        let live = second.map_or_else(|| self.live_encoder_settings(), ResolvedLeg::settings);
        let state = EncoderState::new(tier, target.desired.ceiling_kbps, live)
            .with_dual(self.dual())
            .with_ceiling_deferred(target.ceiling_held || deferred)
            .with_radio_tier(self.radio_tier())
            .with_encoder_respawns(self.encoder_respawns);
        let state = self
            .encoder_control
            .note_applied(state, target.desired.generation, restarted);
        self.publish_encoder_state(&state).await;
    }

    /// Reconcile the encoders against the requested tier and bitrate ceiling.
    ///
    /// Each output has three outcomes, in order:
    ///
    /// 1. **Already live** — no process is touched. A ceiling on a copied stream
    ///    ends here too, published as held ([`Self::encoder_target`]).
    /// 2. **A small ceiling-only change** — accepted but HELD, and
    ///    `ceiling_deferred` is stamped on the sidecar. The radio half of this
    ///    loop applies FEC and MCS through the `wfb_tx` management socket
    ///    precisely so a retune costs no video gap; the encoder half has no such
    ///    channel, so its only actuator is a respawn — a fresh SPS/PPS, a
    ///    decoder reset and a visible black frame, at exactly the moment the
    ///    picture matters most. Below [`CEILING_DEFER_PERCENT`] of the live
    ///    bitrate that trade is not worth making: the FEC ladder absorbs the
    ///    difference.
    /// 3. **Anything else** — respawn only that output's encoder. mediamtx, the
    ///    other output and the vision tap all keep running.
    ///
    /// The deferral compares the target against what is LIVE, never against the
    /// previous request, so a sequence of small steps cannot accumulate past
    /// the threshold unnoticed: once the gap from the running bitrate reaches
    /// it, the next request applies.
    pub(crate) async fn apply_desired_encoder(&mut self) {
        let target = self.encoder_target();
        let primary = self.apply_primary(&target).await;
        let second = self.apply_second_output(&target).await;
        self.follow_radio_feed().await;
        self.acknowledge(
            &target,
            primary.restarted || second.restarted,
            primary.deferred || second.deferred,
        )
        .await;
    }

    async fn apply_primary(&mut self, target: &EncoderTarget) -> Change {
        let live = self.live_encoder_settings();
        if target.primary == live {
            return Change::default();
        }
        // Only while Running is there anything to hold: with no encoder up,
        // applying is free (the next cold start builds from these settings).
        let running = self.state == PipelineState::Running;
        if running && ceiling_change_is_deferrable(live, target.primary) {
            log_deferred(MAIN_PATH, target, live, target.primary);
            return Change {
                deferred: true,
                ..Change::default()
            };
        }
        apply_settings_to(&mut self.camera_cfg, target.primary);
        log_change(MAIN_PATH, target, target.primary);
        Change {
            restarted: running && self.restart_encoder_only().await,
            deferred: false,
        }
    }

    pub(crate) async fn apply_second_output(&mut self, target: &EncoderTarget) -> Change {
        let (Some(live), Some(want)) = (
            self.second_output().map(ResolvedLeg::settings),
            target.second,
        ) else {
            return Change::default();
        };
        if want == live {
            return Change::default();
        }
        if self.second_output_running() && ceiling_change_is_deferrable(live, want) {
            log_deferred(GRID_PATH, target, live, want);
            return Change {
                deferred: true,
                ..Change::default()
            };
        }
        log_change(GRID_PATH, target, want);
        Change {
            restarted: self.restart_second_output(want).await,
            deferred: false,
        }
    }
}

fn log_change(output: &str, target: &EncoderTarget, to: EncoderSettings) {
    tracing::info!(
        output,
        tier = %target.desired.tier,
        width = to.width,
        height = to.height,
        fps = to.fps,
        bitrate_kbps = to.bitrate_kbps,
        "video_output_change"
    );
}

fn log_deferred(
    output: &str,
    target: &EncoderTarget,
    live: EncoderSettings,
    want: EncoderSettings,
) {
    tracing::info!(
        output,
        ceiling_kbps = ?target.desired.ceiling_kbps,
        live_bitrate_kbps = live.bitrate_kbps,
        target_bitrate_kbps = want.bitrate_kbps,
        threshold_percent = CEILING_DEFER_PERCENT,
        "video_ceiling_change_deferred: holding the rung instead of respawning the encoder"
    );
}
