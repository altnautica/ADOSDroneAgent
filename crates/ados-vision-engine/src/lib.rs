//! `ados-vision`: the agent-side vision engine host.
//!
//! The engine owns the camera-frame fast path that plugins are too small and
//! too sandboxed to own. For every engine-owned camera it captures (or taps)
//! frames, normalizes them to a downscaled [`ados_protocol::framebus::FrameFormat`],
//! and publishes them into a per-camera shared-memory ring; consumers map the
//! same ring and read the slot a small descriptor names. It also keeps the
//! registry of inference models, serializes inference on the shared accelerator
//! behind a lease arbiter, and fans detections back out.
//!
//! Plugins never touch the engine directly. They speak the plugin RPC envelope
//! to the host, the host gates each call on a vision capability and proxies it
//! to this engine over `/run/ados/vision.sock` — the same 4-byte big-endian
//! length-prefixed msgpack framing the MAVLink socket uses.
//!
//! Modules:
//! - [`ring`] — the single-writer frame ring writer over a `/dev/shm` mapping
//!   (with an in-memory fallback so it builds and tests off Linux).
//! - [`source`] — the frame sources: a tap reader off the video pipeline, a
//!   V4L2 capture owner and an RTSP capture owner, behind one [`source::FrameSource`] trait.
//! - [`sei`] / [`trigger`] — the simulator frame identity in a stream's SEI and
//!   the sensor-bus trigger records joined to captured frames.
//! - [`backend`] — the inference backends: a mock, an opt-in ONNX Runtime one,
//!   and an IPC client to the accelerator sidecar.
//! - [`engine`] — the per-camera rings + sources, the model registry, the
//!   accelerator lease arbiter, and the detection publisher.
//! - [`visionsock`] — the `/run/ados/vision.sock` request/response server.
//! - [`detection_bus`] — the `/run/ados/vision-detections.sock` broadcast that
//!   re-publishes every detection batch as length-prefixed msgpack so the API
//!   process can forward it to the browser over a WebSocket.
//! - [`frame_bus`] — the `/run/ados/vision-frames.sock` broadcast that
//!   re-publishes every frame descriptor as length-prefixed msgpack so an on-box
//!   service (the world-model capture service) can subscribe and read the ring.
//! - [`config`] — the `vision:` block of the agent config.
//! - [`camera_control`] — routes a camera's exposure and gain requests to the
//!   capture thread that owns its device.
//! - [`work_status`] — the frames-consumed and live-input counters, published
//!   to the `vision-status.json` sidecar the supervisor judges the engine on.
//! - [`depth`] — the depth layer: a monocular depth model's output pooled to
//!   the per-camera grid, scaled with the ranging hits, and searched for
//!   landing zones; [`depth_bus`] re-publishes it on `vision-depth.sock`.
//! - [`sim_pacing`] — vision on the simulator's clock: the frame clock, the
//!   modelled-latency release of results, and each camera's lockstep lane.
//! - [`subject_bus`] — the `vision-subject.sock` broadcast of the designated
//!   subject's world state (`vision.subject.v1`).
//! - [`yuv`] — BT.601 range and colour conversions of 4:2:0 frames.
//! - [`export_feed`] — what the engine reads off the plugin event export:
//!   the planar scan for the depth fit and the follow beacon for the subject.

pub mod backend;
pub mod camera_control;
pub mod cameras;
pub mod config;
pub mod daemon_support;
pub mod depth;
pub mod depth_bus;
pub mod detection_bus;
pub mod engine;
pub mod export_feed;
pub mod frame_bus;
pub mod perception_scheduler;
pub mod ring;
pub mod sei;
pub mod sim_pacing;
pub mod source;
#[cfg(unix)]
pub mod subject_bus;
pub mod trigger;
#[cfg(unix)]
pub mod visionsock;
mod work_rate;
pub mod work_status;
pub mod yuv;
