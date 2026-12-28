use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::routes::gs_fleet_members::tests::ticketed;
use crate::routes::gs_fleet_slot::test_drone::{self, SECRET};
use ados_control_core::lan_links::LAN_LIVE_WINDOW;
use ados_groundlink::LanLink;
use ados_protocol::ws_ticket::WsTicketIssuer;
use axum::http::HeaderMap;
use axum::routing::any;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DRONE: &str = "drone-0001";
const KEY: &str = "drone-key";

/// One request as the drone's API received it.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    target: String,
    headers: HeaderMap,
    body: Bytes,
}

/// A drone's API on loopback: answers every request 201 with its own cookie and
/// CORS header, and echoes the bytes of an upgraded connection.
struct LanDrone {
    port: u16,
    seen: Arc<parking_lot::Mutex<Vec<Seen>>>,
}

async fn lan_drone() -> LanDrone {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = seen.clone();
    let answer = move |mut request: Request| {
        let log = log.clone();
        async move {
            let upgrade = is_websocket_upgrade(request.headers());
            let on_upgrade = hyper::upgrade::on(&mut request);
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            log.lock().push(Seen {
                method: parts.method,
                target: parts.uri.to_string(),
                headers: parts.headers,
                body,
            });
            if let Some(refusal) = signing_refusal(&log.lock()) {
                return refusal;
            }
            let answer = Response::builder();
            if upgrade {
                tokio::spawn(async move {
                    let io = hyper_util::rt::TokioIo::new(on_upgrade.await.unwrap());
                    let (mut read, mut write) = tokio::io::split(io);
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
                return answer
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-protocol", "ados-ws-ticket")
                    .body(Body::empty())
                    .unwrap();
            }
            answer
                .status(StatusCode::CREATED)
                .header("content-type", "application/json")
                .header("location", "/whep/session/1")
                .header("set-cookie", "session=drone")
                .header("access-control-allow-origin", "*")
                .body(Body::from(r#"{"ok":true}"#))
                .unwrap()
        }
    };
    let app = ticketed(axum::Router::new().fallback(any(answer)), KEY);
    tokio::spawn(crate::routes::gs_fleet_members::tests::serve(listener, app));
    LanDrone { port, seen }
}

fn fleet() -> Vec<FleetSlot> {
    vec![FleetSlot {
        slot: 1,
        device_id: DRONE.to_string(),
        relay_secret: Some(SECRET.to_string()),
        lan: Some(LanLink {
            addr: std::net::Ipv4Addr::LOCALHOST,
            api_key: KEY.to_string(),
        }),
        ..Default::default()
    }]
}

fn heard(ago: Duration) -> LanLinks {
    let links = LanLinks::default();
    links.mark(DRONE, Instant::now() - ago);
    links
}

fn to(path: &str) -> axum::http::request::Builder {
    Request::builder().uri(format!("/api/v1/ground-station/relay-proxy/{DRONE}{path}"))
}

fn upgrade_to(path: &str) -> axum::http::request::Builder {
    to(path)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("sec-websocket-version", "13")
}

fn empty(request: axum::http::request::Builder) -> Request {
    request.body(Body::empty()).unwrap()
}

/// Send `request` with the drone on the hotspot and no radio at all.
async fn over_lan(drone: &LanDrone, request: Request) -> Response {
    let links = Links {
        radio: None,
        lan: &heard(Duration::ZERO),
        station: &Station::default(),
        drone_port: drone.port,
    };
    dispatch(&links, &fleet(), DRONE, request).await
}

async fn text(response: Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn a_live_drone_is_shown_its_own_key_and_none_of_the_callers_credentials() {
    let drone = lan_drone().await;
    let request = to("/api/params/ARM%20X?force=1")
        .method("POST")
        .header("content-type", "application/json")
        .header("x-ados-key", "station-key")
        .header("authorization", "Bearer caller")
        .header("cookie", "session=caller")
        .header("x-ados-dashboard-session", "caller")
        .header("x-ados-mcp-token", "caller")
        .header("x-ados-signature", "caller")
        .header("x-forwarded-for", "192.168.1.50")
        .header("origin", "http://station.local")
        .header("proxy-authorization", "Basic caller")
        .header("te", "trailers")
        .body(Body::from(r#"{"value":1}"#))
        .unwrap();
    let response = over_lan(&drone, request).await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()["location"], "/whep/session/1");
    assert!(!response.headers().contains_key("set-cookie"));
    assert!(!response
        .headers()
        .contains_key("access-control-allow-origin"));
    assert_eq!(text(response).await, r#"{"ok":true}"#);

    let seen = drone.seen.lock().pop().unwrap();
    assert_eq!(seen.method, Method::POST);
    assert_eq!(seen.target, "/api/params/ARM%20X?force=1");
    assert_eq!(seen.body, r#"{"value":1}"#);
    assert_eq!(seen.headers["x-ados-key"], KEY);
    let mut names: Vec<&str> = seen.headers.keys().map(|n| n.as_str()).collect();
    names.sort_unstable();
    assert!(
        names.iter().all(|n| [
            "content-length",
            "content-type",
            "host",
            "transfer-encoding",
            "x-ados-key",
            "x-ados-relayed"
        ]
        .contains(n)),
        "{names:?}"
    );

    let response = over_lan(&drone, empty(to("/api/status"))).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(drone.seen.lock().pop().unwrap().target, "/api/status");
}

#[tokio::test]
async fn a_drone_not_on_the_hotspot_is_reached_over_the_radio() {
    let on_radio = test_drone::spawn(DRONE, Some(SECRET)).await;
    let drone = lan_drone().await;
    let call = |lan: LanLinks, drone_port| {
        let proxy = on_radio.proxy.clone();
        async move {
            let links = Links {
                radio: Some(&proxy),
                lan: &lan,
                station: &Station::default(),
                drone_port,
            };
            dispatch(&links, &fleet(), DRONE, empty(to("/api/version")))
                .await
                .status()
        }
    };
    // Last heard too long ago.
    assert_eq!(call(heard(LAN_LIVE_WINDOW), drone.port).await, 200);
    assert!(drone.seen.lock().is_empty());
    assert_eq!(on_radio.seen.lock().len(), 1);

    // Heard just now, and gone: nothing answers at its address.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    assert_eq!(call(heard(Duration::ZERO), port).await, 200);
    assert_eq!(on_radio.seen.lock().len(), 2);

    // Another holds its address: it gets nothing, and is not believed.
    let stranger = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = stranger.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(any(|| async { "lies" }));
    tokio::spawn(async move { axum::serve(stranger, app).await.unwrap() });
    assert_eq!(call(heard(Duration::ZERO), port).await, 200);
    assert_eq!(on_radio.seen.lock().len(), 3);
}

#[tokio::test]
async fn trust_changing_paths_are_refused_on_either_link() {
    let on_radio = test_drone::spawn(DRONE, Some(SECRET)).await;
    let drone = lan_drone().await;
    for lan in [heard(Duration::ZERO), LanLinks::default()] {
        for path in [
            "/api/pairing/unpair",
            "/api/pairing/%75npair",
            "/api/v1/ground-station/factory-reset",
        ] {
            let links = Links {
                radio: Some(&on_radio.proxy),
                lan: &lan,
                station: &Station::default(),
                drone_port: drone.port,
            };
            let request = empty(to(path).method("POST"));
            let status = dispatch(&links, &fleet(), DRONE, request).await.status();
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
    }
    assert!(drone.seen.lock().is_empty());
    assert!(on_radio.seen.lock().is_empty());
}

/// What a drone with request signing on answers the last request it was sent,
/// by the agent's own signing gate; `None` for one it takes.
fn signing_refusal(seen: &[Seen]) -> Option<Response> {
    use ados_control_core::config::SecuritySection;
    use ados_control_core::proxy_auth::{Decision, ProxiedAuth, RequestHeaders};
    let last = seen.last()?;
    if last.target != SIGNED {
        return None;
    }
    let gate = ProxiedAuth::new(SecuritySection {
        hmac_enabled: true,
        hmac_secret: "a-long-enough-secret-key".to_string(),
        ..Default::default()
    });
    let unsigned = RequestHeaders::default();
    match gate.decide_hmac(&last.method, SIGNED, None, &unsigned, &last.body) {
        Decision::Accept => None,
        Decision::Reject {
            status, message, ..
        } => Some(
            Response::builder()
                .status(status)
                .body(Body::from(
                    serde_json::json!({ "error": message }).to_string(),
                ))
                .unwrap(),
        ),
    }
}

/// The path [`LanDrone`] serves with request signing on.
const SIGNED: &str = "/api/signed";

#[tokio::test]
async fn a_drone_that_takes_only_signed_writes_is_named_as_the_reason() {
    let drone = lan_drone().await;
    let refused = over_lan(&drone, empty(to(SIGNED).method("POST"))).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let why = text(refused).await;
    assert!(why.contains("E_DRONE_SIGNS_WRITES"), "{why}");
    assert!(why.contains("security.hmac_enabled"), "{why}");

    // Reads need no signature.
    let read = over_lan(&drone, empty(to(SIGNED))).await;
    assert_eq!(read.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn an_oversized_upload_is_refused_before_it_is_read() {
    let drone = lan_drone().await;
    let request = to("/api/vision/models/upload")
        .method("POST")
        .header("content-length", (2u64 << 30).to_string())
        .body(Body::empty())
        .unwrap();
    let status = over_lan(&drone, request).await.status();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(drone.seen.lock().is_empty());
}

#[tokio::test]
async fn an_upload_of_undeclared_length_arrives_whole() {
    let drone = lan_drone().await;
    let part = Bytes::from(vec![b'm'; 200_000]);
    let parts = std::iter::repeat_n(part, 10).map(Ok::<_, std::convert::Infallible>);
    let body = Body::from_stream(futures_util::stream::iter(parts));
    let request = to("/api/vision/models/upload").method("POST");
    let answer = over_lan(&drone, request.body(body).unwrap()).await;
    assert_eq!(answer.status(), StatusCode::CREATED);
    let seen = drone.seen.lock().pop().unwrap();
    assert_eq!(seen.body.len(), 2_000_000);
    assert!(seen.body.iter().all(|b| *b == b'm'));
}

#[tokio::test]
async fn a_drones_ticket_opens_a_stream_with_no_more_rights_than_it_has() {
    let drone = lan_drone().await;
    let ticket = |key: &str| {
        WsTicketIssuer::from_api_key(key)
            .mint("vision.detections", 30)
            .unwrap()
            .token
    };
    let by_ticket = |token: String| {
        let mut request = empty(
            upgrade_to("/api/vision/detections/ws")
                .header("sec-websocket-protocol", format!("ados-ws-ticket, {token}")),
        );
        request.extensions_mut().insert(DroneTicketUnverified);
        request
    };
    // Another key's ticket, and a caller the edge let through with none.
    let refused = over_lan(&drone, by_ticket(ticket("other"))).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let mut bare = empty(to("/api/status"));
    bare.extensions_mut().insert(DroneTicketUnverified);
    let refused = over_lan(&drone, bare).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert!(drone.seen.lock().is_empty());

    let token = ticket(KEY);
    let opened = over_lan(&drone, by_ticket(token.clone())).await;
    assert_eq!(opened.status(), StatusCode::SWITCHING_PROTOCOLS);
    let seen = drone.seen.lock().pop().unwrap();
    assert!(!seen.headers.contains_key("x-ados-key"));
    assert_eq!(
        seen.headers["sec-websocket-protocol"],
        format!("ados-ws-ticket, {token}")
    );

    // A caller this station admitted: the rights of the key, and not the ticket.
    let request = upgrade_to("/api/vision/detections/ws")
        .header("sec-websocket-protocol", "ados-ws-ticket, v2|station");
    let opened = over_lan(&drone, empty(request)).await;
    assert_eq!(opened.status(), StatusCode::SWITCHING_PROTOCOLS);
    let seen = drone.seen.lock().pop().unwrap();
    assert_eq!(seen.headers["x-ados-key"], KEY);
    assert_eq!(seen.headers["sec-websocket-protocol"], "ados-ws-ticket");
}

#[tokio::test]
async fn an_upgraded_stream_is_carried_both_ways() {
    let drone = lan_drone().await;
    let port = drone.port;
    let station = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = station.local_addr().unwrap();
    let app = axum::Router::new().fallback(any(move |request: Request| async move {
        let links = Links {
            radio: None,
            lan: &heard(Duration::ZERO),
            station: &Station::default(),
            drone_port: port,
        };
        dispatch(&links, &fleet(), DRONE, request).await
    }));
    tokio::spawn(async move { axum::serve(station, app).await.unwrap() });

    let mut client = TcpStream::connect(at).await.unwrap();
    let head = format!(
        "GET /api/v1/ground-station/relay-proxy/{DRONE}/api/vision/detections/ws HTTP/1.1\r\n\
         Host: {at}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    client.write_all(head.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        reply.push(client.read_u8().await.unwrap());
    }
    assert!(reply.starts_with(b"HTTP/1.1 101 "));
    client.write_all(b"frame").await.unwrap();
    let mut echoed = [0u8; 5];
    let read = client.read_exact(&mut echoed);
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("the drone's bytes come back")
        .unwrap();
    assert_eq!(&echoed, b"frame");
}

#[tokio::test]
async fn streams_the_route_does_not_carry_say_why() {
    let drone = lan_drone().await;
    for path in FLIGHT_STREAMS {
        let refused = over_lan(&drone, empty(upgrade_to(path))).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{path}");
        assert!(text(refused).await.contains("E_FLIGHT_STREAM"));
    }
    let token = upgrade_to("/api/v1/nav/stream").header(MCP_SCOPES_HEADER, "read");
    let refused = over_lan(&drone, empty(token)).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let links = Links {
        radio: None,
        lan: &LanLinks::default(),
        station: &Station::default(),
        drone_port: drone.port,
    };
    let request = empty(upgrade_to("/api/v1/nav/stream"));
    let refused = dispatch(&links, &fleet(), DRONE, request).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert!(text(refused).await.contains("E_WS_NEEDS_LAN"));
    assert!(drone.seen.lock().is_empty());
}

#[tokio::test]
async fn a_ticket_is_minted_on_the_drone_except_for_its_pilot_stream() {
    let drone = lan_drone().await;
    let mint = |scope: &str| {
        to(TICKET_PATH)
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(format!(r#"{{"scope":"{scope}"}}"#)))
            .unwrap()
    };
    let minted = over_lan(&drone, mint("vision.detections")).await;
    assert_eq!(minted.status(), StatusCode::CREATED);
    assert_eq!(
        drone.seen.lock().pop().unwrap().body,
        r#"{"scope":"vision.detections"}"#
    );

    let refused = over_lan(&drone, mint(SCOPE_PILOT_CONTROL)).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let mut by_token = mint("vision.detections");
    by_token
        .headers_mut()
        .insert(MCP_SCOPES_HEADER, "admin".parse().unwrap());
    let refused = over_lan(&drone, by_token).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(drone.seen.lock().is_empty());
}
