use std::future::Future;
use std::pin::Pin;

use super::*;

/// Longest wait honoured before a follow. The drone's countdown is three
/// seconds from its first announce; anything longer is a malformed or forged
/// frame, so the retune happens at the cap rather than being parked.
pub(super) const MAX_FOLLOW_WAIT: Duration = Duration::from_secs(3);

/// How long after a follow the drone must be heard on the new channel before the
/// ground station reverts to the channel it left.
pub const FOLLOW_VERIFY_WINDOW: Duration = Duration::from_secs(5);

/// Why a verified HopAnnounce is not followed, or `None` to follow it.
///
/// The ground station acks only an announce it can carry out. An ack commits
/// the drone to the hop, so acking one this station then cannot follow is what
/// split drone and ground onto different channels:
///
/// * more than one registered slot: the one receive radio serves the whole
///   fleet, so following one drone's hop strands every other drone;
/// * no resolved receive interface: there is nothing to retune;
/// * a target outside the adapter's permitted channel set (an empty set means
///   it could not be read, which does not restrict).
///
/// With several radio groups no hop is followed at all, whoever announces it:
/// the channel it names is likely another group's.
pub fn hop_follow_refusal(
    fleet_slots: usize,
    iface_resolved: bool,
    permitted: &std::collections::BTreeSet<u8>,
    channel: u8,
) -> Option<&'static str> {
    if fleet_slots > 1 {
        return Some("fleet_hop_refused");
    }
    if !iface_resolved {
        return Some("no_receive_iface");
    }
    if !permitted.is_empty() && !permitted.contains(&channel) {
        return Some("channel_not_permitted");
    }
    None
}

impl HopFollower {
    pub fn new(setter: Arc<dyn ChannelSetter>, radio_group: crate::wfb_rx::RadioGroup) -> Self {
        Self {
            setter,
            radio_group,
            valid: Arc::new(Mutex::new(None)),
            control: SharedValidCounter::new(),
            pending: Arc::new(Mutex::new(None)),
            verify_window: FOLLOW_VERIFY_WINDOW,
        }
    }

    /// Point the follow verification at the current receive generation's
    /// valid-decode counter.
    pub fn set_valid_counter(&self, counter: SharedValidCounter) {
        *self.valid.lock().unwrap_or_else(|e| e.into_inner()) = Some(counter);
    }

    /// The resolved primary (transmit) interface, if any. The group setter
    /// carries every retune of it to the other receive adapters.
    async fn iface(&self) -> Option<String> {
        self.radio_group.lock().await.first().cloned()
    }

    /// Claim the follow toward `channel`. False when one is already scheduled.
    fn claim(&self, channel: u8) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if *pending == Some(channel) {
            return false;
        }
        *pending = Some(channel);
        true
    }

    fn release(&self, channel: u8) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if *pending == Some(channel) {
            *pending = None;
        }
    }

    /// Count a verified frame of the drone's toward the follow in progress.
    /// `on` is the channel the frame says the drone is on, when it says so: a
    /// frame that names another one was sent before the hop.
    fn drone_heard(&self, on: Option<u8>) {
        let target = *self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if target.is_some() && on.is_none_or(|on| Some(on) == target) {
            self.control.add(1);
        }
    }

    /// Retune `iface` to `channel` after `delay`, then verify. A follow that
    /// does not hold goes back to the channel the radio was on just before the
    /// retune, read live; `hint` (the presence cache's peer channel) stands in
    /// only when that read fails. The hint is where the drone was last heard or
    /// announced, not where this radio is: a watchdog sweep or a drone beacon
    /// can have moved it, and a revert to it landed on a channel nobody was on.
    /// With neither known the radio stays and the valid-packet watchdog owns
    /// recovery.
    pub(super) async fn follow(
        &self,
        iface: &str,
        channel: u8,
        delay: Duration,
        hint: Option<u8>,
        cache: &GsPresenceCache,
    ) -> FollowOutcome {
        tokio::time::sleep(delay.min(MAX_FOLLOW_WAIT)).await;
        let prev = self.setter.live_channel(iface).await.or(hint);
        if !self.setter.set_channel(iface, channel).await {
            tracing::warn!(interface = %iface, channel, "ground_hop_follow_retune_failed");
            self.revert(iface, prev, cache).await;
            return FollowOutcome::RevertedRetuneFailed;
        }
        tracing::info!(interface = %iface, channel, "ground_hop_follow_retuned");
        let counter = self.valid.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(counter) = counter else {
            return FollowOutcome::Followed;
        };
        let before = (counter.get(), self.control.get());
        tokio::time::sleep(self.verify_window).await;
        if counter.get() > before.0 || self.control.get() > before.1 {
            return FollowOutcome::Followed;
        }
        tracing::warn!(
            interface = %iface,
            channel,
            window_s = self.verify_window.as_secs_f64(),
            "ground_hop_follow_no_traffic_reverting"
        );
        self.revert(iface, prev, cache).await;
        FollowOutcome::RevertedNoTraffic
    }

    async fn revert(&self, iface: &str, prev: Option<u8>, cache: &GsPresenceCache) {
        let Some(prev) = prev else {
            return;
        };
        if self.setter.set_channel(iface, prev).await {
            cache.record_hop_announce(prev, "revert");
            tracing::info!(interface = %iface, channel = prev, "ground_hop_follow_reverted");
        } else {
            tracing::warn!(interface = %iface, channel = prev, "ground_hop_follow_revert_failed");
        }
    }
}

/// What dispatching a control frame needs from outside: the path a HopAck echo
/// takes back to the drone, and the channels the receive adapter may tune.
/// The listener's is loopback UDP to `wfb_tx_control` plus the adapter's
/// regulatory list; the radio's hop simulation (`tests/hop_dst`) supplies its
/// own and drives this follower unchanged.
pub trait ControlPort: Send + Sync {
    /// Echo `frame` back as the HopAck. Best effort.
    fn send_ack<'a>(&'a self, frame: &'a [u8]) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    /// The channels `iface` may tune; empty when they cannot be read (does not
    /// restrict).
    fn permitted<'a>(
        &'a self,
        iface: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::collections::BTreeSet<u8>> + Send + 'a>>;
}

/// The listener's control port: the HopAck goes from the listener socket to
/// `wfb_tx_control`'s loopback ingress.
struct UdpControlPort<'s> {
    sock: &'s UdpSocket,
    ack_target: (std::net::Ipv4Addr, u16),
}

impl ControlPort for UdpControlPort<'_> {
    fn send_ack<'a>(&'a self, frame: &'a [u8]) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Err(e) = self.sock.send_to(frame, self.ack_target).await {
                tracing::debug!(error = %e, "ground_hop_ack_send_failed");
            } else {
                tracing::info!(channel = frame[17], "ground_hop_ack_echoed");
            }
        })
    }

    fn permitted<'a>(
        &'a self,
        iface: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::collections::BTreeSet<u8>> + Send + 'a>> {
        Box::pin(ados_radio::adapter::enabled_channels(iface))
    }
}

/// Dispatch one inbound control frame: length-gate, verify, then either handle
/// a 51-byte HopAnnounce or record the peer (68-byte PresenceBeacon).
/// Extracted from `listen_loop` so the dispatch is unit-testable over real
/// loopback sockets. `sock` is the listener socket the HopAck echo is sent
/// from; `ack_target` is `wfb_tx_control`'s loopback ingress.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_control_frame(
    sock: &UdpSocket,
    frame: &[u8],
    pair_key: &[u8; 32],
    cache: &GsPresenceCache,
    own_device_id: &str,
    ack_target: (std::net::Ipv4Addr, u16),
    follower: Option<&HopFollower>,
    ctx: ControlContext,
) {
    let port = UdpControlPort { sock, ack_target };
    handle_control_frame_on(&port, frame, pair_key, cache, own_device_id, follower, ctx).await;
}

/// [`handle_control_frame`] over any [`ControlPort`]. A HopAnnounce is acked
/// only when `follower` can carry it out (see [`hop_follow_refusal`]);
/// otherwise no ack is sent, so the drone stays where it is, and the reason is
/// recorded on the hop snapshot.
pub async fn handle_control_frame_on<P: ControlPort>(
    port: &P,
    frame: &[u8],
    pair_key: &[u8; 32],
    cache: &GsPresenceCache,
    own_device_id: &str,
    follower: Option<&HopFollower>,
    ctx: ControlContext,
) {
    // Length gate first: a 51-byte frame is a HopAnnounce/HopAck, a 68-byte
    // frame is a PresenceBeacon, a 46-byte frame is a RadioCaps. The magic +
    // HMAC verify inside each parser is
    // the second gate, so a 51-byte non-hop frame (or a forged one) is dropped
    // rather than mis-routed.
    match frame.len() {
        HOP_FRAME_LEN => {
            let Some((channel, trigger)) = parse_hop_announce(frame, pair_key) else {
                return;
            };
            let delay = Duration::from_millis(hop_announce_delay_ms(frame).unwrap_or(0));
            if cache.channels_held() {
                cache.record_hop_refusal(channel, "radio_groups");
                return;
            }
            let Some(follower) = follower else {
                cache.record_hop_refusal(channel, "no_receive_iface");
                return;
            };
            let iface = follower.iface().await;
            let permitted = match iface.as_deref() {
                Some(i) => port.permitted(i).await,
                None => std::collections::BTreeSet::new(),
            };
            if let Some(reason) =
                hop_follow_refusal(ctx.fleet_slots, iface.is_some(), &permitted, channel)
            {
                cache.record_hop_refusal(channel, reason);
                tracing::info!(
                    channel,
                    trigger,
                    slot = ctx.slot,
                    fleet_slots = ctx.fleet_slots,
                    reason,
                    "ground_hop_refused"
                );
                return;
            }
            let Some(iface) = iface else { return };
            // The ack commits both sides, so it goes only after the checks
            // above. It is repeated for every announce of the same hop: the
            // drone keeps announcing until one ack gets through.
            port.send_ack(frame).await;
            if !follower.claim(channel) {
                return;
            }
            // The cache's hint, for a revert whose live channel read fails;
            // read before the cache moves it to the new channel.
            let prev = cache.peer_channel();
            cache.record_hop_announce(channel, trigger);
            // Spawned so the listener's recv loop keeps feeding the presence
            // cache through the countdown and the verification window.
            let follower = follower.clone();
            let cache = cache.clone();
            tokio::spawn(async move {
                follower.follow(&iface, channel, delay, prev, &cache).await;
                follower.release(channel);
            });
        }
        PRESENCE_FRAME_LEN => {
            let Some(peer) = verified_beacon(frame, pair_key, own_device_id) else {
                return;
            };
            if let Some(follower) = follower.filter(|_| peer.role == "drone") {
                follower.drone_heard(Some(peer.channel));
            }
            cache.record_peer(
                peer.device_id,
                peer.role,
                peer.channel,
                peer.rssi_dbm,
                ctx.slot,
            );
        }
        ados_link_model::hop::caps::RADIO_CAPS_LEN => {
            if let Some(c) = ados_link_model::hop::caps::parse_radio_caps(frame, pair_key) {
                let theirs = cache.caps().observe(c, std::time::Instant::now());
                if let Some(follower) = follower.filter(|_| theirs) {
                    follower.drone_heard(None);
                }
            }
        }
        _ => {}
    }
}

/// A PresenceBeacon that verifies under `pair_key` and is not this node's
/// own. The self-pair guard skips a beacon that carries our own device-id (the
/// emit loop's frame can loop back via wfb_rx_control's re-emit), compared on
/// the first 16 chars (the beacon device-id field is 16 bytes).
fn verified_beacon(
    frame: &[u8],
    pair_key: &[u8; 32],
    own_device_id: &str,
) -> Option<ados_link_model::hop::PeerPresence> {
    let peer = parse_presence_beacon(frame, pair_key)?;
    if !own_device_id.is_empty() {
        let own_trunc: String = own_device_id.chars().take(16).collect();
        if peer.device_id == own_trunc {
            return None;
        }
    }
    Some(peer)
}

/// Dispatch one frame decoded on the provisional lane (the default fleet's
/// first slot, on a ground off the default fleet): only a verified
/// PresenceBeacon is acted on, recorded as a provisional peer
/// ([`GsPresenceCache::record_provisional_peer`]) so enrolment sees it while
/// the watchdog's presence and channel-follow signal stay with the drone this
/// ground links with. A HopAnnounce is ignored: a drone not yet on this
/// ground's fleet does not hear its ack, and its hop is not this ground's to
/// follow.
pub fn handle_provisional_frame(
    frame: &[u8],
    pair_key: &[u8; 32],
    cache: &GsPresenceCache,
    own_device_id: &str,
) {
    if frame.len() != PRESENCE_FRAME_LEN {
        return;
    }
    if let Some(peer) = verified_beacon(frame, pair_key, own_device_id) {
        cache.record_provisional_peer(peer.device_id, peer.role, peer.channel, peer.rssi_dbm);
    }
}
