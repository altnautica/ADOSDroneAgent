//! One device id per box, also when its card was copied.
//!
//! The device id and everything issued to it live on the card. A card copied
//! from an installed one therefore wakes a second box with the first one's
//! name, keys and fleet slot. So the supervisor keeps a fingerprint of the
//! hardware beside the id ([`hardware`]) and compares it at every start, before
//! it reads the config and before it starts any service.
//!
//! On other hardware the box takes a new device id and drops what was issued to
//! the old one ([`reset`]). It keeps what an operator set up: the config, the
//! extensions, the saved networks and a join file still waiting. A board
//! swapped under the same card looks the same from here and gets the same
//! treatment, so it returns to its fleet only with a valid join file.
//!
//! A box is only ever told apart by an identifier it can read. No fingerprint
//! yet, or hardware that names itself nowhere, changes nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_net::managers::wifi_client::fleet::FleetNetwork;
use ados_net::TokioCmdRunner;
use async_trait::async_trait;

use crate::oscmd::run_status;

mod hardware;
mod reset;
#[cfg(all(test, unix))]
mod tests;

use hardware::{Hardware, HardwareSources, Verdict};
pub use reset::BoxFiles;

/// How long a network port may take to show up at boot before its absence
/// counts. Only a box without a readable serial number waits, and only when no
/// known port is there yet.
const PORT_PATIENCE: Duration = Duration::from_secs(10);

const PORT_RECHECK: Duration = Duration::from_millis(500);

/// What a reset does to the machine beyond its files.
#[async_trait]
pub trait Machine: Send + Sync {
    fn hostname(&self) -> String;
    async fn set_hostname(&self, name: &str);
    /// Forget which hotspot radio the old box was assigned.
    async fn forget_assigned_radio(&self);
    /// Stop the tunnel unit `unit` and keep it from starting.
    async fn stop_tunnel(&self, unit: &str);
}

/// The box this supervisor runs on.
struct SystemMachine;

#[async_trait]
impl Machine for SystemMachine {
    fn hostname(&self) -> String {
        ados_protocol::reach::system_hostname().unwrap_or_default()
    }

    async fn set_hostname(&self, name: &str) {
        crate::fleet_join::rename_host(name).await;
    }

    async fn forget_assigned_radio(&self) {
        FleetNetwork::new(Arc::new(TokioCmdRunner))
            .forget_pinned()
            .await;
    }

    async fn stop_tunnel(&self, unit: &str) {
        if !run_status("systemctl", &["disable", "--now", unit]).await {
            tracing::warn!(unit, "box_identity_tunnel_stop_failed");
        }
    }
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The node has no device id, or its hardware cannot be told apart.
    Unknown,
    /// The first check on this node.
    Recorded,
    /// The hardware the device id was issued on.
    Same,
    /// Other hardware: the box has a new device id.
    Reset { old: String, new: String },
}

/// Check the running node. Call it before anything reads the device id.
pub async fn check() -> Outcome {
    check_at(
        &BoxFiles::live(),
        &HardwareSources::live(),
        PORT_PATIENCE,
        &SystemMachine,
    )
    .await
}

async fn check_at(
    files: &BoxFiles,
    sources: &HardwareSources,
    patience: Duration,
    machine: &dyn Machine,
) -> Outcome {
    let id = std::fs::read_to_string(&files.device_id).unwrap_or_default();
    let id = id.trim();
    if id.is_empty() {
        return Outcome::Unknown;
    }
    let Some(known) = Hardware::load(&files.hardware) else {
        let found = sources.read();
        if found.is_empty() {
            tracing::info!("box_identity_hardware_unreadable");
            return Outcome::Unknown;
        }
        record(&files.hardware, &found);
        return Outcome::Recorded;
    };
    let (verdict, found) = compare(&known, sources, patience).await;
    match verdict {
        Verdict::Unknown => {
            tracing::info!("box_identity_hardware_unreadable");
            Outcome::Unknown
        }
        Verdict::Same => {
            let merged = known.clone().merged(found);
            if merged != known {
                record(&files.hardware, &merged);
            }
            Outcome::Same
        }
        Verdict::Different => match reset::reset(files, id, machine).await {
            Ok(new) => {
                // Last, so a reset the power cut short is started over.
                record(&files.hardware, &found);
                Outcome::Reset {
                    old: id.to_string(),
                    new,
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "box_identity_reset_failed");
                Outcome::Unknown
            }
        },
    }
}

/// Compare the box with `known`, waiting for a late network port before its
/// absence is taken for other hardware.
async fn compare(
    known: &Hardware,
    sources: &HardwareSources,
    patience: Duration,
) -> (Verdict, Hardware) {
    let deadline = tokio::time::Instant::now() + patience;
    loop {
        let found = sources.read();
        let verdict = known.compare(&found);
        let settled = verdict != Verdict::Different || known.serial_differs(&found);
        if settled || tokio::time::Instant::now() >= deadline {
            return (verdict, found);
        }
        tokio::time::sleep(PORT_RECHECK).await;
    }
}

fn record(path: &Path, hardware: &Hardware) {
    if let Err(e) = hardware.store(path) {
        tracing::warn!(path = %path.display(), error = %e, "box_identity_record_failed");
    }
}

/// The fingerprint's file, beside the device id.
fn hardware_file(device_id: &Path) -> PathBuf {
    device_id.with_file_name("device-hardware.json")
}
