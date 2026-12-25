//! One radio-group bring-up: the key guard, the regulatory gates, adapter
//! selection, then the backend's bring-up (monitor mode + channel, the
//! regulatory re-assert, the TX-power clamp and the plane spawn).
//! [`bring_up_group`] returns the live [`GroupCtx`] the run loop hands to the
//! group's tasks, or a [`Park`] telling the loop how long to wait before the
//! next attempt.

mod gates;
pub(crate) mod phy;

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::wfb_status::LinkState;

use crate::adapter;
use crate::backend::{BringUp, LivePlanes, RadioError, Selected};
use crate::process::PlaneHandle;
use crate::reg_gate::BRINGUP_RETRY_SECS;
use crate::watchdog::{new_counters, CounterHandle, WatchdogCounters};
use ados_link_model::config::WfbConfig;
use ados_link_model::hop::{pair_key_for, respawn_channel};
use ados_link_model::keys::{load_shared_key, wfb_tx_key, SharedKey};
use ados_link_model::link_proof::RxProof;
use ados_link_model::link_quality::LinkStats;

use super::service::Service;
use super::sidecar::{
    write_adapters_sidecar, write_stats_sidecar, AdapterInfo, ChannelTruth, RegSnapshot,
};
use super::txrate::TxRates;
use super::KEY_WAIT_INTERVAL;

/// A bring-up that did not reach a running group: wait this long (or until
/// shutdown) and start the next attempt from the top of the run loop.
pub(super) struct Park(pub(super) Duration);

/// Everything a running radio group's tasks share, produced by one successful
/// [`bring_up_group`].
pub(super) struct GroupCtx {
    pub(super) iface: String,
    pub(super) rendezvous_ch: u8,
    pub(super) bringup_ch: u8,
    pub(super) effective_tx_dbm: i8,
    pub(super) pair_key: Option<[u8; 32]>,
    pub(super) enabled_channels: Arc<BTreeSet<u8>>,
    pub(super) enabled_channels_vec: Vec<u8>,
    pub(super) rx_proof: RxProof,
    pub(super) proof_reference: Instant,
    pub(super) wanted_domain: String,
    pub(super) link: Arc<tokio::sync::Mutex<LinkStats>>,
    pub(super) counters: CounterHandle,
    pub(super) spawn_cfg: WfbConfig,
    pub(super) proc: PlaneHandle,
    pub(super) adapter_info: AdapterInfo,
    pub(super) reg_status: adapter::RegStatus,
    /// The peer's RadioCaps for this generation: the control-plane listener
    /// records them, the caps loop and the heartbeat read them.
    pub(super) caps: Arc<ados_link_model::hop::caps::CapsExchange>,
}

fn park_retry() -> Park {
    Park(Duration::from_secs(BRINGUP_RETRY_SECS))
}

/// Bring one radio group up, or park. `retained_trio` is the data-plane trio
/// the previous group was running (`None` until a group ran).
pub(super) async fn bring_up_group(
    svc: &Service<'_>,
    retained_trio: Option<(u8, u8, u8)>,
) -> Result<GroupCtx, Park> {
    let cfg = svc.cfg;
    // ── Key guard — block while unpaired ─────────────────────────────
    if !wfb_tx_key().exists() {
        tracing::info!(key = %wfb_tx_key().display(), "wfb_blocked_unpaired");
        write_stats_sidecar(
            LinkState::Unpaired,
            &ChannelTruth::configured(cfg.rendezvous_channel()),
            &RegSnapshot {
                posture: Some(svc.reg_posture.clone()),
                ..RegSnapshot::default()
            },
            svc.tx_power.requested(),
            None,
            &LinkStats::default(),
            cfg,
            svc.restart_count.load(Ordering::Relaxed),
            &WatchdogCounters::default(),
            &TxRates::default(),
            &svc.bitrate_snapshot.lock().await.clone(),
            Some(&svc.metrics),
        );
        return Err(Park(KEY_WAIT_INTERVAL));
    }

    let rendezvous_ch = cfg.rendezvous_channel();
    gates::domain_gate(svc, rendezvous_ch).await?;

    // ── Adapter selection ─────────────────────────────────────────────
    // The backend detects every adapter it can see (the full list feeds the
    // adapters sidecar), selects the one to drive, and reads the channel sets
    // the regulatory gates judge for it. The air side has no mesh carrier.
    let detection = svc.backend.detect(cfg).await;
    // Publish the full detected list so the GCS panel + the permanent-Python
    // seam see the scan verdict regardless of whether a radio was found.
    write_adapters_sidecar(&detection.scanned);
    let Some(selected) = detection.selected else {
        // No RTL injection-capable adapter could be proven. Fail LOUDLY with
        // the diagnostic counts (total detected + compatible-and-monitor),
        // and keep the sidecar's stranded-radio signal — adapter chipset
        // null, adapter_injection_ok false (a MEASURED verdict: the scan
        // ran and proved none) — so the panel shows the warning rather
        // than a false "connecting" with zero injected frames. The USB
        // link-health fields stay null: nothing enumerated.
        tracing::error!(
            total_adapters = detection.scanned.len(),
            compatible = detection.compatible,
            backend = svc.backend.kind().as_wire(),
            note = "no RTL injection-capable adapter verified; not starting TX",
            "wfb_no_injection_adapter"
        );
        write_stats_sidecar(
            LinkState::NoAdapter,
            &ChannelTruth::configured(rendezvous_ch),
            &RegSnapshot {
                posture: Some(svc.reg_posture.clone()),
                ..RegSnapshot::default()
            },
            svc.tx_power.requested(),
            // The scanned-and-none-found record: the injection verdict is
            // a measured false, not the null an unscanned rig reports.
            Some(&AdapterInfo::none_found(svc.backend.kind())),
            &LinkStats::default(),
            cfg,
            svc.restart_count.load(Ordering::Relaxed),
            &WatchdogCounters::default(),
            &TxRates::default(),
            &svc.bitrate_snapshot.lock().await.clone(),
            Some(&svc.metrics),
        );
        return Err(park_retry());
    };
    let Selected {
        adapter,
        enabled: gate_enabled,
        dfs: gate_dfs,
    } = selected;

    tracing::info!(
        iface = %adapter.ifname,
        chipset = %adapter.chipset,
        verified = adapter.verified,
        backend = svc.backend.kind().as_wire(),
        "adapter_selected"
    );

    let iface = &adapter.ifname;
    gates::channel_gate(svc, rendezvous_ch, &gate_enabled, &gate_dfs).await?;
    // The channel this bring-up tunes: the rendezvous home on a fresh start,
    // or the committed hop channel while the peer was heard recently, so a
    // respawn after a hop never splits the pair.
    let bringup_ch = respawn_channel(&*svc.hop_state.lock().await, Instant::now());
    // Whether the wanted domain permits the rendezvous channel: the regulatory
    // re-assert forces a domain only then. The bring-up gate read this set for
    // THIS adapter already; reuse it (no second `iw phy channels` call).
    let rendezvous_permitted =
        adapter::assert_reg_ready(rendezvous_ch, &gate_enabled, &gate_dfs, cfg.dfs_allowed).is_ok();
    // Bring the data plane up on the trio the previous group was running, so
    // a watchdog kill or a data-tx crash never reverts a pinned manual tier,
    // preset or adaptive step to the boot config.
    let spawn_cfg = match retained_trio {
        Some((fec_k, fec_n, mcs)) => crate::process::data_cfg_from_retained(cfg, fec_k, fec_n, mcs),
        None => cfg.clone(),
    };
    // ── Shared live link stats (fed by the stats-RX reader task) ──────
    let link = Arc::new(tokio::sync::Mutex::new(LinkStats::default()));

    // ── The backend: monitor mode + channel, the regulatory re-assert, ──
    // the TX-power clamp and the plane spawn. Each failure is logged where
    // it happens and re-enters the selection loop rather than starting a
    // dead TX.
    let up = svc
        .backend
        .bring_up(BringUp {
            cfg: &spawn_cfg,
            adapter: &adapter,
            channel: bringup_ch,
            rendezvous: rendezvous_ch,
            rendezvous_permitted,
            region: &svc.posture,
            tx_power: &svc.tx_power,
            video_queue: &svc.ladder.video_queue,
            link: link.clone(),
            events: &svc.events,
        })
        .await;
    // The record follows the radio: once the channel landed, a bring-up on
    // home after the peer went stale must not leave the hop state on the old
    // hop channel, even when a later step parks this attempt.
    if !matches!(up, Err(RadioError::ChannelNotLanded { .. })) {
        svc.hop_state.lock().await.record_bring_up(bringup_ch);
    }
    let Ok(LivePlanes {
        processes: proc,
        tx_dbm: effective_tx_dbm,
    }) = up
    else {
        return Err(park_retry());
    };

    // ── Load pair key for HMAC derivation ────────────────────────────
    // An unbound node (no key file) runs on the cold-start constant; a key
    // file that exists but cannot be read leaves the control plane with no
    // key at all, so nothing is authenticated rather than everything being
    // authenticated under a constant anyone can compute.
    let shared_key = load_shared_key();
    if let SharedKey::Unavailable(reason) = &shared_key {
        tracing::error!(%reason, "hop_pair_key_unavailable: hop and presence authentication refused");
    }
    let pair_key = pair_key_for(&shared_key);

    // ── Regulatory-enabled channel set, for the hop target filter ─────
    // Channels this adapter's reg domain forbids fail `iw set channel` with
    // -22 and split the pair onto divergent frequencies; the hop loop
    // intersects its candidates with this set. Empty = "could not
    // determine" → do not restrict. Reuse the set the regulatory gate
    // already read for this adapter bring-up (no second `iw` call). Under the
    // unrestricted posture the hop filter is disabled (empty set) so the hop
    // loop may target any in-band channel — the operator owns compliance.
    let enabled_channels = Arc::new(if svc.unrestricted {
        BTreeSet::new()
    } else {
        gate_enabled
    });
    // The permitted-set Vec the heartbeat surfaces in every sidecar (the
    // ordered enabled channels). Cloned once here, reused each tick.
    let enabled_channels_vec: Vec<u8> = enabled_channels.iter().copied().collect();

    // ── Received-side link proof (the drone's received-side signal) ───
    // A transmit-only end has no decode stats of its own, so `channel_locked`
    // and `rf_unverified` are derived from whether a verified return signal
    // (a control-plane ack or a peer beacon) was heard recently. The control-
    // plane listener records proof; the heartbeat reads it. The monotonic
    // `reference` is the shared origin all observations are measured against.
    let rx_proof = RxProof::new();
    let proof_reference = Instant::now();
    // Runtime operating channel (process-lifetime, hoisted above the respawn
    // loop): the channel this bring-up landed on. The hop supervisor updates
    // it on a committed move; the heartbeat reads it for `operating_channel`.
    svc.operating_channel
        .store(bringup_ch as u64, Ordering::Relaxed);
    // The wanted regulatory domain, resolved once (constant for this bring-up)
    // so the heartbeat's cheap live read can report verified vs unverified.
    // Region → the pinned region; unrestricted → the configured fallback (the
    // global reconciler keeps that sane, so `verified` still means something).
    let wanted_domain = svc.region_domain.clone();

    // ── Shared watchdog counters (zombie/video-stall kills) — the same ─
    // share pattern as the link stats; the heartbeat reads these onto the
    // sidecar, the watchdogs update them on fire.
    let counters: CounterHandle = new_counters();
    let pid = { proc.lock().await.data_tx_pid().unwrap_or(0) };
    let adapter_info = AdapterInfo {
        interface: iface.clone(),
        chipset: adapter.chipset.clone(),
        injection_ok: adapter.verified,
        usb_speed_mbps: adapter.usb_speed_mbps,
        usb_degraded: adapter.usb_degraded,
        backend: Some(svc.backend.kind()),
        daemon_version: svc.backend.read_info().await.daemon_version,
    };
    // Live regulatory status for the sidecar (the wanted domain is constant
    // for this bring-up; the live read is a cheap `iw reg get`). Re-read by
    // the heartbeat each tick so a domain that changes under the radio
    // surfaces, but seeded here so the first `connecting` sidecar is truthful.
    let reg_status = adapter::read_reg_status(&wanted_domain).await;
    let reg_snapshot = RegSnapshot {
        domain: reg_status.domain.clone(),
        verified: reg_status.verified,
        enabled_channels: enabled_channels_vec.clone(),
        posture: Some(svc.reg_posture.clone()),
    };
    write_stats_sidecar(
        LinkState::Connecting,
        &ChannelTruth::configured(rendezvous_ch),
        &reg_snapshot,
        effective_tx_dbm,
        Some(&adapter_info),
        &LinkStats::default(),
        cfg,
        svc.restart_count.load(Ordering::Relaxed),
        &WatchdogCounters::default(),
        &TxRates::default(),
        &svc.bitrate_snapshot.lock().await.clone(),
        Some(&svc.metrics),
    );
    tracing::info!(iface, channel = rendezvous_ch, pid, "wfb_service_ready");

    Ok(GroupCtx {
        iface: iface.clone(),
        rendezvous_ch,
        bringup_ch,
        effective_tx_dbm,
        pair_key,
        enabled_channels,
        enabled_channels_vec,
        rx_proof,
        proof_reference,
        wanted_domain,
        link,
        counters,
        spawn_cfg,
        proc,
        adapter_info,
        reg_status,
        caps: Arc::new(ados_link_model::hop::caps::CapsExchange::new(
            &ados_protocol::identity::device_id(None),
        )),
    })
}
