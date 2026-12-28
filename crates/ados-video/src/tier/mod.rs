//! Video tiers: how much video this drone sends, and who decides.
//!
//! A tier is one rung of the ladder in [`VideoTier::settings`]:
//!
//! ```text
//! main   the operator's `video.camera` settings (default 1280x720, 30 fps, 4000 kbps)
//! grid   848x480, 15 fps, 800 kbps
//! low    640x360, 10 fps, 600 kbps
//! thumb  320x180,  1 fps,  50 kbps
//! ```
//!
//! # One encode or two
//!
//! A drone whose primary camera the vision engine captures (`framebus://`) runs
//! TWO encodes off the same raw frames: `main` on the media path `main`, always,
//! and a second output on the media path `grid` that runs whichever of the
//! lower tiers is asked for. A tier change touches the second output only, so a
//! viewer who focuses on the drone switches to a picture that is already
//! running. Every other camera has one encoder, publishing on `main`, that is
//! respawned at the new settings.
//!
//! The two encodes are two `ffmpeg` processes, each reading the frame bus
//! through its own pipe. One process with a split filter and two outputs would
//! share the raw read, but `ffmpeg` cannot change the size, rate or bitrate of
//! an output that is already open, so every tier change would restart `main`
//! with it.
//!
//! # The radio's airtime
//!
//! Over the long-range radio a fleet shares ONE 20 MHz channel with one radio
//! per node. Measured on the bench (ch149, 20 MHz, **MCS 1** = 13.0 Mbps PHY,
//! SNR 35 dB):
//!
//! | contributor                                     | airtime |
//! |-------------------------------------------------|---------|
//! | 1 `main` video (4.165 Mbps payload x 1.5 FEC)    | 48%     |
//! | 1 control-only drone (MAVLink telemetry + aux)   | 2.4%    |
//! | 1 `thumb` video                                  | ~0.4%   |
//!
//! So one drone on `main` and 23 on `thumb` come to
//! `48 + 23*0.4 + 23*2.4` = **~112% at MCS 1**, still over the channel. The
//! fleet size that fits at MCS 1 alone is 8 (~68%); 24 needs the adaptive-MCS
//! ladder (~56% at MCS 3, which needs 11 dB against the 35 dB measured).
//!
//! # Two orthogonal inputs, one applier
//!
//! Two independent controllers steer the same encoder and must not clobber each
//! other:
//!
//! * the **tier** ([`VideoTier`]) owns width / height / fps and the nominal
//!   bitrate, driven by the operator's focus and the ground station;
//! * the **bitrate ceiling** ([`EncoderControl::request_ceiling`]) is a clamp
//!   only, driven by the adaptive-bitrate ladder in `ados-radio`.
//!
//! They compose in one place, [`resolve`]:
//!
//! ```text
//! width / height / fps = tier
//! bitrate_kbps         = min(tier.bitrate_kbps, ceiling.unwrap_or(MAX))
//! ```
//!
//! `min` is the only correct composition in both directions: `main` on a bad
//! link MUST be clamped down to the rescue rung, and `thumb` at 50 kbps must
//! NOT be raised to the rescue rung's 1200 kbps. Neither controller does a
//! read-modify-write, so neither can lose a race against the other. On a
//! dual-encode drone the ceiling clamps both outputs whatever the tier, so
//! that a tier change never has to restart `main` to bring a clamp in.
//!
//! # Base tier and leases
//!
//! The tier input is itself a composition, owned by [`EncoderControl`]: the
//! highest live lease, else the base (the boot tier or the last plain set), and
//! never less than an attached vision engine needs. See [`lease`].
//!
//! # What the radio carries
//!
//! A drone on a ground station's hotspot sends its picture there, and keeps the
//! radio warm with next to nothing, so that it has video on it the moment the
//! hotspot is gone. The radio's tier ([`Desired::radio`]) is therefore its own:
//! the highest lease made for the radio, else `thumb` while the drone is on the
//! hotspot. Off the hotspot the radio is what the drone sends its picture by,
//! and it carries the drone's tier.
//!
//! On a dual-encode drone the radio's tap reads `main` for a radio tier of
//! `main` and `grid` otherwise. While the hotspot pulls `grid` at more than the
//! radio wants, the tap passes on a keyframe every other second of it, which
//! costs what `thumb` does. A drone with one encoder sends that one stream both
//! ways.
//!
//! # Boot tier
//!
//! [`boot_tier`] decides what a node runs before anyone asks for anything.

pub mod ipc;
pub mod lease;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ados_link_model::encoder::{EncoderSettings, EncoderState, VideoTier};
use ados_protocol::fleet_join::{address_toward, FleetMembership};
use tokio::sync::watch;

use crate::config::CameraConfig;

pub use ipc::serve;
use lease::{LeaseTable, MonotonicClock, SystemClock};

/// The tier a node boots into.
///
/// - A drone on the hotspot of the ground station it joined runs `grid`: that is
///   what the ground station's video wall pulls. So does one that joined and has
///   no radio to fall back to.
/// - Otherwise a node on the radio (`wfb`) shares one channel with the rest of
///   its fleet, so it runs `low` until it is asked for more: aircraft powering up
///   together must not each take 48% of the channel.
/// - Otherwise the node has no shared channel to protect and runs `main`.
pub fn boot_tier(video_mode: &str, hotspot: Hotspot) -> VideoTier {
    match (hotspot, has_radio(video_mode)) {
        (Hotspot::On, _) | (Hotspot::Away, false) => VideoTier::Grid,
        (Hotspot::Away | Hotspot::Never, true) => VideoTier::Low,
        (Hotspot::Never, false) => VideoTier::Main,
    }
}

/// Whether a node in this `video.mode` sends its picture over the radio.
pub fn has_radio(video_mode: &str) -> bool {
    video_mode == "wfb"
}

/// Where a drone stands with a ground station's hotspot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hotspot {
    /// It never joined one.
    #[default]
    Never,
    /// It joined one and is not on it now.
    Away,
    /// It is on the hotspot it joined.
    On,
}

impl Hotspot {
    /// As the membership at `path` and the node's addresses say now.
    pub fn read(path: &Path) -> Self {
        match FleetMembership::load(path) {
            None => Self::Never,
            Some(member) if address_toward(member.gs_addr).is_some() => Self::On,
            Some(_) => Self::Away,
        }
    }
}

/// The `main` tier of a camera: the operator's own settings.
pub fn main_settings(cfg: &CameraConfig) -> EncoderSettings {
    EncoderSettings {
        width: cfg.width,
        height: cfg.height,
        fps: cfg.fps,
        bitrate_kbps: cfg.bitrate_kbps,
    }
}

/// Compose the two orthogonal inputs into the settings an encoder actually
/// runs: geometry and frame rate come from the tier (`main` is the operator's
/// settings, the rest are fixed), bitrate is the tier's nominal value clamped by
/// the adaptive ladder's ceiling.
///
/// See the module docs for why this is `min` and not last-writer-wins.
pub fn resolve(
    tier: VideoTier,
    ceiling_kbps: Option<u32>,
    main: EncoderSettings,
) -> EncoderSettings {
    let mut s = match tier {
        VideoTier::Main => main,
        lower => lower.settings(),
    };
    if let Some(c) = ceiling_kbps {
        s.bitrate_kbps = s.bitrate_kbps.min(c);
    }
    s
}

/// What the command socket asked for, and the monotonic request generation a
/// waiter blocks on until the orchestrator has actually applied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desired {
    /// The effective tier (see [`lease`]), not the base.
    pub tier: VideoTier,
    /// What the second output of a dual-encode drone runs at; never `main`.
    pub second_output: VideoTier,
    /// What the radio carries, on a drone that sends video over one.
    pub radio: VideoTier,
    pub ceiling_kbps: Option<u32>,
    pub generation: u64,
}

/// What the orchestrator last actually applied to the encoder.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub state: EncoderState,
    /// The highest [`Desired::generation`] this reflects.
    pub generation: u64,
    /// Whether applying it required an encoder restart (`false` = the resolved
    /// settings were already live, so nothing was touched).
    pub restarted: bool,
}

/// The shared handle between the command-socket server (which requests) and the
/// video orchestrator (which applies).
///
/// Deliberately two watch channels rather than one lock: a requester never
/// reads-then-writes, it only publishes its own concern and waits for the
/// applier's acknowledgement, so the tier setter and the ceiling setter can
/// never clobber each other. The base tier and the leases share one lock
/// because the effective tier is a function of both.
#[derive(Debug)]
pub struct EncoderControl {
    desired: watch::Sender<Desired>,
    applied: watch::Sender<Applied>,
    leases: Mutex<LeaseTable>,
}

impl EncoderControl {
    /// A control seeded with the state the orchestrator is about to cold-start
    /// the encoder with.
    pub fn new(boot: EncoderState) -> Arc<Self> {
        Self::with_clock(boot, Arc::new(SystemClock))
    }

    /// [`Self::new`] with lease expiry read from `clock` (tests inject one).
    pub fn with_clock(state: EncoderState, clock: Arc<dyn MonotonicClock>) -> Arc<Self> {
        let table = LeaseTable::new(state.base_tier, clock);
        let (desired, _) = watch::channel(Desired {
            tier: table.effective(),
            second_output: table.second_output(),
            radio: table.radio(),
            ceiling_kbps: state.ceiling_kbps,
            generation: 0,
        });
        let (applied, _) = watch::channel(Applied {
            state,
            generation: 0,
            restarted: false,
        });
        Arc::new(Self {
            desired,
            applied,
            leases: Mutex::new(table),
        })
    }

    /// The currently requested tier + ceiling.
    pub fn desired(&self) -> Desired {
        *self.desired.borrow()
    }

    /// The state the encoder is actually running.
    pub fn applied(&self) -> Applied {
        self.applied.borrow().clone()
    }

    /// Watch handle the orchestrator's run loop selects on.
    pub fn subscribe_desired(&self) -> watch::Receiver<Desired> {
        self.desired.subscribe()
    }

    /// Request an adaptive bitrate clamp (`None` clears it). Returns the
    /// generation to wait on.
    pub fn request_ceiling(&self, ceiling_kbps: Option<u32>) -> u64 {
        self.bump(|d| d.ceiling_kbps = ceiling_kbps)
    }

    fn bump(&self, f: impl FnOnce(&mut Desired)) -> u64 {
        let mut generation = 0;
        self.desired.send_modify(|d| {
            f(d);
            d.generation += 1;
            generation = d.generation;
        });
        generation
    }

    /// Record what the orchestrator spawned, releasing any waiter blocked on a
    /// generation at or below `generation`. Returns `state` stamped with the
    /// base tier and the live leases, which is what the caller publishes.
    pub fn note_applied(
        &self,
        state: EncoderState,
        generation: u64,
        restarted: bool,
    ) -> EncoderState {
        let state = self.stamp_leases(state);
        self.applied.send_replace(Applied {
            state: state.clone(),
            generation,
            restarted,
        });
        state
    }

    /// Block until the orchestrator has applied a request at least as new as
    /// `generation`, or the bound elapses. `None` on timeout — the caller
    /// reports the request as accepted-but-unconfirmed rather than lying that
    /// it took effect.
    pub async fn wait_applied(&self, generation: u64, bound: Duration) -> Option<Applied> {
        let mut rx = self.applied.subscribe();
        if rx.borrow().generation >= generation {
            return Some(rx.borrow().clone());
        }
        tokio::time::timeout(bound, async {
            loop {
                if rx.changed().await.is_err() {
                    return None;
                }
                let a = rx.borrow().clone();
                if a.generation >= generation {
                    return Some(a);
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

/// Write the state sidecar atomically, so a reader polling it at 10 Hz (the
/// state-snapshot builder, which feeds the swarm beacon's full-video bit) can never
/// observe a torn file.
pub fn write_sidecar(path: &Path, state: &EncoderState) -> std::io::Result<()> {
    ados_protocol::sidecar::write_json_atomic(path, state, 0o644)
}

/// [`write_sidecar`] on the blocking pool.
///
/// Called from the async health tick; the sync
/// filesystem work does not belong on a reactor worker.
pub async fn write_sidecar_async(
    path: std::path::PathBuf,
    state: EncoderState,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || write_sidecar(&path, &state))
        .await
        .map_err(std::io::Error::other)?
}

#[cfg(test)]
mod tests;
