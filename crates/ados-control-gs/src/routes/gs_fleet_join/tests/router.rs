//! Joining over the operator's Wi-Fi router, beside the hotspot.

use std::sync::Mutex;

use ados_net::fleet_router::{FleetRouter, RouterStation, Surroundings, NOT_SET_UP};

use super::*;

const ON_ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 10);
const PSK: &str = "field passphrase";

/// A bench whose addresses the test changes while it runs.
fn bench_at(addrs: &[Ipv4Addr]) -> (Bench, Arc<Mutex<Vec<Ipv4Addr>>>) {
    let stations = Arc::new(Mutex::new(addrs.to_vec()));
    let asked = Arc::clone(&stations);
    let mut b = bench();
    b.desk = JoinDesk::new(
        b.desk.registry_path().to_path_buf(),
        b.desk.invite_path().to_path_buf(),
        b.dir.path().join("secrets/station.key"),
        move || asked.lock().unwrap().clone(),
        || vec!["02:00:00:00:00:0a".into(), "02:00:00:00:00:0b".into()],
        |_| None,
    );
    (b, stations)
}

fn router(station: Result<Ipv4Addr, String>) -> Option<FleetRouter> {
    Some(FleetRouter {
        ssid: "Field".into(),
        station: station.map(|addr| RouterStation {
            iface: "eno1".into(),
            addr,
        }),
    })
}

/// [`network_facts`] with the router's passphrase on disk.
fn facts(
    wanted: Option<InviteNetwork>,
    router: Option<FleetRouter>,
    unpaired: bool,
) -> Result<NetworkFacts, Response> {
    let dir = tempfile::tempdir().unwrap();
    let psk = dir.path().join("passphrase");
    std::fs::write(&psk, format!("{PSK}\n")).unwrap();
    network_facts(wanted, router, &psk, unpaired, "ground-0001".into())
}

/// The status, code and text of a refused invite.
async fn why(outcome: Result<NetworkFacts, Response>) -> (u16, String, String) {
    let response = outcome.err().expect("refused");
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let error = &body["detail"]["error"];
    let text = |key: &str| error[key].as_str().unwrap().to_string();
    (status, text("code"), text("message"))
}

/// A whole join of drone `n` from `peer`, which reached `local`.
fn join(
    b: &Bench,
    file: &JoinFile,
    n: usize,
    peer: Ipv4Addr,
    local: Ipv4Addr,
) -> Result<JoinAnswer, Refusal> {
    let (from, to) = (Some(peer.into()), Some(local.into()));
    let given = b.desk.challenge(from, to, NOW_MS)?.challenge;
    let request = JoinRequest {
        addr: peer,
        ..request(n, &file.token)
    };
    let (message, answer) = seal_request(&key_of(file), &given, &request).unwrap();
    let (_, sealed) = b
        .desk
        .answer(from, to, &message, &|_| false, &|_| false, NOW_MS)?;
    match answer.open(&sealed).unwrap() {
        JoinReply::Admitted(admitted) => Ok(admitted),
        JoinReply::Refused(refused) => panic!("{refused:?}"),
    }
}

#[test]
fn the_join_file_names_the_router_while_it_is_on() {
    let (b, _) = bench_at(&[GS, ON_ROUTER]);
    for wanted in [None, Some(InviteNetwork::Router)] {
        let facts = facts(wanted, router(Ok(ON_ROUTER)), false).unwrap();
        let file = b.desk.mint(facts, 24, 24, NOW_MS).unwrap();
        assert_eq!((file.ssid.as_str(), file.psk.as_str()), ("Field", PSK));
        assert_eq!(file.gs_addr, ON_ROUTER);
        let kept = Invite::load(b.desk.invite_path()).unwrap();
        assert_eq!(kept.gs_addr, Some(ON_ROUTER));
    }
}

#[tokio::test]
async fn an_unpaired_station_invites_over_its_hotspot_only() {
    let unpaired = |wanted, router| facts(wanted, router, true);
    let (status, code, text) = why(unpaired(None, router(Ok(ON_ROUTER)))).await;
    assert_eq!((status, code.as_str()), (409, "E_STATION_NOT_PAIRED"));
    assert_eq!(
        text,
        "Pair this ground station first. Anyone on the router's network could take it over otherwise."
    );
    // The hotspot is judged by whether it runs, which it does not here.
    for (wanted, router) in [
        (Some(InviteNetwork::Hotspot), router(Ok(ON_ROUTER))),
        (None, None),
    ] {
        let (status, code, _) = why(unpaired(wanted, router)).await;
        assert_eq!((status, code.as_str()), (409, "E_HOTSPOT_NOT_READY"));
    }
}

#[tokio::test]
async fn a_router_drones_cannot_use_is_refused_with_the_reason() {
    let settings = ados_config::fleet_router::FleetRouterSettings {
        enabled: true,
        ssid: "Field".into(),
        interface: String::new(),
    };
    let no_cable = Surroundings {
        passphrase: true,
        shared: true,
        ports: &[],
    }
    .station(&settings)
    .unwrap_err();
    assert!(no_cable.contains("Check the cable"), "{no_cable}");
    let not_ready = |text: &str| (409, "E_ROUTER_NOT_READY".to_string(), text.to_string());

    let refused = facts(None, router(Err(no_cable.clone())), false);
    assert_eq!(why(refused).await, not_ready(&no_cable));
    let switched_off = facts(Some(InviteNetwork::Router), None, false);
    assert_eq!(why(switched_off).await, not_ready(NOT_SET_UP));
    let no_passphrase = network_facts(
        None,
        router(Ok(ON_ROUTER)),
        FsPath::new("/nonexistent/passphrase"),
        false,
        "ground-0001".into(),
    );
    assert_eq!(why(no_passphrase).await, not_ready(NOT_SET_UP));
}

#[test]
fn a_drone_is_given_a_hotspot_radio_on_the_hotspot_only() {
    let (b, _) = bench_at(&[GS, ON_ROUTER]);
    let file = b.mint(24);
    let over_router = Ipv4Addr::new(192, 168, 50, 21);
    let answer = join(&b, &file, 1, over_router, ON_ROUTER).unwrap();
    assert_eq!((answer.slot, answer.bssid), (1, None));
    assert_eq!(b.addr_of("drone-0001"), Some(over_router));

    let over_hotspot = Ipv4Addr::new(192, 168, 4, 21);
    let answer = join(&b, &file, 1, over_hotspot, GS).unwrap();
    assert_eq!(answer.bssid.as_deref(), Some("02:00:00:00:00:0a"));
    assert_eq!(b.addr_of("drone-0001"), Some(over_hotspot));
}

#[test]
fn only_a_client_of_the_router_in_use_is_heard_there() {
    let (b, stations) = bench_at(&[GS, ON_ROUTER]);
    let file = b.mint(24);
    let on_router = Ipv4Addr::new(192, 168, 50, 21);
    let turned_away = |peer, local| {
        let refusal = join(&b, &file, 1, peer, local).unwrap_err();
        assert_eq!(refusal.status().as_u16(), 403, "{peer} on {local}");
        assert_eq!(refusal.body().error, "E_NOT_ON_FLEET_NETWORK");
    };
    turned_away(Ipv4Addr::new(192, 168, 51, 21), ON_ROUTER);
    turned_away(Ipv4Addr::new(192, 168, 4, 21), ON_ROUTER);
    turned_away(on_router, GS);
    turned_away(ON_ROUTER, ON_ROUTER);

    // Switched off, and back with another address: each counts at once.
    *stations.lock().unwrap() = vec![GS];
    turned_away(on_router, ON_ROUTER);
    let moved = Ipv4Addr::new(192, 168, 50, 11);
    *stations.lock().unwrap() = vec![GS, moved];
    turned_away(on_router, ON_ROUTER);
    assert!(join(&b, &file, 1, on_router, moved).is_ok());
}
