//! The mirror task: feeds the core, writes the mirror file and publishes the
//! mission block.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::shutdown::Shutdown;
use bytes::Bytes;
use serde_json::json;
use tokio::sync::{broadcast, Mutex};

use super::{wire, MirrorCore, VehiclePosition};
use crate::connection::FcConnection;
use crate::state::VehicleState;

/// The mirror file's identity: a change of any of these rewrites it.
type FileKey = (u32, bool, bool);

/// The mirror file and what it last held.
struct MirrorFile {
    path: std::path::PathBuf,
    written: Option<FileKey>,
    failing: bool,
}

impl MirrorFile {
    fn new(dir: &str) -> Self {
        Self {
            path: Path::new(dir).join(ados_protocol::paths::MISSION_MIRROR_JSON),
            written: None,
            failing: false,
        }
    }

    /// Bring the file up to the mirror; true once it holds it. A failed write
    /// is retried on the next tick and logged once until one succeeds.
    async fn sync(&mut self, core: &MirrorCore) -> bool {
        let key = (core.mirror.rev, core.mirror.present, core.mirror.home_slot);
        if self.written == Some(key) {
            return true;
        }
        let body = core.mirror_json().to_string();
        let path = self.path.clone();
        let wrote = tokio::task::spawn_blocking(move || {
            ados_protocol::sidecar::write_durable(&path, body.as_bytes())
        })
        .await
        .map_err(std::io::Error::other)
        .and_then(|r| r);
        match wrote {
            Ok(()) => {
                self.written = Some(key);
                self.failing = false;
                true
            }
            Err(e) => {
                if !self.failing {
                    self.failing = true;
                    tracing::warn!(error = %e, "mission_mirror_write_failed");
                }
                false
            }
        }
    }
}

/// Drive the core from the FC fan-out and the client tap, publish into the
/// state, and send the download frames through the router's own path. The
/// core's deadlines and the vehicle position it reads are on the vehicle
/// state's clock (ADOS time); the 200 ms poll is a fixed wall rate.
pub async fn run(
    fc: Arc<FcConnection>,
    state: Arc<Mutex<VehicleState>>,
    mut client_rx: broadcast::Receiver<Bytes>,
    dir: String,
    cancel: Shutdown,
) {
    let mut core = MirrorCore::new(fc.our_ids());
    let clock = state.lock().await.clock.clone();
    let mut file = MirrorFile::new(&dir);
    let mut fc_rx = fc.subscribe();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let out = tokio::select! {
            frame = fc_rx.recv() => match frame {
                Ok(f) => {
                    let now = clock.now();
                    let mut out = Vec::new();
                    for m in wire::frames(&f.bytes) {
                        out.extend(core.on_fc_frame(&m, now));
                    }
                    out
                }
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => return,
            },
            bytes = client_rx.recv() => match bytes {
                Ok(b) => {
                    let now = clock.now();
                    for m in wire::frames(&b) {
                        core.on_client_frame(&m, now);
                    }
                    Vec::new()
                }
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => {
                let now = clock.now();
                let (fw, position) = {
                    let s = state.lock().await;
                    (s.firmware, VehiclePosition::of(&s))
                };
                core.set_firmware(fw);
                core.set_position(position);
                let out = core.tick(now);
                // The file first: a reader that sees the new `rev` then finds
                // its items there.
                let current = file.sync(&core).await;
                let mut mission = core.state_json(now);
                if !current {
                    mission["route_stale"] = json!(true);
                }
                state.lock().await.mission = Some(mission);
                out
            }
            _ = cancel.wait() => return,
        };
        for msg in out {
            if !fc.send_own(&msg).await {
                tracing::debug!("mission_mirror_send_failed");
            }
        }
    }
}
