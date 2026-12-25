//! Pure health-decision logic for the video-pipeline FSM.
//!
//! Every function here is a side-effect-free transition over a sampled value
//! (a counter, an elapsed time, a restart attempt count), so each one is
//! unit-testable without a single subprocess. The orchestrator's health tick
//! reads the live counters, applies these decisions, and then performs the
//! side effects (latching first-packet, recording bytes/s, restarting). The
//! sequencing is a faithful port of the Python `VideoPipeline` health rules.

use std::time::{Duration, Instant};

// --- tunables ------------------------------------------------------------------

// The health tick's period, which is also every recovery ladder's fixed
// retry interval, is `crate::recovery::RETRY_INTERVAL`.

/// Max startup grace before a publisher-less pipeline is declared dead
/// (`_STARTUP_GRACE_MAX_SECS`).
pub const STARTUP_GRACE_MAX: Duration = Duration::from_secs(30);
/// Inbound-byte stall window (`_INBOUND_FLOW_STALL_SECONDS`).
pub const INBOUND_FLOW_STALL: Duration = Duration::from_secs(12);

/// Wall-clock ceiling on ONE `--once` SEI-tap session.
///
/// The tap is expected to exit, so `!is_running()` is its respawn trigger —
/// but a session whose RTSP connect blocks forever stays `is_running()`, the
/// exit check never fires, and latency telemetry stops with no symptom. Work
/// that is finite by construction can use its wall time as the delta signal.
///
/// 60 s is generous against the real session: the tap reads a short stretch of
/// the live bitstream, so a healthy run is seconds. The margin covers a cold
/// SBC and a slow first IDR without ever reaping a session that is progressing.
pub const SEI_TAP_SESSION_MAX: Duration = Duration::from_secs(60);

/// Is a running one-shot SEI tap wedged rather than working?
///
/// `started_at` is `None` when no session is in flight. Pure so the ceiling is
/// unit-tested without a subprocess, and so the decision has one home rather
/// than being inlined in the tick body where it cannot be asserted on.
pub fn sei_tap_session_wedged(started_at: Option<Instant>, now: Instant) -> bool {
    started_at.is_some_and(|since| now.saturating_duration_since(since) >= SEI_TAP_SESSION_MAX)
}

/// Pipeline lifecycle state (`PipelineState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineState {
    Stopped,
    Starting,
    Running,
    Error,
}

/// The tagged cause of the most recent `start_stream` failure, stamped on the
/// camera-state sidecar so the operator sees why the pipeline is down
/// (`_last_start_error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// No camera won the auto-assign (transient USB hotplug, or no camera).
    NoPrimaryCamera,
    /// The declared primary's device is not present. No other camera is opened
    /// in its place.
    PrimaryCameraMissing,
    /// The primary is a network camera that does not accept a connection: the
    /// encoder is held until it answers.
    CameraSourceUnreachable,
    /// No encoder backend available for the camera.
    NoEncoder,
    /// The encoder argv could not be composed for the discovered camera.
    EncoderCommandFailed,
    /// The configured wire codec has no tuning arm in the encoder builder, so
    /// publishing it would put an unbounded-GOP stream with no in-band
    /// parameter sets onto an H.264-framed leg. Config error, never transient.
    UnsupportedCodec,
    /// The configured rotation is one the CSI capture tool cannot apply.
    UnsupportedRotation,
    /// The encoder subprocess failed to spawn.
    EncoderSpawnFailed,
    /// mediamtx failed to start.
    MediamtxFailed,
    /// The last start succeeded or the cause is unknown.
    None,
}

impl StartError {
    /// The operator's words for this failure, for the camera-state sidecar and
    /// the status surface. Every arm names what to check, because "error" with
    /// no reason is what sends an operator hunting through journals.
    pub fn reason(self) -> Option<&'static str> {
        Some(match self {
            StartError::NoPrimaryCamera => {
                "no camera was discovered (check the CSI ribbon / USB enumeration)"
            }
            StartError::PrimaryCameraMissing => {
                "the primary camera's configured device is not present (check its cable and \
                 the camera's source in the agent config); no other camera is used in its place"
            }
            StartError::CameraSourceUnreachable => {
                "camera_source_unreachable: the network camera does not accept a connection \
                 (check its power, its link and the camera's source address)"
            }
            StartError::NoEncoder => {
                "no encoder backend is available for this camera (CSI needs rpicam-vid + ffmpeg; \
                 USB/IP needs ffmpeg + gst-launch)"
            }
            StartError::EncoderCommandFailed => {
                "the encoder command could not be built for this camera (check the \
                 video.camera source / geometry settings in the agent config)"
            }
            StartError::UnsupportedCodec => {
                "video.camera.codec names a codec this pipeline cannot frame (only \"h264\" \
                 carries a bounded keyframe interval and in-band SPS/PPS, and the radio leg \
                 is typed H.264)"
            }
            StartError::UnsupportedRotation => {
                "a CSI camera can only be rotated by 0 or 180 degrees (check the camera's \
                 rotation in the agent config)"
            }
            StartError::EncoderSpawnFailed => {
                "the encoder process failed to start (check its stderr in the ados-video journal)"
            }
            StartError::MediamtxFailed => "mediamtx failed to start or accept its configuration",
            StartError::None => return Option::None,
        })
    }
}

// --- pure health-decision functions (testable without subprocesses) ----------

/// Consecutive cold-start attempts that never produced a first packet before the
/// orchestrator abandons the current (hardware / GStreamer) encoder for the
/// always-available software (ffmpeg libx264) path. Small so a wedged HW encoder
/// recovers to working video within a few restart cycles instead of
/// crash-looping on an encoder that cannot stream on this box.
pub const ENCODER_FALLBACK_ATTEMPTS: u32 = 3;

/// Whether the run loop should abandon the current encoder for the software
/// fallback: it has failed to produce a first packet [`ENCODER_FALLBACK_ATTEMPTS`]
/// times in a row and is not already on the software path. Pure so the trigger is
/// unit-tested without a subprocess. The hardware path is retried fresh on the
/// next process start (a reboot / service restart), never latched to disk.
pub fn should_fallback_to_software(no_first_packet_failures: u32, already_software: bool) -> bool {
    !already_software && no_first_packet_failures >= ENCODER_FALLBACK_ATTEMPTS
}

/// The decision the startup-grace branch of the health check makes, given the
/// mediamtx publisher probe + elapsed time. Pure so it is unit-testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraceDecision {
    /// A publisher appeared — latch first-packet and report healthy.
    FirstPacket,
    /// Still inside the grace window with no publisher yet — report healthy.
    StillWaiting,
    /// Grace expired with no publisher — report unhealthy (restart).
    Expired,
}

/// Grace-window decision (`_check_health` pre-first-packet block).
pub fn grace_decision(path_ready: bool, elapsed: Duration) -> GraceDecision {
    if path_ready {
        GraceDecision::FirstPacket
    } else if elapsed < STARTUP_GRACE_MAX {
        GraceDecision::StillWaiting
    } else {
        GraceDecision::Expired
    }
}

/// The inbound-byte watchdog decision (`_check_inbound_flow_healthy`), as a
/// pure transition over the prior counter sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InboundDecision {
    /// First sample — seed the counter, report healthy.
    Seed,
    /// Counter advanced — report healthy, record the new bytes/s.
    Advanced { bytes_per_s: f64 },
    /// Counter flat but still within the stall window — report healthy.
    WithinStall,
    /// Counter flat past the stall window — report unhealthy (restart publish).
    Stalled,
}

/// Inbound-flow decision over a new `current` byte sample.
///
/// `prev` is the previously recorded counter (`< 0` ⇒ no sample yet).
/// `since_change` is how long the counter has sat flat. `interval` floors the
/// elapsed used for the bytes/s rate so a zero-elapsed sample cannot divide by
/// zero (the elapsed is `max(since_change, interval)`).
pub fn inbound_decision(
    prev: i64,
    current: i64,
    since_change: Duration,
    interval: Duration,
) -> InboundDecision {
    if prev < 0 {
        return InboundDecision::Seed;
    }
    if current > prev {
        let delta = (current - prev) as f64;
        let elapsed = since_change.max(interval).as_secs_f64();
        return InboundDecision::Advanced {
            bytes_per_s: delta / elapsed,
        };
    }
    if since_change < INBOUND_FLOW_STALL {
        InboundDecision::WithinStall
    } else {
        InboundDecision::Stalled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::RETRY_INTERVAL;

    /// A one-shot with no session in flight is never wedged: `!is_running()`
    /// is the correct respawn trigger and this check must not double-fire.
    #[test]
    fn no_sei_tap_session_is_not_wedged() {
        assert!(!sei_tap_session_wedged(None, Instant::now()));
    }

    /// A session inside the ceiling is progressing, not wedged.
    #[test]
    fn a_young_sei_tap_session_is_not_wedged() {
        let now = Instant::now();
        let started = now - (SEI_TAP_SESSION_MAX - Duration::from_secs(5));
        assert!(!sei_tap_session_wedged(Some(started), now));
    }

    /// THE CASE `!is_running()` CANNOT SEE. The tap is a real RTSP consumer,
    /// so a session whose connect blocks forever stays running — the
    /// exit-triggered respawn never fires and latency telemetry stops with no
    /// symptom. A one-shot's work is finite by construction, so its wall time
    /// is the delta signal.
    #[test]
    fn a_sei_tap_session_past_its_ceiling_is_wedged() {
        let now = Instant::now();
        let started = now - (SEI_TAP_SESSION_MAX + Duration::from_secs(1));
        assert!(sei_tap_session_wedged(Some(started), now));
    }

    #[test]
    fn grace_decision_transitions() {
        // Publisher present at any time → first packet.
        assert_eq!(
            grace_decision(true, Duration::ZERO),
            GraceDecision::FirstPacket
        );
        assert_eq!(
            grace_decision(true, Duration::from_secs(40)),
            GraceDecision::FirstPacket
        );
        // No publisher inside the window → still waiting.
        assert_eq!(
            grace_decision(false, Duration::from_secs(5)),
            GraceDecision::StillWaiting
        );
        assert_eq!(
            grace_decision(false, Duration::from_millis(29_999)),
            GraceDecision::StillWaiting
        );
        // No publisher past the window → expired.
        assert_eq!(
            grace_decision(false, Duration::from_secs(30)),
            GraceDecision::Expired
        );
        assert_eq!(
            grace_decision(false, Duration::from_secs(45)),
            GraceDecision::Expired
        );
    }

    #[test]
    fn inbound_decision_seed_on_first_sample() {
        assert_eq!(
            inbound_decision(-1, 1000, Duration::ZERO, RETRY_INTERVAL),
            InboundDecision::Seed
        );
    }

    #[test]
    fn inbound_decision_advanced_computes_rate() {
        // 10000 bytes over 5 s (longer than the floor) → 2000 B/s.
        let d = inbound_decision(0, 10_000, Duration::from_secs(5), RETRY_INTERVAL);
        match d {
            InboundDecision::Advanced { bytes_per_s } => {
                assert!((bytes_per_s - 2000.0).abs() < 1e-6, "got {bytes_per_s}");
            }
            other => panic!("expected Advanced, got {other:?}"),
        }
        // A sub-interval elapsed is floored to the interval so the rate cannot
        // spike artificially.
        let d = inbound_decision(0, 5_000, Duration::from_millis(100), RETRY_INTERVAL);
        match d {
            InboundDecision::Advanced { bytes_per_s } => {
                // floored to the tick interval, not 50000 B/s over 100 ms.
                let want = 5_000.0 / RETRY_INTERVAL.as_secs_f64();
                assert!((bytes_per_s - want).abs() < 1e-6, "got {bytes_per_s}");
            }
            other => panic!("expected Advanced, got {other:?}"),
        }
    }

    #[test]
    fn inbound_decision_within_and_past_stall() {
        // Flat counter inside the 12s stall window → still healthy.
        assert_eq!(
            inbound_decision(1000, 1000, Duration::from_secs(11), RETRY_INTERVAL),
            InboundDecision::WithinStall
        );
        // Flat counter at exactly 12s → stalled.
        assert_eq!(
            inbound_decision(1000, 1000, Duration::from_secs(12), RETRY_INTERVAL),
            InboundDecision::Stalled
        );
        // Counter went backwards (mediamtx path reset) is treated as flat →
        // stall logic applies.
        assert_eq!(
            inbound_decision(2000, 1500, Duration::from_secs(20), RETRY_INTERVAL),
            InboundDecision::Stalled
        );
    }

    /// The stall window is wall-clock, not a tick count: sampling a flat
    /// counter once per retry interval never trips it early, and trips it on
    /// the first sample at or past the window.
    #[test]
    fn a_faster_tick_does_not_shorten_the_stall_window() {
        for k in 0..20u32 {
            let since = RETRY_INTERVAL * k;
            let want = if since < INBOUND_FLOW_STALL {
                InboundDecision::WithinStall
            } else {
                InboundDecision::Stalled
            };
            assert_eq!(
                inbound_decision(1000, 1000, since, RETRY_INTERVAL),
                want,
                "flat for {since:?}"
            );
        }
    }

    #[test]
    fn software_fallback_triggers_only_after_the_threshold_and_never_when_already_software() {
        // Below the threshold: keep trying the hardware / GStreamer encoder.
        assert!(!should_fallback_to_software(0, false));
        assert!(!should_fallback_to_software(
            ENCODER_FALLBACK_ATTEMPTS - 1,
            false
        ));
        // At/above the threshold on a non-software encoder: fall back.
        assert!(should_fallback_to_software(
            ENCODER_FALLBACK_ATTEMPTS,
            false
        ));
        assert!(should_fallback_to_software(
            ENCODER_FALLBACK_ATTEMPTS + 5,
            false
        ));
        // Already on software: never fall back again (no flip-flop).
        assert!(!should_fallback_to_software(
            ENCODER_FALLBACK_ATTEMPTS + 5,
            true
        ));
    }
}
