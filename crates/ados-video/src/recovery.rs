//! The video pipeline's one retry cadence.
//!
//! Every recovery path in this crate retries on the run loop's tick: the
//! primary encoder respawn after its source drops, the cold start from the
//! error state, and the consumer ladders (wfb tap, vision tap,
//! SEI tap, secondary-leg encoders). The tick period is [`RETRY_INTERVAL`] and
//! it is fixed: no backoff, no multiplier, no attempt ceiling, and no recovery
//! path adds a sleep of its own on top of it. A source that comes back is
//! therefore republished on `main` within one interval plus the encoder's own
//! spawn and connect time, and every consumer of `main` is respawned on the
//! first tick that sees the publisher, inside that same tick.
//!
//! The primary's input stage has one faster path on top of the tick. While
//! the inbound byte counter is flat the run loop re-checks the input every
//! [`INPUT_WATCH_INTERVAL`], so the publisher leaving `main` or the encoder
//! exiting is acted on within that interval rather than on the next tick; and
//! while a network source is unreachable the encoder is held and the source is
//! probed (fast for the first seconds, then at a steady back-off, see
//! [`ados_protocol::source_probe::probe_delay`]), so the encoder
//! is respawned the moment the source answers instead of after its connect
//! has sat out the kernel's SYN retransmit schedule. Neither path runs while
//! the input is healthy.
//!
//! Stall detection is a separate concern with its own wall-clock thresholds
//! (`health::INBOUND_FLOW_STALL`, `health::STARTUP_GRACE_MAX`,
//! `wfb_tee::progress::WFB_TEE_PROGRESS_TIMEOUT`); sampling them more often does not
//! make them trip sooner.

use std::time::Duration;

/// The fixed retry interval shared by every recovery path, and the period of
/// the run loop's health tick that drives them.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// The run loop's tick: the first tick completes at once, then one every
/// [`RETRY_INTERVAL`]. A tick body that overruns the interval (a cold start
/// waiting on mediamtx) skips the ticks it missed instead of firing them in a
/// burst; the late tick fires as soon as it is polled and the one after it is
/// at most one interval later, so an overrun never pushes the schedule out.
pub fn retry_ticker() -> tokio::time::Interval {
    let mut tick = tokio::time::interval(RETRY_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick
}

/// The input watch's period: how often the primary's input is re-checked while
/// its inbound byte counter is flat.
pub const INPUT_WATCH_INTERVAL: Duration = Duration::from_millis(250);

/// The SIGTERM grace each pipeline stage gets on a teardown before it is
/// killed.
///
/// An ffmpeg blocked reading an empty frame-bus pipe, or a socket whose peer
/// went silent, does not act on SIGTERM until that read returns, so a long
/// grace waits on the very source that failed: a 5 s grace per stage, stage
/// after stage, held the restart until the camera came back. A stage that is
/// working exits on SIGTERM in well under this; every stage of a teardown is
/// stopped at once, so the whole teardown is bounded by it.
pub const STAGE_STOP_GRACE: Duration = Duration::from_secs(1);

/// Terminate every stage at once, each with [`STAGE_STOP_GRACE`]: the
/// teardown takes as long as the slowest stage, never the sum.
pub async fn stop_stages(stages: Vec<crate::process::ManagedProcess>) {
    let stops: Vec<_> = stages
        .into_iter()
        .map(|mut stage| tokio::spawn(async move { stage.terminate(STAGE_STOP_GRACE).await }))
        .collect();
    for stop in stops {
        let _ = stop.await;
    }
}

/// What a consumer ladder does with an unhealthy tap on this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapRecovery {
    /// `main` has no publisher: tear the tap down and look again next tick.
    Defer,
    /// `main` is published: respawn the tap now, inside this tick.
    Respawn,
}

/// The decision for an unhealthy tap. It depends only on whether the tap's
/// source is published right now, never on how many attempts came before, so a
/// tap that has failed a hundred times is respawned on the same tick as one
/// that failed once.
pub fn tap_recovery(source_ready: bool) -> TapRecovery {
    if source_ready {
        TapRecovery::Respawn
    } else {
        TapRecovery::Defer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(unix)]
    use std::sync::Arc;

    #[cfg(unix)]
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[cfg(unix)]
    use tokio::net::TcpListener;
    use tokio::time::Instant;

    #[cfg(unix)]
    use crate::config::{AgentVideoConfig, CameraConfig, VisionTapConfig, WfbVideoConfig};
    #[cfg(unix)]
    use crate::encoder::EncoderEnv;
    #[cfg(unix)]
    use crate::health::PipelineState;
    #[cfg(unix)]
    use crate::mediamtx::MediamtxManager;
    #[cfg(unix)]
    use crate::orchestrator::VideoOrchestrator;

    #[test]
    fn the_retry_interval_sits_inside_the_fixed_window() {
        assert!(RETRY_INTERVAL >= Duration::from_secs(2));
        assert!(RETRY_INTERVAL <= Duration::from_secs(5));
    }

    /// Fifty consecutive failed attempts, one per tick: every gap is exactly
    /// the retry interval. Nothing grows with the failure count.
    #[tokio::test(start_paused = true)]
    async fn the_retry_schedule_is_fixed_across_consecutive_failures() {
        let mut tick = retry_ticker();
        tick.tick().await;
        let mut previous = Instant::now();
        for attempt in 1..=50u32 {
            tick.tick().await;
            let now = Instant::now();
            assert_eq!(
                now - previous,
                RETRY_INTERVAL,
                "attempt {attempt} waited a different interval"
            );
            previous = now;
        }
    }

    /// An attempt that overran the interval is followed at once by the next
    /// one, and the attempt after that is no more than one interval later.
    #[tokio::test(start_paused = true)]
    async fn an_overrunning_attempt_does_not_push_the_schedule_out() {
        let mut tick = retry_ticker();
        tick.tick().await;
        // The attempt took more than two intervals.
        tokio::time::advance(RETRY_INTERVAL * 2 + Duration::from_millis(500)).await;
        let late = Instant::now();
        tick.tick().await;
        assert_eq!(
            Instant::now(),
            late,
            "the missed tick fires as soon as it is polled"
        );
        tick.tick().await;
        let gap = Instant::now() - late;
        assert!(gap > Duration::ZERO && gap <= RETRY_INTERVAL, "gap {gap:?}");
        // And from there on the cadence is the fixed interval again.
        let resumed = Instant::now();
        tick.tick().await;
        assert_eq!(Instant::now() - resumed, RETRY_INTERVAL);
    }

    #[test]
    fn a_tap_respawns_on_the_first_tick_its_source_is_back() {
        // Many ticks with the source down: every one defers, none respawns.
        for _ in 0..100 {
            assert_eq!(tap_recovery(false), TapRecovery::Defer);
        }
        // The first tick that sees `main` published respawns, whatever the
        // history: there is no attempt count to wait out.
        assert_eq!(tap_recovery(true), TapRecovery::Respawn);
    }

    /// A stand-in for the mediamtx control API: every `GET` answers 200 with
    /// the path's `ready` flag read from `ready`.
    #[cfg(unix)]
    async fn fake_mediamtx_api(ready: Arc<AtomicBool>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let ready = ready.load(Ordering::Acquire);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 512];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let body = format!("{{\"ready\":{ready},\"bytesReceived\":4096}}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        port
    }

    /// The consumer ladders run independently inside one tick: on the tick
    /// `main` is published again, the vision tap AND the SEI tap both come
    /// back, with no wait of their own and without one tap's respawn holding
    /// the other over to a later tick.
    #[cfg(unix)]
    #[tokio::test]
    async fn every_tap_respawns_inside_the_tick_the_source_returns() {
        let dir = tempfile::tempdir().unwrap();
        let ready = Arc::new(AtomicBool::new(false));
        let api_port = fake_mediamtx_api(Arc::clone(&ready)).await;

        let cfg = AgentVideoConfig {
            vision: VisionTapConfig {
                enabled: true,
                sink: dir
                    .path()
                    .join("vision-tap.sock")
                    .to_string_lossy()
                    .into_owned(),
                ..VisionTapConfig::default()
            },
            wfb: WfbVideoConfig { sei_latency: true },
            ..AgentVideoConfig::default()
        };
        let mut o = VideoOrchestrator::new(
            cfg,
            CameraConfig::default(),
            dir.path(),
            EncoderEnv::detect(),
        );
        let mediamtx = MediamtxManager::new(dir.path());
        o.mediamtx = mediamtx
            .with_ports(api_port, 18554, 18889, 18888)
            .with_api_key(ados_protocol::mediamtx_api::ApiKey::new("test-key"));
        o.camera_state_path = Some(dir.path().join("camera-state.json"));
        o.video_streams_path = Some(dir.path().join("video-streams.json"));
        // A tap session whose program exits at once stands in for ffmpeg.
        o.sei_tap_program = "true";
        // The radio RTP rides the encoder, so there is no separate wfb tap here.
        o.encoder_emits_wfb_rtp = true;
        o.state = PipelineState::Running;

        // Source down: every tap is deferred, nothing is spawned.
        o.tick_consumers().await;
        assert!(o.vision_tap.is_none());
        assert!(o.sei_tap.is_none());

        // Source back: one tick brings every tap up, inside the tick.
        ready.store(true, Ordering::Release);
        tokio::time::timeout(RETRY_INTERVAL, o.tick_consumers())
            .await
            .expect("a tap respawn must not wait on a timer of its own");
        assert!(o.vision_tap.is_some(), "vision tap respawned on this tick");
        assert!(o.sei_tap.is_some(), "SEI tap respawned on the same tick");

        o.stop_vision_tap().await;
        if let Some(mut tap) = o.sei_tap.take() {
            tap.terminate(Duration::from_secs(1)).await;
        }
    }
}
