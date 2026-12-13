//! Byte-exact checks of the crate-private crypto against vectors produced by
//! libsodium (tests/fixtures/crypto.json, see tools/gen-vectors).

use serde::Deserialize;

use crate::crypto::{self, SessionBox, BOX_NONCE_LEN, SESSION_KEY_LEN};
use crate::session::{self, SessionData};
use crate::wire::{BLOCK_HEADER_LEN, FEC_VDM_RS};

#[derive(Deserialize)]
struct Fixture {
    keys: Keys,
    sessions: Vec<SessionCase>,
    data_packets: Vec<DataCase>,
}

#[derive(Deserialize)]
struct Keys {
    seeded: Seeded,
}

#[derive(Deserialize)]
struct Seeded {
    drone: Party,
    gs: Party,
}

#[derive(Deserialize)]
struct Party {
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
    session_key: String,
    nonce: String,
    tags: String,
    packet: String,
}

#[derive(Deserialize)]
struct DataCase {
    name: String,
    session_key: String,
    plaintext: String,
    packet: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!("../tests/fixtures/crypto.json")).unwrap()
}

fn bytes<const N: usize>(hex_str: &str) -> [u8; N] {
    hex::decode(hex_str).unwrap().try_into().unwrap()
}

#[test]
fn session_packets_match_libsodium() {
    let f = fixture();
    let (drone, gs) = (&f.keys.seeded.drone, &f.keys.seeded.gs);
    for case in &f.sessions {
        let (sender, receiver) = if case.sender == "drone" {
            (drone, gs)
        } else {
            (gs, drone)
        };
        let data = SessionData {
            epoch: case.epoch,
            channel_id: case.channel_id,
            fec_type: FEC_VDM_RS,
            fec_k: case.fec_k,
            fec_n: case.fec_n,
            session_key: bytes::<SESSION_KEY_LEN>(&case.session_key),
        };
        let packet = hex::decode(&case.packet).unwrap();

        if case.tags.is_empty() {
            let tx_box = SessionBox::new(&bytes(&sender.secret), &bytes(&receiver.public));
            let nonce = bytes::<BOX_NONCE_LEN>(&case.nonce);
            assert_eq!(
                session::seal(&data, &nonce, &tx_box),
                packet,
                "{}",
                case.name
            );
        }

        let rx_box = SessionBox::new(&bytes(&receiver.secret), &bytes(&sender.public));
        let mut scratch = Vec::new();
        let opened = session::open(&packet, &rx_box, &mut scratch).unwrap();
        assert_eq!(opened, data, "{}", case.name);

        // The sender's own box cannot open what it sealed for the peer.
        let wrong = SessionBox::new(&bytes(&sender.secret), &bytes(&sender.public));
        assert!(
            session::open(&packet, &wrong, &mut scratch).is_err(),
            "{}",
            case.name
        );
    }
}

#[test]
fn data_packets_match_libsodium() {
    for case in fixture().data_packets {
        let key = bytes::<SESSION_KEY_LEN>(&case.session_key);
        let packet = hex::decode(&case.packet).unwrap();
        let plaintext = hex::decode(&case.plaintext).unwrap();
        let header = &packet[..BLOCK_HEADER_LEN];
        let nonce: [u8; 8] = header[1..].try_into().unwrap();

        let mut sealed = plaintext.clone();
        let tag = crypto::aead_seal(&key, &nonce, header, &mut sealed);
        sealed.extend_from_slice(&tag);
        assert_eq!(sealed, packet[BLOCK_HEADER_LEN..], "{}", case.name);

        let mut opened = Vec::new();
        crypto::aead_open(
            &key,
            &nonce,
            header,
            &packet[BLOCK_HEADER_LEN..],
            &mut opened,
        )
        .unwrap();
        assert_eq!(opened, plaintext, "{}", case.name);

        // The header is authenticated: a different fragment index fails.
        let mut other_header = header.to_vec();
        other_header[8] ^= 1;
        assert!(crypto::aead_open(
            &key,
            &nonce,
            &other_header,
            &packet[BLOCK_HEADER_LEN..],
            &mut opened
        )
        .is_err());
    }
}
