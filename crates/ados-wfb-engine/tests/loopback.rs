//! Engine-to-engine runs: a transmitter's frames fed straight into a receiver,
//! with and without loss.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ados_wfb_engine::wire::{IEEE80211_HEADER_LEN, PACKET_DATA};
use ados_wfb_engine::{
    generate_keys, hash_link_domain, FrameType, LinkKeys, OutFrame, RateSel, RxConfig, RxMeta,
    Tunnel, TxConfig, WfbRx, WfbTx,
};

const LINK_ID: u32 = 0x00c0_ffee;

fn rate() -> RateSel {
    RateSel {
        mcs: 1,
        width_mhz: 20,
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    }
}

fn tx_config(port: u8, k: u8, n: u8, fec_timeout_ms: u32) -> TxConfig {
    TxConfig {
        link_id: LINK_ID,
        radio_port: port,
        fec_k: k,
        fec_n: n,
        fec_timeout_ms,
        frame_type: FrameType::Data,
        rate: rate(),
        epoch: 0,
    }
}

fn plane(keys: &LinkKeys, k: u8, n: u8, fec_timeout_ms: u32) -> (WfbTx, WfbRx) {
    let tx = WfbTx::new(tx_config(0, k, n, fec_timeout_ms), &keys.drone).unwrap();
    let rx = WfbRx::new(
        RxConfig {
            link_id: LINK_ID,
            radio_port: 0,
            epoch_floor: 0,
        },
        &keys.gs,
    );
    (tx, rx)
}

/// Deterministic xorshift for payload contents and drop patterns.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn payloads(count: usize, rng: &mut Rng) -> Vec<Vec<u8>> {
    (0..count)
        .map(|i| {
            // Mix of empty, small and near-MTU payloads.
            let len = match i % 7 {
                0 => 0,
                1 => 1400,
                _ => 1 + rng.below(1200),
            };
            (0..len).map(|_| rng.next() as u8).collect()
        })
        .collect()
}

fn send_all(tx: &mut WfbTx, payloads: &[Vec<u8>]) -> Vec<OutFrame> {
    let mut frames = Vec::new();
    for p in payloads {
        tx.push(p, &mut frames);
    }
    frames
}

fn receive(rx: &mut WfbRx, frames: &[OutFrame], meta: &RxMeta) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for f in frames {
        rx.on_frame(&f.mpdu, meta, &mut out);
    }
    out
}

/// `(block_idx, fragment_idx)` of a data frame, `None` for session frames.
fn fragment_of(frame: &OutFrame) -> Option<(u64, u8)> {
    let packet = &frame.mpdu[IEEE80211_HEADER_LEN..];
    (packet[0] == PACKET_DATA).then(|| {
        let nonce = u64::from_be_bytes(packet[1..9].try_into().unwrap());
        (nonce >> 8, (nonce & 0xff) as u8)
    })
}

#[test]
fn video_plane_8_of_12_round_trips() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 8, 12, 0);
    let sent = payloads(200, &mut Rng(1));
    let frames = send_all(&mut tx, &sent);
    assert!(frames.iter().all(|f| f.rate == rate()));
    let got = receive(&mut rx, &frames, &RxMeta::default());
    assert_eq!(got, sent);
    let (ts, rs) = (tx.stats(), rx.stats());
    assert_eq!((ts.blocks, ts.parity_fragments), (25, 100));
    assert_eq!(rs.packets_outgoing, 200);
    assert_eq!(
        (rs.fec_recovered, rs.packets_lost, rs.decrypt_errors),
        (0, 0, 0)
    );
}

#[test]
fn control_plane_1_of_2_round_trips() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 1, 2, 0);
    let sent = payloads(50, &mut Rng(2));
    let frames = send_all(&mut tx, &sent);
    // Every second data frame is the parity copy; drop all primaries.
    let parity_only: Vec<OutFrame> = frames
        .into_iter()
        .filter(|f| fragment_of(f).is_none_or(|(_, frag)| frag == 1))
        .collect();
    let got = receive(&mut rx, &parity_only, &RxMeta::default());
    assert_eq!(got, sent);
    assert_eq!(rx.stats().fec_recovered, 50);
}

#[test]
fn up_to_n_minus_k_losses_per_block_are_recovered() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 8, 12, 0);
    let sent = payloads(400, &mut Rng(3));
    let frames = send_all(&mut tx, &sent);
    let mut rng = Rng(4);
    // 0..=4 distinct fragments lost per block, any of the 12.
    let mut lost_by_block: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut kept = Vec::new();
    for f in frames {
        let Some((block, frag)) = fragment_of(&f) else {
            kept.push(f);
            continue;
        };
        let lost = lost_by_block.entry(block).or_insert_with(|| {
            let losses = rng.below(5);
            let mut lost = Vec::new();
            while lost.len() < losses {
                let f = rng.below(12) as u8;
                if !lost.contains(&f) {
                    lost.push(f);
                }
            }
            lost
        });
        if !lost.contains(&frag) {
            kept.push(f);
        }
    }
    let dropped_primaries: u64 = lost_by_block
        .values()
        .map(|lost| lost.iter().filter(|&&f| f < 8).count() as u64)
        .sum();
    assert!(dropped_primaries > 0);
    let got = receive(&mut rx, &kept, &RxMeta::default());
    assert_eq!(got, sent);
    let stats = rx.stats();
    assert_eq!(stats.fec_recovered, dropped_primaries);
    assert_eq!(stats.packets_lost, 0);
}

#[test]
fn losses_beyond_parity_cost_only_that_block() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 8, 12, 0);
    let sent = payloads(48, &mut Rng(5));
    let frames = send_all(&mut tx, &sent);
    // Block 3 loses primaries 2..=6: five losses against four parity fragments.
    let kept: Vec<OutFrame> = frames
        .into_iter()
        .filter(|f| !matches!(fragment_of(f), Some((3, 2..=6))))
        .collect();
    let got = receive(&mut rx, &kept, &RxMeta::default());
    let expected: Vec<Vec<u8>> = sent
        .iter()
        .enumerate()
        .filter(|(i, _)| !(26..=30).contains(i))
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(got, expected);
    assert_eq!(rx.stats().packets_lost, 5);
}

#[test]
fn whole_lost_blocks_are_skipped_and_counted() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 1, 2, 0);
    let sent = payloads(10, &mut Rng(7));
    let frames = send_all(&mut tx, &sent);
    // Blocks 3, 4 and 5 lose both fragments, so the receiver jumps three
    // blocks at once.
    let kept: Vec<OutFrame> = frames
        .into_iter()
        .filter(|f| fragment_of(f).is_none_or(|(block, _)| !(3..=5).contains(&block)))
        .collect();
    let got = receive(&mut rx, &kept, &RxMeta::default());
    let want: Vec<Vec<u8>> = sent
        .iter()
        .enumerate()
        .filter(|(i, _)| !(3..=5).contains(i))
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(got, want);
    assert_eq!(rx.stats().packets_lost, 3);
}

#[test]
fn duplicate_frames_from_two_adapters_deliver_once() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 8, 12, 0);
    let sent = payloads(64, &mut Rng(6));
    let frames = send_all(&mut tx, &sent);
    let a = RxMeta {
        rssi_dbm: [-40, -42],
        snr_db: [30, 28],
        adapter: 1,
        tsf_us: 0,
    };
    let b = RxMeta {
        rssi_dbm: [-70, i8::MIN],
        snr_db: [5, 0],
        adapter: 2,
        tsf_us: 0,
    };
    let mut got = Vec::new();
    for f in &frames {
        rx.on_frame(&f.mpdu, &a, &mut got);
        rx.on_frame(&f.mpdu, &b, &mut got);
    }
    assert_eq!(got, sent);
    let stats = rx.stats();
    // Adapter 1 reports both chains, adapter 2 one.
    assert_eq!(stats.antennas.len(), 3);
    let data_frames = frames.iter().filter(|f| fragment_of(f).is_some()).count() as u64;
    assert!(stats.antennas.iter().all(|s| s.frames == data_frames));
}

#[test]
fn wrong_key_or_wrong_plane_delivers_nothing() {
    let keys = generate_keys().unwrap();
    let (mut tx, _) = plane(&keys, 8, 12, 0);
    let frames = send_all(&mut tx, &payloads(16, &mut Rng(7)));

    let stranger = generate_keys().unwrap();
    let mut wrong_key = WfbRx::new(
        RxConfig {
            link_id: LINK_ID,
            radio_port: 0,
            epoch_floor: 0,
        },
        &stranger.gs,
    );
    assert!(receive(&mut wrong_key, &frames, &RxMeta::default()).is_empty());
    assert_eq!(wrong_key.stats().decrypt_errors, frames.len() as u64);

    let mut other_port = WfbRx::new(
        RxConfig {
            link_id: LINK_ID,
            radio_port: 1,
            epoch_floor: 0,
        },
        &keys.gs,
    );
    assert!(receive(&mut other_port, &frames, &RxMeta::default()).is_empty());
    assert_eq!(other_port.stats().packets_all, 0);
}

#[test]
fn fec_timeout_closes_a_partial_block() {
    let keys = generate_keys().unwrap();
    let (mut tx, mut rx) = plane(&keys, 8, 12, 10);
    let sent = payloads(3, &mut Rng(8));
    let mut frames = send_all(&mut tx, &sent);
    let t0 = Instant::now();
    for step in 1..=5 {
        tx.tick(t0 + Duration::from_millis(11 * step), &mut frames);
    }
    assert_eq!(tx.stats().fec_timeouts, 5);
    assert_eq!(tx.stats().blocks, 1);
    // Losing the second payload's fragment leaves a gap only parity can fill.
    let kept: Vec<OutFrame> = frames
        .into_iter()
        .filter(|f| fragment_of(f) != Some((0, 1)))
        .collect();
    let got = receive(&mut rx, &kept, &RxMeta::default());
    assert_eq!(got, sent);
    assert_eq!(rx.stats().fec_recovered, 1);
}

#[test]
fn bind_tunnel_carries_ip_both_ways() {
    let keys = generate_keys().unwrap();
    let link_id = hash_link_domain("drone_bind");
    let cfg = |tx_port: u8, rx_port: u8| {
        (
            TxConfig {
                link_id,
                ..tx_config(tx_port, 1, 2, 0)
            },
            RxConfig {
                link_id,
                radio_port: rx_port,
                epoch_floor: 0,
            },
        )
    };
    let (dtx, drx) = cfg(0x7f, 0xff);
    let (gtx, grx) = cfg(0xff, 0x7f);
    let mut drone = Tunnel::new(dtx, drx, &keys.drone).unwrap();
    let mut gs = Tunnel::new(gtx, grx, &keys.gs).unwrap();
    let t0 = Instant::now();
    let flush = t0 + ados_wfb_engine::AGG_TIMEOUT;

    let up: Vec<Vec<u8>> = (0..5u8).map(|i| vec![0x45, i, 0, 40]).collect();
    let mut frames = Vec::new();
    for p in &up {
        drone.send(t0, p, &mut frames);
    }
    drone.tick(flush, &mut frames);
    let mut at_gs = Vec::new();
    for f in &frames {
        gs.on_frame(&f.mpdu, &RxMeta::default(), &mut at_gs);
    }
    assert_eq!(at_gs, up);

    let down = vec![vec![0x45, 0xee, 1, 2, 3]];
    frames.clear();
    gs.send(t0, &down[0], &mut frames);
    gs.tick(flush, &mut frames);
    let mut at_drone = Vec::new();
    for f in &frames {
        drone.on_frame(&f.mpdu, &RxMeta::default(), &mut at_drone);
    }
    assert_eq!(at_drone, down);
    assert_eq!(drone.stats().batches_out, 1);
    assert_eq!(gs.stats().packets_out, 5);
}
