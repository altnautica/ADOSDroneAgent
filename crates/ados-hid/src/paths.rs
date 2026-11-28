//! Runtime path resolvers for the HID services.
//!
//! The registered sockets and sidecars resolve through `ados_protocol::paths`
//! (re-exported here) under the run directory, so a test can redirect them:
//!
//! * `pic_state_json` — the PIC arbiter state sidecar the `ados-pic` daemon
//!   writes on every transition, so a reader (the display layer, a status route,
//!   the residual `/pic/events` consumer) can read the current holder without a
//!   socket round-trip and survive the daemon being momentarily unreachable.
//! * `hid_cmd_sock` — the `ados-input` daemon's operator command socket, the
//!   write seam for the primary-gamepad selection. The daemon owns the running
//!   hotplug tracker (the live primary), so a write that must take effect on the
//!   running state forwards here rather than only touching the on-disk sidecar.
//! * `pic_sock`, `buttons_sock` — the PIC control and button fanout sockets.
//! * `pilot_sock` — the ground station's pilot relay socket (`pilot.v1`).
//!
//! The on-disk input selection sidecar stays in
//! [`crate::sidecar::GS_INPUT_JSON`] under `/etc/ados`.

use std::path::PathBuf;

pub use ados_protocol::paths::{buttons_sock, hid_cmd_sock, pic_sock, pic_state_json, pilot_sock};

/// The native controller's runtime sidecar under the resolved runtime dir.
pub fn gs_input_state_json() -> PathBuf {
    ados_protocol::paths::run_path(crate::pilot_input::status::GS_INPUT_STATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_dir_honours_the_override() {
        // ADOS_RUN_DIR is process-global; this test mutates + restores it. The
        // crate's other path tests do not read it, so no lock is needed here.
        let prev = std::env::var("ADOS_RUN_DIR").ok();
        std::env::set_var("ADOS_RUN_DIR", "/tmp/ados-test-run");
        assert_eq!(
            pic_state_json(),
            PathBuf::from("/tmp/ados-test-run/pic-state.json")
        );
        assert_eq!(
            hid_cmd_sock(),
            PathBuf::from("/tmp/ados-test-run/hid-cmd.sock")
        );
        match prev {
            Some(v) => std::env::set_var("ADOS_RUN_DIR", v),
            None => std::env::remove_var("ADOS_RUN_DIR"),
        }
    }
}
