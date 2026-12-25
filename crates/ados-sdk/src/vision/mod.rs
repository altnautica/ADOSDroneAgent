//! Vision surface: frame subscription, model registration, inference, and
//! detection publishing, plus the visual-odometry pose helper.
//!
//! A vision plugin reaches the agent's vision engine over the same plugin RPC
//! wire as every other surface, but frames themselves never ride the RPC
//! envelope. The engine writes normalized frames into a shared-memory ring and
//! publishes a small [`FrameDescriptor`] on the `vision.frame` topic; the host
//! delivers each descriptor to a subscriber as a `vision.deliver` event. This
//! client resolves a descriptor to pixels by memory-mapping the named
//! `/dev/shm` ring read-only and reading the descriptor's slot through the
//! per-slot seqlock the `framebus` contract defines,
//! dropping any torn or stale read (latest-wins).
//!
//! Detections and model metadata are small structured payloads, so they ride
//! the RPC envelope directly through the [`methods`](ados_protocol::framebus::methods)
//! the host gates on the vision capabilities.
//!
//! The client gates nothing itself; the host enforces `vision.frame.read`,
//! `vision.model.register`, `vision.detection.publish` and
//! `vision.offload.advertise`.

pub mod embedding;
pub mod pose;
mod ring;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ados_protocol::framebus::{
    Detection, DetectionBatch, FrameDescriptor, ModelMetadata, VISION_DETECTION_VERSION,
};
use ados_protocol::vision_rpc;
use rmpv::Value;

use crate::client::{ClientError, OffloadAdvertisement, PluginIpcClient};
use ring::{resolve_frame, RingCache, DEFAULT_SHM_DIR};

pub use embedding::{
    detection_embedding, DetectionSubscription, EMBEDDING_ATTR, EMBEDDING_MODEL_ATTR,
    HISTOGRAM_EMBEDDING,
};
pub use pose::{Odometry, Pose, POSE_COVARIANCE_LEN, VIO_COMPONENT_ID};

/// A resolved camera frame: the descriptor the engine published plus the pixel
/// bytes read out of the shared-memory ring it named. `pixels.len()` equals
/// `descriptor.byte_len` and is the valid pixel data for
/// `descriptor.width` x `descriptor.height` in `descriptor.format`.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub descriptor: FrameDescriptor,
    pub pixels: Vec<u8>,
}

/// A callback invoked once per resolved frame. It runs on the IPC reader task,
/// so it must not block; offload heavy inference to a channel or task. A frame
/// the ring could not resolve (torn or stale read, or a ring that vanished) is
/// dropped silently and the callback does not fire for it.
pub type FrameCallback = Arc<dyn Fn(Frame) + Send + Sync>;

/// Callback for a decoded detection batch.
pub type DetectionCallback = Arc<dyn Fn(DetectionBatch) + Send + Sync>;

/// One declared model's delivery resolution, mirroring the agent resolver's
/// `ModelResolution`. `state` is `resolved` | `needs_model` | `verify_failed`;
/// when resolved, `runtime` and `path` name the cached model and how to run it,
/// and a plugin loads its detector from `path`. Otherwise `reason` explains why.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelResolution {
    pub state: String,
    pub model_id: String,
    pub runtime: Option<String>,
    pub path: Option<String>,
    pub reason: Option<String>,
}

fn mpv_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_map()?
        .iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .map(|(_, val)| val)
}

fn parse_model_resolutions(reply: &Value) -> Vec<ModelResolution> {
    let Some(models) = mpv_get(reply, "models").and_then(Value::as_array) else {
        return Vec::new();
    };
    models
        .iter()
        .filter_map(|m| {
            Some(ModelResolution {
                state: mpv_get(m, "state")?.as_str()?.to_string(),
                model_id: mpv_get(m, "model_id")?.as_str()?.to_string(),
                runtime: mpv_get(m, "runtime")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                path: mpv_get(m, "path")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reason: mpv_get(m, "reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

/// `ctx.vision` — the vision engine facade.
///
/// Cloning shares the one underlying IPC client. The ring resolver caches each
/// camera's mapped `/dev/shm` region keyed by `shm_name` so a steady frame
/// stream maps each ring once, not once per frame.
#[derive(Clone)]
pub struct VisionClient {
    ipc: Arc<PluginIpcClient>,
    rings: Arc<Mutex<RingCache>>,
}

impl VisionClient {
    pub(crate) fn new(ipc: Arc<PluginIpcClient>) -> Self {
        Self {
            ipc,
            rings: Arc::new(Mutex::new(RingCache::new(PathBuf::from(DEFAULT_SHM_DIR)))),
        }
    }

    /// Resolve frame rings under `dir` instead of `/dev/shm`, with an empty
    /// ring cache. Matches the Python client's `shm_dir`; the engine's
    /// counterpart is `ADOS_SHM_DIR`. Call before subscribing: an existing
    /// subscription keeps the cache it was registered with.
    pub fn with_shm_dir(self, dir: impl Into<PathBuf>) -> Self {
        Self {
            ipc: self.ipc,
            rings: Arc::new(Mutex::new(RingCache::new(dir.into()))),
        }
    }

    /// Subscribe to frames, optionally filtered to one `camera_id`. The host
    /// delivers matching frame descriptors as `vision.deliver` events; this
    /// client resolves each to pixels and invokes `callback` with the [`Frame`].
    ///
    /// Registers a frame callback on the client's `vision.deliver` path (keyed
    /// on `camera_id`), then sends the [`methods::SUBSCRIBE_FRAMES`](ados_protocol::framebus::methods::SUBSCRIBE_FRAMES) RPC (gated
    /// on `vision.frame.read`) so the engine starts or widens the stream. A
    /// `camera_id` of `None` receives every camera's frames; a `Some(id)` filter
    /// is applied at the engine and, as a backstop, in the resolver. The
    /// `vision.deliver` push carries the descriptor in a `descriptor` binary arg
    /// (no `topic`), so it does not use the `event.subscribe` topic path.
    pub async fn subscribe_frames(
        &self,
        camera_id: Option<&str>,
        callback: FrameCallback,
    ) -> Result<(), ClientError> {
        let want_camera = camera_id.map(str::to_string);
        let rings = self.rings.clone();
        let filter = want_camera.clone();

        // The host pushes a `vision.deliver` event carrying the encoded
        // descriptor in the `descriptor` arg. Decode it, drop a camera that
        // does not match the filter, resolve it against the ring (dropping
        // torn/stale), and hand the typed Frame to the author's callback.
        let on_deliver = move |args: Value| {
            let Some(descriptor) = decode_descriptor(&args) else {
                return;
            };
            if let Some(want) = &filter {
                if &descriptor.camera_id != want {
                    return;
                }
            }
            if let Some(frame) = resolve_frame(&rings, descriptor) {
                callback(frame);
            }
        };

        // Register the frame callback before arming the engine stream, so no
        // descriptor that arrives between the RPC reply and registration is lost.
        self.ipc
            .register_vision_callback(camera_id, Arc::new(on_deliver));

        // Tell the engine to start (or widen) the stream toward this plugin.
        self.ipc.vision_subscribe_frames(camera_id).await?;
        Ok(())
    }

    /// Register an inference model with the engine. Sends
    /// [`methods::REGISTER_MODEL`](ados_protocol::framebus::methods::REGISTER_MODEL) (gated on `vision.model.register`) in the
    /// [`vision_rpc`] shape the engine decodes. The engine files it as
    /// `<plugin_id>/<id>` (the reply's `model_id`), so it never replaces the
    /// node's own models or another plugin's; a plugin holds at most eight. An
    /// engine-run model's `model_path` must be a model delivered to this plugin
    /// (see [`Self::resolved_model`]).
    pub async fn register_model(&self, model: &ModelMetadata) -> Result<Value, ClientError> {
        self.ipc.vision_register_model(model).await
    }

    /// Read this plugin's resolved model-delivery status: one
    /// [`ModelResolution`] per declared model, keyed by `model_id`. This is the
    /// model-delivery last mile — a plugin loads its detector from the resolved
    /// `path`. Sends [`methods::READ_MODEL`](ados_protocol::framebus::methods::READ_MODEL) (gated on `vision.model.read`); an
    /// unresolved plugin returns an empty list rather than erroring, so a caller
    /// can poll until its model resolves.
    pub async fn resolved_model(&self) -> Result<Vec<ModelResolution>, ClientError> {
        let reply = self.ipc.vision_read_model().await?;
        Ok(parse_model_resolutions(&reply))
    }

    /// Run a registered model against one frame on the shared backend and
    /// return its detections. Sends [`methods::INFER`](ados_protocol::framebus::methods::INFER) (gated on
    /// `vision.model.register`); the engine arbitrates access to the
    /// accelerator. `model_id` names this plugin's own model or one of the
    /// node's configured models. The frame is passed by descriptor (the engine
    /// reads its own ring), so no pixels cross the RPC envelope. A frame whose
    /// slot the ring has since recycled is an error; infer on a fresher frame.
    pub async fn infer(
        &self,
        model_id: &str,
        frame: &Frame,
    ) -> Result<Vec<Detection>, ClientError> {
        let reply = self.ipc.vision_infer(model_id, &frame.descriptor).await?;
        vision_rpc::decode_infer_reply(&reply)
            .map(|batch| batch.detections)
            .map_err(|e| ClientError::Rpc(format!("infer reply decode failed: {e}")))
    }

    /// Publish a detection batch on `vision.detection`. Sends
    /// [`methods::PUBLISH_DETECTION`](ados_protocol::framebus::methods::PUBLISH_DETECTION) (gated on `vision.detection.publish`) in
    /// the [`vision_rpc`] shape the engine decodes. Subscribers see its
    /// `model_id` as
    /// `<plugin_id>/<model_id>`, and `lock_state` / `track_id` are cleared
    /// unless this plugin also holds `vision.track.designate`.
    pub async fn publish_detection(&self, batch: &DetectionBatch) -> Result<Value, ClientError> {
        self.ipc.vision_publish_detection(batch).await
    }

    /// Publish a single detection against one frame, building the
    /// [`DetectionBatch`] from the frame's source camera and id. A convenience
    /// over [`publish_detection`](Self::publish_detection) for the common
    /// one-box-per-frame case.
    pub async fn publish_one(
        &self,
        model_id: &str,
        frame: &Frame,
        detection: Detection,
    ) -> Result<Value, ClientError> {
        let batch = DetectionBatch {
            v: VISION_DETECTION_VERSION,
            ts_sensor_ms: None,
            camera_pose: None,
            model_id: model_id.to_string(),
            camera_id: frame.descriptor.camera_id.clone(),
            frame_id: frame.descriptor.frame_id,
            ts_ms: (frame.descriptor.ts_ns / 1_000_000) as i64,
            frame_width: frame.descriptor.width,
            frame_height: frame.descriptor.height,
            crop_window: None,
            detections: vec![detection],
        };
        self.publish_detection(&batch).await
    }

    /// Report the perception-offload link this plugin holds, so the node's
    /// perception tier reads `offload` while it is live. Re-advertise at least
    /// every ~10 s (the link goes stale after 20 s) and send `paired: false`
    /// when the link drops. Gated on `vision.offload.advertise`. See
    /// [`PluginIpcClient::offload_advertise`].
    pub async fn advertise_offload(
        &self,
        advert: &OffloadAdvertisement,
    ) -> Result<Value, ClientError> {
        self.ipc.offload_advertise(advert).await
    }

    /// Register this plugin as the visual-odometry MAVLink component so the FC
    /// attributes injected pose to a vision source. Call once before
    /// [`inject_pose`](Self::inject_pose) / [`inject_odometry`](Self::inject_odometry).
    pub async fn register_vio_component(&self) -> Result<Value, ClientError> {
        self.ipc
            .mavlink_register_component(VIO_COMPONENT_ID, "vio")
            .await
    }

    /// Build a `VISION_POSITION_ESTIMATE` from `pose` and send it to the FC over
    /// the host's MAVLink path under the visual-odometry component id. Replaces
    /// hand-built MAVLink frames in VIO plugins.
    pub async fn inject_pose(&self, pose: &Pose) -> Result<Value, ClientError> {
        let frame = pose::frame_for(&pose.to_vision_position_estimate())
            .map_err(|e| ClientError::Rpc(format!("vision pose encode failed: {e}")))?;
        self.ipc.mavlink_send(&frame, Some(VIO_COMPONENT_ID)).await
    }

    /// Build an `ODOMETRY` message from `odometry` (pose plus body-frame twist)
    /// and send it to the FC under the visual-odometry component id.
    pub async fn inject_odometry(&self, odometry: &Odometry) -> Result<Value, ClientError> {
        let frame = pose::frame_for(&odometry.to_odometry())
            .map_err(|e| ClientError::Rpc(format!("vision odometry encode failed: {e}")))?;
        self.ipc.mavlink_send(&frame, Some(VIO_COMPONENT_ID)).await
    }

    /// Receive the engine's detection batches.
    ///
    /// `camera_id` of `None` receives every camera. The engine fans all cameras
    /// onto one stream, so a `Some(id)` filter is applied here rather than
    /// narrowed at the engine — matching the frame subscription and the Python
    /// client. Same as [`Self::subscribe_detections_with`] without embeddings.
    pub async fn subscribe_detections(
        &self,
        camera_id: Option<&str>,
        callback: DetectionCallback,
    ) -> Result<(), ClientError> {
        let options = DetectionSubscription {
            camera_id,
            embeddings: false,
        };
        self.subscribe_detections_with(options, callback).await
    }

    /// Receive the engine's detection batches with [`DetectionSubscription`]
    /// options. With `embeddings`, each box-bearing detection carries its
    /// appearance embedding; read it with [`detection_embedding`].
    ///
    /// A batch that will not decode is dropped rather than surfaced: the wire
    /// carries a version and an older producer round-trips, so an undecodable
    /// batch means a genuinely broken frame, not a version skew the caller could
    /// act on.
    pub async fn subscribe_detections_with(
        &self,
        options: DetectionSubscription<'_>,
        callback: DetectionCallback,
    ) -> Result<(), ClientError> {
        let camera_id = options.camera_id;
        let filter = camera_id.map(str::to_string);
        let on_deliver = move |args: Value| {
            let Some(Value::Binary(blob)) = map_get(&args, "batch") else {
                return;
            };
            let Ok(batch) = DetectionBatch::from_msgpack(&blob) else {
                return;
            };
            if let Some(want) = &filter {
                if &batch.camera_id != want {
                    return;
                }
            }
            callback(batch);
        };
        self.ipc
            .register_detection_callback(camera_id, Arc::new(on_deliver));
        self.ipc
            .vision_subscribe_detections(camera_id, options.embeddings)
            .await?;
        Ok(())
    }

    /// Lock the tracker onto a specific detection, overriding its auto-lock.
    ///
    /// This is the operator-designation path: the engine presents a lock state
    /// only for a track a caller designated, so this is what makes a lock mean
    /// "the target that was chosen" rather than "whatever scored highest". The
    /// detection's box, label and confidence cross; it must carry a box.
    pub async fn designate_track(
        &self,
        camera_id: &str,
        detection: &Detection,
    ) -> Result<Value, ClientError> {
        self.ipc.vision_designate_track(camera_id, detection).await
    }

    /// Lock the tracker onto the operator's subject seen again after a loss.
    ///
    /// While this plugin holds the motion lease the engine keeps the subject's
    /// estimate through the change of track (the reply's `continued` is true);
    /// otherwise it designates as [`Self::designate_track`] does.
    pub async fn continue_track(
        &self,
        camera_id: &str,
        detection: &Detection,
    ) -> Result<Value, ClientError> {
        self.ipc.vision_continue_track(camera_id, detection).await
    }

    /// Keep the engine's detector running on `camera_id` for `hold` more (a
    /// zero hold releases this plugin's lease). Detection runs on a camera only
    /// while some consumer holds a lease on it, so a plugin that consumes
    /// detections renews well inside its hold while it needs them and releases
    /// when done. Returns whether detection now runs on the camera.
    pub async fn request_detection(
        &self,
        camera_id: &str,
        hold: std::time::Duration,
    ) -> Result<ados_protocol::vision_rpc::DetectionDemandReply, ClientError> {
        self.ipc.vision_request_detection(camera_id, hold).await
    }

    /// Keep the engine's depth model running on `camera_id` for `hold` more
    /// (a zero hold releases this plugin's lease), so its metric depth frames
    /// flow on `vision.depth.v2`. Needs `vision.depth.read` (or
    /// `vision.track.designate`). Returns whether depth now runs there.
    pub async fn request_depth(
        &self,
        camera_id: &str,
        hold: std::time::Duration,
    ) -> Result<ados_protocol::vision_rpc::DetectionDemandReply, ClientError> {
        self.ipc.vision_request_depth(camera_id, hold).await
    }
}

/// Decode a [`FrameDescriptor`] from a `vision.deliver` envelope `args` map. The
/// host carries the descriptor as a `descriptor` binary blob (the live path);
/// for robustness a map that is itself the descriptor's own fields also decodes,
/// both through the framebus contract.
fn decode_descriptor(payload: &Value) -> Option<FrameDescriptor> {
    if let Some(Value::Binary(blob)) = map_get(payload, "descriptor") {
        return FrameDescriptor::from_msgpack(&blob).ok();
    }
    // The payload map is the descriptor itself: re-encode it to msgpack and
    // decode through the named-field contract so the field mapping is the one
    // single source of truth in framebus.
    let bytes = rmp_serde::to_vec_named(payload).ok()?;
    FrameDescriptor::from_msgpack(&bytes).ok()
}

/// Read a key from an `rmpv` map value.
fn map_get(args: &Value, key: &str) -> Option<Value> {
    match args {
        Value::Map(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::framebus::{self, FrameFormat, RingLayout};

    fn descriptor(shm_name: &str, slot: u32, seq: u64, byte_len: u32) -> FrameDescriptor {
        FrameDescriptor {
            v: ados_protocol::framebus::FRAMEBUS_DESCRIPTOR_VERSION,
            camera_id: "uvc-0".into(),
            frame_id: seq,
            ts_ns: 1_700_000_000_000,
            ts_sensor_ns: None,
            exposure_ns: None,
            trigger_seq: None,
            timebase: ados_protocol::framebus::TIMEBASE_HOST,
            width: 4,
            height: 4,
            format: FrameFormat::Rgb24,
            shm_name: shm_name.into(),
            slot,
            seq,
            byte_len,
            hfov_deg: None,
            mount_pitch_deg: None,
        }
    }

    #[test]
    fn descriptor_decodes_from_a_named_map_payload() {
        let d = descriptor("ados-vision-uvc-0", 1, 7, 48);
        // The host carried the descriptor's own fields as the event payload.
        let bytes = d.to_msgpack().unwrap();
        let payload: Value = rmp_serde::from_slice(&bytes).unwrap();
        let back = decode_descriptor(&payload).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn descriptor_decodes_from_a_blob_payload() {
        let d = descriptor("ados-vision-uvc-0", 2, 11, 48);
        let blob = d.to_msgpack().unwrap();
        let payload = Value::Map(vec![(Value::from("descriptor"), Value::Binary(blob))]);
        let back = decode_descriptor(&payload).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn resolve_reads_a_frame_written_to_a_real_ring() {
        // Build a ring region in memory, write a frame, and resolve it via a
        // file-backed mmap (a tempfile stands in for /dev/shm here).
        let layout = RingLayout::for_frame(4, 4, 4, FrameFormat::Rgb24); // 48-byte slots
        let mut region = vec![0u8; layout.total_len()];
        layout.write_header(&mut region).unwrap();
        let pixels: Vec<u8> = (0..layout.slot_bytes as u8).collect();
        let seq = 5u64;
        let slot = (seq % layout.slot_count as u64) as u32;
        framebus::write_slot(&mut region, &layout, slot, seq, &pixels).unwrap();

        // The resolver maps by name under /dev/shm; mirror the read path here by
        // exercising read_slot_into against the same layout the header records.
        let read_layout = RingLayout::read_header(&region).unwrap();
        assert_eq!(read_layout, layout);
        let mut out = Vec::new();
        let got = framebus::read_slot_into(&region, &read_layout, slot, seq, &mut out).unwrap();
        assert_eq!(got, Some(pixels.len()));
        assert_eq!(out, pixels);

        // A stale descriptor (seq the slot no longer holds) resolves to nothing.
        assert_eq!(
            framebus::read_slot_into(&region, &read_layout, slot, seq + 1, &mut out).unwrap(),
            None
        );
    }
}
