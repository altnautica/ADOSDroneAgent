use super::*;

/// A client's frames that find no flight controller are counted against the
/// edge they came in on, frame by frame.
#[tokio::test]
async fn client_frames_without_a_flight_controller_are_counted() {
    use crate::config::MavlinkConfig;
    use crate::param_cache::ParamCache;
    use crate::state::VehicleState;
    use ados_protocol::mavlink::ardupilotmega::{MavMessage, PARAM_REQUEST_LIST_DATA};
    use ados_protocol::mavlink::{serialize_v2, MavHeader};
    use tokio::sync::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let fc = FcConnection::new(
        MavlinkConfig::default(),
        Arc::new(Mutex::new(VehicleState::default())),
        Arc::new(Mutex::new(ParamCache::new(dir.path().join("params.json")))),
    );
    let header = MavHeader {
        system_id: 255,
        component_id: 190,
        sequence: 0,
    };
    let request = MavMessage::PARAM_REQUEST_LIST(PARAM_REQUEST_LIST_DATA {
        target_system: 1,
        target_component: 1,
    });
    let frame = serialize_v2(header, &request).unwrap();
    let mut framer = ClientFramer::default();
    let link = ClientLink {
        edge: Edge::Tcp,
        origin: ClientOrigin::Trusted,
        ep: None,
        id: crate::follow_beacon::LinkId::Tcp(1),
        drone: None,
    };
    forward_client_bytes(&fc, &mut framer, &[frame.clone(), frame].concat(), link).await;
    let counts = fc.undelivered().to_value();
    assert_eq!(counts["tcp"], 2);
    assert_eq!(counts["ws"], 0);

    // A plugin's tunnel goes to the plugins' fan-out and never toward the FC.
    let tunnel = mavlink::build_tunnel_v2(header, 40_000, 1, 1, b"hello").unwrap();
    let mut plugins = fc.subscribe();
    let link = ClientLink {
        edge: Edge::Tcp,
        origin: ClientOrigin::Trusted,
        ep: None,
        id: crate::follow_beacon::LinkId::Tcp(1),
        drone: None,
    };
    forward_client_bytes(&fc, &mut framer, &tunnel, link).await;
    assert_eq!(plugins.try_recv().unwrap().bytes, tunnel);
    assert_eq!(fc.undelivered().to_value()["tcp"], 2);
}

#[test]
fn udp_refused_peer_one_warn() {
    let mut cache = UdpVerdicts::new(Duration::from_secs(2), 64);
    let peer: SocketAddr = "192.168.1.50:14550".parse().unwrap();
    let t0 = Instant::now();
    let mut lookups = 0;
    let mut warns = 0;
    for i in 0..100u64 {
        let now = t0 + Duration::from_millis(i);
        let got = cache.admit(peer, now, || {
            lookups += 1;
            (None, Access::Unauthorized)
        });
        assert_eq!(got.origin, None);
        if got.warn.is_some() {
            warns += 1;
        }
    }
    assert_eq!(warns, 1);
    assert_eq!(lookups, 1, "one route lookup per TTL");
    // After the TTL the verdict is re-decided; after the log window the
    // warning carries the suppressed count.
    let later = t0 + UDP_REFUSAL_LOG_EVERY;
    let got = cache.admit(peer, later, || (None, Access::Unauthorized));
    assert_eq!(got.warn, Some(99));
}

#[test]
fn the_verdict_cache_is_bounded() {
    let mut cache = UdpVerdicts::new(Duration::from_secs(2), 4);
    let now = Instant::now();
    for p in 0..10u16 {
        let peer: SocketAddr = format!("192.168.1.50:{}", 1000 + p).parse().unwrap();
        cache.admit(peer, now + Duration::from_millis(u64::from(p)), || {
            (Some(ClientOrigin::Trusted), Access::Accept)
        });
    }
    assert_eq!(cache.entries.len(), 4);
}

#[test]
fn the_peer_generation_moves_only_on_a_change() {
    let peers = UdpPeers::default();
    let a: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let now = Instant::now();
    peers.touch(a, now, 64);
    let g = peers.generation();
    peers.touch(a, now, 64);
    assert_eq!(peers.generation(), g, "a refresh is not a change");
    peers.evict(now + super::super::UDP_PEER_TTL + Duration::from_secs(1));
    assert_ne!(peers.generation(), g, "an eviction is");
    let mut targets = vec![a];
    peers.fill(&mut targets);
    assert!(targets.is_empty());
}
