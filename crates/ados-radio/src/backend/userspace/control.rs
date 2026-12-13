//! [`PlaneControl`] over the userspace planes, so the command socket, the aux
//! lane, the bitrate controller and the watchdogs drive them unchanged.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::planes::UserspacePlanes;
use super::{aux_planes, Session};
use crate::config::WfbConfig;
use crate::link_quality::LinkStats;
use crate::process::{
    fec_ratio_valid, mcs_index_valid, ApplyCounters, PlaneControl, TxPlaneCounters, TxPlaneTotals,
};

const DATA_PORT: u8 = 0;
const CONTROL_PORT: u8 = 1;
const AUX_TX_PORT: u8 = 2;
const AUX_RX_PORT: u8 = 3;

/// The userspace backend's live planes and the retained data-plane trio.
pub struct UserspaceControl {
    session: Arc<Session>,
    planes: UserspacePlanes,
    cfg: WfbConfig,
    fec: (u8, u8),
    mcs: u8,
    applies: ApplyCounters,
    aux_wanted: bool,
    /// Kept so a lost daemon connection is reported as an exited plane once.
    reported_exit: bool,
    /// Survives `kill_all`: watchdogs keep reading the same totals.
    data_stats: Arc<TxPlaneCounters>,
}

impl UserspaceControl {
    pub fn new(session: Arc<Session>, planes: UserspacePlanes, cfg: WfbConfig) -> Self {
        let data_stats = planes.watchdog_stats(DATA_PORT).unwrap_or_default();
        Self {
            fec: (cfg.fec_k, cfg.fec_n),
            mcs: cfg.mcs_index,
            session,
            planes,
            cfg,
            applies: ApplyCounters::default(),
            aux_wanted: false,
            reported_exit: false,
            data_stats,
        }
    }

    pub fn planes(&self) -> &UserspacePlanes {
        &self.planes
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    fn totals(&self, port: u8) -> TxPlaneTotals {
        self.planes
            .watchdog_stats(port)
            .map(|s| s.totals())
            .unwrap_or_default()
    }

    async fn apply_fec(&mut self, k: u8, n: u8) -> bool {
        match self.planes.set_fec(DATA_PORT, k, n).await {
            Ok(()) => {
                self.fec = (k, n);
                self.applies.tx_cmd += 1;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, k, n, "userspace_set_fec_failed");
                self.applies.tx_cmd_failed += 1;
                false
            }
        }
    }

    async fn apply_mcs(&mut self, mcs: u8) {
        let mut rate = self.planes.rate();
        rate.mcs = mcs;
        self.planes.set_rate(rate).await;
        self.mcs = mcs;
        self.applies.tx_cmd += 1;
    }
}

#[async_trait::async_trait]
impl PlaneControl for UserspaceControl {
    fn data_fec(&self) -> (u8, u8) {
        self.fec
    }
    fn data_mcs(&self) -> u8 {
        self.mcs
    }
    async fn set_fec(&mut self, fec_k: u8, fec_n: u8) -> bool {
        if !fec_ratio_valid(fec_k, fec_n) {
            tracing::warn!(k = fec_k, n = fec_n, "set_fec_invalid");
            return false;
        }
        if self.fec == (fec_k, fec_n) {
            return true;
        }
        self.apply_fec(fec_k, fec_n).await
    }
    async fn set_mcs(&mut self, mcs: u8) -> bool {
        if !mcs_index_valid(mcs) {
            tracing::warn!(mcs, "set_mcs_out_of_range");
            return false;
        }
        if self.mcs != mcs {
            self.apply_mcs(mcs).await;
        }
        true
    }
    async fn set_manual_tier(&mut self, mcs: u8, fec_k: u8, fec_n: u8) -> bool {
        if !mcs_index_valid(mcs) || !fec_ratio_valid(fec_k, fec_n) {
            tracing::warn!(mcs, k = fec_k, n = fec_n, "set_manual_tier_invalid");
            return false;
        }
        if self.fec != (fec_k, fec_n) && !self.apply_fec(fec_k, fec_n).await {
            return false;
        }
        if self.mcs != mcs {
            self.apply_mcs(mcs).await;
        }
        true
    }
    async fn apply_tx_power(&self, dbm: i8, max_dbm: i8, unrestricted: bool) -> Option<i8> {
        let want = if unrestricted { dbm } else { dbm.min(max_dbm) };
        match self.session.set_tx_power(i16::from(want) * 4).await {
            Ok((applied, _readback)) => Some((applied / 4) as i8),
            Err(e) => {
                tracing::warn!(error = %e, dbm = want, "userspace_tx_power_failed");
                None
            }
        }
    }
    fn apply_counters(&self) -> ApplyCounters {
        self.applies
    }
    fn data_stats(&self) -> Arc<TxPlaneCounters> {
        Arc::clone(&self.data_stats)
    }
    fn data_tx_pid(&self) -> Option<u32> {
        None
    }
    fn exited_plane(&mut self) -> Option<&'static str> {
        if self.reported_exit {
            return None;
        }
        // A lost daemon connection or a lost adapter ends every plane: the
        // service respawns the group, which reopens the adapter once the
        // daemon offers it again.
        let exited = if self.planes.client().is_closed() {
            Some("radiod")
        } else if self.session.adapter_lost() {
            Some("radio_adapter")
        } else {
            None
        };
        self.reported_exit = exited.is_some();
        exited
    }
    fn control_progress(&self) -> (TxPlaneTotals, u64) {
        (self.totals(CONTROL_PORT), self.planes.reports())
    }
    fn aux_totals(&self) -> TxPlaneTotals {
        self.totals(AUX_TX_PORT)
    }
    fn aux_wanted(&self) -> bool {
        self.aux_wanted
    }
    fn aux_active(&self) -> bool {
        self.planes.has_plane(AUX_TX_PORT)
    }
    fn aux_running(&self) -> bool {
        self.planes.has_plane(AUX_TX_PORT)
    }
    fn aux_exited(&mut self) -> bool {
        self.aux_wanted && !self.planes.has_plane(AUX_TX_PORT)
    }
    async fn open_aux_stream(&mut self, cfg: &WfbConfig) -> bool {
        self.aux_wanted = true;
        if self.planes.has_plane(AUX_TX_PORT) {
            return true;
        }
        self.cfg = cfg.clone();
        let (tx, rx) = aux_planes(cfg);
        let ok = match self.planes.add_tx(tx).await {
            Ok(()) => self.planes.add_rx(rx).await.is_ok(),
            Err(_) => false,
        };
        if !ok {
            self.planes.remove(AUX_TX_PORT);
            self.planes.remove(AUX_RX_PORT);
            tracing::warn!("userspace_aux_open_failed");
        }
        ok
    }
    async fn close_aux_stream(&mut self) {
        self.aux_wanted = false;
        self.planes.remove(AUX_TX_PORT);
        self.planes.remove(AUX_RX_PORT);
    }
    async fn restart_aux_stream(&mut self) -> bool {
        self.planes.remove(AUX_TX_PORT);
        self.planes.remove(AUX_RX_PORT);
        let cfg = self.cfg.clone();
        self.open_aux_stream(&cfg).await
    }
    /// The planes do not depend on the channel (the backend retunes the
    /// adapter through the daemon), so a hop needs no restart.
    async fn respawn_group(&mut self, _cfg: &WfbConfig, _link: Arc<Mutex<LinkStats>>) -> bool {
        self.applies.respawn += 1;
        true
    }
    async fn kill_all(&mut self) {
        for port in [DATA_PORT, CONTROL_PORT, AUX_TX_PORT, AUX_RX_PORT] {
            self.planes.remove(port);
        }
    }
    fn data_phy(&self) -> Option<crate::hop::caps::LinkPhy> {
        self.planes.data_phy()
    }
    async fn set_data_phy(&mut self, phy: crate::hop::caps::LinkPhy) -> bool {
        if self.planes.data_phy() != Some(phy) {
            self.planes.set_data_phy(phy).await;
            tracing::info!(
                width_mhz = phy.width_mhz,
                ldpc = phy.ldpc,
                stbc = phy.stbc,
                "radio.userspace.data_phy"
            );
        }
        true
    }
}
