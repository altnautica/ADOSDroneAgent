//! What arrives over the air is untrusted: arbitrary and damaged frames must
//! never panic the receive path, and nothing but a payload the transmitter
//! sent may ever come out of it.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Instant;

use ados_wfb_engine::fec::Fec;
use ados_wfb_engine::forward::ForwardHeader;
use ados_wfb_engine::session::SessionData;
use ados_wfb_engine::{
    derive_keys, radiotap, FrameType, LinkKeys, OutFrame, RateSel, RxConfig, RxMeta, Tunnel,
    TxConfig, WfbRx, WfbTx,
};
use proptest::prelude::*;

const LINK_ID: u32 = 0x0012_3456;

/// Derived once: the key derivation is deliberately slow.
fn keys() -> &'static LinkKeys {
    static KEYS: OnceLock<LinkKeys> = OnceLock::new();
    KEYS.get_or_init(|| derive_keys("robustness").unwrap())
}

fn tx_config(k: u8, n: u8) -> TxConfig {
    TxConfig {
        link_id: LINK_ID,
        radio_port: 0,
        fec_k: k,
        fec_n: n,
        fec_timeout_ms: 0,
        frame_type: FrameType::Data,
        rate: RateSel {
            mcs: 1,
            width_mhz: 20,
            sgi: false,
            ldpc: false,
            stbc: false,
            vht: false,
        },
        epoch: 0,
    }
}

fn rx(keys: &LinkKeys) -> WfbRx {
    WfbRx::new(
        RxConfig {
            link_id: LINK_ID,
            radio_port: 0,
            epoch_floor: 0,
        },
        &keys.gs,
    )
}

const META: RxMeta = RxMeta {
    rssi_dbm: [-50, -52],
    snr_db: [25, 24],
    adapter: 0,
    tsf_us: 0,
};

/// One genuine stream: the payloads and the frames that carry them.
fn genuine(payloads: &[Vec<u8>], k: u8, n: u8) -> Vec<OutFrame> {
    let mut tx = WfbTx::new(tx_config(k, n), &keys().drone).unwrap();
    let mut frames = Vec::new();
    for p in payloads {
        tx.push(p, &mut frames);
    }
    tx.tick(Instant::now(), &mut frames);
    frames
}

/// How a damaged stream differs from the genuine one.
#[derive(Debug, Clone)]
enum Damage {
    Drop(prop::sample::Index),
    Flip(prop::sample::Index, prop::sample::Index, u8),
    Truncate(prop::sample::Index, prop::sample::Index),
    Duplicate(prop::sample::Index),
    Swap(prop::sample::Index, prop::sample::Index),
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        any::<prop::sample::Index>().prop_map(Damage::Drop),
        (
            any::<prop::sample::Index>(),
            any::<prop::sample::Index>(),
            1u8..
        )
            .prop_map(|(f, b, v)| Damage::Flip(f, b, v)),
        (any::<prop::sample::Index>(), any::<prop::sample::Index>())
            .prop_map(|(f, at)| Damage::Truncate(f, at)),
        any::<prop::sample::Index>().prop_map(Damage::Duplicate),
        (any::<prop::sample::Index>(), any::<prop::sample::Index>())
            .prop_map(|(a, b)| Damage::Swap(a, b)),
    ]
}

fn apply(frames: &mut Vec<Vec<u8>>, d: &Damage) {
    if frames.is_empty() {
        return;
    }
    let pick = |i: &prop::sample::Index, f: &Vec<Vec<u8>>| i.index(f.len());
    match d {
        Damage::Drop(i) => {
            let i = pick(i, frames);
            frames.remove(i);
        }
        Damage::Flip(f, b, v) => {
            let f = pick(f, frames);
            if !frames[f].is_empty() {
                let b = b.index(frames[f].len());
                frames[f][b] ^= v;
            }
        }
        Damage::Truncate(f, at) => {
            let f = pick(f, frames);
            let at = at.index(frames[f].len() + 1);
            frames[f].truncate(at);
        }
        Damage::Duplicate(i) => {
            let i = pick(i, frames);
            let copy = frames[i].clone();
            frames.insert(i, copy);
        }
        Damage::Swap(a, b) => {
            let (a, b) = (pick(a, frames), pick(b, frames));
            frames.swap(a, b);
        }
    }
}

fn payloads() -> impl Strategy<Value = Vec<Vec<u8>>> {
    proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..300), 1..12)
}

fn fec() -> impl Strategy<Value = (u8, u8)> {
    prop_oneof![Just((1u8, 2u8)), Just((4, 8)), Just((8, 12))]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn arbitrary_frames_yield_nothing(
        body in proptest::collection::vec(any::<u8>(), 0..600),
        with_header in any::<bool>(),
    ) {
        let keys = keys();
        let mut mpdu = Vec::new();
        if with_header {
            // A genuine header reaches the session and data decode paths.
            let real = genuine(&[vec![0u8; 8]], 1, 2);
            mpdu.extend_from_slice(&real[0].mpdu[..24]);
        }
        mpdu.extend(body);
        let mut out = Vec::new();
        rx(keys).on_frame(&mpdu, &META, &mut out);
        prop_assert!(out.is_empty());
    }

    #[test]
    fn damaged_streams_never_yield_a_payload_that_was_not_sent(
        payloads in payloads(),
        (k, n) in fec(),
        damages in proptest::collection::vec(damage(), 0..10),
    ) {
        let sent: HashSet<Vec<u8>> = payloads.iter().cloned().collect();
        let mut frames: Vec<Vec<u8>> = genuine(&payloads, k, n).into_iter().map(|f| f.mpdu).collect();
        for d in &damages {
            apply(&mut frames, d);
        }
        let keys = keys();
        let mut receiver = rx(keys);
        let mut out = Vec::new();
        for f in &frames {
            receiver.on_frame(f, &META, &mut out);
        }
        for p in &out {
            prop_assert!(sent.contains(p), "a payload nobody sent came out");
        }
        if damages.is_empty() {
            prop_assert_eq!(out, payloads);
        }
    }

    #[test]
    fn arbitrary_relay_datagrams_yield_nothing(datagram in proptest::collection::vec(any::<u8>(), 0..400)) {
        let keys = keys();
        let mut out = Vec::new();
        if let Some((hdr, packet)) = ForwardHeader::parse(&datagram) {
            rx(keys).on_forwarded(packet, &hdr.to_meta(), &mut out);
        }
        prop_assert!(out.is_empty());
    }

    #[test]
    fn arbitrary_tunnel_frames_yield_nothing(mpdu in proptest::collection::vec(any::<u8>(), 0..600)) {
        let keys = keys();
        let rx_cfg = RxConfig { link_id: LINK_ID, radio_port: 0x7f, epoch_floor: 0 };
        let mut tunnel = Tunnel::new(tx_config(1, 2), rx_cfg, &keys.gs).unwrap();
        let mut out = Vec::new();
        tunnel.on_frame(&mpdu, &META, &mut out);
        prop_assert!(out.is_empty());
    }

    #[test]
    fn arbitrary_radiotap_and_session_bytes_never_panic(buf in proptest::collection::vec(any::<u8>(), 0..128)) {
        if let Ok(rt) = radiotap::parse(&buf) {
            let _ = rt.mpdu(&buf);
        }
        let _ = SessionData::decode(&buf);
    }

    #[test]
    fn arbitrary_fec_index_sets_are_refused_or_decoded(
        (k, n) in fec(),
        index in proptest::collection::vec(0usize..16, 0..10),
        sz in 0usize..64,
        missing in 0usize..10,
    ) {
        let fec = Fec::new(k, n).unwrap();
        let inputs: Vec<Vec<u8>> = index.iter().map(|&i| vec![i as u8; sz]).collect();
        let mut out = vec![vec![0u8; sz]; missing];
        if fec.decode(&inputs, &index, &mut out, sz).is_ok() {
            prop_assert!(out.iter().all(|o| o.len() == sz));
        }
    }
}
