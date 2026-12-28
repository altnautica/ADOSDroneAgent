//! One hop end to end: announce, ACK wait, channel change, and the beacons that
//! tell the ground station this side arrived; the call-back announce after a
//! failed retune; and the return to the rendezvous channel.

use tokio::task::JoinSet;

use super::*;

/// How often this side beacons on a channel it just hopped to, and how many
/// times: the ground station keeps a hop only if it hears this side there within
/// 5 s, and with the camera off nothing else is on the air that often.
const ARRIVAL_INTERVAL: Duration = Duration::from_millis(500);
const ARRIVAL_BEACONS: u32 = 10;

/// Moves the radio for the hop supervisor, and records each move.
pub(super) struct Hopper<R: HopRadio> {
    pub(super) radio: Arc<R>,
    pub(super) state: Arc<tokio::sync::Mutex<HopState>>,
    /// Acked target channels, from the control-plane listener.
    pub(super) ack_rx: tokio::sync::mpsc::Receiver<u8>,
    pub(super) pair_key: [u8; 32],
    pub(super) device_id: String,
    pub(super) restart_count: Arc<AtomicU64>,
    /// The arrival beacons of the last hop. Dropped with the supervisor.
    pub(super) arrival: JoinSet<()>,
}

impl<R: HopRadio> Hopper<R> {
    /// Announce a hop to `target`, wait for the matching ACK, and on success
    /// execute the channel change (kill the radio group → `iw set channel` →
    /// respawn). Every attempt is recorded in the hop history under its
    /// trigger's label and starts the hop cooldown, one nobody acknowledged
    /// included. Shared by the periodic, reactive and manual triggers.
    ///
    /// The ground station acks only when it can follow, so an ack commits both
    /// sides. If this side then fails to retune, the ground station has moved
    /// without it: [`reannounce_back`] tells it to come back to the channel
    /// this radio is still on.
    pub(super) async fn hop(&mut self, target: u8, trigger: HopTrigger) {
        self.arrival.abort_all();
        let label = trigger.label();
        let from = {
            let mut s = self.state.lock().await;
            if !s.begin_hop() {
                tracing::info!(channel = target, trigger = label, "hop_refused_moving");
                return;
            }
            s.channel
        };
        // The flip is scheduled on this side's monotonic clock; each announce
        // carries the time remaining, so the peer schedules against its own.
        let deadline = tokio::time::Instant::now() + HOP_COUNTDOWN;
        if !announce_until_acked(
            &*self.radio,
            &mut self.ack_rx,
            &self.pair_key,
            target,
            trigger,
            deadline,
            hop_announce_rounds(),
        )
        .await
        {
            self.record(target, label, false).await;
            tracing::warn!(channel = target, trigger = label, "hop_not_acknowledged");
            return;
        }
        tokio::time::sleep_until(deadline).await;
        // A bind that opened during the countdown owns the adapter now: the bind
        // writes its sentinel seconds before it stops this unit, so the flip
        // would retune under it. Stay; a ground station that followed finds no
        // traffic on the target and reverts on its own.
        if self.radio.bind_active() {
            self.record(target, label, false).await;
            tracing::warn!(channel = target, trigger = label, "hop_flip_refused_bind");
            return;
        }
        // A silent `iw set channel` failure makes the hop outcome false even
        // when the radio respawns cleanly: a hop that landed on the old channel
        // is not a successful hop. The radio is always respawned so the link is
        // never left dead.
        let channel_ok = self.radio.set_channel(target).await;
        let spawn_ok = self.radio.respawn_group().await;
        let landed = channel_ok && spawn_ok;
        self.record(target, label, landed).await;
        let iface = self.radio.iface();
        if spawn_ok {
            self.restart_count.fetch_add(1, Ordering::Relaxed);
        } else {
            tracing::warn!(iface, channel = target, "hop_wfb_restart_failed");
        }
        if landed {
            tracing::info!(iface, channel = target, trigger = label, "hop_executed");
            self.arrival = JoinSet::new();
            self.arrival.spawn(announce_arrival(
                self.radio.clone(),
                self.device_id.clone(),
                self.pair_key,
                target,
            ));
        } else if !channel_ok {
            tracing::warn!(
                iface,
                channel = target,
                trigger = label,
                "hop_channel_unverified"
            );
            reannounce_back(
                &*self.radio,
                &mut self.ack_rx,
                &self.pair_key,
                from,
                trigger,
            )
            .await;
        }
    }

    async fn record(&self, target: u8, label: &str, ok: bool) {
        self.state.lock().await.record_hop(target, label, ok);
    }

    /// Return to the rendezvous channel. A radio already there is left alone: a
    /// retune and a respawn would interrupt the video of a drone whose ground
    /// station only stopped talking.
    pub(super) async fn return_home(&mut self) {
        self.arrival.abort_all();
        let home = self.state.lock().await.home_channel;
        if self.radio.live_channel().await == Some(home) {
            self.state.lock().await.confirm_home();
            tracing::info!(home, "hop_already_home");
            return;
        }
        tracing::info!(home, "hop_return_home");
        // Always attempt the channel set AND the respawn (never leave the radio
        // group dead), but a silent `iw set channel` failure makes the recorded
        // outcome false: respawning the radio on the wrong channel is not a
        // successful return home.
        let channel_ok = self.radio.set_channel(home).await;
        let spawn_ok = self.radio.respawn_group().await;
        if spawn_ok {
            self.restart_count.fetch_add(1, Ordering::Relaxed);
        } else {
            tracing::warn!("return_home_restart_failed");
        }
        self.state
            .lock()
            .await
            .record_return_home(channel_ok && spawn_ok);
    }
}

/// Beacon on `channel`, the one this side just hopped to.
async fn announce_arrival<C: ControlPlane>(
    control: Arc<C>,
    device_id: String,
    pair_key: [u8; 32],
    channel: u8,
) {
    for _ in 0..ARRIVAL_BEACONS {
        let pkt = build_presence_beacon(&device_id, true, channel, 0, now_unix_ms(), &pair_key);
        control.send_control(&pkt).await;
        tokio::time::sleep(ARRIVAL_INTERVAL).await;
    }
}

/// Rounds of the announce that calls the ground station back after a failed
/// retune: long enough to outlast its own no-traffic revert window, so the
/// call is heard whichever of the two brings it back first.
pub(super) const REANNOUNCE_ROUNDS: u32 = 80;

/// Call the ground station back to `channel`, the one this radio is still on.
///
/// The ground station acked and retuned; this side's retune failed. It reverts
/// on its own when no traffic arrives on the new channel, but that takes
/// seconds and a ground station that cannot verify traffic would stay. The
/// announce is the explicit instruction, and costs nothing if it went back
/// already.
pub(super) async fn reannounce_back<C: ControlPlane>(
    control: &C,
    ack_rx: &mut tokio::sync::mpsc::Receiver<u8>,
    pair_key: &[u8; 32],
    channel: u8,
    trigger: HopTrigger,
) {
    tracing::warn!(channel, "hop_retune_failed_calling_peer_back");
    let deadline = tokio::time::Instant::now() + HOP_COUNTDOWN;
    let acked = announce_until_acked(
        control,
        ack_rx,
        pair_key,
        channel,
        trigger,
        deadline,
        REANNOUNCE_ROUNDS,
    )
    .await;
    if acked {
        tracing::info!(channel, "hop_peer_called_back");
    }
}

/// Send the announce for `target` up to `rounds` times, 100 ms apart, each
/// carrying the milliseconds left until `deadline`; stop on the matching ACK.
/// Returns whether the peer acked.
pub(super) async fn announce_until_acked<C: ControlPlane>(
    control: &C,
    ack_rx: &mut tokio::sync::mpsc::Receiver<u8>,
    pair_key: &[u8; 32],
    target: u8,
    trigger: HopTrigger,
    deadline: tokio::time::Instant,
    rounds: u32,
) -> bool {
    // Drain stale acks so we only count one for THIS announce.
    while ack_rx.try_recv().is_ok() {}
    for _ in 0..rounds {
        // The deadline's clock: tokio's, as the flip's `sleep_until` reads.
        let delay = delay_until_ms(deadline.into_std(), tokio::time::Instant::now().into_std());
        let pkt = build_hop_announce(delay, target, trigger, pair_key);
        control.send_control(&pkt).await;
        if let Ok(Some(ch)) = tokio::time::timeout(hop_announce_interval(), ack_rx.recv()).await {
            if ch == target {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
#[path = "execute_tests.rs"]
mod tests;
