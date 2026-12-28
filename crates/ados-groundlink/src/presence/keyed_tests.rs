use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::time::Instant;

use ados_link_model::hop::caps::{
    device_id_hash, slot_clock_us, LocalCaps, RadioCaps, FLAG_KEYED_HOP, FLAG_PEER_HEARD,
};
use ados_link_model::hop::keyed::START_LEAD;
use ados_radio::adapter::{DetectedAdapter, DetectionOutcome};
use ados_radio::backend::BackendKind;

use super::*;
use crate::wfb_rx::{IfaceBringUp, KernelRadio, Program};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const LOCAL: LocalCaps = LocalCaps {
    widths: 0b0_0100,
    ldpc: false,
    stbc: false,
    max_nss: 1,
    hop_us: 2_000,
};

/// A radio that advertises; the hopper asks it nothing else.
struct AdvertisingRadio;

impl GroundRadio for AdvertisingRadio {
    fn kind(&self) -> BackendKind {
        KernelRadio.kind()
    }
    fn detect<'a>(
        &'a self,
        _: &'a str,
        _: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome> {
        Box::pin(async { Default::default() })
    }
    fn present(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
    fn channel_sets<'a>(&'a self, _: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(async { Default::default() })
    }
    fn bring_up_iface<'a>(&'a self, _: &'a str, _: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn setter(&self) -> Arc<dyn ChannelSetter> {
        KernelRadio.setter()
    }
    fn rx_program(&self) -> Program {
        KernelRadio.rx_program()
    }
    fn tx_program(&self) -> Program {
        KernelRadio.tx_program()
    }
    fn release<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn local_caps(&self) -> Option<LocalCaps> {
        Some(LOCAL)
    }
}

/// Records every retune with when it was made.
#[derive(Default)]
struct Retunes(Mutex<Vec<(u8, Instant)>>);

impl ChannelSetter for Retunes {
    fn set_channel<'a>(&'a self, _: &'a str, channel: u8) -> BoxFuture<'a, bool> {
        self.0.lock().unwrap().push((channel, Instant::now()));
        Box::pin(async { true })
    }
}

/// The drone's slot clock runs this far ahead of ours here.
const DRONE_AHEAD_US: u64 = 3_333_333;

fn drone_clock(at: Instant) -> u64 {
    slot_clock_us_at(at) + DRONE_AHEAD_US
}

fn drone_advert(flags: u8, now: Instant) -> RadioCaps {
    let mut caps = RadioCaps::advertise(&LOCAL, device_id_hash("drone-a"), drone_clock(now));
    caps.flags = flags;
    caps
}

fn group() -> RadioGroup {
    Arc::new(tokio::sync::Mutex::new(vec!["1-1".to_string()]))
}

#[tokio::test]
async fn the_ground_follows_the_drones_slots_and_returns_home() {
    // A dev host has no pair key file, which reads as the cold-start key.
    let Some(key) = resolve_pair_key().0 else {
        return;
    };
    const SLOT_MS: u16 = 40;
    let set = vec![149, 157, 165];
    slot_clock_us();
    let cache = GsPresenceCache::new();
    let retunes = Arc::new(Retunes::default());
    let task = tokio::spawn(keyed_follow_loop(
        cache.clone(),
        Arc::new(AdvertisingRadio),
        retunes.clone(),
        group(),
        set.clone(),
        SLOT_MS,
        149,
    ));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let ready = Instant::now();
    let both = FLAG_KEYED_HOP | FLAG_PEER_HEARD;
    cache.caps().observe(drone_advert(both, ready), ready);
    assert_eq!(cache.caps().keyed_flags(ready), both);

    tokio::time::sleep(START_LEAD + Duration::from_millis(500)).await;
    assert!(cache.caps().keyed_active());
    let hops = std::mem::take(&mut *retunes.0.lock().unwrap());
    assert!(hops.len() >= 3, "{hops:?}");
    let s = KeyedSchedule::new(schedule_key(&key), &set, SLOT_MS).unwrap();
    let start_us = s.start_us(drone_clock(ready));
    for (channel, at) in hops {
        let clock = drone_clock(at);
        assert!(clock >= start_us);
        assert_eq!(channel, s.channel(s.slot_at(clock)));
    }

    // The drone stops hearing this station.
    let now = Instant::now();
    cache.caps().observe(drone_advert(FLAG_KEYED_HOP, now), now);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!cache.caps().keyed_active());
    assert_eq!(retunes.0.lock().unwrap().last().unwrap().0, 149);
    task.abort();
}

#[tokio::test]
async fn a_refused_hop_set_ends_the_hopper_and_is_never_advertised() {
    // Without the rendezvous channel, and with nothing to hop between.
    for set in [vec![153, 157], vec![149]] {
        let cache = GsPresenceCache::new();
        keyed_follow_loop(
            cache.clone(),
            Arc::new(AdvertisingRadio),
            Arc::new(Retunes::default()),
            group(),
            set,
            20,
            149,
        )
        .await;
        let now = Instant::now();
        let both = FLAG_KEYED_HOP | FLAG_PEER_HEARD;
        cache.caps().observe(drone_advert(both, now), now);
        assert_eq!(cache.caps().keyed_flags(now), 0);
        assert!(!cache.caps().keyed_active());
    }
}
