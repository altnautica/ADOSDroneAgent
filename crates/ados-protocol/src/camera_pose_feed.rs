//! Following `camera-pose.sock` from a reader's side.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::{CameraPose, CameraPoses, PoseHistory, CAMERA_POSE_MAX_BYTES};
use crate::ipc::read_length_prefixed;
use crate::local_socket::UnixStream;
use crate::shutdown::Shutdown;

/// Pause between reconnect attempts.
const RETRY: Duration = Duration::from_secs(1);

/// The camera poses off the router's socket, shared by the task that reads
/// them and everything that asks for one.
#[derive(Debug, Default)]
pub struct PoseFeed {
    history: Mutex<PoseHistory>,
}

impl PoseFeed {
    fn history(&self) -> MutexGuard<'_, PoseHistory> {
        self.history.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take one record.
    pub fn push_all(&self, poses: CameraPoses) {
        self.history().push_all(poses);
    }

    /// `camera_id`'s pose at `at_ns` ([`PoseHistory::at`]).
    pub fn at(&self, camera_id: &str, at_ns: u64) -> Option<CameraPose> {
        self.history().at(camera_id, at_ns)
    }

    async fn session(&self, path: &Path) -> io::Result<()> {
        let mut stream = UnixStream::connect(path).await?;
        tracing::info!(path = %path.display(), "camera_pose_feed_connected");
        while let Some(body) =
            read_length_prefixed(&mut stream, CAMERA_POSE_MAX_BYTES, false).await?
        {
            match CameraPoses::from_msgpack(&body) {
                Ok(poses) => self.push_all(poses),
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e)),
            }
        }
        Ok(())
    }

    /// Keep the poses current from the socket at `path` until `cancel`,
    /// reconnecting quietly while the router is absent.
    pub async fn run(self: Arc<Self>, path: PathBuf, cancel: Shutdown) {
        loop {
            tokio::select! {
                r = self.session(&path) => {
                    if let Err(e) = r {
                        tracing::debug!(error = %e, path = %path.display(), "camera_pose_feed_unavailable");
                    }
                }
                _ = cancel.wait() => return,
            }
            tokio::select! {
                _ = tokio::time::sleep(RETRY) => {}
                _ = cancel.wait() => return,
            }
        }
    }
}
