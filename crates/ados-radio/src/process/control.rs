//! The control surface every data-plane implementation offers.
//!
//! The command socket, the aux lane, the adaptive bitrate controller and the
//! watchdogs drive the planes only through [`PlaneControl`], so the same
//! code serves the wfb-ng process groups ([`RadioProcesses`]) and the
//! in-process engine planes of the userspace backend.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::{ApplyCounters, RadioProcesses, TxPlaneCounters, TxPlaneTotals};
use ados_link_model::config::WfbConfig;
use ados_link_model::link_quality::LinkStats;

/// Shared handle to the live planes.
pub type PlaneHandle = Arc<Mutex<Box<dyn PlaneControl>>>;

/// Box `planes` into a [`PlaneHandle`].
pub fn plane_handle(planes: impl PlaneControl + 'static) -> PlaneHandle {
    Arc::new(Mutex::new(Box::new(planes)))
}

#[async_trait::async_trait]
pub trait PlaneControl: Send + Sync {
    /// Retained data-plane FEC `(k, n)`.
    fn data_fec(&self) -> (u8, u8);
    /// Retained data-plane MCS.
    fn data_mcs(&self) -> u8;
    async fn set_fec(&mut self, fec_k: u8, fec_n: u8) -> bool;
    async fn set_mcs(&mut self, mcs: u8) -> bool;
    async fn set_manual_tier(&mut self, mcs: u8, fec_k: u8, fec_n: u8) -> bool;
    /// Apply TX power; returns the dBm actually in effect.
    async fn apply_tx_power(&self, dbm: i8, max_dbm: i8, unrestricted: bool) -> Option<i8>;
    fn apply_counters(&self) -> ApplyCounters;
    /// Cumulative data-plane transmit counters.
    fn data_stats(&self) -> Arc<TxPlaneCounters>;
    /// PID of the data transmitter, `None` when the plane is not a process.
    fn data_tx_pid(&self) -> Option<u32>;
    /// Name of a plane that stopped on its own since the last call.
    fn exited_plane(&mut self) -> Option<&'static str>;
    /// Control-plane transmit totals and the uplink receiver's report count.
    fn control_progress(&self) -> (TxPlaneTotals, u64);
    fn aux_totals(&self) -> TxPlaneTotals;
    fn aux_wanted(&self) -> bool;
    fn aux_active(&self) -> bool;
    /// The aux transmitter is running (a PID for process planes).
    fn aux_running(&self) -> bool;
    fn aux_exited(&mut self) -> bool;
    async fn open_aux_stream(&mut self, cfg: &WfbConfig) -> bool;
    async fn close_aux_stream(&mut self);
    async fn restart_aux_stream(&mut self) -> bool;
    /// Restart every plane (after a channel change).
    async fn respawn_group(&mut self, cfg: &WfbConfig, link: Arc<Mutex<LinkStats>>) -> bool;
    async fn kill_all(&mut self);
    /// Run the data plane at `phy` (width, LDPC, STBC) over its MCS. Process
    /// planes take their PHY from the kernel interface and return `false`.
    async fn set_data_phy(&mut self, _phy: ados_link_model::hop::caps::LinkPhy) -> bool {
        false
    }
    /// The data plane's PHY over its MCS; `None` where the plane does not set
    /// its own (process planes).
    fn data_phy(&self) -> Option<ados_link_model::hop::caps::LinkPhy> {
        None
    }
}

#[async_trait::async_trait]
impl PlaneControl for RadioProcesses {
    fn data_fec(&self) -> (u8, u8) {
        RadioProcesses::data_fec(self)
    }
    fn data_mcs(&self) -> u8 {
        RadioProcesses::data_mcs(self)
    }
    async fn set_fec(&mut self, fec_k: u8, fec_n: u8) -> bool {
        RadioProcesses::set_fec(self, fec_k, fec_n).await
    }
    async fn set_mcs(&mut self, mcs: u8) -> bool {
        RadioProcesses::set_mcs(self, mcs).await
    }
    async fn set_manual_tier(&mut self, mcs: u8, fec_k: u8, fec_n: u8) -> bool {
        RadioProcesses::set_manual_tier(self, mcs, fec_k, fec_n).await
    }
    async fn apply_tx_power(&self, dbm: i8, max_dbm: i8, unrestricted: bool) -> Option<i8> {
        RadioProcesses::apply_tx_power(self, dbm, max_dbm, unrestricted).await
    }
    fn apply_counters(&self) -> ApplyCounters {
        RadioProcesses::apply_counters(self)
    }
    fn data_stats(&self) -> Arc<TxPlaneCounters> {
        RadioProcesses::data_stats(self)
    }
    fn data_tx_pid(&self) -> Option<u32> {
        RadioProcesses::data_tx_pid(self)
    }
    fn exited_plane(&mut self) -> Option<&'static str> {
        RadioProcesses::exited_plane(self)
    }
    fn control_progress(&self) -> (TxPlaneTotals, u64) {
        RadioProcesses::control_progress(self)
    }
    fn aux_totals(&self) -> TxPlaneTotals {
        RadioProcesses::aux_totals(self)
    }
    fn aux_wanted(&self) -> bool {
        RadioProcesses::aux_wanted(self)
    }
    fn aux_active(&self) -> bool {
        RadioProcesses::aux_active(self)
    }
    fn aux_running(&self) -> bool {
        RadioProcesses::aux_tx_pid(self).is_some()
    }
    fn aux_exited(&mut self) -> bool {
        RadioProcesses::aux_exited(self)
    }
    async fn open_aux_stream(&mut self, cfg: &WfbConfig) -> bool {
        RadioProcesses::open_aux_stream(self, cfg).await
    }
    async fn close_aux_stream(&mut self) {
        RadioProcesses::close_aux_stream(self).await
    }
    async fn restart_aux_stream(&mut self) -> bool {
        RadioProcesses::restart_aux_stream(self).await
    }
    async fn respawn_group(&mut self, cfg: &WfbConfig, link: Arc<Mutex<LinkStats>>) -> bool {
        RadioProcesses::respawn_group(self, cfg, link).await
    }
    async fn kill_all(&mut self) {
        RadioProcesses::kill_all(self).await
    }
}
