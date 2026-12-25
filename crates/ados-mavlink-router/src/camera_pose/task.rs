//! The task that feeds the resolver and broadcasts its poses.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ados_config::camera_optics::camera_optics;
use ados_protocol::camera_pose::{CameraPoses, CAMERA_POSE_MAX_BYTES};
use ados_protocol::frame::encode_frame;
use ados_protocol::ipc::IpcBroadcast;
use ados_protocol::mavlink::{msg_id, parse_any, Frames};
use ados_protocol::shutdown::Shutdown;
use ados_sensorbus::time::mono_ns;
use tokio::sync::broadcast::error::RecvError;

use super::Resolver;
use crate::connection::FcConnection;

/// How often every pose is written with no message to cause it: a fixed
/// camera's, and that a gimbal or a zoom went silent.
const TICK: Duration = Duration::from_millis(500);

/// Ticks between two looks at the config file: an edit of the roster applies
/// without a router restart.
const CONFIG_TICKS: u32 = 4;

/// Per-client outbound queue: a few seconds of records.
const QUEUE_DEPTH: usize = 64;

/// The messages the resolver reads; every other frame is skipped on its
/// header.
const MSG_IDS: &[u32] = &[
    285, // GIMBAL_DEVICE_ATTITUDE_STATUS
    265, // MOUNT_ORIENTATION
    271, // CAMERA_FOV_STATUS
    251, // NAMED_VALUE_FLOAT
];

/// The roster of the config file, re-read when the file changes.
struct Roster {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
}

impl Roster {
    /// Load the roster into `resolver` when the file is not the one last read
    /// (`force` reads it whatever its state).
    async fn refresh(&mut self, resolver: &mut Resolver, force: bool) {
        let stamp = match tokio::fs::metadata(&self.path).await {
            Ok(m) => m.modified().ok().map(|t| (t, m.len())),
            Err(_) => None,
        };
        if !force && stamp == self.seen {
            return;
        }
        self.seen = stamp;
        let text = tokio::fs::read_to_string(&self.path)
            .await
            .unwrap_or_default();
        let cameras = camera_optics(&text);
        for c in cameras.iter().filter(|c| !c.calibrated()) {
            tracing::info!(
                camera = %c.id,
                fov_deg = ?c.fov_deg,
                mount_pitch_deg = ?c.mount_pitch_deg,
                "camera_not_calibrated: nothing is ranged on it"
            );
        }
        resolver.set_cameras(cameras);
    }
}

async fn send(server: &IpcBroadcast, poses: &CameraPoses) {
    let framed = poses
        .to_msgpack()
        .map_err(|e| e.to_string())
        .and_then(|b| encode_frame(&b, CAMERA_POSE_MAX_BYTES).map_err(|e| e.to_string()));
    match framed {
        Ok(bytes) => server.broadcast(bytes.into()).await,
        Err(error) => tracing::warn!(error, "camera_pose_encode_failed"),
    }
}

/// Hand every frame of `data` the resolver reads to it, received at `rx_ns`.
/// Returns whether one changed a pose.
fn feed(resolver: &mut Resolver, data: &[u8], rx_ns: u64) -> bool {
    let mut changed = false;
    for frame in Frames::new(data) {
        if !msg_id(frame).is_some_and(|id| MSG_IDS.contains(&id)) {
            continue;
        }
        if let Ok((header, msg)) = parse_any(frame) {
            changed |= resolver.on_message(rx_ns, header.component_id, &msg);
        }
    }
    changed
}

/// Serve the poses at `socket` until `cancel`, with the roster of the config
/// file at `config`.
async fn run(fc: Arc<FcConnection>, socket: PathBuf, config: PathBuf, cancel: Shutdown) {
    let server = match IpcBroadcast::bind(&socket, QUEUE_DEPTH, true, None).await {
        Ok((server, _no_inbound)) => server,
        Err(e) => {
            tracing::error!(path = %socket.display(), error = %e, "camera_pose_sock_bind_failed");
            return;
        }
    };
    let mut frames = fc.subscribe();
    let mut writes = fc.subscribe_client_writes();
    let mut resolver = Resolver::default();
    let mut roster = Roster {
        path: config,
        seen: None,
    };
    roster.refresh(&mut resolver, true).await;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks = 0u32;
    loop {
        let changed = tokio::select! {
            r = frames.recv() => match r {
                Ok(f) => feed(&mut resolver, &f.bytes, f.rx_ns),
                Err(RecvError::Lagged(_)) => false,
                Err(RecvError::Closed) => return,
            },
            r = writes.recv() => match r {
                Ok(data) => feed(&mut resolver, &data, mono_ns()),
                Err(RecvError::Lagged(_)) => false,
                Err(RecvError::Closed) => return,
            },
            _ = tick.tick() => {
                ticks = ticks.wrapping_add(1);
                if ticks.is_multiple_of(CONFIG_TICKS) {
                    roster.refresh(&mut resolver, false).await;
                }
                true
            }
            _ = cancel.wait() => return,
        };
        if changed {
            send(&server, &resolver.poses(mono_ns())).await;
        }
    }
}

/// Start publishing on `camera-pose.sock` in `dir`.
pub fn spawn(fc: &Arc<FcConnection>, dir: &Path, cancel: &Shutdown) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(
        fc.clone(),
        dir.join(ados_protocol::paths::CAMERA_POSE_SOCK),
        ados_protocol::paths::config_path(),
        cancel.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_edited_roster_reaches_the_poses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut roster = Roster {
            path: path.clone(),
            seen: None,
        };
        let mut r = Resolver::default();
        roster.refresh(&mut r, true).await;
        let poses = r.poses(1);
        assert_eq!(poses.cameras.len(), 1);
        assert!(!poses.cameras[0].calibrated, "no config: not calibrated");

        std::fs::write(
            &path,
            "cameras:\n  - { id: main, fov_deg: 80, mount_pitch_deg: -20 }\n",
        )
        .unwrap();
        roster.refresh(&mut r, false).await;
        let pose = &r.poses(2).cameras[0];
        assert!(pose.usable());
        assert_eq!(pose.pitch_deg, Some(-20.0));
    }
}
