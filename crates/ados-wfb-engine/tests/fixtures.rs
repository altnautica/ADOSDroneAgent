//! Byte-exact checks against vectors produced by the reference FEC code,
//! libsodium and the Python link-id function (see tools/gen-vectors).

use ados_wfb_engine::fec::Fec;
use ados_wfb_engine::frame::{self, FrameType};
use ados_wfb_engine::{
    derive_keys, hash_link_domain, load_keypair, seed_keypair, KeyError, KeyPair, RxConfig, RxMeta,
    WfbRx,
};
use serde::Deserialize;

fn load<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

#[derive(Deserialize)]
struct FecFixture {
    codes: Vec<FecCode>,
}

#[derive(Deserialize)]
struct FecCode {
    k: u8,
    n: u8,
    sz: usize,
    blocks: Vec<String>,
    decodes: Vec<FecDecode>,
}

#[derive(Deserialize)]
struct FecDecode {
    index: Vec<usize>,
    recovered: Vec<Recovered>,
}

#[derive(Deserialize)]
struct Recovered {
    block: usize,
    data: String,
}

#[test]
fn fec_matches_reference_encode_and_decode() {
    let fixture: FecFixture = load("fec.json");
    assert_eq!(fixture.codes.len(), 3);
    for code in fixture.codes {
        let label = format!("k={} n={}", code.k, code.n);
        let fec = Fec::new(code.k, code.n).unwrap();
        let k = usize::from(code.k);
        let blocks: Vec<Vec<u8>> = code.blocks.iter().map(|b| unhex(b)).collect();
        let mut parity = vec![Vec::new(); usize::from(code.n) - k];
        fec.encode(&blocks[..k], &mut parity, code.sz).unwrap();
        assert_eq!(parity, blocks[k..], "{label} parity");

        for dec in code.decodes {
            let inputs: Vec<&[u8]> = dec.index.iter().map(|&i| blocks[i].as_slice()).collect();
            let mut out = vec![Vec::new(); dec.recovered.len()];
            fec.decode(&inputs, &dec.index, &mut out, code.sz).unwrap();
            for (got, want) in out.iter().zip(&dec.recovered) {
                assert_eq!(*got, unhex(&want.data), "{label} index {:?}", dec.index);
                assert_eq!(*got, blocks[want.block], "{label} block {}", want.block);
            }
        }
    }
}

#[derive(Deserialize)]
struct CryptoFixture {
    keys: Keys,
    sessions: Vec<SessionCase>,
    stream: Stream,
}

#[derive(Deserialize)]
struct Keys {
    seeded: KeySet,
    password: PasswordKeys,
}

#[derive(Deserialize)]
struct KeySet {
    drone: Party,
    gs: Party,
    drone_key: String,
    gs_key: String,
}

#[derive(Deserialize)]
struct PasswordKeys {
    password: String,
    drone_key: String,
    gs_key: String,
}

#[derive(Deserialize)]
struct Party {
    seed: String,
    public: String,
    secret: String,
}

#[derive(Deserialize)]
struct SessionCase {
    name: String,
    sender: String,
    epoch: u64,
    channel_id: u32,
    fec_k: u8,
    fec_n: u8,
    packet: String,
}

#[derive(Deserialize)]
struct Stream {
    channel_id: u32,
    session: String,
    blocks: Vec<StreamBlock>,
}

#[derive(Deserialize)]
struct StreamBlock {
    payload: String,
    data: String,
    parity: String,
}

fn keypair(hex_str: &str) -> KeyPair {
    KeyPair::from_bytes(&unhex(hex_str)).unwrap()
}

fn rx_for(channel_id: u32, kp: &KeyPair) -> WfbRx {
    WfbRx::new(
        RxConfig {
            link_id: channel_id >> 8,
            radio_port: (channel_id & 0xff) as u8,
            epoch_floor: 0,
        },
        kp,
    )
}

#[test]
fn seeded_keypairs_and_key_files_match_libsodium() {
    let f: CryptoFixture = load("crypto.json");
    let s = &f.keys.seeded;
    for party in [&s.drone, &s.gs] {
        let (public, secret) = seed_keypair(&unhex(&party.seed));
        assert_eq!(public.to_vec(), unhex(&party.public));
        assert_eq!(secret.to_vec(), unhex(&party.secret));
    }
    let drone = keypair(&s.drone_key);
    let gs = keypair(&s.gs_key);
    assert_eq!(drone.public().to_vec(), unhex(&s.drone.public));
    assert_eq!(drone.peer_public, gs.public());
    assert_eq!(drone.to_bytes().to_vec(), unhex(&s.drone_key));

    let dir = std::env::temp_dir().join(format!("ados-wfb-engine-keys-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("drone.key");
    std::fs::write(&path, unhex(&s.drone_key)).unwrap();
    assert_eq!(load_keypair(&path).unwrap(), drone);
    std::fs::write(&path, &unhex(&s.drone_key)[..63]).unwrap();
    assert!(matches!(load_keypair(&path), Err(KeyError::BadLength(63))));
    let mut long = unhex(&s.drone_key);
    long.push(0);
    std::fs::write(&path, long).unwrap();
    assert!(matches!(load_keypair(&path), Err(KeyError::BadLength(65))));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn password_derived_key_files_match_libsodium() {
    let f: CryptoFixture = load("crypto.json");
    let p = &f.keys.password;
    let keys = derive_keys(&p.password).unwrap();
    assert_eq!(keys.drone.to_bytes().to_vec(), unhex(&p.drone_key));
    assert_eq!(keys.gs.to_bytes().to_vec(), unhex(&p.gs_key));
}

#[test]
fn receiver_accepts_reference_session_packets() {
    let f: CryptoFixture = load("crypto.json");
    let drone = keypair(&f.keys.seeded.drone_key);
    let gs = keypair(&f.keys.seeded.gs_key);
    for case in &f.sessions {
        let receiver = if case.sender == "drone" { &gs } else { &drone };
        let packet = unhex(&case.packet);
        let mut out = Vec::new();

        let mut rx = rx_for(case.channel_id, receiver);
        rx.on_forwarded(&packet, &RxMeta::default(), &mut out);
        rx.on_forwarded(&packet, &RxMeta::default(), &mut out);
        let stats = rx.stats();
        assert_eq!(stats.session_packets, 2, "{}", case.name);
        assert_eq!(stats.decrypt_errors, 0, "{}", case.name);
        let session = stats.session.expect("session adopted");
        assert_eq!(
            (session.epoch, session.fec_k, session.fec_n),
            (case.epoch, case.fec_k, case.fec_n),
            "{}",
            case.name
        );

        // Another plane of the same link refuses the session.
        let mut other = rx_for(case.channel_id ^ 0x40, receiver);
        other.on_forwarded(&packet, &RxMeta::default(), &mut out);
        assert_eq!(other.stats().decrypt_errors, 1, "{}", case.name);
        assert!(other.stats().session.is_none());
        assert!(out.is_empty());
    }
}

#[test]
fn receiver_decodes_reference_stream_with_fec() {
    let f: CryptoFixture = load("crypto.json");
    let gs = keypair(&f.keys.seeded.gs_key);
    let st = &f.stream;
    let mut rx = rx_for(st.channel_id, &gs);
    let wrap = |packet: &str| {
        let mut mpdu = Vec::new();
        frame::write_header(&mut mpdu, FrameType::Data, st.channel_id, 0);
        mpdu.extend_from_slice(&unhex(packet));
        mpdu
    };
    let meta = RxMeta {
        rssi_dbm: [-50, -55],
        snr_db: [25, 20],
        adapter: 3,
        tsf_us: 0,
    };
    let mut out = Vec::new();
    rx.on_frame(&wrap(&st.session), &meta, &mut out);
    // Block 0: data fragment only. Block 1: parity only. Block 2: both.
    rx.on_frame(&wrap(&st.blocks[0].data), &meta, &mut out);
    rx.on_frame(&wrap(&st.blocks[1].parity), &meta, &mut out);
    rx.on_frame(&wrap(&st.blocks[2].data), &meta, &mut out);
    rx.on_frame(&wrap(&st.blocks[2].parity), &meta, &mut out);

    let payloads: Vec<Vec<u8>> = st.blocks.iter().map(|b| unhex(&b.payload)).collect();
    assert_eq!(out, payloads);
    let stats = rx.stats();
    assert_eq!(stats.fec_recovered, 1);
    assert_eq!(stats.packets_received, 4);
    assert_eq!(stats.packets_lost, 0);
    assert_eq!(stats.antennas.len(), 2);
    assert!(stats
        .antennas
        .iter()
        .all(|a| a.adapter == 3 && a.frames == 4));
}

#[derive(Deserialize)]
struct LinkFixture {
    cases: Vec<LinkCase>,
}

#[derive(Deserialize)]
struct LinkCase {
    domain: String,
    link_id: u32,
}

#[test]
fn link_ids_match_the_python_function() {
    let fixture: LinkFixture = load("link_domain.json");
    assert!(!fixture.cases.is_empty());
    for case in fixture.cases {
        assert_eq!(
            hash_link_domain(&case.domain),
            case.link_id,
            "{:?}",
            case.domain
        );
    }
}
