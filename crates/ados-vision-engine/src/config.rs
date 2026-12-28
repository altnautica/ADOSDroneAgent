//! Vision engine configuration, read from the `vision:` block of
//! `/etc/ados/config.yaml`, plus the cameras the engine owns (the top-level
//! `cameras[]` entries marked `capture: true`), the video pipeline's frame tap
//! (`video.vision`) and the simulation flag. Every field is `#[serde(default)]`
//! so a partial or malformed config never blocks startup — a missing `vision:`
//! block yields a disabled engine, which is the safe default on a rig that
//! does not run vision.

use ados_config::cameras::{camera_entries, CaptureCamera, InvalidCamera};
use serde::Deserialize;

use crate::engine::{DetectionDemandMode, DetectionPolicy};

mod models;
mod sockets;
mod subject;
use models::default_threads;
pub use models::{
    DepthConfig, DepthPlan, DetectorConfig, ReidConfig, DEFAULT_DEPTH_FILE_STEM,
    DEFAULT_DEPTH_MODEL_ID, DEPTH_RATE_ACCEL_HZ, DEPTH_RATE_CPU_HZ,
};
pub use subject::SubjectSettings;

fn default_socket_dir() -> String {
    ados_protocol::paths::run_dir()
        .to_string_lossy()
        .into_owned()
}
fn default_downscale_width() -> u32 {
    640
}
fn default_downscale_height() -> u32 {
    480
}
fn default_backend() -> String {
    "auto".to_string()
}
fn default_slot_count() -> u32 {
    4
}
/// Default per-camera ring budget in megabytes, matching
/// [`crate::ring::DEFAULT_RING_BUDGET_BYTES`]. `/dev/shm` is tmpfs, so this is
/// resident RAM taken from the same pool the encoder and the model use.
fn default_shm_budget_mb() -> u32 {
    (crate::ring::DEFAULT_RING_BUDGET_BYTES / (1024 * 1024)) as u32
}

fn default_designate_hold_s() -> f32 {
    30.0
}

fn default_max_box_area_frac() -> f32 {
    0.5
}

fn default_confidence_threshold() -> f32 {
    crate::engine::DEFAULT_CONFIDENCE_THRESHOLD
}

fn default_whole_frame_conf() -> f32 {
    crate::engine::DEFAULT_WHOLE_FRAME_CONF
}

/// A confidence threshold as the engine applies it: within the detector's
/// decode floor and 1, the shipped `default` when not a number.
fn confidence(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(crate::backend::DETECTION_DECODE_FLOOR, 1.0)
    } else {
        default
    }
}

fn default_models_dir() -> String {
    "/opt/ados/models/vision".to_string()
}

/// The `vision:` config block.
#[derive(Debug, Clone, Deserialize)]
pub struct VisionConfig {
    /// Master enable. The engine exits cleanly when false.
    #[serde(default)]
    pub enabled: bool,
    /// Agent profile, resolved from `agent.profile`. The engine exits early on
    /// a ground-station profile (no air-side cameras).
    #[serde(default)]
    pub profile: Option<String>,
    /// Directory the engine binds `vision.sock` in and resolves default tap /
    /// sidecar socket paths under.
    #[serde(default = "default_socket_dir")]
    pub socket_dir: String,
    /// The cameras this engine owns: the enabled `capture: true` entries it can
    /// take of the top-level `cameras[]` list, trigger channels resolved.
    #[serde(skip)]
    pub cameras: Vec<CaptureCamera>,
    /// Ids of the valid `cameras[]` entries the engine does not own (not
    /// `capture: true`, or disabled): plugins may not change their controls.
    #[serde(skip)]
    pub other_camera_ids: Vec<String>,
    /// The primary camera (the `cameras[]` entry with role `primary`, else the
    /// first) is one this engine owns: the video pipeline encodes it from the
    /// frame bus, so its tap carries this engine's own frames back.
    #[serde(skip)]
    pub primary_captured: bool,
    /// The video pipeline's raw frame tap of the primary stream
    /// (`video.vision.sink`) when `video.vision.enabled`; the engine reads it
    /// as camera `main`.
    #[serde(skip)]
    pub tap_sink: Option<String>,
    /// `simulation.*` and `vision.sim_latency_ms`: frames carry simulator
    /// time, which the engine reports to the clock and paces results on.
    #[serde(skip)]
    pub sim: crate::sim_pacing::SimSetup,
    /// `cameras[]` entries that do not validate: skipped by every consumer,
    /// reported in the status sidecar's `source_errors`.
    #[serde(skip)]
    pub invalid_cameras: Vec<InvalidCamera>,
    /// Width frames are downscaled to before publishing.
    #[serde(default = "default_downscale_width")]
    pub downscale_width: u32,
    /// Height frames are downscaled to before publishing.
    #[serde(default = "default_downscale_height")]
    pub downscale_height: u32,
    /// Slots per camera ring (latest-wins recycling depth).
    #[serde(default = "default_slot_count")]
    pub slot_count: u32,
    /// Ceiling, in megabytes, on ONE camera ring's `/dev/shm` footprint. The
    /// depth above is reduced to fit it, because the slot size is the camera's
    /// frame size and is not known until a frame arrives.
    #[serde(default = "default_shm_budget_mb")]
    pub shm_budget_mb: u32,
    /// Backend preference: "auto" (pick by SoC) | "mock" | "onnx" | "onnx-cuda" | "rknn" | "hailo".
    #[serde(default = "default_backend")]
    pub backend: String,
    /// Bench aid for the mock backend: emit one synthetic `person` detection
    /// that orbits the frame centre, so detection consumers can be exercised
    /// without a real model. The backend still reports itself as not
    /// inference-capable. Default off.
    #[serde(default)]
    pub mock_target: bool,
    /// Track every detection between inference and publish, so it carries a
    /// stable `track_id`, and hold the designated subject's lock. Default: on
    /// when a detector is configured. Off, the engine publishes raw detections
    /// and refuses a designation.
    #[serde(default)]
    pub tracker_enabled: bool,
    /// Build the tracker with appearance association so identity survives a
    /// crossing. Requires `tracker_enabled`; uses the `reid` model when it is
    /// loaded, else the colour histogram. Default off: motion-only.
    #[serde(default)]
    pub reid_enabled: bool,
    /// The re-id model id the appearance model loads in the sidecar (when
    /// `reid_enabled`). Resolved through the model registry like any other model.
    #[serde(default)]
    pub reid_model_id: Option<String>,
    /// The camera id an operator-driven designate/follow flow targets by default
    /// (the click-to-follow camera). `None` ⇒ no default; the caller names the
    /// camera per request.
    #[serde(default)]
    pub designate_camera: Option<String>,
    /// A detector the engine auto-loads and runs on the cameras detection is
    /// wanted on, to produce the detection stream. Absent ⇒ no engine-driven
    /// detections.
    #[serde(default)]
    pub detector: Option<DetectorConfig>,
    /// The appearance (re-id) model the engine loads whenever it is set. Absent
    /// ⇒ embeddings come from the colour histogram descriptor.
    #[serde(default)]
    pub reid: Option<ReidConfig>,
    /// When the detector runs: `on_demand` (default) only on a camera some
    /// consumer holds a lease on; `always` on every captured camera.
    #[serde(default)]
    pub detection_demand: DetectionDemandMode,
    /// Seconds of detection an operator designation holds on its camera.
    #[serde(default = "default_designate_hold_s")]
    pub designate_hold_s: f32,
    /// ffmpeg threads each RTSP decoder runs on. Default 1.
    #[serde(default = "default_threads")]
    pub decode_threads: u32,
    /// Detections whose box covers more than this fraction of the frame are
    /// dropped before tracking (a person that close is under a metre from the
    /// lens, never a follow target). Default 0.5; `1` keeps every box.
    #[serde(default = "default_max_box_area_frac")]
    pub max_box_area_frac: f32,
    /// The least confidence a detection keeps on the crop pass around a
    /// designated subject and on a plugin's own inference. Default 0.25.
    #[serde(default = "default_confidence_threshold")]
    pub confidence_threshold: f32,
    /// The least confidence a detection keeps on a whole-frame pass. Default
    /// 0.45: the letterboxed whole frame finds a person at 0.25 too, with ten
    /// times the false boxes of the crop's scenery-free window.
    #[serde(default = "default_whole_frame_conf")]
    pub whole_frame_conf: f32,
    /// The depth model behind the depth and surfaces layers.
    #[serde(default)]
    pub depth: DepthConfig,
    /// The designated subject's world estimate.
    #[serde(default)]
    pub subject: SubjectSettings,
    /// Where installed models live (the registry downloads here).
    #[serde(default = "default_models_dir")]
    pub models_dir: String,
    /// Each camera's mount and field of view, from `cameras[]`.
    #[serde(skip)]
    pub camera_mounts: std::collections::HashMap<String, crate::depth::geometry::CameraMount>,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            profile: None,
            socket_dir: default_socket_dir(),
            cameras: Vec::new(),
            other_camera_ids: Vec::new(),
            primary_captured: false,
            tap_sink: None,
            sim: crate::sim_pacing::SimSetup::default(),
            invalid_cameras: Vec::new(),
            downscale_width: default_downscale_width(),
            downscale_height: default_downscale_height(),
            slot_count: default_slot_count(),
            shm_budget_mb: default_shm_budget_mb(),
            backend: default_backend(),
            mock_target: false,
            tracker_enabled: false,
            reid_enabled: false,
            reid_model_id: None,
            designate_camera: None,
            detector: None,
            reid: None,
            detection_demand: DetectionDemandMode::default(),
            designate_hold_s: default_designate_hold_s(),
            decode_threads: default_threads(),
            max_box_area_frac: default_max_box_area_frac(),
            confidence_threshold: default_confidence_threshold(),
            whole_frame_conf: default_whole_frame_conf(),
            depth: DepthConfig::default(),
            subject: SubjectSettings::default(),
            models_dir: default_models_dir(),
            camera_mounts: std::collections::HashMap::new(),
        }
    }
}

impl VisionConfig {
    /// Load from `/etc/ados/config.yaml`. Returns defaults (disabled) when the
    /// file is missing or unparseable so startup never blocks on config.
    pub fn load_from(path: &std::path::Path) -> Self {
        #[derive(Debug, Default, Deserialize)]
        struct RawConfig {
            #[serde(default)]
            agent: AgentSection,
            #[serde(default)]
            vision: Option<VisionSection>,
            #[serde(default)]
            video: VideoSection,
        }
        #[derive(Debug, Default, Deserialize)]
        struct VideoSection {
            #[serde(default)]
            vision: TapSection,
        }
        #[derive(Debug, Default, Deserialize)]
        struct TapSection {
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            sink: Option<String>,
        }
        #[derive(Debug, Default, Deserialize)]
        struct AgentSection {
            #[serde(default)]
            profile: Option<String>,
        }
        #[derive(Debug, Deserialize)]
        struct VisionSection {
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            profile: Option<String>,
            #[serde(default = "default_socket_dir")]
            socket_dir: String,
            #[serde(default = "default_downscale_width")]
            downscale_width: u32,
            #[serde(default = "default_downscale_height")]
            downscale_height: u32,
            #[serde(default = "default_slot_count")]
            slot_count: u32,
            #[serde(default = "default_shm_budget_mb")]
            shm_budget_mb: u32,
            #[serde(default = "default_backend")]
            backend: String,
            #[serde(default)]
            mock_target: bool,
            #[serde(default)]
            tracker_enabled: Option<bool>,
            #[serde(default)]
            reid_enabled: bool,
            #[serde(default)]
            reid_model_id: Option<String>,
            #[serde(default)]
            designate_camera: Option<String>,
            #[serde(default)]
            detector: Option<DetectorConfig>,
            #[serde(default)]
            reid: Option<ReidConfig>,
            #[serde(default)]
            detection_demand: DetectionDemandMode,
            #[serde(default = "default_designate_hold_s")]
            designate_hold_s: f32,
            #[serde(default = "default_threads")]
            decode_threads: u32,
            #[serde(default = "default_max_box_area_frac")]
            max_box_area_frac: f32,
            #[serde(default = "default_confidence_threshold")]
            confidence_threshold: f32,
            #[serde(default = "default_whole_frame_conf")]
            whole_frame_conf: f32,
            #[serde(default)]
            depth: DepthConfig,
            #[serde(default)]
            subject: SubjectSettings,
            #[serde(default = "default_models_dir")]
            models_dir: String,
        }

        let Ok(text) = std::fs::read_to_string(path) else {
            return VisionConfig::default();
        };
        let raw: RawConfig = ados_config::yaml_or_default(&text, "vision");
        let entries = camera_entries(&text);
        let primary_captured = entries
            .primary()
            .is_some_and(CaptureCamera::engine_captures);
        // The video service captures a camera this engine cannot take, so it is
        // logged here and is no source error: its picture is not lost.
        for (_, _, c) in entries.valid.iter().filter(|(_, _, c)| c.capture) {
            if let Some(why) = c.capture_refusal() {
                tracing::warn!(camera = %c.id, reason = %why, "camera left to the video service");
            }
        }
        let (cameras, others): (Vec<CaptureCamera>, Vec<CaptureCamera>) = entries
            .valid
            .into_iter()
            .map(|(_, _, c)| c)
            .partition(CaptureCamera::engine_captures);
        let other_camera_ids: Vec<String> = others.into_iter().map(|c| c.id).collect();
        let invalid_cameras = entries.invalid;
        let camera_mounts = crate::depth::geometry::mounts_from_config(&text);
        let sim = crate::sim_pacing::SimSetup::from_config(&text);
        let tap_sink = raw.video.vision.enabled.then(|| {
            raw.video.vision.sink.clone().unwrap_or_else(|| {
                ados_protocol::paths::vision_tap_main_sock()
                    .to_string_lossy()
                    .into_owned()
            })
        });
        let Some(v) = raw.vision else {
            // No `vision:` block ⇒ disabled, but still carry the agent profile
            // so the ground-station gate is consistent.
            return VisionConfig {
                profile: raw.agent.profile,
                cameras,
                other_camera_ids,
                primary_captured,
                tap_sink,
                sim,
                invalid_cameras,
                camera_mounts,
                ..VisionConfig::default()
            };
        };
        VisionConfig {
            enabled: v.enabled,
            // `agent.profile` is canonical; a `vision.profile` override pins it.
            profile: v.profile.or(raw.agent.profile),
            socket_dir: v.socket_dir,
            cameras,
            other_camera_ids,
            primary_captured,
            tap_sink,
            sim,
            invalid_cameras,
            downscale_width: v.downscale_width,
            downscale_height: v.downscale_height,
            slot_count: v.slot_count,
            shm_budget_mb: v.shm_budget_mb,
            backend: v.backend,
            mock_target: v.mock_target,
            // A detector without the tracker would name nobody: no track ids,
            // so nothing to designate and nobody for the pilot to keep clear of.
            tracker_enabled: v.tracker_enabled.unwrap_or(v.detector.is_some()),
            reid_enabled: v.reid_enabled,
            reid_model_id: v.reid_model_id,
            designate_camera: v.designate_camera,
            detector: v.detector,
            reid: v.reid,
            detection_demand: v.detection_demand,
            designate_hold_s: v.designate_hold_s,
            decode_threads: v.decode_threads,
            max_box_area_frac: v.max_box_area_frac,
            confidence_threshold: v.confidence_threshold,
            whole_frame_conf: v.whole_frame_conf,
            depth: v.depth,
            subject: v.subject,
            models_dir: v.models_dir,
            camera_mounts,
        }
    }

    /// The engine's detection policy from the demand keys. A negative or
    /// non-finite designation hold grants nothing; a non-finite box cutoff
    /// keeps every box; a confidence threshold is held to the detector's
    /// decode floor and 1.
    pub fn detection_policy(&self) -> DetectionPolicy {
        let hold_s = if self.designate_hold_s.is_finite() {
            self.designate_hold_s.max(0.0)
        } else {
            0.0
        };
        DetectionPolicy {
            mode: self.detection_demand,
            designate_hold_ms: (hold_s as f64 * 1000.0).round() as u64,
            max_box_area_frac: if self.max_box_area_frac.is_finite() {
                self.max_box_area_frac
            } else {
                1.0
            },
            confidence_threshold: confidence(
                self.confidence_threshold,
                default_confidence_threshold(),
            ),
            whole_frame_conf: confidence(self.whole_frame_conf, default_whole_frame_conf()),
        }
    }

    /// The detector's inference threads (at least one), one when no detector
    /// is configured.
    pub fn detector_threads(&self) -> u32 {
        self.detector.as_ref().map_or(1, |d| d.threads.max(1))
    }

    /// The slot count to size camera rings with, clamped to the range the ring
    /// header can represent. The header records `slot_count` in two bytes, so a
    /// configured value above that maximum would truncate and make the writer's
    /// `seq % slot_count` math diverge from a header-deriving reader; clamping
    /// here keeps the writer and every consumer in agreement. A value below 2 is
    /// raised to 2 (the engine needs at least two slots to recycle without
    /// every read racing the single live frame).
    ///
    /// This is only the header-representability bound. What the depth costs in
    /// RAM depends on the camera's frame size, which is not known until a frame
    /// arrives, so the memory bound is [`Self::effective_shm_budget_bytes`] and
    /// the engine reduces the depth to fit it.
    pub fn effective_slot_count(&self) -> u32 {
        self.slot_count.clamp(
            crate::ring::MIN_SLOT_COUNT,
            ados_protocol::framebus::MAX_SLOT_COUNT,
        )
    }

    /// The per-camera ring byte budget, floored so a zero or absurdly small
    /// configured value cannot leave the engine unable to open a ring at all.
    /// One 1080p rgb24 frame is ~6 MB, so the floor holds two of them.
    pub fn effective_shm_budget_bytes(&self) -> usize {
        const FLOOR_MB: u32 = 16;
        self.shm_budget_mb.max(FLOOR_MB) as usize * 1024 * 1024
    }

    /// The depth model's ONNX intra-op threads (at least one).
    pub fn depth_threads(&self) -> u32 {
        self.depth.threads.max(1)
    }

    /// Whether the engine has work: vision is enabled, or a camera is marked
    /// `capture: true` (the engine is its only owner, whatever
    /// `vision.enabled` says).
    pub fn should_run(&self) -> bool {
        self.enabled || !self.cameras.is_empty()
    }

    /// True when the resolved profile is the ground station (the engine exits).
    pub fn is_ground_station(&self) -> bool {
        matches!(
            self.profile.as_deref(),
            Some("ground_station") | Some("ground-station")
        )
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
