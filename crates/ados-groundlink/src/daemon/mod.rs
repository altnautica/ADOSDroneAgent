//! The ground-station data-plane service. The `[[bin]]` is a thin wrapper over [`run`].
//!
//! Dispatches on the mesh role: `direct` runs the standalone WFB receive
//! manager (`receive::receive_loop`); `relay` forwards drone fragments to a
//! receiver over batman-adv; `receiver` aggregates the local NIC + remote relay
//! forwards and republishes the combined FEC stream. Each role runs as its own
//! systemd unit (`ados-wfb-rx` / `ados-wfb-relay` / `ados-wfb-receiver`), which
//! passes its role on `--role`. The supervisor decides which unit runs; a unit
//! started while the `/etc/ados/mesh/role` sentinel names another role exits
//! cleanly without touching the adapter.
//!
//! Direct-role detail: per generation it spawns the data RX + both control
//! planes, starts the video fan-out and the presence emit/listen loops as
//! sub-services, and runs the stats reader, the valid-packet watchdog, and the
//! stdout-silence zombie watchdog concurrently. When the data RX exits (or a
//! watchdog terminates it), the generation ends and the loop respawns with a
//! bounded backoff.
//!
//! Adapter detection for the direct receive plane takes the already-prepared
//! interface from config; the relay/receiver roles run the shared radio
//! selector themselves (adapter detect + monitor mode) before spawning their
//! forwarder/aggregator. The rx-key pairing gate and regulatory-domain/tx-power
//! application stay where they were.

mod direct;
mod generation;
mod ground_video;
mod receive;
#[cfg(unix)]
mod service;
#[cfg(unix)]
mod services;
mod stop;
// Public so the in-process simulation (`tests/dst`) drives a generation's
// transmitters with a fake pair.
pub mod uplink_tx;

use ados_protocol::shutdown::Shutdown;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Mutex;

use ados_radio::config::WfbConfig;
use ados_radio::link_quality::LinkStats;

use crate::wfb_rx::{
    self, DataRxHandle, GroundBackend, SharedValidCounter, SlotReceivers, SystemClock, WfbRxManager,
};
use crate::{
    fanout, presence, FleetRegistry, GsPresenceCache, FLEET_RECONCILE_INTERVAL, FLEET_REGISTRY_PATH,
};
use direct::run_direct;
pub use direct::DirectHost;
#[cfg(unix)]
pub use service::run;
pub use stop::StopSignals;

/// How often the unpaired-state sidecar is refreshed while the pairing gate
/// blocks. Comfortably inside every reader's staleness window, and far below the
/// 5 s poll cadence, so an unpaired ground station stays visible without writing
/// to the card twelve times a minute.
const UNPAIRED_SIDECAR_REFRESH: Duration = Duration::from_secs(20);

/// Fixed retry between receive-plane attempts: adapter detect, the regulatory
/// gate, the chain spawn and the generation restart all wait exactly this long.
///
/// Flat, with no ceiling and no attempt cap. The ladder this replaces doubled to
/// a 30 s ceiling, so a ground station whose RTL adapter re-enumerated after a
/// USB glitch — or whose regulatory gate transiently blocked — left the operator
/// staring at a black video panel for up to half a minute after the hardware was
/// already back.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// The direct receive plane and the ground media server, for a host with no
/// service manager (the desktop link service): runs until a stop signal, with
/// MAVLink republished where `host` says.
pub async fn run_desktop(host: DirectHost) -> Result<()> {
    let mut stop = StopSignals::new()?;
    let progress = ados_supervisor::sdnotify::MonitorProgress::new();
    let shutdown = Shutdown::new();
    let video = tokio::spawn(ground_video::run(
        shutdown.clone(),
        ados_protocol::paths::run_dir(),
    ));
    let result = run_direct(progress, &mut stop, host).await;
    shutdown.trigger();
    let _ = video.await;
    result
}

#[cfg(test)]
mod tests;
