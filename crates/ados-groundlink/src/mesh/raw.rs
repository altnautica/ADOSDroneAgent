//! The raw-injection mesh carrier (`ground_station.mesh.carrier: raw`): an
//! `ados-wfb-plane mesh` process on a radio driver adapter that exposes the
//! TAP interface [`MESH_IFNAME`] for batman-adv. No 802.11s join and no
//! wpa_supplicant: membership is the group key drawn from the mesh
//! pre-shared key, written 0600 for the process to read.
//!
//! The carrier takes an adapter of its own when one is assigned to the mesh;
//! otherwise it shares the video link's adapter, riding the link's channel
//! and transmitting only in its `share_pct` of each cycle.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ados_link_model::config::{AdapterRole, RadioAdaptersConfig};
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use ados_radio::backend::userspace::plane_proc::mesh::{group_keypair, link_adapter};
pub use ados_radio::backend::userspace::plane_proc::mesh::{MeshArgs, MeshRadio, MESH_IFNAME};

use super::iface::published_mesh_adapter;
use super::secure_join::write_private;

/// The carrier value that selects this path.
pub const CARRIER: &str = "raw";
const IFACE_WAIT: Duration = Duration::from_secs(15);
const IFACE_POLL: Duration = Duration::from_millis(250);
const STOP_GRACE: Duration = Duration::from_secs(5);

/// The adapter the raw carrier runs on, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPlan {
    pub adapter: String,
    pub radio: MeshRadio,
}

/// The radio driver adapter (USB path) given to the mesh: the operator's
/// pin, else the one the role loop's resolver left to the mesh, else the
/// adapter `radio.adapters` gives the mesh role.
pub fn adapter(
    configured: Option<&str>,
    role: &str,
    run_dir: &Path,
    adapters: &RadioAdaptersConfig,
) -> Option<String> {
    if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
        return Some(c.to_string());
    }
    published_mesh_adapter(role, run_dir, std::time::SystemTime::now())
        .or_else(|| adapters.path_for(AdapterRole::Mesh))
}

/// The carrier's plan: a mesh adapter of its own on `raw_channel`, else the
/// video link's adapter shared at `share_pct`; `None` with neither.
pub async fn plan(dedicated: Option<String>, raw_channel: u8, share_pct: u8) -> Option<RawPlan> {
    if let Some(adapter) = dedicated {
        let radio = MeshRadio::Dedicated {
            channel: raw_channel,
        };
        return Some(RawPlan { adapter, radio });
    }
    let adapter = link_adapter("ados-batman").await?;
    let radio = MeshRadio::Shared { pct: share_pct };
    Some(RawPlan { adapter, radio })
}

/// Where the group key is written for the carrier process.
pub fn key_path(dir: &Path) -> PathBuf {
    dir.join("carrier.key")
}

/// Write the group key and start the carrier; `None` unless the TAP
/// interface appears under `sys_net` while the process runs.
pub async fn start(args: &MeshArgs, psk: &[u8], sys_net: &Path) -> Option<GroupChild> {
    if let Err(e) = write_private(&args.key, group_keypair(psk).to_bytes()) {
        tracing::error!(path = %args.key.display(), error = %e, "mesh_carrier_key_write_failed");
        return None;
    }
    let argv = args.to_args();
    let program = ados_radio::backend::userspace::plane_bin();
    let program = program.to_string_lossy();
    let spec = Spec {
        program: &program,
        args: &argv,
        stdout: StdoutMode::Null,
        stderr: StderrMode::Inherit,
    };
    let mut child = match GroupChild::spawn("ados-wfb-plane", spec) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(adapter = %args.adapter, error = %e, "mesh_carrier_spawn_failed");
            return None;
        }
    };
    let deadline = Instant::now() + IFACE_WAIT;
    while child.is_running() {
        if sys_net.join(MESH_IFNAME).exists() {
            return Some(child);
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(IFACE_POLL).await;
    }
    tracing::error!(adapter = %args.adapter, radio = ?args.radio, "mesh_carrier_not_up");
    child.terminate(STOP_GRACE).await;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapters(text: &str) -> RadioAdaptersConfig {
        serde_norway::from_str(text).unwrap()
    }

    #[test]
    fn the_pin_wins_then_the_configured_mesh_adapter() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = adapters("adapters:\n  - match: { usb_path: \"1-1.2\" }\n    role: rxtx\n  - match: { usb_path: \"1-1.3\" }\n    role: mesh\n");
        assert_eq!(
            adapter(Some("2-1"), "relay", dir.path(), &cfg).as_deref(),
            Some("2-1")
        );
        assert_eq!(
            adapter(Some(" "), "relay", dir.path(), &cfg).as_deref(),
            Some("1-1.3")
        );
        assert_eq!(
            adapter(None, "relay", dir.path(), &adapters("adapters: []\n")),
            None
        );
    }

    #[test]
    fn a_fresh_role_assignment_outranks_the_configured_adapter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("wfb-relay.json"),
            r#"{"mesh_adapter": "1-1.4"}"#,
        )
        .unwrap();
        let cfg = adapters("adapters:\n  - match: { usb_path: \"1-1.3\" }\n    role: mesh\n");
        assert_eq!(
            adapter(None, "relay", dir.path(), &cfg).as_deref(),
            Some("1-1.4")
        );
    }
}
