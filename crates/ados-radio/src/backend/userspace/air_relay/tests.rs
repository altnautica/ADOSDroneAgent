use super::*;
use ados_wfb_engine::frame::write_header;
use ados_wfb_engine::{channel_id, FrameType};

fn frame(link: u32, port: u8, seq: u16) -> Vec<u8> {
    let mut f = Vec::new();
    write_header(&mut f, FrameType::Data, channel_id(link, port), seq);
    f.extend_from_slice(b"payload");
    f
}

fn matches(f: &[u8], (mask, value): ([u8; RX_MATCH_LEN], [u8; RX_MATCH_LEN])) -> bool {
    (0..RX_MATCH_LEN).all(|i| f[i] & mask[i] == value[i])
}

fn adapter(id: u32, path: &str, state: AdapterState) -> AdapterInfo {
    AdapterInfo {
        id,
        vid: 0x0bda,
        pid: 0xa81a,
        bus_path: path.into(),
        serial: String::new(),
        rfe: 0,
        state,
    }
}

#[test]
fn the_link_filter_takes_every_port_of_one_link() {
    let upstream = link_id(7, 2);
    for port in [0u8, 1, 0x10, 0xff] {
        assert!(matches(&frame(upstream, port, 0), link_filter(upstream)));
    }
    assert!(!matches(&frame(link_id(7, 3), 0, 0), link_filter(upstream)));
    assert!(matches(&frame(link_id(7, 3), 0, 0), wfb_filter()));
}

#[test]
fn frames_go_down_from_the_upstream_drone_and_up_from_the_ground() {
    let upstream = link_id(7, 2);
    let ground = link_id(7, SLOT_GROUND);
    let (up, down) = (1, 2);
    assert_eq!(
        way(&frame(upstream, 0, 0), up, up, down, upstream),
        Some(Way::Down)
    );
    assert_eq!(
        way(&frame(ground, 1, 0), down, up, down, upstream),
        Some(Way::Up)
    );
    // The wrong adapter, another drone or another fleet's ground: not ours.
    assert_eq!(way(&frame(upstream, 0, 0), down, up, down, upstream), None);
    assert_eq!(
        way(&frame(link_id(7, 3), 0, 0), up, up, down, upstream),
        None
    );
    assert_eq!(
        way(
            &frame(link_id(8, SLOT_GROUND), 1, 0),
            down,
            up,
            down,
            upstream
        ),
        None
    );
    assert_eq!(way(b"short", up, up, down, upstream), None);
    // One adapter: both directions on it.
    assert_eq!(
        way(&frame(upstream, 0, 0), up, up, up, upstream),
        Some(Way::Down)
    );
    assert_eq!(
        way(&frame(ground, 1, 0), up, up, up, upstream),
        Some(Way::Up)
    );
}

#[test]
fn a_frame_is_forwarded_once_until_it_ages_out() {
    let mut seen = Seen::default();
    let f = frame(link_id(7, 2), 0, 1);
    assert!(seen.first(&f));
    assert!(!seen.first(&f), "the same frame heard again");
    assert!(seen.first(&frame(link_id(7, 2), 0, 2)));
    for seq in 3..(SEEN as u16 + 3) {
        seen.first(&frame(link_id(7, 2), 0, seq));
    }
    assert!(seen.first(&f), "aged out of the window");
}

#[test]
fn the_relay_takes_two_adapters_or_repeats_on_one() {
    let cfg = RelayConfig::default();
    let two = [
        adapter(1, "1-1.2", AdapterState::Free),
        adapter(2, "1-1.3", AdapterState::Free),
    ];
    let (up, down) = pick_pair(&two, &cfg).unwrap();
    assert_ne!(up.id, down.id);

    let one = [adapter(1, "1-1.2", AdapterState::Free)];
    let (up, down) = pick_pair(&one, &cfg).unwrap();
    assert_eq!(up.id, down.id);

    let pinned = RelayConfig {
        upstream_adapter: "1-1.3".into(),
        downstream_adapter: "1-1.2".into(),
        ..RelayConfig::default()
    };
    let (up, down) = pick_pair(&two, &pinned).unwrap();
    assert_eq!(
        (up.bus_path.as_str(), down.bus_path.as_str()),
        ("1-1.3", "1-1.2")
    );

    let missing = RelayConfig {
        downstream_adapter: "2-1".into(),
        ..RelayConfig::default()
    };
    assert!(pick_pair(&two, &missing).is_none());
    assert!(pick_pair(&[], &cfg).is_none());
}
