//! The video encoder's tier state and the client of its command socket.
//!
//! `ados-video` owns the encoder; the radio's bitrate ladder and the ground
//! station's tier assignments steer it from other processes, by the verbs here.
//! The server and the composition rules are `ados-video`'s `tier` module.
//!
//! Poll the published sidecar with [`read_state`]; [`state`] costs a connection.

use std::path::Path;
use std::time::Duration;

use ados_protocol::commands::EncoderCommand;
use ados_protocol::local_socket::UnixStream;
use ados_protocol::paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// How much video a drone sends, from least to most.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Default,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum VideoTier {
    /// Proof of life over the long-range radio: 320x180, 1 fps, 50 kbps.
    Thumb,
    /// A congested or long-range link: 640x360, 10 fps, 600 kbps.
    Low,
    /// The video wall: 848x480, 15 fps, 800 kbps.
    #[default]
    Grid,
    /// In focus: 1280x720, 30 fps, 4000 kbps.
    Main,
}

impl VideoTier {
    /// Every tier, from least to most.
    pub const ALL: [Self; 4] = [Self::Thumb, Self::Low, Self::Grid, Self::Main];

    /// The wire string used by the HTTP routes, the command socket, the
    /// sidecar and the media path names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Thumb => "thumb",
            Self::Low => "low",
            Self::Grid => "grid",
            Self::Main => "main",
        }
    }

    /// Parse a wire string, exactly: a typo fails instead of picking a tier.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// The tier's place on the quality ladder.
    pub const fn settings(self) -> EncoderSettings {
        let (width, height, fps, bitrate_kbps) = match self {
            Self::Thumb => (320, 180, 1, 50),
            Self::Low => (640, 360, 10, 600),
            Self::Grid => (848, 480, 15, 800),
            Self::Main => (1280, 720, 30, 4000),
        };
        EncoderSettings {
            width,
            height,
            fps,
            bitrate_kbps,
        }
    }
}

impl std::fmt::Display for VideoTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The local media path a dual-encode drone publishes its second output on.
pub const GRID_PATH: &str = "grid";

/// The role `video-streams.json` lists that path under. It is the primary
/// camera again, so a surface that lists cameras leaves it out.
pub const ROLE_GRID: &str = "grid";

/// Geometry, frame rate and bitrate an encoder output runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

/// The full encoder state, as published on the sidecar and returned by every
/// command-socket op.
///
/// `width`, `height`, `fps` and `bitrate_kbps` are what the output at `tier`
/// really runs: on a dual-encode drone that is the `main` output while the tier
/// is `main`, and the `grid` output otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderState {
    /// The effective tier: the highest live lease, else the base, and never
    /// below what an attached vision engine needs.
    pub tier: VideoTier,
    /// What the drone runs with no lease live: the boot tier or the last plain
    /// set.
    pub base_tier: VideoTier,
    /// Two encodes run side by side: `main` always, and the tier moves the
    /// second output (the `grid` media path) only.
    pub dual: bool,
    /// The adaptive ladder's clamp, or `None` when unclamped. `ados-radio`
    /// self-heals off this field, so it must always be present in the sidecar
    /// (JSON `null` when clear).
    pub ceiling_kbps: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// The ceiling above was ACCEPTED but has deliberately NOT been pushed to
    /// the encoder, because applying it would have cost a respawn worth more
    /// than the change buys (see the orchestrator's ceiling-deferral rule).
    /// `bitrate_kbps` therefore reports what the encoder is really running, not
    /// the clamp — the two disagreeing is the whole point of this flag, and a
    /// consumer that renders the ceiling as the live bitrate would be reporting
    /// a value the encoder never received.
    #[serde(default)]
    pub ceiling_deferred: bool,
    /// What the long-range radio carries: `thumb` too when only a keyframe
    /// every other second of a larger stream is sent. `None` on a drone that sends no video
    /// over the radio.
    #[serde(default)]
    pub radio_tier: Option<VideoTier>,
    /// Respawns of the `main` output's encoder alone since `ados-video` started.
    /// A tier change on a dual-encode drone never moves it. A climbing counter is
    /// the visible form of a respawn storm: every respawn costs a fresh
    /// SPS/PPS, a decoder reset and a black frame, so an oscillating adaptive
    /// ladder is diagnosable from this sidecar instead of from an operator
    /// reporting a blinking picture. The radio ladder carries its own
    /// equivalent counter.
    #[serde(default)]
    pub encoder_respawns: u64,
    /// The live leases. `expires_in_s` is `None` for an internal lease with no
    /// expiry (the attached vision engine).
    #[serde(default)]
    pub leases: Vec<LeaseView>,
}

impl EncoderState {
    /// The state of a single-encoder drone at `tier` with no lease live.
    pub fn new(tier: VideoTier, ceiling_kbps: Option<u32>, s: EncoderSettings) -> Self {
        Self {
            tier,
            base_tier: tier,
            dual: false,
            ceiling_kbps,
            width: s.width,
            height: s.height,
            fps: s.fps,
            bitrate_kbps: s.bitrate_kbps,
            ceiling_deferred: false,
            radio_tier: None,
            encoder_respawns: 0,
            leases: Vec::new(),
        }
    }

    /// Mark the drone as running two encodes.
    pub fn with_dual(mut self, dual: bool) -> Self {
        self.dual = dual;
        self
    }

    /// Say what the radio carries.
    pub fn with_radio_tier(mut self, tier: Option<VideoTier>) -> Self {
        self.radio_tier = tier;
        self
    }

    /// Mark the accepted ceiling as held back from the encoder.
    pub fn with_ceiling_deferred(mut self, deferred: bool) -> Self {
        self.ceiling_deferred = deferred;
        self
    }

    /// Stamp the encoder-only respawn count the publisher has observed.
    pub fn with_encoder_respawns(mut self, respawns: u64) -> Self {
        self.encoder_respawns = respawns;
        self
    }

    pub fn settings(&self) -> EncoderSettings {
        EncoderSettings {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_kbps: self.bitrate_kbps,
        }
    }
}

/// Shortest lease a remote holder may request, in seconds.
pub const LEASE_MIN_S: u64 = 5;

/// Longest lease a remote holder may request, in seconds.
pub const LEASE_MAX_S: u64 = 120;

/// The lease the HTTP route grants when the request names none, in seconds.
pub const LEASE_DEFAULT_S: u64 = 30;

/// Longest accepted holder id, in characters.
pub const LEASE_HOLDER_MAX_LEN: usize = 64;

/// The internal holder the vision tap uses while an engine is attached. Not
/// accepted from a remote caller, so no request can release it.
pub const VISION_LEASE_HOLDER: &str = "vision";

/// One lease as reported on the command socket, the sidecar and the HTTP
/// route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaseView {
    pub holder: String,
    /// The claim is on what the long-range radio carries, not on what is pulled
    /// over the network.
    #[serde(default)]
    pub radio: bool,
    pub tier: VideoTier,
    /// Seconds until the lease ends, or `None` for a lease with no expiry.
    pub expires_in_s: Option<f64>,
}

/// Validate a remote holder id: 1-64 characters of `[A-Za-z0-9._:-]`, and
/// not the reserved [`VISION_LEASE_HOLDER`]. The error is the operator-facing
/// detail.
pub fn check_lease_holder(holder: &str) -> Result<(), &'static str> {
    let well_formed = !holder.is_empty()
        && holder.len() <= LEASE_HOLDER_MAX_LEN
        && holder.bytes().all(holder_byte_ok);
    if !well_formed {
        return Err("holder must be 1-64 characters of [A-Za-z0-9._:-]");
    }
    if holder == VISION_LEASE_HOLDER {
        return Err("holder \"vision\" is reserved for the on-board vision tap");
    }
    Ok(())
}

fn holder_byte_ok(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')
}

/// Whether `ttl_s` is inside the accepted `LEASE_MIN_S..=LEASE_MAX_S` range.
pub fn lease_seconds_in_range(ttl_s: u64) -> bool {
    (LEASE_MIN_S..=LEASE_MAX_S).contains(&ttl_s)
}

/// How long a set waits for the orchestrator's acknowledgement. Comfortably
/// over an encoder respawn (a terminate with a 5 s grace plus a spawn) so a
/// healthy switch always answers `applied: true`.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a client waits on the whole socket round-trip. Strictly longer than
/// [`APPLY_TIMEOUT`] so the server's own honest "not confirmed" answer reaches
/// the caller instead of being pre-empted by the client's clock.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Select the drone's base tier. The canonical socket path.
pub async fn set_tier(tier: VideoTier) -> anyhow::Result<EncoderState> {
    set_tier_at(&paths::video_encoder_sock(), tier).await
}

/// [`set_tier`] against an explicit socket path (tests, alternate run dirs).
pub async fn set_tier_at(sock: &Path, tier: VideoTier) -> anyhow::Result<EncoderState> {
    request(
        sock,
        &EncoderCommand::TierSet {
            tier: Some(tier.as_str().to_string()),
        },
    )
    .await
}

/// Create or renew `holder`'s lease on `tier` for `ttl_s` seconds, on what the
/// radio carries when `radio` is set. The canonical socket path.
pub async fn set_lease(
    holder: &str,
    tier: VideoTier,
    ttl_s: u64,
    radio: bool,
) -> anyhow::Result<EncoderState> {
    set_lease_at(&paths::video_encoder_sock(), holder, tier, ttl_s, radio).await
}

/// [`set_lease`] against an explicit socket path.
pub async fn set_lease_at(
    sock: &Path,
    holder: &str,
    tier: VideoTier,
    ttl_s: u64,
    radio: bool,
) -> anyhow::Result<EncoderState> {
    request(
        sock,
        &EncoderCommand::LeaseSet {
            holder: Some(holder.to_string()),
            tier: Some(tier.as_str().to_string()),
            ttl_s: Some(ttl_s),
            radio: Some(radio),
        },
    )
    .await
}

/// Release `holder`'s lease (a no-op for an unknown holder). The
/// canonical socket path.
pub async fn release_lease(holder: &str) -> anyhow::Result<EncoderState> {
    release_lease_at(&paths::video_encoder_sock(), holder).await
}

/// [`release_lease`] against an explicit socket path.
pub async fn release_lease_at(sock: &Path, holder: &str) -> anyhow::Result<EncoderState> {
    request(
        sock,
        &EncoderCommand::LeaseRelease {
            holder: Some(holder.to_string()),
        },
    )
    .await
}

/// Apply the adaptive ladder's bitrate clamp (`None` clears it). This only ever
/// reduces the bitrate below the active tier's nominal value.
pub async fn set_bitrate_ceiling(kbps: Option<u32>) -> anyhow::Result<EncoderState> {
    set_bitrate_ceiling_at(&paths::video_encoder_sock(), kbps).await
}

/// [`set_bitrate_ceiling`] against an explicit socket path.
pub async fn set_bitrate_ceiling_at(
    sock: &Path,
    kbps: Option<u32>,
) -> anyhow::Result<EncoderState> {
    request(sock, &EncoderCommand::CeilingSet { bitrate_kbps: kbps }).await
}

/// Read the live state over the socket. Prefer [`read_state`] for polling — this
/// costs a connection and exists for callers that need a same-process-as-truth
/// read rather than the sidecar's up-to-one-apply lag.
pub async fn state() -> anyhow::Result<EncoderState> {
    state_at(&paths::video_encoder_sock()).await
}

/// [`state`] against an explicit socket path.
pub async fn state_at(sock: &Path) -> anyhow::Result<EncoderState> {
    request(sock, &EncoderCommand::Get {}).await
}

async fn request(sock: &Path, body: &EncoderCommand) -> anyhow::Result<EncoderState> {
    let reply = tokio::time::timeout(CLIENT_TIMEOUT, roundtrip(sock, body))
        .await
        .map_err(|_| anyhow::anyhow!("encoder command socket timed out"))??;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("E_UNKNOWN");
        let detail = reply.get("detail").and_then(Value::as_str).unwrap_or("");
        anyhow::bail!("encoder command rejected: {code} {detail}");
    }
    Ok(serde_json::from_value(reply)?)
}

async fn roundtrip(sock: &Path, body: &EncoderCommand) -> anyhow::Result<Value> {
    let mut stream = UnixStream::connect(sock).await?;
    let mut line = serde_json::to_vec(body)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    stream.flush().await?;
    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    reader.read_line(&mut resp).await?;
    Ok(serde_json::from_str(&resp)?)
}

/// The published encoder state, or `None` when `ados-video` has not stamped
/// it (the service is down, or this node runs no pipeline).
///
/// Non-fatal by construction and never touches the socket: this is the poll
/// path for the adaptive ladder's self-heal check and for the state-snapshot
/// builder that feeds the swarm beacon's full-video bit.
pub fn read_state() -> Option<EncoderState> {
    read_state_from(&paths::video_tier_json())
}

/// [`read_state`] against an explicit sidecar path.
pub fn read_state_from(path: &Path) -> Option<EncoderState> {
    ados_protocol::sidecar::read_fresh_from(path, "video-tier", std::time::SystemTime::now())
        .fresh()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_wire_strings_round_trip_and_reject_typos() {
        for t in VideoTier::ALL {
            assert_eq!(VideoTier::parse(t.as_str()), Some(t));
        }
        for typo in ["Main", "thumbnail", "full", ""] {
            assert_eq!(VideoTier::parse(typo), None, "{typo}");
        }
        assert!(VideoTier::Thumb < VideoTier::Low);
        assert!(VideoTier::Low < VideoTier::Grid);
        assert!(VideoTier::Grid < VideoTier::Main);
    }

    #[test]
    fn holder_ids_are_bounded_to_the_documented_charset_and_length() {
        let longest = "a".repeat(LEASE_HOLDER_MAX_LEN);
        for ok in ["a", "gcs-1", "mc:tab.7_x", "A.b_C:d-E", longest.as_str()] {
            assert_eq!(check_lease_holder(ok), Ok(()), "{ok}");
        }
        let too_long = "a".repeat(LEASE_HOLDER_MAX_LEN + 1);
        for bad in [
            "",
            "has space",
            "a/b",
            "a\"b",
            "caf\u{e9}",
            too_long.as_str(),
        ] {
            assert!(check_lease_holder(bad).is_err(), "{bad}");
        }
        // The internal vision holder cannot be claimed or released remotely.
        assert!(check_lease_holder(VISION_LEASE_HOLDER).is_err());
    }

    #[test]
    fn lease_seconds_are_bounded_inclusively() {
        assert!(!lease_seconds_in_range(LEASE_MIN_S - 1));
        assert!(lease_seconds_in_range(LEASE_MIN_S));
        assert!(lease_seconds_in_range(LEASE_DEFAULT_S));
        assert!(lease_seconds_in_range(LEASE_MAX_S));
        assert!(!lease_seconds_in_range(LEASE_MAX_S + 1));
    }

    #[test]
    fn an_absent_or_corrupt_sidecar_reads_as_none_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_state_from(&dir.path().join("missing.json")).is_none());
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, b"{not json").unwrap();
        assert!(read_state_from(&bad).is_none());
    }
}
