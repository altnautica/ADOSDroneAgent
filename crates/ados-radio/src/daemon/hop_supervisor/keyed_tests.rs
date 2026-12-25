use std::sync::Mutex as StdMutex;

use super::*;
use ados_link_model::hop::caps::{
    device_id_hash, LocalCaps, RadioCaps, FLAG_KEYED_HOP, FLAG_PEER_HEARD,
};
use ados_link_model::hop::keyed::{schedule_key, KeyedSchedule, START_LEAD};

/// Both ends hear each other and run keyed hopping.
const BOTH: u8 = FLAG_KEYED_HOP | FLAG_PEER_HEARD;

/// Records every retune; advertises as told.
struct FakeRadio {
    advertises: bool,
    retunes: StdMutex<Vec<u8>>,
}

#[async_trait]
impl KeyedRadio for FakeRadio {
    async fn advertises(&self) -> bool {
        self.advertises
    }
    async fn retune(&self, channel: u8) -> bool {
        self.retunes.lock().unwrap().push(channel);
        true
    }
}

fn peer(flags: u8) -> RadioCaps {
    let local = LocalCaps {
        widths: 0b0_0100,
        ldpc: false,
        stbc: false,
        max_nss: 1,
        hop_us: 2_000,
    };
    let mut c = RadioCaps::advertise(&local, device_id_hash("gs"), 0);
    c.flags = flags;
    c
}

fn schedule() -> KeyedSchedule {
    KeyedSchedule::new(schedule_key(&[3; 32]), &[149, 153, 157, 161, 165], 10).unwrap()
}

#[tokio::test]
async fn the_hopper_walks_the_schedule_while_both_ends_advertise_and_returns_home_after() {
    let radio = Arc::new(FakeRadio {
        advertises: true,
        retunes: StdMutex::new(Vec::new()),
    });
    let exchange = Arc::new(CapsExchange::new("drone"));
    let cancel = Shutdown::new();
    let task = {
        let (radio, exchange, cancel) = (radio.clone(), exchange.clone(), cancel.clone());
        tokio::spawn(
            async move { keyed_hopper(&*radio, &schedule(), &exchange, 149, cancel).await },
        )
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    // The peer hears this end, whose own advert says the same back.
    exchange.observe(peer(BOTH), Instant::now());
    let ready = Instant::now();
    assert_eq!(exchange.keyed_flags(ready), BOTH);
    while !exchange.keyed_active() {
        assert!(radio.retunes.lock().unwrap().is_empty(), "home until then");
        assert!(ready.elapsed() < Duration::from_secs(4), "never started");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(ready.elapsed() >= START_LEAD);
    let hopped = loop {
        let hopped = radio.retunes.lock().unwrap().clone();
        if hopped.len() >= 4 {
            break hopped;
        }
        assert!(ready.elapsed() < Duration::from_secs(8), "{hopped:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(hopped.iter().all(|c| schedule().channels().contains(c)));
    assert!(
        hopped.windows(2).all(|w| w[0] != w[1]),
        "a retune per change only: {hopped:?}"
    );

    // The peer stops advertising keyed hopping: back to the rendezvous home.
    exchange.observe(peer(0), Instant::now());
    let stopped = Instant::now();
    while exchange.keyed_active() || radio.retunes.lock().unwrap().last() != Some(&149) {
        assert!(
            stopped.elapsed() < Duration::from_secs(4),
            "never went home"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    cancel.trigger();
    task.await.unwrap();
}

#[tokio::test]
async fn the_hopper_stays_put_without_both_advertisements() {
    // A radio that does not advertise, a peer without keyed hopping, and a
    // peer that never says it hears this end.
    for (advertises, flags) in [(false, BOTH), (true, 0), (true, FLAG_KEYED_HOP)] {
        let radio = Arc::new(FakeRadio {
            advertises,
            retunes: StdMutex::new(Vec::new()),
        });
        let exchange = Arc::new(CapsExchange::new("drone"));
        exchange.enable_keyed();
        exchange.observe(peer(flags), Instant::now());
        exchange.keyed_flags(Instant::now());
        let cancel = Shutdown::new();
        let task = {
            let (radio, exchange, cancel) = (radio.clone(), exchange.clone(), cancel.clone());
            tokio::spawn(
                async move { keyed_hopper(&*radio, &schedule(), &exchange, 149, cancel).await },
            )
        };
        tokio::time::sleep(START_LEAD + Duration::from_millis(50)).await;
        assert!(!exchange.keyed_active());
        assert!(radio.retunes.lock().unwrap().is_empty());
        cancel.trigger();
        task.await.unwrap();
    }
}

#[test]
fn a_hop_set_outside_the_regulatory_set_refuses_keyed_hopping() {
    let cfg = WfbConfig {
        hop_mode: "keyed".into(),
        ..WfbConfig::default()
    };
    let key = [1u8; 32];
    assert!(keyed_schedule(&cfg, &key, &BTreeSet::new()).is_some());
    let permitted: BTreeSet<u8> = [149, 153, 157, 161].into_iter().collect();
    assert!(keyed_schedule(&cfg, &key, &permitted).is_none());
    assert!(keyed_schedule(&WfbConfig::default(), &key, &BTreeSet::new()).is_none());
}

#[test]
fn a_hop_set_without_the_rendezvous_channel_refuses_keyed_hopping() {
    let mut cfg = WfbConfig {
        hop_mode: "keyed".into(),
        rendezvous_channel: Some(153),
        ..WfbConfig::default()
    };
    let key = [1u8; 32];
    assert!(keyed_schedule(&cfg, &key, &BTreeSet::new()).is_none());
    cfg.hop_set.push(153);
    assert!(keyed_schedule(&cfg, &key, &BTreeSet::new()).is_some());
}
