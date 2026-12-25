//! Recorded frames played back at a receiver: a session it has moved on from
//! must neither displace the live one nor deliver its payloads again.

use ados_wfb_engine::{
    generate_keys, FrameType, LinkKeys, OutFrame, RateSel, RxConfig, RxMeta, TxConfig, WfbRx, WfbTx,
};

const LINK_ID: u32 = 0x0100;
const PORT: u8 = 3;

fn transmitter(keys: &LinkKeys, epoch: u64) -> WfbTx {
    let cfg = TxConfig {
        link_id: LINK_ID,
        radio_port: PORT,
        fec_k: 1,
        fec_n: 2,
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
        epoch,
    };
    WfbTx::new(cfg, &keys.gs).unwrap()
}

fn receiver(keys: &LinkKeys, epoch_floor: u64) -> WfbRx {
    let cfg = RxConfig {
        link_id: LINK_ID,
        radio_port: PORT,
        epoch_floor,
    };
    WfbRx::new(cfg, &keys.drone)
}

/// The frames of `payload`, the session announcement included when due.
fn send(tx: &mut WfbTx, payload: &[u8]) -> Vec<OutFrame> {
    let mut frames = Vec::new();
    tx.push(payload, &mut frames);
    frames
}

fn receive(rx: &mut WfbRx, frames: &[OutFrame]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for f in frames {
        rx.on_frame(&f.mpdu, &RxMeta::default(), &mut out);
    }
    out
}

#[test]
fn a_recorded_older_session_is_refused_and_the_live_one_goes_on() {
    let keys = generate_keys().unwrap();
    let mut rx = receiver(&keys, 0);
    let recorded = send(&mut transmitter(&keys, 5), b"arm");
    assert_eq!(receive(&mut rx, &recorded), [b"arm"]);

    let mut live = transmitter(&keys, 6);
    assert_eq!(receive(&mut rx, &send(&mut live, b"hold")), [b"hold"]);

    assert!(receive(&mut rx, &recorded).is_empty());
    assert_eq!(rx.epoch(), 6);
    // No new announcement is due yet: the live session was never displaced.
    assert_eq!(receive(&mut rx, &send(&mut live, b"land")), [b"land"]);
}

#[test]
fn a_session_key_retired_within_one_epoch_is_refused() {
    let keys = generate_keys().unwrap();
    let mut rx = receiver(&keys, 0);
    let mut tx = transmitter(&keys, 5);
    let recorded = send(&mut tx, b"first");
    assert_eq!(receive(&mut rx, &recorded), [b"first"]);
    // Each change of the FEC ratio starts a session under the same epoch.
    for (n, payload) in [(3, b"second"), (2, b"third!")] {
        tx.set_fec(1, n).unwrap();
        assert_eq!(receive(&mut rx, &send(&mut tx, payload)), [payload]);
        assert!(receive(&mut rx, &recorded).is_empty());
    }
    assert_eq!(rx.epoch(), 5);
    assert_eq!(receive(&mut rx, &send(&mut tx, b"fourth")), [b"fourth"]);
}

#[test]
fn a_restarted_transmitter_is_accepted() {
    let keys = generate_keys().unwrap();
    let mut rx = receiver(&keys, 0);
    // The last one repeats its epoch, as a node that could not save it does.
    for epoch in [5, 6, 6] {
        let frames = send(&mut transmitter(&keys, epoch), b"up");
        assert_eq!(receive(&mut rx, &frames), [b"up"], "epoch {epoch}");
    }
}

#[test]
fn a_restarted_receiver_keeps_refusing_sessions_below_its_floor() {
    let keys = generate_keys().unwrap();
    let recorded = send(&mut transmitter(&keys, 5), b"arm");
    let mut live = transmitter(&keys, 6);
    let announced = send(&mut live, b"hold");
    let mut rx = receiver(&keys, 0);
    receive(&mut rx, &recorded);
    receive(&mut rx, &announced);

    let mut restarted = receiver(&keys, rx.epoch());
    assert!(receive(&mut restarted, &recorded).is_empty());
    assert_eq!(restarted.stats().session, None);
    // The session that set the floor is still the live one.
    assert_eq!(receive(&mut restarted, &announced), [b"hold"]);
}

#[test]
fn a_receiver_without_a_floor_takes_the_first_session_then_the_highest() {
    let keys = generate_keys().unwrap();
    let recorded = send(&mut transmitter(&keys, 5), b"old");
    let mut rx = receiver(&keys, 0);
    assert_eq!(receive(&mut rx, &recorded), [b"old"]);
    let live = send(&mut transmitter(&keys, 900), b"live");
    assert_eq!(receive(&mut rx, &live), [b"live"]);
    assert!(receive(&mut rx, &recorded).is_empty());
}
