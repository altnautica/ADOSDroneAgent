use std::sync::Mutex;

use ados_link_model::hop::{derive_pair_key, PeerPresence};

use super::*;

const HOME: u8 = 149;
const NEW: u8 = 153;

/// A radio, and the ground station's beacons as they reach it: each names its
/// channel and is heard only there.
struct FakeRadio {
    channel: Mutex<u8>,
    retunes: Mutex<Vec<u8>>,
    /// Retunes that still fail.
    refusals: Mutex<u32>,
    beacons: Mutex<Vec<u8>>,
    saved: Mutex<Vec<serde_json::Value>>,
    station_on: Vec<u8>,
    bind: bool,
    state: Arc<tokio::sync::Mutex<HopState>>,
}

#[async_trait]
impl ControlPlane for FakeRadio {
    type Port = ();
    fn iface(&self) -> &str {
        "sim0"
    }
    async fn bind_return_port(&self) -> std::io::Result<()> {
        Ok(())
    }
    async fn recv_return(&self, _: &(), _: &mut [u8]) -> std::io::Result<usize> {
        std::future::pending().await
    }
    async fn send_control(&self, pkt: &[u8]) {
        let said = parse_presence_beacon(pkt, &derive_pair_key(None)).expect("only beacons");
        self.beacons.lock().unwrap().push(said.channel);
        let on = *self.channel.lock().unwrap();
        assert_eq!(said.channel, on, "a beacon names the channel it is sent on");
        if self.station_on.contains(&on) {
            tokio::time::sleep(Duration::from_millis(1)).await;
            self.state.lock().await.on_peer_beacon(station(on));
        }
    }
    async fn live_channel(&self) -> Option<u8> {
        Some(*self.channel.lock().unwrap())
    }
}

#[async_trait]
impl HopRadio for FakeRadio {
    async fn set_channel(&self, channel: u8) -> bool {
        self.retunes.lock().unwrap().push(channel);
        let mut refusals = self.refusals.lock().unwrap();
        if *refusals > 0 && channel == HOME {
            *refusals -= 1;
            return false;
        }
        *self.channel.lock().unwrap() = channel;
        true
    }
    async fn respawn_group(&self) -> bool {
        panic!("a move keeps the radio processes running")
    }
    async fn pick_hop_target(&self, current: u8, _: Option<&BTreeSet<u8>>) -> u8 {
        current
    }
    async fn restore_monitor_if_needed(&self, _: u8) {}
    fn bind_active(&self) -> bool {
        self.bind
    }
    fn paired(&self) -> bool {
        true
    }
    fn write_sidecar(&self, name: &str, value: &serde_json::Value) {
        assert_eq!(name, RADIO_HOME_JSON);
        self.saved.lock().unwrap().push(value.clone());
    }
}

fn station(channel: u8) -> PeerPresence {
    PeerPresence {
        device_id: "gs-0001".into(),
        role: "gs".into(),
        channel,
        rssi_dbm: -50,
        hopping_off: false,
    }
}

fn drone(station_on: &[u8]) -> (FakeRadio, MoveContext) {
    let mut state = HopState::new(HOME);
    state.on_peer_beacon(station(HOME));
    let state = Arc::new(tokio::sync::Mutex::new(state));
    let radio = FakeRadio {
        channel: Mutex::new(HOME),
        retunes: Mutex::default(),
        refusals: Mutex::default(),
        beacons: Mutex::default(),
        saved: Mutex::default(),
        station_on: station_on.to_vec(),
        bind: false,
        state: state.clone(),
    };
    let ctx = MoveContext {
        pair_key: derive_pair_key(None),
        pairing_channel: HOME,
        device_id: "drone-0001".into(),
        enabled_channels: Arc::new(BTreeSet::from([HOME, NEW])),
        operating_channel: Arc::new(AtomicU64::new(u64::from(HOME))),
        state,
        caps: Arc::default(),
    };
    (radio, ctx)
}

const ACCEPTED: HopVerdict = HopVerdict::Accepted { channel: NEW };

/// Run the mover for `secs` seconds after asking it for `NEW`; its verdict.
async fn ask(radio: &FakeRadio, ctx: MoveContext, waited: Duration, secs: u64) -> HopVerdict {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (reply, verdict) = tokio::sync::oneshot::channel();
    let request = MoveRequest {
        channel: NEW,
        asked_at: tokio::time::Instant::now(),
        reply,
    };
    tx.send(request).await.unwrap();
    tokio::time::sleep(waited).await;
    let cancel = Shutdown::new();
    let stop = async {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        cancel.trigger();
    };
    tokio::join!(serve_moves(radio, ctx, rx, cancel.clone()), stop);
    verdict.await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_drone_that_hears_the_station_on_the_new_channel_makes_it_its_home() {
    let (radio, ctx) = drone(&[HOME, NEW]);
    let (state, operating) = (ctx.state.clone(), ctx.operating_channel.clone());
    assert_eq!(ask(&radio, ctx, Duration::ZERO, 20).await, ACCEPTED);
    assert_eq!(*radio.retunes.lock().unwrap(), [NEW]);
    let state = state.lock().await;
    assert_eq!((state.channel, state.home_channel), (NEW, NEW));
    assert_eq!(operating.load(Ordering::Relaxed), u64::from(NEW));
    assert_eq!(*radio.saved.lock().unwrap(), [json!({ "channel": NEW })]);
    let beacons = radio.beacons.lock().unwrap();
    assert!(beacons.len() > 10 && beacons.iter().all(|c| *c == NEW));
}

#[tokio::test(start_paused = true)]
async fn a_drone_that_hears_nothing_there_is_back_within_the_window() {
    let (radio, ctx) = drone(&[HOME]);
    *radio.refusals.lock().unwrap() = 1;
    let state = ctx.state.clone();
    let settled = async {
        let began = tokio::time::Instant::now();
        while *radio.retunes.lock().unwrap() != [NEW, HOME, HOME] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        began.elapsed()
    };
    let (took, verdict) = tokio::join!(settled, ask(&radio, ctx, Duration::ZERO, 20));
    assert_eq!(verdict, ACCEPTED);
    let due = ANSWER_GRACE + ANSWER_WINDOW + RETUNE_RETRY;
    assert!(
        took >= due && took < due + Duration::from_millis(100),
        "{took:?}"
    );
    let state = state.lock().await;
    assert_eq!((state.channel, state.home_channel), (HOME, HOME));
    assert!(state.can_hop(), "hopping goes on");
    assert!(radio.saved.lock().unwrap().is_empty());
    assert_eq!(radio.beacons.lock().unwrap().last(), Some(&HOME));
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_caller_may_be_gone_is_not_carried_out() {
    let (radio, ctx) = drone(&[HOME, NEW]);
    let late = HopVerdict::Rejected { reason: "late" };
    let waited = REQUEST_MAX_AGE + Duration::from_millis(1);
    assert_eq!(ask(&radio, ctx, waited, 20).await, late);
    assert!(radio.retunes.lock().unwrap().is_empty());

    let (radio, ctx) = drone(&[HOME, NEW]);
    let state = ctx.state.clone();
    let mut mover = Mover {
        radio: &radio,
        ctx,
        say: 0,
        away: None,
        search_after: tokio::time::Instant::now(),
    };
    let (reply, gone) = tokio::sync::oneshot::channel();
    drop(gone);
    let request = MoveRequest {
        channel: NEW,
        asked_at: tokio::time::Instant::now(),
        reply,
    };
    mover.asked(request).await;
    assert!(radio.retunes.lock().unwrap().is_empty());
    assert!(state.lock().await.begin_move(), "the radio is free again");
}

/// The station left the channel it had moved the drone to.
#[tokio::test(start_paused = true)]
async fn a_drone_whose_channel_went_silent_finds_the_station_on_its_own_one() {
    for (station_on, home) in [(&[HOME][..], HOME), (&[][..], NEW)] {
        let (radio, ctx) = drone(station_on);
        *radio.channel.lock().unwrap() = NEW;
        assert!(ctx.state.lock().await.begin_move());
        ctx.state.lock().await.end_move(Some(NEW));
        let state = ctx.state.clone();
        let (_requests, rx) = tokio::sync::mpsc::channel(1);
        let cancel = Shutdown::new();
        let watch = async {
            tokio::time::sleep(SILENCE - Duration::from_secs(1)).await;
            assert!(radio.retunes.lock().unwrap().is_empty(), "not yet");
            tokio::time::sleep(SEARCH + HOME_STAY).await;
            cancel.trigger();
        };
        tokio::join!(serve_moves(&radio, ctx, rx, cancel.clone()), watch);
        let state = state.lock().await;
        assert_eq!((state.channel, state.home_channel), (home, home));
        let retunes = radio.retunes.lock().unwrap().clone();
        if home == HOME {
            assert_eq!(retunes, [HOME]);
            assert_eq!(*radio.saved.lock().unwrap(), [json!({ "channel": HOME })]);
        } else {
            assert_eq!(retunes, [HOME, NEW], "and it will look again");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_move_and_a_hop_exclude_each_other() {
    let (radio, ctx) = drone(&[HOME, NEW]);
    let hopping = HopVerdict::Rejected { reason: "hopping" };
    assert!(ctx.state.lock().await.begin_hop());
    assert_eq!(ctx.verdict(&radio, NEW).await, hopping);
    ctx.state.lock().await.record_hop(HOME, "manual", true);

    assert_eq!(ctx.verdict(&radio, NEW).await, ACCEPTED);
    assert_eq!(ctx.verdict(&radio, NEW).await, hopping, "one at a time");
    let mut state = ctx.state.lock().await;
    assert!(!state.begin_hop());
    assert!(!state.reactive_allowed() && !state.can_hop() && !state.should_return_home());
}

#[tokio::test]
async fn a_channel_the_region_forbids_and_an_open_bind_are_refused() {
    let (mut radio, ctx) = drone(&[]);
    let refused = |reason| HopVerdict::Rejected { reason };
    assert_eq!(ctx.verdict(&radio, 36).await, refused("invalid channel"));
    radio.bind = true;
    assert_eq!(ctx.verdict(&radio, NEW).await, refused("mid-bind"));
    assert!(radio.retunes.lock().unwrap().is_empty());
}
