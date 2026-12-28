//! Whether a radio is on the air, by asking the radio.

use super::*;

/// How long an interface's transmit counter may stay flat, *while at least one
/// station is associated*, before hostapd is judged wedged.
///
/// The station qualifier is load-bearing and not conservatism for its own sake:
/// on mac80211 beacons are emitted by the driver's beacon path and are not
/// accounted into the netdev `tx_packets` counter, so an idle AP with no client
/// legitimately shows a flat counter forever. Condemning on the counter alone
/// would restart a perfectly healthy AP every window. An associated station
/// that is receiving nothing is the case where flatness does mean a wedge.
pub(super) const TX_STALL_WINDOW: Duration = Duration::from_secs(30);

/// How long after a start the phy gets to enter AP mode with an operating
/// channel before it is judged stalled. `Type=simple` means systemctl returns
/// as soon as the fork succeeds, so its exit code says nothing about the BSS.
const SETTLE: Duration = Duration::from_secs(10);

/// What the radio says about an interface. Every field is absent rather than
/// defaulted when it could not be read: "the probe did not answer" and "the
/// probe answered, and the answer is no" are different facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RadioView {
    /// The `iw dev <iface> info` probe produced a parseable answer at all.
    pub probe_ok: bool,
    /// `AP`, `managed`, `monitor`, … as the kernel reports it.
    pub iface_type: Option<String>,
    /// The channel the phy currently holds. Present only once the BSS is up,
    /// which makes it the cheapest honest "the SSID is on the air" signal.
    pub operating_channel: Option<u16>,
}

/// Verdict of one liveness pass over a unit that is already `active`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApLiveness {
    /// The phy is in AP mode with an operating channel: the SSID is on the air.
    Radiating { channel: Option<u16> },
    /// hostapd is alive and the AP is not being served. Carries a stable reason
    /// string for the log.
    Stalled(&'static str),
    /// No usable signal. NEVER acted on: a probe that could not be made is not
    /// evidence of a fault, and restarting the AP on it would turn a missing
    /// `iw` binary into a restart loop.
    Unknown,
}

/// Last observed transmit counter on an interface and when it last moved.
#[derive(Debug, Clone, Copy)]
pub(super) struct TxSample {
    pub packets: u64,
    pub flat_since: Instant,
}

/// What a radio that is meant to serve is doing.
#[derive(Debug, Default)]
pub(super) struct Live {
    pub up: bool,
    /// The channel it is on the air on.
    pub channel: Option<u16>,
    pub error: Option<String>,
    /// When this process last started it; `None` when it was found running.
    pub started: Option<Instant>,
    pub tx: Option<TxSample>,
}

/// Parse `iw dev <iface> info`.
///
/// `probe_ok` requires a `type` line: every `iw` version prints one, so its
/// absence means the interface does not exist, the binary is missing, or the
/// call timed out — none of which is evidence about the AP.
pub fn parse_iw_info(stdout: &str) -> RadioView {
    let mut view = RadioView::default();
    for line in stdout.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("type ") {
            view.iface_type = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("channel ") {
            view.operating_channel = rest.split_whitespace().next().and_then(|c| c.parse().ok());
        }
    }
    view.probe_ok = view.iface_type.is_some();
    view
}

/// Fold one transmit-counter reading into the running baseline and report how
/// long the counter has been flat, or `None` when there is no reading.
///
/// An unreadable counter clears the baseline rather than carrying the old one
/// forward: a gap in the samples is not elapsed flatness, and treating it as
/// such would let a transient sysfs read failure age straight into a stall.
pub(super) fn observe_tx(
    slot: &mut Option<TxSample>,
    reading: Option<u64>,
    now: Instant,
) -> Option<Duration> {
    let Some(packets) = reading else {
        *slot = None;
        return None;
    };
    match slot {
        Some(prev) if prev.packets == packets => Some(now.duration_since(prev.flat_since)),
        _ => {
            *slot = Some(TxSample {
                packets,
                flat_since: now,
            });
            Some(Duration::ZERO)
        }
    }
}

impl HostapdManager {
    pub(super) async fn has_station(&self, iface: &str) -> bool {
        self.runner
            .run(&["iw", "dev", iface, "station", "dump"], SHORT_TIMEOUT)
            .await
            .stdout
            .lines()
            .any(|l| l.trim_start().starts_with("Station "))
    }

    /// Judge a radio whose unit is active. Pure observation — no restart.
    ///
    /// Order matters: the interface mode is the load-bearing assertion and the
    /// transmit delta only ever corroborates it, because a beacon does not move
    /// the netdev counter (see [`TX_STALL_WINDOW`]).
    pub(super) async fn check_liveness(&mut self, id: &str, iface: &str) -> ApLiveness {
        let info = self
            .runner
            .run(&["iw", "dev", iface, "info"], SHORT_TIMEOUT)
            .await;
        let radio = parse_iw_info(&info.stdout);
        if !info.ok() || !radio.probe_ok {
            return ApLiveness::Unknown;
        }
        if radio.iface_type.as_deref() != Some("AP") {
            return ApLiveness::Stalled("not_ap_mode");
        }
        let station = self.has_station(iface).await;
        let counter = self
            .paths
            .sysfs_net
            .join(iface)
            .join("statistics/tx_packets");
        let reading = std::fs::read_to_string(counter)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        let live = self.live.entry(id.to_string()).or_default();
        let flat_for = observe_tx(&mut live.tx, reading, Instant::now());
        if radio.operating_channel.is_none() && !station {
            // In AP mode with no channel context and nobody associated: the
            // BSS never started, so nothing is being broadcast.
            return ApLiveness::Stalled("no_operating_channel");
        }
        if station && flat_for.is_some_and(|d| d >= TX_STALL_WINDOW) {
            return ApLiveness::Stalled("tx_flat_with_stations");
        }
        ApLiveness::Radiating {
            channel: radio.operating_channel,
        }
    }

    /// Check a radio whose unit is active and record what it is doing. Returns
    /// whether hostapd has to be restarted: it had its time to come up and the
    /// radio is not serving.
    pub(super) async fn judge(&mut self, id: &str, iface: &str) -> bool {
        let verdict = self.check_liveness(id, iface).await;
        let was_up = self.live.get(id).is_some_and(|l| l.up);
        if matches!(verdict, ApLiveness::Radiating { .. }) && !was_up {
            // `ap_isolate` keeps the clients of one radio apart; this does the
            // same between two radios.
            self.runner
                .run(
                    &[
                        "ip",
                        "link",
                        "set",
                        "dev",
                        iface,
                        "type",
                        "bridge_slave",
                        "isolated",
                        "on",
                    ],
                    SHORT_TIMEOUT,
                )
                .await;
            info!(id, iface, "hotspot_radio_on_the_air");
        }
        let live = self.live.entry(id.to_string()).or_default();
        let settling = live.started.is_some_and(|at| at.elapsed() < SETTLE);
        live.up = false;
        live.channel = None;
        match verdict {
            ApLiveness::Radiating { channel } => {
                live.up = true;
                live.channel = channel;
                live.error = None;
                false
            }
            ApLiveness::Unknown => {
                live.error = Some("The Wi-Fi adapter does not answer".to_string());
                false
            }
            ApLiveness::Stalled(_) if settling => false,
            ApLiveness::Stalled(reason) => {
                warn!(id, iface, reason, "ap_not_radiating_restarting_hostapd");
                live.error = Some(format!(
                    "The hotspot did not come on the air on this adapter. See: journalctl -u {}",
                    netif::hostapd_unit(id)
                ));
                true
            }
        }
    }
}
