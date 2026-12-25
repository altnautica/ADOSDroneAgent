use std::sync::Mutex;

use super::*;
use ados_link_model::hop::{derive_pair_key, parse_hop_announce};

const HOME: u8 = 149;

/// A radio that records what is asked of it.
struct FakeRadio {
    channel: Mutex<u8>,
    /// Whether the peer acks the announces it hears, and where to.
    acks: Option<tokio::sync::mpsc::Sender<u8>>,
    /// Every channel the radio was retuned to.
    retunes: Mutex<Vec<u8>>,
    respawns: Mutex<u32>,
    /// The channels this side's beacons named.
    beacons: Mutex<Vec<u8>>,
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

    async fn recv_return(&self, _port: &(), _buf: &mut [u8]) -> std::io::Result<usize> {
        std::future::pending().await
    }

    async fn send_control(&self, pkt: &[u8]) {
        let key = derive_pair_key(None);
        if let Some((target, _)) = parse_hop_announce(pkt, &key) {
            if let Some(acks) = &self.acks {
                let _ = acks.try_send(target);
            }
        } else if let Some(p) = parse_presence_beacon(pkt, &key) {
            assert_eq!(p.role, "drone");
            self.beacons.lock().unwrap().push(p.channel);
        }
    }

    async fn live_channel(&self) -> Option<u8> {
        Some(*self.channel.lock().unwrap())
    }
}

#[async_trait]
impl HopRadio for FakeRadio {
    async fn set_channel(&self, channel: u8) -> bool {
        *self.channel.lock().unwrap() = channel;
        self.retunes.lock().unwrap().push(channel);
        true
    }

    async fn respawn_group(&self) -> bool {
        *self.respawns.lock().unwrap() += 1;
        true
    }

    async fn pick_hop_target(&self, current: u8, _enabled: Option<&BTreeSet<u8>>) -> u8 {
        current
    }

    async fn restore_monitor_if_needed(&self, _current: u8) {}

    fn bind_active(&self) -> bool {
        false
    }

    fn paired(&self) -> bool {
        true
    }

    fn write_sidecar(&self, _name: &str, _value: &serde_json::Value) {}
}

/// A hopper on `channel` whose peer is there, answering announces or not.
async fn hopper(channel: u8, peer_acks: bool) -> Hopper<FakeRadio> {
    let (ack_tx, ack_rx) = tokio::sync::mpsc::channel(8);
    let mut state = HopState::new(HOME);
    state.on_peer_heard();
    state.record_bring_up(channel);
    Hopper {
        radio: Arc::new(FakeRadio {
            channel: Mutex::new(channel),
            acks: peer_acks.then_some(ack_tx),
            retunes: Mutex::default(),
            respawns: Mutex::default(),
            beacons: Mutex::default(),
        }),
        state: Arc::new(tokio::sync::Mutex::new(state)),
        ack_rx,
        pair_key: derive_pair_key(None),
        device_id: "drone-0001".to_string(),
        restart_count: Arc::new(AtomicU64::new(0)),
        arrival: JoinSet::new(),
    }
}

/// A hop the peer never acknowledges leaves the radio alone, is in the history,
/// and is not tried again for 30 s.
#[tokio::test(start_paused = true)]
async fn an_unacknowledged_hop_starts_the_cooldown() {
    let mut h = hopper(HOME, false).await;
    assert!(h.state.lock().await.reactive_allowed());
    h.hop(153, HopTrigger::Reactive).await;
    assert!(h.radio.retunes.lock().unwrap().is_empty());
    {
        let s = h.state.lock().await;
        assert_eq!(s.channel, HOME);
        let last = s.history().last().expect("the attempt is recorded");
        assert_eq!((last.to, last.ok), (153, false));
        assert_eq!(last.trigger, "reactive");
        assert!(!s.reactive_allowed());
    }
    tokio::time::sleep(Duration::from_secs(29)).await;
    assert!(!h.state.lock().await.reactive_allowed());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(h.state.lock().await.reactive_allowed());
}

/// A drone that landed says so on the new channel, often enough for a ground
/// station that receives no video to keep the hop.
#[tokio::test(start_paused = true)]
async fn a_landed_hop_beacons_from_the_new_channel() {
    let mut h = hopper(HOME, true).await;
    h.hop(153, HopTrigger::Manual).await;
    assert_eq!(*h.radio.retunes.lock().unwrap(), [153]);
    assert_eq!(h.state.lock().await.channel, 153);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let beacons = h.radio.beacons.lock().unwrap().clone();
    assert!(beacons.len() >= 8, "{beacons:?}");
    assert!(beacons.iter().all(|&c| c == 153));
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(
        h.radio.beacons.lock().unwrap().len() <= 10,
        "the burst ends"
    );
}

/// A peer gone silent costs a drone that is already home nothing.
#[tokio::test(start_paused = true)]
async fn a_return_home_from_home_does_not_touch_the_radio() {
    let mut h = hopper(HOME, false).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(h.state.lock().await.should_return_home());
    h.return_home().await;
    assert!(h.radio.retunes.lock().unwrap().is_empty());
    assert_eq!(*h.radio.respawns.lock().unwrap(), 0);
    assert!(!h.state.lock().await.should_return_home());

    let mut away = hopper(157, false).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    away.return_home().await;
    assert_eq!(*away.radio.retunes.lock().unwrap(), [HOME]);
    assert_eq!(*away.radio.respawns.lock().unwrap(), 1);
    assert_eq!(away.state.lock().await.channel, HOME);
}
