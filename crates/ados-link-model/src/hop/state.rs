//! The drone's hop gating state, its history ring and the respawn-channel rule.

use std::time::{Duration, Instant};

use super::{now_unix, PeerPresence, HOPPING_OFF_FOR, PEER_STALE_SECS};

/// One entry in the hop history ring (the `hop-supervisor.json` `history` list).
#[derive(Debug, Clone, serde::Serialize)]
pub struct HopHistoryEntry {
    pub at: f64,
    pub from: u8,
    pub to: u8,
    pub trigger: String,
    pub ok: bool,
}

/// How long after a hop attempt the next automatic one waits.
const HOP_COOLDOWN: Duration = Duration::from_secs(30);

/// Gating state — the drone only hops after the first peer ACK is received.
#[derive(Debug, Default)]
pub struct HopState {
    /// Whether a peer has ever been seen on this link.
    pub(super) was_linked: bool,
    /// Monotonic instant of the last peer beacon received.
    pub(super) peer_last_seen: Option<Instant>,
    /// Wall-clock unix of the last peer beacon (for `peer-presence.json`).
    peer_last_seen_unix: Option<f64>,
    /// Decoded peer (device-id / role / channel / rssi) from the last beacon.
    peer: Option<PeerPresence>,
    /// Current operating channel.
    pub channel: u8,
    /// Home (rendezvous) channel: the configured one until the ground station
    /// moves this drone to another of its channels.
    pub home_channel: u8,
    /// When a hop was last attempted, landed or not: the hop cooldown counts
    /// from it.
    last_attempt_at: Option<Instant>,
    /// A hop is being announced or executed now.
    hopping: bool,
    /// This drone is moving to another channel of its ground station, or back.
    moving: bool,
    /// When the last beacon of the peer was decoded.
    peer_beacon_at: Option<Instant>,
    /// When the ground station last said that it follows no hop. `None` once it
    /// said otherwise.
    hopping_off_at: Option<Instant>,
    /// Wall-clock unix of the last hop that landed (for `hop-supervisor.json`).
    last_hop_at_unix: Option<f64>,
    /// Hop history ring (last 32 kept on read).
    history: Vec<HopHistoryEntry>,
    /// Whether a return to the rendezvous channel has succeeded since the peer
    /// was last heard. Cleared by every peer beacon.
    returned_home_this_outage: bool,
}

/// The monotonic clock every hop gate reads: tokio's, which is the system
/// monotonic clock in the service and a virtual one under a paused runtime (the
/// deterministic simulation in `tests/dst`), so peer ages and the hop cooldown
/// advance with the simulated time the rest of the supervisor runs on.
fn mono_now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// Time since `t` on [`mono_now`]'s clock.
fn since(t: Instant) -> Duration {
    mono_now().saturating_duration_since(t)
}

impl HopState {
    pub fn new(home_channel: u8) -> Self {
        Self {
            channel: home_channel,
            home_channel,
            ..Default::default()
        }
    }

    /// Record a verified PresenceBeacon from the peer (drives the link gate +
    /// the `peer-presence.json` sidecar).
    pub fn on_peer_beacon(&mut self, presence: PeerPresence) {
        self.was_linked = true;
        self.peer_last_seen = Some(mono_now());
        self.peer_last_seen_unix = Some(now_unix());
        self.hopping_off_at = self.peer_last_seen.filter(|_| presence.hopping_off);
        self.peer = Some(presence);
        self.peer_beacon_at = self.peer_last_seen;
        self.returned_home_this_outage = false;
    }

    /// When anything of the peer was last heard.
    pub fn last_heard(&self) -> Option<Instant> {
        self.peer_last_seen
    }

    /// The decoded peer, if one has been seen.
    pub fn peer(&self) -> Option<&PeerPresence> {
        self.peer.as_ref()
    }

    /// Whether the ground station keeps to fixed channels: it said so within
    /// [`HOPPING_OFF_FOR`] and has not taken it back. A hop would be announced to
    /// nobody, and the scan before it costs seconds off the air.
    pub fn hopping_off(&self) -> bool {
        self.hopping_off_at
            .is_some_and(|at| since(at) < HOPPING_OFF_FOR)
    }

    /// The last beacon decoded from the peer, and when.
    pub fn peer_beacon(&self) -> Option<(&PeerPresence, Instant)> {
        Some((self.peer.as_ref()?, self.peer_beacon_at?))
    }

    /// Wall-clock unix of the last peer beacon (for the sidecar).
    pub fn peer_last_seen_unix(&self) -> Option<f64> {
        self.peer_last_seen_unix
    }

    /// Wall-clock unix of the last hop that landed (for the sidecar).
    pub fn last_hop_at_unix(&self) -> Option<f64> {
        self.last_hop_at_unix
    }

    /// The last 32 hop-history entries (the sidecar `history` list).
    pub fn history(&self) -> &[HopHistoryEntry] {
        let n = self.history.len();
        &self.history[n.saturating_sub(32)..]
    }

    /// Record any other authenticated frame from the peer: a verified HopAck or
    /// RadioCaps, or an uplink packet that decoded under the session key. The
    /// peer is on this side's channel, so it is as present as a beacon would
    /// show: the link gate and the peer's age are refreshed (the decoded peer
    /// record stays the last beacon's). Beacons are 10 s apart and get lost;
    /// judged by them alone a peer that is talking could read as stale, and the
    /// return home would take the drone off the channel the peer is on.
    pub fn on_peer_heard(&mut self) {
        self.was_linked = true;
        self.peer_last_seen = Some(mono_now());
        self.peer_last_seen_unix = Some(now_unix());
        self.returned_home_this_outage = false;
    }

    /// True if the peer has been silent for more than PEER_STALE_SECS.
    pub fn peer_is_stale(&self) -> bool {
        self.peer_last_seen
            .map(|t| since(t).as_secs_f64() > PEER_STALE_SECS)
            .unwrap_or(false)
    }

    /// True if a peer beacon was decoded within the last `secs` seconds.
    ///
    /// Used to skip the periodic `iw scan` while the link is healthy: the scan
    /// locks the radio for several seconds and drops `wfb_tx` frames, so when the
    /// control plane heard the peer recently the rescan is pure waste. `false`
    /// when no peer has ever been seen.
    pub fn peer_fresh_within(&self, secs: f64) -> bool {
        self.peer_last_seen
            .map(|t| since(t).as_secs_f64() < secs)
            .unwrap_or(false)
    }

    /// Whether the hop cooldown has passed. It starts at every attempt: one the
    /// peer never acknowledged costs as long a scan and announce as one that
    /// landed, and repeating it at once would not reach the peer either.
    fn cooldown_over(&self) -> bool {
        self.last_attempt_at
            .is_none_or(|t| since(t) >= HOP_COOLDOWN)
    }

    /// True if a periodic hop is allowed: link established, peer not stale, the
    /// hop cooldown over, no channel move under way, and a station that follows.
    pub fn can_hop(&self) -> bool {
        !self.moving
            && !self.hopping_off()
            && self.was_linked
            && !self.peer_is_stale()
            && self.cooldown_over()
    }

    /// Should we return to the rendezvous channel? True once the peer has been
    /// gone for more than [`PEER_STALE_SECS`] after ever being linked, until a
    /// return succeeds.
    ///
    /// Not only when the recorded channel is off home: the record says where
    /// this side last committed, not where the radio is, and a peer that went
    /// silent may be waiting on rendezvous after a hop that half-completed. One
    /// return per outage re-asserts home on the radio itself; while off home it
    /// keeps retrying until it lands. Never while the drone is moving, which
    /// ends on one of the ground station's channels by itself.
    pub fn should_return_home(&self) -> bool {
        !self.moving
            && self.was_linked
            && self.peer_is_stale()
            && (self.channel != self.home_channel || !self.returned_home_this_outage)
    }

    /// Record the outcome of a return to the rendezvous channel. A success ends
    /// the outage's return; a failure leaves it due on the next check.
    pub fn record_return_home(&mut self, ok: bool) {
        self.record_hop(self.home_channel, "return_home", ok);
        if ok {
            self.returned_home_this_outage = true;
        }
    }

    /// Record the channel a radio-group bring-up landed on ([`respawn_channel`]:
    /// the committed hop while the peer is fresh, else the rendezvous home).
    /// The record follows the radio. Left on the old hop channel after a
    /// bring-up on home, it outlived the outage: once the peer was heard on
    /// home again nothing corrected it, so the next respawn tuned back to the
    /// old hop channel and a failed hop's call-back named a channel nobody was
    /// on.
    pub fn record_bring_up(&mut self, channel: u8) {
        self.channel = channel;
        self.hopping = false;
        self.moving = false;
    }

    /// True if a REACTIVE hop is allowed: the link was established and the hop
    /// cooldown is over. Unlike [`can_hop`](Self::can_hop), this does NOT gate on
    /// peer-freshness — a degrading link (the reactive trigger) is exactly when
    /// the peer may be going stale, and fleeing the bad channel is the point.
    pub fn reactive_allowed(&self) -> bool {
        !self.moving && !self.hopping_off() && self.was_linked && self.cooldown_over()
    }

    /// Start the hop cooldown without a hop: a scan found nowhere to go.
    pub fn start_cooldown(&mut self) {
        self.hopping = false;
        self.last_attempt_at = Some(mono_now());
    }

    /// The radio is on the rendezvous channel already: the outage's return is
    /// done without moving it.
    pub fn confirm_home(&mut self) {
        self.channel = self.home_channel;
        self.returned_home_this_outage = true;
    }

    /// A hop starts: the scan for its target or its announce goes out next.
    /// [`record_hop`](Self::record_hop) or [`start_cooldown`](Self::start_cooldown)
    /// ends it, whatever the outcome. `false` while a channel move is under way,
    /// which owns the radio.
    pub fn begin_hop(&mut self) -> bool {
        self.hopping = !self.moving;
        self.hopping
    }

    /// The drone leaves for another channel of its ground station. `false` while
    /// a hop or another move owns the radio. [`end_move`](Self::end_move) ends it.
    pub fn begin_move(&mut self) -> bool {
        if self.hopping || self.moving {
            return false;
        }
        self.moving = true;
        true
    }

    /// The move is over: the drone stays on `new_home`, or is back where it was.
    pub fn end_move(&mut self, new_home: Option<u8>) {
        self.moving = false;
        if let Some(channel) = new_home {
            self.channel = channel;
            self.home_channel = channel;
        }
    }

    /// Where the supervisor is, as the status surfaces show it: `hopping`,
    /// `locked` (the peer is there) or `searching`.
    pub fn phase(&self) -> &'static str {
        if self.hopping {
            "hopping"
        } else if self.was_linked && !self.peer_is_stale() {
            "locked"
        } else {
            "searching"
        }
    }

    /// Record a hop attempt with its trigger label and outcome (for the history
    /// ring), and start the hop cooldown. `from` is the channel before the hop.
    pub fn record_hop(&mut self, new_channel: u8, trigger: &str, ok: bool) {
        let from = self.channel;
        let now = now_unix();
        self.last_attempt_at = Some(mono_now());
        self.hopping = false;
        if ok {
            self.channel = new_channel;
            self.last_hop_at_unix = Some(now);
        }
        self.history.push(HopHistoryEntry {
            at: now,
            from,
            to: new_channel,
            trigger: trigger.to_string(),
            ok,
        });
        // Bound the ring so it cannot grow without limit (we only ever expose
        // the last 32, but keep the Vec from ballooning over a long flight).
        if self.history.len() > 128 {
            let drop = self.history.len() - 64;
            self.history.drain(..drop);
        }
    }
}

/// The channel a whole-group respawn brings the radio up on: the hopped
/// channel while the peer was heard within [`PEER_STALE_SECS`] of `now` (it is
/// waiting there, and tuning home would split the pair), otherwise the
/// rendezvous home (the same return-home rule the hop loop applies).
pub fn respawn_channel(hop: &HopState, now: Instant) -> u8 {
    let peer_fresh = hop
        .peer_last_seen
        .is_some_and(|t| now.saturating_duration_since(t).as_secs_f64() <= PEER_STALE_SECS);
    if peer_fresh {
        hop.channel
    } else {
        hop.home_channel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respawn_channel_hopped_fresh_vs_stale() {
        let now = Instant::now();
        let mut state = HopState::new(149);
        // Never linked: home.
        assert_eq!(respawn_channel(&state, now), 149);
        state.was_linked = true;
        state.channel = 157;
        // Hopped with a fresh peer: stay on the hopped channel.
        state.peer_last_seen = Some(now - Duration::from_secs(3));
        assert_eq!(respawn_channel(&state, now), 157);
        // Hopped but the peer went stale: return home.
        state.peer_last_seen = Some(now - Duration::from_secs(30));
        assert_eq!(respawn_channel(&state, now), 149);
    }

    #[test]
    fn a_bring_up_on_home_moves_the_record_so_the_next_respawn_stays_home() {
        // Hopped to 157, the peer went stale, the group came back on home.
        let now = Instant::now();
        let mut state = HopState::new(149);
        state.was_linked = true;
        state.channel = 157;
        state.peer_last_seen = Some(now - Duration::from_secs(30));
        let ch = respawn_channel(&state, now);
        assert_eq!(ch, 149);
        state.record_bring_up(ch);
        // The peer is heard on home again; a later respawn stays there.
        state.peer_last_seen = Some(now);
        assert_eq!(state.channel, 149);
        assert_eq!(respawn_channel(&state, now), 149);
    }

    #[test]
    fn hop_state_blocks_hop_before_link() {
        let state = HopState::new(149);
        assert!(!state.can_hop()); // _was_linked = false
    }

    #[test]
    fn hop_state_allows_hop_after_peer_seen() {
        let mut state = HopState::new(149);
        state.on_peer_heard();
        // Fresh peer (< 25s): can hop.
        assert!(state.can_hop());
    }

    #[test]
    fn hop_state_should_return_home_when_stale_and_off_home() {
        // Manually set was_linked + stale peer + wrong channel.
        let mut state = HopState::new(149);
        state.was_linked = true;
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(30));
        state.channel = 36; // not home
        assert!(state.should_return_home());
    }

    #[test]
    fn a_stale_peer_on_home_is_returned_once_per_outage() {
        // The record says home, but the radio may not be there: the return runs
        // once, then not again until the peer is heard and lost anew.
        let mut state = HopState::new(149);
        state.was_linked = true;
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(30));
        state.channel = 149;
        assert!(state.should_return_home());
        state.record_return_home(false);
        assert!(state.should_return_home(), "a failed return is retried");
        state.record_return_home(true);
        assert!(!state.should_return_home());

        state.on_peer_heard();
        assert!(!state.should_return_home(), "a live peer needs no return");
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(30));
        assert!(state.should_return_home(), "a new outage returns again");
    }

    #[test]
    fn off_home_a_stale_peer_keeps_the_return_due_until_it_lands() {
        let mut state = HopState::new(149);
        state.was_linked = true;
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(30));
        state.channel = 36;
        state.record_return_home(false);
        assert_eq!(state.channel, 36);
        assert!(state.should_return_home());
        state.record_return_home(true);
        assert_eq!(state.channel, 149);
        assert!(!state.should_return_home());
    }

    #[test]
    fn a_peer_ack_is_presence_so_an_acked_hop_is_not_returned_home() {
        // The peer's beacons were lost (the last one 30 s ago), then it acked a
        // hop: it is following the drone, so the return home must not fire.
        let mut state = HopState::new(149);
        state.was_linked = true;
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(30));
        assert!(state.should_return_home());
        state.on_peer_heard();
        state.record_hop(153, "reactive", true);
        assert!(!state.peer_is_stale());
        assert!(!state.should_return_home());
        assert_eq!(state.channel, 153);
    }

    #[test]
    fn peer_fresh_within_window() {
        let mut state = HopState::new(149);
        // No peer ever seen → never fresh.
        assert!(!state.peer_fresh_within(60.0));
        // A peer seen just now is fresh within 60s.
        state.on_peer_heard();
        assert!(state.peer_fresh_within(60.0));
        // A peer seen 90s ago is NOT fresh within 60s.
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs(90));
        assert!(!state.peer_fresh_within(60.0));
    }

    #[test]
    fn periodic_hop_window_is_reachable_when_skip_is_below_stale() {
        // The periodic-hop arm fires only when `can_hop()` holds (peer NOT stale,
        // i.e. seen within PEER_STALE_SECS) AND the peer is NOT fresh within the
        // supervisor's skip window. For that intersection to be non-empty the skip
        // window must be below PEER_STALE_SECS. Model a skip window at half the
        // stale threshold and a peer aged into the gap (skip < age < stale): the
        // peer passes can_hop yet is no longer "fresh", so the scan is reachable.
        let skip = PEER_STALE_SECS / 2.0;
        let age = (skip + PEER_STALE_SECS) / 2.0; // strictly between skip and stale
        let mut state = HopState::new(149);
        state.on_peer_heard();
        state.peer_last_seen = Some(Instant::now() - Duration::from_secs_f64(age));
        // Not stale → can_hop holds (was_linked set by on_peer_heard, no prior hop).
        assert!(!state.peer_is_stale());
        assert!(state.can_hop());
        // Past the skip window → the periodic scan is NOT skipped.
        assert!(!state.peer_fresh_within(skip));
    }

    #[test]
    fn on_peer_beacon_drives_link_gate_and_peer_cache() {
        let mut s = HopState::new(149);
        assert!(!s.can_hop()); // not linked yet
        s.on_peer_beacon(PeerPresence {
            device_id: "gs1".into(),
            role: "gs".into(),
            channel: 149,
            rssi_dbm: -48,
            hopping_off: false,
        });
        assert!(s.can_hop());
        assert_eq!(s.peer().unwrap().device_id, "gs1");
        assert!(s.peer_last_seen_unix().is_some());
    }

    #[test]
    fn record_hop_appends_history_and_caps_exposure_at_32() {
        let mut s = HopState::new(149);
        for i in 0..40u8 {
            s.record_hop(36 + (i % 5), "periodic", true);
        }
        // Only the last 32 are exposed even though 40 were recorded.
        assert_eq!(s.history().len(), 32);
        assert!(s.last_hop_at_unix().is_some());
    }

    #[test]
    fn a_failed_attempt_keeps_the_channel_and_is_in_the_history() {
        let mut s = HopState::new(149);
        s.record_hop(157, "reactive", false);
        assert_eq!(s.channel, 149); // failed hop does not change channel
        assert_eq!(s.history().len(), 1);
        assert!(!s.history()[0].ok);
        assert_eq!(s.history()[0].trigger, "reactive");
        assert!(s.last_hop_at_unix().is_none(), "no hop landed");
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_nobody_acknowledged_starts_the_cooldown() {
        let mut s = HopState::new(149);
        s.on_peer_heard();
        assert!(s.reactive_allowed() && s.can_hop());
        s.record_hop(157, "reactive", false);
        tokio::time::advance(Duration::from_millis(29_900)).await;
        s.on_peer_heard();
        assert!(!s.reactive_allowed() && !s.can_hop());
        tokio::time::advance(Duration::from_millis(200)).await;
        assert!(s.reactive_allowed() && s.can_hop());
    }

    #[tokio::test(start_paused = true)]
    async fn the_phase_follows_the_peer_and_the_hop() {
        let mut s = HopState::new(149);
        assert_eq!(s.phase(), "searching");
        s.on_peer_heard();
        assert_eq!(s.phase(), "locked");
        assert!(s.begin_hop());
        assert_eq!(s.phase(), "hopping");
        s.record_hop(153, "manual", false);
        assert_eq!(s.phase(), "locked");
        // A radio group that dies mid-hop ends the hop with it, and a move.
        assert!(s.begin_hop());
        s.record_bring_up(149);
        assert_eq!(s.phase(), "locked");
        assert!(s.begin_move());
        s.record_bring_up(149);
        assert!(s.begin_hop());
        s.start_cooldown();
        tokio::time::advance(Duration::from_secs(26)).await;
        assert_eq!(s.phase(), "searching");
    }
}
