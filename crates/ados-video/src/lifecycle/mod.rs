//! Subprocess start/stop lifecycle for the video pipeline.
//!
//! This module owns the cold-start sequence (`start_stream`) and every leaf
//! spawn/teardown the orchestrator drives — the wfb radio tap, the decoupled
//! vision tap, and the headless SEI tap. Each spawn carries the
//! setpgid/killpg process-group ownership (via [`crate::process::ManagedProcess`])
//! so a dropped future can never orphan a child onto a mediamtx publisher slot.
//!
//! The supervision policy (the health ticks, the restart ladders, the run
//! loop) lives in [`crate::orchestrator`]; this module is the mechanism those
//! decisions actuate.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::simclock::SimFeed;

use crate::discover;
use crate::encoder::{
    binary_present, build_encoder_command, detect_encoder_for_camera, wrap_with_sei_inject,
    CameraInfo, CameraType, EncoderParams, SeiSplit,
};
use crate::health::{PipelineState, StartError};
use crate::mediamtx::MAIN_PATH;
use crate::orchestrator::VideoOrchestrator;
use crate::process::{kill_input_orphans, kill_orphans, kill_publisher_orphans, ManagedProcess};
use crate::sei_tap::sei_tap_args;
#[cfg(any(unix, test))]
use crate::tap;
#[cfg(unix)]
use crate::tap::{spawn_vision_tap, ENGINE_IDLE_STOP};
#[cfg(unix)]
use crate::tap_lazy::{run_lazy_vision_tap, TapGeometry, TapLegState};
use crate::wfb_tee::progress::{drain_wfb_tee_stderr, ProgressTracker};
use crate::wfb_tee::{orphan_pattern, spawn_wfb_tee};

mod leaves;
mod primary;
mod second_output;
mod secondary;
mod startup;

/// An encoder exactly as it will run: one command, or the encode and
/// publish stages of an SEI split with the in-process injector between them.
#[derive(Debug, Clone)]
pub(crate) enum EncoderCommandLine {
    Single(Vec<String>),
    Sei(SeiSplit),
}

impl EncoderCommandLine {
    /// Every token of the pipeline, for reading facts off it (the encoder
    /// label, whether it emits the radio RTP).
    pub(crate) fn tokens(&self) -> Vec<String> {
        match self {
            Self::Single(cmd) => cmd.clone(),
            Self::Sei(split) => split.render(),
        }
    }

    /// Spawn it as one process group named `label`.
    fn spawn(&self, label: &str) -> std::io::Result<ManagedProcess> {
        match self {
            Self::Single(cmd) => {
                let (program, args) = cmd
                    .split_first()
                    .ok_or_else(|| std::io::Error::other("empty encoder command"))?;
                ManagedProcess::spawn(label, program, args)
            }
            Self::Sei(split) => {
                ManagedProcess::spawn_sei_pipeline(label, &split.encode, &split.publish)
            }
        }
    }
}

#[cfg(test)]
mod presence_tests;
#[cfg(test)]
mod start_tests;
#[cfg(test)]
mod tests;
