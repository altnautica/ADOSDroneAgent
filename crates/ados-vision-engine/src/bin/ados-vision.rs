//! `ados-vision` entry point.
//!
//! Resolves the `vision:` config, gates on enablement + the agent profile (a
//! ground-station node or a disabled engine exits cleanly with no work), picks
//! an inference backend for the board, then starts:
//!
//! - one capture task per engine camera (the owned `capture: true` entries of
//!   `cameras[]` and the video pipeline's tap), each opening its frame source
//!   and publishing normalized frames into the engine's ring,
//! - the `/run/ados/vision.sock` request/response server the plugin host
//!   connects to.
//!
//! It runs until SIGTERM / SIGINT. The accelerator runtime is never linked
//! here: NPU inference is reached through the Python sidecar, ONNX is an opt-in
//! cargo feature, and the default build runs the mock backend.

// A crate root resolves `mod` next to itself, where Cargo would take a file
// for a binary of its own; the module lives in the binary's own directory.
#[cfg(unix)]
#[path = "ados-vision/daemon.rs"]
mod daemon;

#[cfg(unix)]
fn main() {
    daemon::main();
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("ados-vision: runs only on Linux (the drone and ground-station service); this build is for development on other hosts");
    std::process::ExitCode::from(2)
}
