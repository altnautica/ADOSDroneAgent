//! The boxes of radio-only drones, handed to the control plane.
//!
//! The per-slot aux consumers deliver every detections datagram here. One
//! decoder per slot rebuilds the batches a drone would serve itself, and
//! `fleet-detections.sock` broadcasts each as one length-prefixed
//! [`SlotBatch`]. The control plane joins them with the batches it reads over
//! Wi-Fi.
//!
//! Nothing is replayed to a new client: a batch carries the drone's clock, so
//! its age cannot be told here and an old one would look current. A client that
//! stops reading is disconnected.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ados_protocol::detections_radio::{RadioDecoder, RadioDetectionsError, SlotBatch};
use ados_protocol::frame::encode_frame;
use ados_protocol::ipc::supervise::bind_until;
use ados_protocol::ipc::IpcBroadcast;
use ados_protocol::shutdown::Shutdown;
use ados_protocol::state::STATE_V2_MAX_FRAME;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::aux_consumer::DetectionsSink;

/// Batches held between the decoders and the socket: two rounds of a full
/// fleet. Past it the oldest are dropped.
const PENDING: usize = 2 * crate::FLEET_MAX_SLOTS as usize;

/// Per-client outbound queue: about half a second of a full fleet at 5 Hz.
const CLIENT_QUEUE: usize = 64;

/// The decoders, one per slot, feeding the socket.
pub struct FleetDetections {
    decoders: Mutex<HashMap<u8, RadioDecoder>>,
    batches: broadcast::Sender<SlotBatch>,
}

impl FleetDetections {
    fn new() -> Self {
        Self {
            decoders: Mutex::default(),
            batches: broadcast::channel(PENDING).0,
        }
    }
}

impl DetectionsSink for FleetDetections {
    fn deliver(&self, slot: u8, payload: &[u8]) -> Result<(), RadioDetectionsError> {
        let batch = self
            .decoders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(slot)
            .or_default()
            .accept(payload)?;
        if let Some(batch) = batch {
            // Refused only while the socket is not bound, when nobody reads.
            let _ = self.batches.send(SlotBatch { slot, batch });
        }
        Ok(())
    }
}

/// The sink, with its socket served until `shutdown`.
pub fn start(shutdown: Shutdown) -> Arc<FleetDetections> {
    start_at(ados_protocol::paths::fleet_detections_sock(), shutdown).0
}

fn start_at(
    path: PathBuf,
    shutdown: Shutdown,
) -> (Arc<FleetDetections>, tokio::task::JoinHandle<()>) {
    let sink = Arc::new(FleetDetections::new());
    let batches = sink.batches.subscribe();
    let task = tokio::spawn(async move { serve(batches, &path, shutdown).await });
    (sink, task)
}

async fn serve(mut batches: broadcast::Receiver<SlotBatch>, path: &Path, shutdown: Shutdown) {
    let bound = bind_until(
        &shutdown,
        || IpcBroadcast::bind(path, CLIENT_QUEUE, false, None),
        |e| tracing::warn!(path = %path.display(), error = %e, "fleet_detections_bind_failed"),
    )
    .await;
    let Some((server, _)) = bound else {
        return;
    };
    tracing::info!(path = %path.display(), "fleet_detections_listening");
    loop {
        let batch = tokio::select! {
            received = batches.recv() => match received {
                Ok(batch) => batch,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            },
            _ = shutdown.wait() => return,
        };
        if server.client_count().await == 0 {
            continue;
        }
        let frame = batch
            .to_msgpack()
            .map_err(|e| e.to_string())
            .and_then(|body| encode_frame(&body, STATE_V2_MAX_FRAME).map_err(|e| e.to_string()));
        match frame {
            Ok(frame) => server.broadcast(frame.into()).await,
            Err(error) => tracing::warn!(slot = batch.slot, %error, "fleet_detections_encode"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use ados_protocol::detections_radio::RadioEncoder;
    use ados_protocol::framebus::{
        BoundingBox, Detection, DetectionBatch, VISION_DETECTION_VERSION,
    };
    use ados_protocol::ipc::{connect_with_retry, read_length_prefixed};

    fn batch(label: &str) -> DetectionBatch {
        DetectionBatch {
            v: VISION_DETECTION_VERSION,
            model_id: "det".into(),
            camera_id: "main".into(),
            frame_id: 1,
            ts_ms: 5_000,
            ts_sensor_ms: None,
            camera_pose: None,
            frame_width: 1280,
            frame_height: 720,
            crop_window: None,
            detections: vec![Detection {
                bbox: Some(BoundingBox {
                    x: 0.0,
                    y: 0.0,
                    width: 1280.0,
                    height: 720.0,
                }),
                class_label: label.into(),
                confidence: 1.0,
                track_id: Some(4),
                assoc_confidence: None,
                lock_state: None,
                attributes: None,
                mask: None,
                keypoints: None,
                depth: None,
                world_pos: None,
                track_state: None,
                appearance_id: None,
            }],
        }
    }

    #[tokio::test]
    async fn each_slot_keeps_its_own_names_and_reaches_the_socket_as_a_whole_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ados_protocol::paths::FLEET_DETECTIONS_SOCK);
        let shutdown = Shutdown::new();
        let (sink, task) = start_at(path.clone(), shutdown.clone());

        // Sent before anyone is connected: never replayed.
        let mut stray = RadioEncoder::new(1);
        sink.deliver(9, &stray.encode(&batch("old")).unwrap())
            .unwrap();

        let mut client = connect_with_retry(&path, 50, Duration::from_millis(20))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Both drones hand out class index 0, for different things.
        for (slot, label) in [(1, "person"), (2, "car")] {
            let mut drone = RadioEncoder::new(u16::from(slot));
            let boxes = drone.encode(&batch(label)).unwrap();
            for table in drone.tables() {
                sink.deliver(slot, &table).unwrap();
            }
            sink.deliver(slot, &boxes).unwrap();
        }
        for (slot, label) in [(1, "person"), (2, "car")] {
            let read = read_length_prefixed(&mut client, STATE_V2_MAX_FRAME, true);
            let body = tokio::time::timeout(Duration::from_secs(2), read)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let got = SlotBatch::from_msgpack(&body).unwrap();
            assert_eq!(got.slot, slot);
            assert_eq!(got.batch, batch(label));
        }

        assert!(sink.deliver(1, b"junk").is_err());
        shutdown.trigger();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
}
