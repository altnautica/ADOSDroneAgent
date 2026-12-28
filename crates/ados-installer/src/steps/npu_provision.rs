//! NPU provision: on a board that runs a detector, install the inference
//! runtime, provision the detector model and turn on the vision config, so a
//! fresh install brings the on-board vision pipeline up with zero manual steps.
//! Optional: a board that runs none, or a profile without the vision engine, is
//! a clean `Skipped`, and any sub-step failure degrades (not aborts) the
//! install. Checkpoint `npu-provision`. Runs after `venv_agent` (the sidecar
//! wheel installs into the agent venv) and after the node's config is written
//! and migrated.
//!
//! What this step OWNS on an NPU board:
//!   1. the rknn-toolkit-lite2 wheel installed into the agent venv (the Python
//!      side of the sidecar; the wheel carries only the Python API),
//!   2. the librknnrt runtime library placed at `/usr/lib/librknnrt.so` (a
//!      separate artifact the wheel does NOT bundle; the sidecar unit gates on
//!      its presence),
//!   3. the detector model the registry recommends for the board, fetched into
//!      the model cache and written to `vision.detector` with its head, input
//!      size and labels. A `.rknn` file built for the board's RKNN platform is
//!      preferred; a platform the registry has no `.rknn` file for takes the
//!      ONNX detector on the CPU, never no detector,
//!   4. the vision config turned on (`vision.enabled`, the frame tap, and
//!      `vision.backend` = the backend the fetched detector runs on), even when
//!      the model fetch failed; the fetch step reads that backend to install
//!      the onnx-enabled vision build for an ONNX fallback.
//!
//! The supervisor starts the `ados-vision-rknn.service` sidecar when
//! `vision.backend` is `rknn` or `auto`; the unit skips on a board without the
//! runtime library this step places.
//!
//! On a CUDA board (a Jetson) and on a board that runs its detector on the CPU
//! only steps 3 and 4 run: the ONNX detector, and `vision.backend` `onnx-cuda`
//! (ONNX Runtime's CUDA execution provider, or the CPU when the runtime library
//! has none) or `onnx`. The fetch step installs the onnx-enabled vision build.
//!
//! A Raspberry Pi 5 gets two things more, before any of that: its ribbon camera
//! is given to the vision engine ([`ribbon_camera`]), and an AI HAT its runtime
//! and a detector compiled for it ([`hailo`]). A HAT that cannot be set up is
//! reported in one line and the board runs its detector on the CPU.

use std::path::Path;

use ados_hal_probe::board_sidecar::{load_profiles, resolve, BoardFingerprint};
use ados_hal_probe::host_facts::probe_host_facts;
use ados_hal_probe::probe::cameras::{discover_csi, SystemHost};

use crate::ctx::Ctx;
use crate::env::CONFIG_YAML;
use crate::graph::{Step, StepKind, StepOutcome};

mod coco;
mod detector;
mod hailo;
mod ribbon_camera;
mod rknn;

use detector::{enable_vision_config, provision_detector};
pub(crate) use rknn::read_board_identity;
use rknn::{install_rknn_wheel, provision_librknnrt};
pub use rknn::{is_npu_board, librknnrt_url, wheel_cp_tag, wheel_filename, wheel_url};

/// The inference accelerator a board's detector is provisioned for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accelerator {
    /// A Rockchip NPU, driven through the RKNN sidecar.
    Rknn,
    /// An NVIDIA CUDA GPU (a Jetson), driven through the in-process ONNX
    /// backend's CUDA execution provider.
    Cuda,
    /// No accelerator: the in-process ONNX backend on the CPU.
    Cpu,
}

impl Accelerator {
    /// The `vision.backend` a detector fetched for model `runtime` (`rknn` or
    /// `onnx`) runs on: an NPU board runs a `.rknn` file on the sidecar and
    /// falls back to the ONNX CPU backend for an `.onnx` file; a CUDA board
    /// runs every `.onnx` file on `onnx-cuda`. Pure.
    pub fn detector_backend(self, runtime: &str) -> &'static str {
        match (self, runtime) {
            (Accelerator::Rknn, "rknn") => "rknn",
            (Accelerator::Rknn | Accelerator::Cpu, _) => "onnx",
            (Accelerator::Cuda, _) => "onnx-cuda",
        }
    }

    /// The `vision.backend` written when no detector was written now and the
    /// config names none.
    pub fn default_backend(self) -> &'static str {
        match self {
            Accelerator::Rknn => "rknn",
            Accelerator::Cuda => "onnx-cuda",
            Accelerator::Cpu => "onnx",
        }
    }
}

/// Board-model substrings that identify a CUDA-GPU board (the Jetson Orin
/// Nano), matched case-insensitively against the board string: its display
/// name, its profile stem (the `board_override` grammar) and the Tegra234 SoC
/// token in the device-tree `compatible`.
const CUDA_BOARD_SUBSTRINGS: &[&str] = &["orin nano", "jetson-orin-nano", "tegra234"];

/// True when the board string names a CUDA-GPU board. Pure.
pub fn is_cuda_board(model: &str) -> bool {
    let m = model.to_lowercase();
    CUDA_BOARD_SUBSTRINGS.iter().any(|k| m.contains(k))
}

/// What the board's detector is provisioned for, if it runs one: its NPU, its
/// CUDA GPU, or the CPU when its profile's `compute.local_inference` is `onnx`.
/// Pure.
pub fn board_accelerator(model: &str, local_inference: &str) -> Option<Accelerator> {
    if is_npu_board(model) {
        Some(Accelerator::Rknn)
    } else if is_cuda_board(model) {
        Some(Accelerator::Cuda)
    } else if local_inference == "onnx" {
        Some(Accelerator::Cpu)
    } else {
        None
    }
}

/// Set a file's permission bits (Unix only; a no-op elsewhere).
fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

/// Fetch the detector and turn the vision config on. The config is turned on
/// even when the fetch failed, so a detector installed later runs with no
/// further setup; the failure is still returned, so the install degrades and
/// the next run retries the fetch. Returns the backend the config names.
fn provision_vision(
    config: &Path,
    board: &BoardFingerprint,
    identity: &str,
    accel: Accelerator,
) -> Result<String, String> {
    let fetched = provision_detector(config, board, identity);
    let runtime = fetched.as_ref().ok().and_then(Option::as_deref);
    let backend = enable_vision_config(
        config,
        runtime.map(|r| accel.detector_backend(r)),
        accel.default_backend(),
    )?;
    fetched.map(|_| backend)
}

/// Provision the on-board inference path on the boards that run a detector:
/// RKNN-class NPU boards, CUDA-GPU boards and boards that run it on the CPU.
pub struct NpuProvision;

impl Step for NpuProvision {
    fn id(&self) -> &str {
        "npu_provision"
    }
    fn requires(&self) -> &[&str] {
        // The sidecar wheel installs into the agent venv, and the vision
        // settings merge into the node's written and migrated config.
        &["venv_agent", "config_identity", "config_migrate"]
    }
    fn checkpoint(&self) -> Option<&str> {
        Some("npu-provision")
    }
    fn kind(&self) -> StepKind {
        StepKind::Optional
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        if let Some(skip) = crate::host::personal_skip(ctx, "npu_provision") {
            return skip;
        }
        let runs_vision = crate::binaries::for_profile(&ctx.profile)
            .iter()
            .any(|b| b.service == "ados-vision");
        if !runs_vision {
            tracing::info!(profile = %ctx.profile, "this profile runs no vision engine");
            return StepOutcome::Skipped;
        }
        let identity = read_board_identity();
        let board = resolve(&load_profiles(), &probe_host_facts());
        let Some(accel) = board_accelerator(&identity, &board.local_inference) else {
            tracing::info!(
                board = %identity,
                "this board runs no detector; skipping inference provisioning"
            );
            return StepOutcome::Skipped;
        };
        let config = Path::new(CONFIG_YAML);
        // What failed on the way, in plain words; none of it stops the rest.
        let mut degraded: Vec<String> = Vec::new();

        if ribbon_camera::is_raspberry_pi_5(&identity) {
            if ctx.profile == "drone" {
                let cameras = discover_csi(&SystemHost);
                match ribbon_camera::provision(config, &ados_config::profile_conf_path(), &cameras)
                {
                    Ok(wrote) => tracing::info!(found = cameras.len(), wrote, "ribbon camera"),
                    Err(e) => degraded.push(e),
                }
            }
            let set_up = hailo::detect(Path::new("/sys/bus/pci/devices")).and_then(|chip| {
                chip.map(|chip| hailo::provision(config, chip, &ctx.progress))
                    .transpose()
            });
            match set_up {
                Ok(Some(())) => return outcome(ctx, degraded),
                Ok(None) => {}
                Err(e) => degraded.push(format!("{e}; detection runs on the CPU")),
            }
        }
        tracing::info!(
            board = %identity,
            accelerator = ?accel,
            "provisioning the inference path"
        );

        if accel == Accelerator::Rknn {
            // 1. The Python side of the sidecar (the rknn-toolkit-lite2 wheel).
            if let Err(e) = install_rknn_wheel() {
                return StepOutcome::Failed(e);
            }
            // 2. The runtime library the sidecar unit gates on.
            if let Err(e) = provision_librknnrt() {
                return StepOutcome::Failed(e);
            }
        }
        // 3 and 4. The detector model and the vision config.
        match provision_vision(config, &board, &identity, accel) {
            Ok(backend) => {
                tracing::info!(accelerator = ?accel, backend = %backend, "inference path provisioned");
            }
            Err(e) => degraded.push(e),
        }
        outcome(ctx, degraded)
    }
}

/// The step's outcome: each thing that could not be set up is one line in the
/// install's log.
fn outcome(ctx: &Ctx, degraded: Vec<String>) -> StepOutcome {
    if degraded.is_empty() {
        return StepOutcome::Ok;
    }
    for line in &degraded {
        ctx.progress.sub_log("npu_provision", line);
    }
    StepOutcome::Failed(degraded.join("; "))
}

#[cfg(test)]
mod tests;
