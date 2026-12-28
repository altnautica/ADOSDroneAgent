//! Moving this drone to another radio channel of its ground station, and finding
//! the station again when its channel went quiet.
//!
//! A ground station with several radio groups has one channel per group and asks
//! a drone to change group. That is not a hop: the station does not follow, it is
//! on both channels already. So the drone goes by itself, says on the new
//! channel that it is there, and stays only if it hears the station there: a
//! verified presence beacon that names the new channel. Hearing none within
//! [`ANSWER_WINDOW`] it goes back to where it came from. Either way it then
//! beacons for a while, so the station hears where it ended up. What each side
//! does when something is lost on the way is the table in
//! `ados_control_gs::routes::gs_radio_group`.
//!
//! A drone that stays has a new home: it returns there after an outage, comes up
//! there after a restart of its radio, and leaves the channel for the front to
//! save ([`RADIO_HOME_JSON`]), which owns the config file. The radio processes
//! keep running throughout; only the adapter is retuned.
//!
//! The station may leave that home for good: its channels were changed, or it
//! runs one again. So once it has been silent for [`SILENCE`], the drone looks for
//! it on its own pairing channel for [`SEARCH`], every [`HOME_STAY`] until
//! something is heard. A station listens there for every drone that went quiet.
//!
//! It works with hopping off as well. A move and a hop never overlap: each waits
//! for the other to be over ([`HopState::begin_move`], [`HopState::begin_hop`]).

use ados_protocol::paths::RADIO_HOME_JSON;
use ados_protocol::radio_groups::{RadioHome, MOVE_SETTLES_WITHIN};

use super::*;
use crate::radio_cmd::MoveRequest;

/// How long the answer to the request has to leave over the link that is about
/// to drop.
pub const ANSWER_GRACE: Duration = Duration::from_millis(500);
/// How long the drone listens for the station on the new channel.
pub const ANSWER_WINDOW: Duration = Duration::from_secs(3);
const _: () =
    assert!(ANSWER_GRACE.as_millis() + ANSWER_WINDOW.as_millis() < MOVE_SETTLES_WITHIN.as_millis());
/// A request that waited longer than this is refused. Its caller gives up after
/// five seconds, and a drone must not leave for one who may have.
pub const REQUEST_MAX_AGE: Duration = Duration::from_secs(2);
/// How long nothing at all is heard of the station before it is looked for. Far
/// past the drone's own link-loss failsafe, which this does not touch.
pub const SILENCE: Duration = Duration::from_secs(120);
/// How long it is looked for at a time: two of its beacons fit.
pub const SEARCH: Duration = Duration::from_secs(25);
/// How long the drone listens at home between two searches.
pub const HOME_STAY: Duration = Duration::from_secs(60);
/// How often it says where it is, and how often it looks for the answer.
const BEACON_INTERVAL: Duration = Duration::from_millis(500);
const LOOK_INTERVAL: Duration = Duration::from_millis(50);
/// Beacons after it decided.
const SETTLED_BEACONS: u32 = 20;
/// Between attempts to get back on the old channel.
const RETUNE_RETRY: Duration = Duration::from_secs(2);

/// What the mover shares with the rest of the radio service.
pub struct MoveContext {
    pub pair_key: [u8; 32],
    /// This drone's own channel, whatever channel it was moved to.
    pub pairing_channel: u8,
    pub device_id: String,
    pub enabled_channels: Arc<BTreeSet<u8>>,
    pub operating_channel: Arc<AtomicU64>,
    pub state: Arc<tokio::sync::Mutex<HopState>>,
    pub caps: Arc<CapsExchange>,
}

/// Bind the mover's own control socket (retried until it binds) and serve moves
/// on the drone's radio until `cancel`.
pub(crate) async fn run_channel_moves(
    iface: &str,
    cfg: &WfbConfig,
    backend: DynBackend,
    region: Posture,
    ctx: MoveContext,
    requests: tokio::sync::mpsc::Receiver<MoveRequest>,
    cancel: Shutdown,
) {
    let Some(control) = LoopbackControl::bind(iface, backend.clone(), &cancel).await else {
        return;
    };
    let radio = LiveRadio {
        control,
        cfg: cfg.clone(),
        backend,
        region,
    };
    serve_moves(&radio, ctx, requests, cancel).await;
}

/// Serve moves and look for a lost station until `cancel`.
pub async fn serve_moves<R: HopRadio>(
    radio: &R,
    ctx: MoveContext,
    mut requests: tokio::sync::mpsc::Receiver<MoveRequest>,
    cancel: Shutdown,
) {
    let mut mover = Mover {
        radio,
        ctx,
        say: 0,
        away: None,
        search_after: tokio::time::Instant::now() + SILENCE,
    };
    let mut tick = tokio::time::interval(BEACON_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let step = async {
            tokio::select! {
                request = requests.recv() => match request {
                    Some(request) => mover.asked(request).await,
                    None => return false,
                },
                _ = tick.tick() => mover.tick().await,
            }
            true
        };
        tokio::select! {
            more = step => if !more { return },
            () = cancel.wait() => return,
        }
    }
}

/// The drone looks for its station on its pairing channel.
struct Away {
    since: tokio::time::Instant,
}

struct Mover<'a, R: HopRadio> {
    radio: &'a R,
    ctx: MoveContext,
    /// Beacons still to send from where the drone settled.
    say: u32,
    away: Option<Away>,
    /// No search before this.
    search_after: tokio::time::Instant,
}

impl<R: HopRadio> Mover<'_, R> {
    /// Answer a request, then carry it out.
    async fn asked(&mut self, request: MoveRequest) {
        let MoveRequest {
            channel,
            asked_at,
            reply,
        } = request;
        let late = asked_at.elapsed() > REQUEST_MAX_AGE;
        if !late && self.away.is_some() {
            self.come_home().await;
        }
        let verdict = if late {
            HopVerdict::Rejected { reason: "late" }
        } else {
            self.ctx.verdict(self.radio, channel).await
        };
        let accepted = matches!(verdict, HopVerdict::Accepted { .. });
        // Nobody is told that the drone goes, so it does not go.
        if reply.send(verdict).is_err() {
            if accepted {
                self.ctx.state.lock().await.end_move(None);
            }
            return;
        }
        if accepted {
            self.carry_out(channel).await;
        }
    }

    async fn carry_out(&mut self, to: u8) {
        let from = self.ctx.state.lock().await.channel;
        tokio::time::sleep(ANSWER_GRACE).await;
        // A bind that opened meanwhile owns the adapter.
        if self.radio.bind_active() {
            self.ctx.state.lock().await.end_move(None);
            return;
        }
        tracing::info!(from, to, "channel_move_started");
        let stays = self.radio.set_channel(to).await && self.answered_on(to).await;
        if stays {
            self.settle_on(to).await;
        } else {
            self.back_to(from).await;
        }
        tracing::info!(from, to, stays, "channel_move_settled");
        self.say = SETTLED_BEACONS;
    }

    /// Make `channel` this drone's home.
    async fn settle_on(&mut self, channel: u8) {
        self.ctx.state.lock().await.end_move(Some(channel));
        self.ctx.now_on(channel);
        self.radio
            .write_sidecar(RADIO_HOME_JSON, &json!(RadioHome { channel }));
    }

    /// Return to `home` after a move or a search that found nobody. The state says
    /// `home` all along, so nothing else moves the radio before it is back.
    async fn back_to(&mut self, home: u8) {
        while !self.radio.set_channel(home).await {
            tracing::warn!(home, "channel_move_return_failed_retrying");
            tokio::time::sleep(RETUNE_RETRY).await;
        }
        self.ctx.now_on(home);
        self.ctx.state.lock().await.end_move(None);
    }

    /// Say on `channel` that this drone is there until the ground station is
    /// heard on it; whether it was in time.
    async fn answered_on(&self, channel: u8) -> bool {
        let arrived = tokio::time::Instant::now();
        let mut say = tokio::time::interval(BEACON_INTERVAL);
        let mut look = tokio::time::interval(LOOK_INTERVAL);
        let window = tokio::time::sleep(ANSWER_WINDOW);
        tokio::pin!(window);
        loop {
            tokio::select! {
                _ = say.tick() => self.beacon(channel).await,
                _ = look.tick() => if self.ctx.station_on(channel, arrived).await {
                    return true;
                },
                () = &mut window => return false,
            }
        }
    }

    async fn tick(&mut self) {
        if let Some(away) = &self.away {
            let (since, pairing) = (away.since, self.ctx.pairing_channel);
            self.beacon(pairing).await;
            if self.ctx.station_on(pairing, since).await {
                tracing::info!(channel = pairing, "lost_station_found");
                self.away = None;
                self.settle_on(pairing).await;
                self.say = SETTLED_BEACONS;
            } else if since.elapsed() >= SEARCH {
                self.come_home().await;
            }
        } else if self.say > 0 {
            self.say -= 1;
            let channel = self.ctx.state.lock().await.channel;
            self.beacon(channel).await;
        } else if self.search_due().await {
            let pairing = self.ctx.pairing_channel;
            tracing::warn!(channel = pairing, "station_silent_searching");
            if self.radio.set_channel(pairing).await {
                self.ctx.now_on(pairing);
                self.away = Some(Away {
                    since: tokio::time::Instant::now(),
                });
            } else {
                self.come_home().await;
            }
        }
    }

    /// Whether the station has been silent long enough to look for it. A search
    /// that is due has begun, and holds the radio like a move.
    async fn search_due(&self) -> bool {
        let now = tokio::time::Instant::now();
        if now < self.search_after || !self.radio.paired() || self.radio.bind_active() {
            return false;
        }
        let mut state = self.ctx.state.lock().await;
        let silent = state
            .last_heard()
            .is_none_or(|at| now.into_std().saturating_duration_since(at) >= SILENCE);
        silent
            && state.home_channel != self.ctx.pairing_channel
            && !self.ctx.caps.keyed_active()
            && state.begin_move()
    }

    /// Give a search up.
    async fn come_home(&mut self) {
        self.away = None;
        let home = self.ctx.state.lock().await.home_channel;
        self.back_to(home).await;
        self.search_after = tokio::time::Instant::now() + HOME_STAY;
    }

    async fn beacon(&self, channel: u8) {
        let ctx = &self.ctx;
        let packet = build_presence_beacon(
            &ctx.device_id,
            true,
            channel,
            0,
            now_unix_ms(),
            &ctx.pair_key,
        );
        self.radio.send_control(&packet).await;
    }
}

impl MoveContext {
    /// Whether the drone goes to `to`. An accepted move has begun.
    async fn verdict<R: HopRadio>(&self, radio: &R, to: u8) -> HopVerdict {
        let reason = if !radio.paired() {
            "not paired"
        } else if radio.bind_active() {
            "mid-bind"
        } else if !self.enabled_channels.is_empty() && !self.enabled_channels.contains(&to) {
            "invalid channel"
        } else if self.caps.keyed_active() || !self.state.lock().await.begin_move() {
            "hopping"
        } else {
            return HopVerdict::Accepted { channel: to };
        };
        HopVerdict::Rejected { reason }
    }

    /// Whether the station said after `since` that it is on `channel`.
    async fn station_on(&self, channel: u8, since: tokio::time::Instant) -> bool {
        let state = self.state.lock().await;
        state
            .peer_beacon()
            .is_some_and(|(peer, at)| peer.channel == channel && at > since.into_std())
    }

    fn now_on(&self, channel: u8) {
        self.operating_channel
            .store(u64::from(channel), Ordering::Relaxed);
    }
}

#[cfg(test)]
#[path = "channel_move_tests.rs"]
mod tests;
