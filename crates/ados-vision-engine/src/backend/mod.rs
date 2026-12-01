//! Inference backends.
//!
//! A [`VisionBackend`] loads a model into a [`LoadedModel`] that runs inference
//! on one frame at a time. Four backends share the trait:
//!
//! - [`MockBackend`] — returns no detections (or, with `vision.mock_target`, one
//!   synthetic target). Selected only by an explicit `backend: mock`, for unit
//!   tests and hardware-free benches; never a silent stand-in for a real one.
//! - `OnnxBackend` — an ONNX Runtime backend, compiled in only under the `onnx`
//!   cargo feature so the default build stays free of the heavy native runtime.
//!   As `onnx-cuda` it registers ONNX Runtime's CUDA execution provider (the
//!   `cuda` feature, a Jetson GPU) and runs on the CPU when that is absent.
//! - [`SidecarBackend`] — an IPC client that forwards load + infer requests
//!   to the Python accelerator sidecar over `/run/ados/vision-rknn.sock` using
//!   the same 4-byte big-endian length-prefixed msgpack framing as the other
//!   agent sockets. The NPU vendor runtime (RKNN, or HailoRT on a
//!   Pi AI HAT) is reached only through that sidecar, never linked here — one
//!   sidecar client, the accelerator differs by socket + name.
//! - [`UnavailableBackend`] — what the picker returns when the requested real
//!   backend cannot exist in this build (ONNX not compiled in, an unknown
//!   name). It loads nothing, and the engine reports `backend_state =
//!   "unavailable"` with the reason instead of pretending to run inference.

use ados_protocol::framebus::{
    BoundingBox, Detection, DetectionHead, FrameFormat, LockState, ModelMetadata,
};
use anyhow::{anyhow, Context, Result};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where one detector pass spent its time, in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StageTimes {
    /// Resizing the frame (or a window of it) into the input tensor.
    pub preprocess_ms: f32,
    /// The model run itself.
    pub run_ms: f32,
    /// Decoding the output into boxes, with non-maximum suppression.
    pub decode_ms: f32,
}

/// A loaded, ready-to-run model.
pub trait LoadedModel: Send + Sync {
    /// Run inference on one raw frame in `format` at `width` x `height` and
    /// return the detections.
    fn infer(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Vec<Detection>>;

    /// Run inference on `window` (frame pixels) of a raw rgb24 frame, resized
    /// to `input_w` x `input_h`, and return the detections in that resized
    /// crop's pixels: what [`Self::infer`] returns on the cut-out crop. The
    /// default cuts the crop out and runs [`Self::infer`] on it; a backend that
    /// resizes into its own input tensor samples the window straight from the
    /// frame instead, with no intermediate image.
    #[allow(clippy::too_many_arguments)]
    fn infer_window(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
        window: &BoundingBox,
        input_w: u32,
        input_h: u32,
    ) -> Result<Vec<Detection>> {
        if format != FrameFormat::Rgb24 {
            return Err(anyhow!("a crop is cut from rgb24 frames, got {format:?}"));
        }
        let crop =
            ados_vision::reid::crop_resize_rgb24(frame, width, height, window, input_w, input_h)
                .ok_or_else(|| anyhow!("the crop window holds no pixels of the frame"))?;
        self.infer(&crop, input_w, input_h, FrameFormat::Rgb24)
    }

    /// The stage times of the last [`Self::infer`] or [`Self::infer_window`],
    /// when the backend measures them (`None`, the default, when it does not:
    /// a sidecar's stages run in another process).
    fn last_stages(&self) -> Option<StageTimes> {
        None
    }

    /// Extract a re-id appearance embedding from a pre-cropped, model-input-sized
    /// `crop` (the engine crops + resizes a detection box to this model's input
    /// before calling). Returns the embedding as a flat f32 vector, or `None`
    /// when this model is a detector / the backend cannot embed (the default).
    /// The caller L2-normalizes the result, so an embedder need not.
    fn embed(
        &self,
        _crop: &[u8],
        _width: u32,
        _height: u32,
        _format: FrameFormat,
    ) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }

    /// Run a dense model (a monocular depth model) on one raw frame and
    /// return its per-pixel output covering the whole frame. A detector or an
    /// embedder has none, the default.
    fn infer_dense(
        &self,
        _frame: &[u8],
        _width: u32,
        _height: u32,
        _format: FrameFormat,
    ) -> Result<DenseMap> {
        Err(anyhow!("this model has no dense output"))
    }

    /// The metadata the model actually runs with, when loading refined the
    /// registered one (a self-describing file's head, classes or input size;
    /// see [`model_props`]). `None` keeps the registered metadata.
    fn resolved_metadata(&self) -> Option<&ModelMetadata> {
        None
    }
}

/// What the selected backend can do right now, as `GET /api/vision/status`
/// reports it (`backend_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendState {
    /// A real backend that can run inference now.
    Ready,
    /// The explicitly configured mock: runs, but nothing it reports is measured.
    Mock,
    /// The requested backend cannot run inference: not compiled in, unknown,
    /// or its accelerator sidecar is not answering.
    Unavailable,
}

impl BackendState {
    /// The wire form: `ready` | `mock` | `unavailable`.
    pub fn as_str(self) -> &'static str {
        match self {
            BackendState::Ready => "ready",
            BackendState::Mock => "mock",
            BackendState::Unavailable => "unavailable",
        }
    }
}

/// A backend that can load models of the kinds it supports.
pub trait VisionBackend: Send + Sync {
    /// Load `meta` into a runnable model.
    fn load(&self, meta: &ModelMetadata) -> Result<Box<dyn LoadedModel>>;
    /// Short backend name for logs and the registry (`mock`, `onnx`, `rknn`, `hailo`).
    fn name(&self) -> &str;
    /// Whether this backend is actually able to run inference right now. The
    /// mock backend returns no detections, and a sidecar backend whose sidecar
    /// is not answering returns none either; a vision engine wired to one
    /// produces a silently-empty detection stream, which `/api/status` must
    /// report as such rather than as a working accelerator. An in-process
    /// runtime that is linked in is always capable, so the default is `true`;
    /// a backend whose runtime lives somewhere that can be absent overrides.
    fn is_inference_capable(&self) -> bool {
        true
    }
    /// The operator-facing state. Derived from [`Self::is_inference_capable`]
    /// by default; the mock overrides it to [`BackendState::Mock`].
    fn state(&self) -> BackendState {
        if self.is_inference_capable() {
            BackendState::Ready
        } else {
            BackendState::Unavailable
        }
    }
    /// Why the backend cannot run inference, when the backend knows. `None`
    /// for a working backend (and for a sidecar, whose reason is its socket).
    fn unavailable_reason(&self) -> Option<&str> {
        None
    }
    /// Whether the requested backend does not exist in this build at all (its
    /// runtime not compiled in, or an unknown backend name), so no restart can
    /// bring it up. `false` for a backend that is merely not answering.
    fn runtime_missing(&self) -> bool {
        false
    }
}

/// The least confidence an in-process detector decodes: the engine keeps a
/// pass's boxes at its own threshold above it (`vision.confidence_threshold`,
/// `vision.whole_frame_conf`), which cannot go lower.
pub const DETECTION_DECODE_FLOOR: f32 = 0.05;

/// The decode parameters of one in-process detector pass of `meta` on
/// `window` of a `width` x `height` frame (`None`: all of it), its input
/// letterboxed from that window (`ados_vision::yolo::preprocess_rgb24_nchw_into`),
/// its boxes back in an `out_w` x `out_h` image of the window: the frame's own
/// pixels for a whole-frame pass, the window resized to the model input for
/// [`LoadedModel::infer_window`]. `None` when the window holds no pixel.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn detector_decode_params<'a>(
    meta: &'a ModelMetadata,
    width: u32,
    height: u32,
    window: Option<&BoundingBox>,
    out_w: u32,
    out_h: u32,
    conf_threshold: f32,
    nms_iou: f32,
) -> Option<ados_vision::yolo::DecodeParams<'a>> {
    let (_, _, src_w, src_h) = ados_vision::yolo::window_region(width, height, window)?;
    Some(ados_vision::yolo::DecodeParams {
        head: meta.head,
        labels: &meta.output_classes,
        input_w: meta.input_width,
        input_h: meta.input_height,
        src_w,
        src_h,
        frame_w: out_w,
        frame_h: out_h,
        conf_threshold,
        nms_iou,
    })
}

// --- mock -----------------------------------------------------------------

mod dense;
mod mock;
pub mod model_props;
#[cfg(feature = "onnx")]
mod onnx_backend;
mod sidecar;
mod unavailable;

pub use dense::{preprocess_depth_nchw, synthetic_depth, DenseMap};
use mock::mock_backend;
pub use mock::{mock_target_at, MockBackend, MockTargetBackend, MOCK_TARGET_TRACK_ID};
#[cfg(feature = "onnx")]
pub use onnx_backend::OnnxBackend;
pub use sidecar::SidecarBackend;
pub use unavailable::UnavailableBackend;

// --- picker ---------------------------------------------------------------

/// The minimal config view the picker needs (avoids a config dependency cycle).
pub struct BackendPrefs<'a> {
    /// Operator preference: "auto" | "mock" | "onnx" | "onnx-cuda" | "rknn" | "hailo".
    pub preference: &'a str,
    /// The accelerator sidecar socket path for the rknn backend.
    pub rknn_socket_path: String,
    /// The accelerator sidecar socket path for the hailo backend (Pi + AI HAT).
    pub hailo_socket_path: String,
    /// `vision.mock_target`: a resolved mock backend emits the orbiting
    /// synthetic target instead of no detections.
    pub mock_target: bool,
    /// `vision.detector.threads`: intra-op threads an ONNX detection session
    /// runs on (the re-id model always runs on one).
    pub onnx_threads: usize,
    /// `vision.depth.threads`: intra-op threads an ONNX depth session runs on.
    pub depth_threads: usize,
}

/// Whether the build carries the ONNX CPU backend.
const ONNX_COMPILED: bool = cfg!(feature = "onnx");

/// Pick the backend for a board.
///
/// "auto" resolves by SoC family: a Rockchip part with an NPU (`rk3576`,
/// `rk3588`, `rk3566`, ...) prefers the accelerator sidecar; an NVIDIA Tegra
/// (a Jetson) takes the ONNX backend on its CUDA GPU (`onnx-cuda`, which runs
/// on the CPU when the runtime library has no CUDA provider); any other board
/// (a Pi-class CPU-only SoC) takes the ONNX CPU backend. An explicit
/// preference is honoured.
///
/// A requested real backend that cannot exist in this build (ONNX without the
/// `onnx` feature, an unknown name) resolves to an [`UnavailableBackend`], never
/// to the mock: the engine still runs, but it logs `vision_backend_unavailable`
/// at error level and reports `backend_state = "unavailable"` so an operator
/// who enabled vision sees that no inference is running. The mock is selected
/// only by an explicit `mock` preference.
pub fn select_backend(board_soc: &str, prefs: &BackendPrefs) -> Box<dyn VisionBackend> {
    let soc = board_soc.to_ascii_lowercase();
    let want = match prefs.preference {
        "auto" => {
            if soc.starts_with("rk") {
                "rknn"
            } else if soc.contains("tegra") {
                "onnx-cuda"
            } else {
                "onnx"
            }
        }
        other => other,
    };
    let backend: Box<dyn VisionBackend> = match want {
        "rknn" => Box::new(SidecarBackend::new(prefs.rknn_socket_path.clone(), "rknn")),
        // The Pi 5 + AI HAT (Hailo-8) is selected explicitly, not by "auto": the HAT is a PCIe device,
        // not the SoC, so the SoC string (bcm2712) does not reveal it. The Python sidecar owns HailoRT.
        "hailo" => Box::new(SidecarBackend::new(
            prefs.hailo_socket_path.clone(),
            "hailo",
        )),
        "onnx" => onnx_backend_or_unavailable(prefs.onnx_threads, prefs.depth_threads, false),
        "onnx-cuda" => onnx_backend_or_unavailable(prefs.onnx_threads, prefs.depth_threads, true),
        "mock" => mock_backend(prefs.mock_target),
        unknown => Box::new(UnavailableBackend::new(
            unknown,
            format!("unknown vision backend {unknown:?}"),
        )),
    };
    match backend.state() {
        BackendState::Ready => {}
        BackendState::Mock => tracing::warn!(
            soc = %soc,
            mock_target = prefs.mock_target,
            "vision backend is the configured mock: detections are synthetic or empty"
        ),
        // Loud, not silent: the engine runs but no detection will come out of
        // it. The same state rides on the engine's status reply, so
        // `/api/vision/status` says `unavailable` and `/api/status` reports the
        // offload tier instead of claiming local inference that cannot happen.
        BackendState::Unavailable => tracing::error!(
            event = "vision_backend_unavailable",
            soc = %soc,
            backend = backend.name(),
            preference = prefs.preference,
            onnx_compiled = ONNX_COMPILED,
            reason = backend
                .unavailable_reason()
                .unwrap_or("the accelerator sidecar is not answering on its socket"),
            "vision_backend_unavailable"
        ),
    }
    backend
}

/// The ONNX backend (on the CUDA execution provider when `cuda`) when the
/// build carries it, else an unavailable backend that says so.
fn onnx_backend_or_unavailable(
    #[allow(unused_variables)] threads: usize,
    #[allow(unused_variables)] depth_threads: usize,
    cuda: bool,
) -> Box<dyn VisionBackend> {
    #[cfg(feature = "onnx")]
    {
        let backend = OnnxBackend::new(threads, depth_threads);
        Box::new(if cuda { backend.with_cuda() } else { backend })
    }
    #[cfg(not(feature = "onnx"))]
    {
        Box::new(UnavailableBackend::new(
            if cuda { "onnx-cuda" } else { "onnx" },
            "this build does not include the onnx inference runtime (cargo feature `onnx`)",
        ))
    }
}

#[cfg(test)]
mod tests;
