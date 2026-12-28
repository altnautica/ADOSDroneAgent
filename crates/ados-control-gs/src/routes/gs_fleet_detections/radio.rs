//! The batches of the drones on the long-range radio, which the receive plane
//! puts back together and publishes on one local socket.

use std::path::Path;
use std::time::Duration;

use ados_protocol::detections_radio::SlotBatch;
use ados_protocol::local_socket::UnixStream;
use tokio::io::AsyncReadExt;

use super::{DetectionHub, Via};

const RECONNECT: Duration = Duration::from_secs(3);
/// The largest frame accepted.
const MAX_FRAME: usize = 1024 * 1024;

/// Hand on every radio batch until dropped. `name` says which drone is on a
/// slot. A station without a radio has no socket, and this keeps looking.
pub async fn forward(socket: &Path, hub: &DetectionHub, name: impl Fn(u8) -> Option<String>) {
    loop {
        if let Ok(mut stream) = UnixStream::connect(socket).await {
            while let Ok(frame) = read_frame(&mut stream).await {
                let batch = match SlotBatch::from_msgpack(&frame) {
                    Ok(batch) => batch,
                    Err(error) => {
                        tracing::debug!(%error, "fleet_detections_radio_batch_unreadable");
                        continue;
                    }
                };
                let Some(device_id) = name(batch.slot) else {
                    continue;
                };
                if let Ok(json) = serde_json::to_string(&batch.batch) {
                    hub.batch(&device_id, Via::Radio, &json);
                }
            }
            hub.close(Via::Radio, |_| true);
        }
        tokio::time::sleep(RECONNECT).await;
    }
}

/// One frame: a big-endian length, then that many bytes.
async fn read_frame(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let len = stream.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut frame = vec![0; len];
    stream.read_exact(&mut frame).await?;
    Ok(frame)
}
