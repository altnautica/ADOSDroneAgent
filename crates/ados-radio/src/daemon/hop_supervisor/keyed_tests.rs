use std::sync::Mutex as StdMutex;

use super::*;
use crate::hop::caps::{device_id_hash, LocalCaps, RadioCaps, FLAG_KEYED_HOP};
use crate::hop::keyed::{schedule_key, KeyedSchedule};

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
    exchange.observe(peer(FLAG_KEYED_HOP), Instant::now());
    let cancel = Shutdown::new();
    let task = {
        let (radio, exchange, cancel) = (radio.clone(), exchange.clone(), cancel.clone());
        tokio::spawn(
            async move { keyed_hopper(&*radio, &schedule(), &exchange, 149, cancel).await },
        )
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(exchange.keyed_active());
    let hopped = radio.retunes.lock().unwrap().clone();
    assert!(hopped.len() >= 4, "{hopped:?}");
    assert!(hopped.iter().all(|c| schedule().channels().contains(c)));
    assert!(
        hopped.windows(2).all(|w| w[0] != w[1]),
        "a retune per change only: {hopped:?}"
    );

    // The peer stops advertising keyed hopping: back to the rendezvous home.
    exchange.observe(peer(0), Instant::now());
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!exchange.keyed_active());
    assert_eq!(radio.retunes.lock().unwrap().last(), Some(&149));
    cancel.trigger();
    task.await.unwrap();
}

#[tokio::test]
async fn the_hopper_stays_put_without_both_advertisements() {
    for (advertises, flags) in [(false, FLAG_KEYED_HOP), (true, 0)] {
        let radio = Arc::new(FakeRadio {
            advertises,
            retunes: StdMutex::new(Vec::new()),
        });
        let exchange = Arc::new(CapsExchange::new("drone"));
        exchange.observe(peer(flags), Instant::now());
        let cancel = Shutdown::new();
        let task = {
            let (radio, exchange, cancel) = (radio.clone(), exchange.clone(), cancel.clone());
            tokio::spawn(
                async move { keyed_hopper(&*radio, &schedule(), &exchange, 149, cancel).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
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
