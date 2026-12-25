//! The video encoder's attention state and the client of its command socket.
//!
//! `ados-video` owns the encoder; the radio's bitrate ladder and the fleet's
//! hero assignment steer it from other processes, by the verbs here. The server
//! and the composition rules are `ados-video`'s `profile` module.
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

/// Which attention profile the encoder is running.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum VideoProfile {
    /// The operator's selected aircraft: the full `video.camera` settings.
    Hero,
    /// Every other registered aircraft: 320x180 / 1 fps / 50 kbps.
    #[default]
    Thumbnail,
}

impl VideoProfile {
    /// The wire string (`"hero"` / `"thumbnail"`) used by the HTTP routes, the
    /// command socket and the sidecar.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hero => "hero",
            Self::Thumbnail => "thumbnail",
        }
    }

    /// Parse a wire string. Case-sensitive and exact — an operator typo must
    /// fail loudly rather than silently pick a profile.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hero" => Some(Self::Hero),
            "thumbnail" => Some(Self::Thumbnail),
            _ => None,
        }
    }
}

impl std::fmt::Display for VideoProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn default_thumbnail_width() -> u32 {
    320
}
fn default_thumbnail_height() -> u32 {
    180
}
fn default_thumbnail_fps() -> u32 {
    1
}
fn default_thumbnail_bitrate_kbps() -> u32 {
    50
}

/// Geometry, frame rate and bitrate the encoder runs at. Also the shape of the
/// `video.camera.thumbnail:` config block (the Python `CameraThumbnailProfile`),
/// whose defaults these are: what a drone streams while another one holds the
/// operator's attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct EncoderSettings {
    #[serde(default = "default_thumbnail_width")]
    pub width: u32,
    #[serde(default = "default_thumbnail_height")]
    pub height: u32,
    #[serde(default = "default_thumbnail_fps")]
    pub fps: u32,
    #[serde(default = "default_thumbnail_bitrate_kbps")]
    pub bitrate_kbps: u32,
}

impl Default for EncoderSettings {
    fn default() -> Self {
        Self {
            width: default_thumbnail_width(),
            height: default_thumbnail_height(),
            fps: default_thumbnail_fps(),
            bitrate_kbps: default_thumbnail_bitrate_kbps(),
        }
    }
}

/// The full encoder attention state, as published on the sidecar and returned
/// by every command-socket op.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderState {
    /// The effective profile: hero while any lease is live, else the base.
    pub profile: VideoProfile,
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
    /// Encoder-only respawns since `ados-video` started. A climbing counter is
    /// the visible form of a respawn storm: every respawn costs a fresh
    /// SPS/PPS, a decoder reset and a black frame, so an oscillating adaptive
    /// ladder is diagnosable from this sidecar instead of from an operator
    /// reporting a blinking picture. The radio ladder carries its own
    /// equivalent counter.
    #[serde(default)]
    pub encoder_respawns: u64,
    /// The profile the node runs with no lease live: the boot profile or the
    /// last plain set. `None` only in a sidecar written before leases existed.
    #[serde(default)]
    pub base_profile: Option<VideoProfile>,
    /// The live hero leases. `expires_in_s` is `None` for an internal lease
    /// with no expiry (the attached vision engine).
    #[serde(default)]
    pub leases: Vec<LeaseView>,
}

impl EncoderState {
    pub fn new(profile: VideoProfile, ceiling_kbps: Option<u32>, s: EncoderSettings) -> Self {
        Self {
            profile,
            ceiling_kbps,
            width: s.width,
            height: s.height,
            fps: s.fps,
            bitrate_kbps: s.bitrate_kbps,
            ceiling_deferred: false,
            encoder_respawns: 0,
            base_profile: Some(profile),
            leases: Vec::new(),
        }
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

/// Whether `lease_s` is inside the accepted `LEASE_MIN_S..=LEASE_MAX_S` range.
pub fn lease_seconds_in_range(lease_s: u64) -> bool {
    (LEASE_MIN_S..=LEASE_MAX_S).contains(&lease_s)
}

/// How long a set waits for the orchestrator's acknowledgement. Comfortably
/// over an encoder respawn (a terminate with a 5 s grace plus a spawn) so a
/// healthy switch always answers `applied: true`.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a client waits on the whole socket round-trip. Strictly longer than
/// [`APPLY_TIMEOUT`] so the server's own honest "not confirmed" answer reaches
/// the caller instead of being pre-empted by the client's clock.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Select the drone's base attention profile. The canonical socket path.
pub async fn set_profile(profile: VideoProfile) -> anyhow::Result<EncoderState> {
    set_profile_at(&paths::video_encoder_sock(), profile).await
}

/// [`set_profile`] against an explicit socket path (tests, alternate run dirs).
pub async fn set_profile_at(sock: &Path, profile: VideoProfile) -> anyhow::Result<EncoderState> {
    request(
        sock,
        &EncoderCommand::ProfileSet {
            profile: Some(profile.as_str().to_string()),
        },
    )
    .await
}

/// Create or renew `holder`'s hero lease for `lease_secs` seconds. The
/// canonical socket path.
pub async fn set_lease(holder: &str, lease_secs: u64) -> anyhow::Result<EncoderState> {
    set_lease_at(&paths::video_encoder_sock(), holder, lease_secs).await
}

/// [`set_lease`] against an explicit socket path.
pub async fn set_lease_at(
    sock: &Path,
    holder: &str,
    lease_secs: u64,
) -> anyhow::Result<EncoderState> {
    request(
        sock,
        &EncoderCommand::LeaseSet {
            holder: Some(holder.to_string()),
            lease_s: Some(lease_secs),
        },
    )
    .await
}

/// Release `holder`'s hero lease (a no-op for an unknown holder). The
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
/// reduces the bitrate below the active profile's nominal value.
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

/// The published attention state, or `None` when `ados-video` has not stamped
/// it (the service is down, or this node runs no pipeline).
///
/// Non-fatal by construction and never touches the socket: this is the poll
/// path for the adaptive ladder's self-heal check and for the state-snapshot
/// builder that feeds the swarm beacon's hero bit.
pub fn read_state() -> Option<EncoderState> {
    read_state_from(&paths::video_profile_json())
}

/// [`read_state`] against an explicit sidecar path.
pub fn read_state_from(path: &Path) -> Option<EncoderState> {
    ados_protocol::sidecar::read_fresh_from(path, "video-profile", std::time::SystemTime::now())
        .fresh()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_wire_strings_round_trip_and_reject_typos() {
        for p in [VideoProfile::Hero, VideoProfile::Thumbnail] {
            assert_eq!(VideoProfile::parse(p.as_str()), Some(p));
        }
        assert_eq!(VideoProfile::parse("Hero"), None);
        assert_eq!(VideoProfile::parse("thumb"), None);
        assert_eq!(VideoProfile::parse(""), None);
    }

    #[test]
    fn a_sidecar_without_the_lease_fields_still_parses() {
        let old = r#"{"profile":"hero","ceiling_kbps":null,"width":1280,"height":720,
            "fps":30,"bitrate_kbps":4000}"#;
        let st: EncoderState = serde_json::from_str(old).unwrap();
        assert_eq!(st.profile, VideoProfile::Hero);
        assert_eq!(st.base_profile, None);
        assert!(st.leases.is_empty());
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
