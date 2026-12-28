//! Browser pages at the LAN edge: a website open on the node's own computer, a
//! rebound DNS name, the kiosk and the PROXY-protocol listener, driven through
//! the real edge.

use super::listener::serve_proxied;
use super::*;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::util::ServiceExt;

const KEY: &str = "ados_secret";
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];
const LAN_PEER: [u8; 4] = [192, 168, 1, 50];
const LAN_LOCAL: [u8; 4] = [192, 168, 1, 20];
const HOSTED_GCS: &str = "https://command.altnautica.com";

fn app(dir: &Path, paired: bool, config: &str) -> Router {
    let pairing_path = dir.join("pairing.json");
    std::fs::write(
        &pairing_path,
        format!(r#"{{"paired": {paired}, "api_key": "{KEY}"}}"#),
    )
    .unwrap();
    let config_path = dir.join("config.yaml");
    std::fs::write(&config_path, config).unwrap();
    let security = Arc::new(SecurityState::with_ttl(config_path.clone(), Duration::ZERO));
    let edge = EdgeAuth {
        pairing: Arc::new(PairingState::with_path(pairing_path)),
        rate: Arc::new(RateLimiter::default_control()),
        proven_rate: Arc::new(RateLimiter::default_proven()),
        proxied: Arc::new(ProxiedAuth::live(security.clone())),
        dashboard_pin: Arc::new(crate::dashboard_pin::DashboardPin::with_path(
            dir.join("dashboard-pin.json"),
        )),
        mcp_tokens: Arc::new(McpTokenStore::with_path(dir.join("mcp-token.json"))),
        config_path,
        security,
    };
    let ok = || async { "ok" };
    let routes = Router::new()
        .route("/", axum::routing::get(ok))
        .route("/cockpit/", axum::routing::get(ok))
        .route("/api/status", axum::routing::get(ok))
        .route("/api/pairing/info", axum::routing::get(ok))
        .route("/api/pairing/claim", axum::routing::post(ok))
        .route("/api/pairing/unpair", axum::routing::post(ok));
    edge_router(routes, edge)
}

/// One request with no body, from `peer` to `local`.
async fn send(
    app: &Router,
    (peer, local): ([u8; 4], [u8; 4]),
    (method, uri): (&str, &str),
    headers: &[(&str, &str)],
) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .extension(PeerAddr(SocketAddr::from((peer, 45678))))
        .extension(LocalAddr(SocketAddr::from((local, 8080))));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

const ON_BOX: ([u8; 4], [u8; 4]) = (LOOPBACK, LOOPBACK);
const ON_LAN: ([u8; 4], [u8; 4]) = (LAN_PEER, LAN_LOCAL);
const HERE: (&str, &str) = ("host", "127.0.0.1:8080");
const UNPAIR: (&str, &str) = ("POST", "/api/pairing/unpair");
const CLAIM: (&str, &str) = ("POST", "/api/pairing/claim");

/// A bodyless POST needs no CORS preflight, so the edge is the only thing
/// between a website and the node on the same computer.
#[tokio::test]
async fn a_bodyless_post_from_a_website_is_refused_on_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), true, "agent: {}\n");
    for page in [
        ("origin", "https://example.com"),
        ("origin", "null"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
    ] {
        assert_eq!(
            send(&app, ON_BOX, UNPAIR, &[HERE, page]).await,
            StatusCode::UNAUTHORIZED,
            "{page:?}"
        );
    }
    // The key is what such a caller needs, as from any other host.
    assert_eq!(
        send(
            &app,
            ON_BOX,
            UNPAIR,
            &[HERE, ("origin", HOSTED_GCS), ("x-ados-key", KEY)]
        )
        .await,
        StatusCode::OK
    );
    // The CLI sends neither header.
    assert_eq!(send(&app, ON_BOX, UNPAIR, &[HERE]).await, StatusCode::OK);
}

/// The HDMI kiosk, the on-node dashboard and the desktop app are pages served
/// from this computer and keep the local operator's trust on a paired node.
#[tokio::test]
async fn pages_served_from_this_computer_keep_on_box_trust() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), true, "agent: {}\n");
    for (host, origin) in [
        ("127.0.0.1:8080", "http://127.0.0.1:8080"),
        ("localhost:8080", "http://localhost:8080"),
        ("[::1]:8080", "http://[::1]:8080"),
        ("127.0.0.1:8080", "http://localhost:4000"),
    ] {
        let host = ("host", host);
        // The kiosk opens the page, the page reads, the page writes.
        type Pair<'a> = (&'a str, &'a str);
        let steps: [(Pair, &[Pair]); 3] = [
            (("GET", "/cockpit/"), &[host, ("sec-fetch-site", "none")]),
            (
                ("GET", "/api/status"),
                &[host, ("sec-fetch-site", "same-origin")],
            ),
            (UNPAIR, &[host, ("origin", origin)]),
        ];
        for (target, headers) in steps {
            assert_eq!(
                send(&app, ON_BOX, target, headers).await,
                StatusCode::OK,
                "{target:?} {headers:?}"
            );
        }
    }
}

/// On an unpaired node a website gets neither data nor the claim, while the
/// hosted Mission Control may still claim the ground station it runs beside.
#[tokio::test]
async fn only_an_allowed_page_claims_an_unpaired_node_on_the_same_computer() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), false, "agent: {}\n");
    let from = |origin| [HERE, ("origin", origin)];
    let status = ("GET", "/api/status");
    for origin in ["https://example.com", "https://gcs.other-tailnet.ts.net"] {
        for target in [CLAIM, status, UNPAIR] {
            assert_eq!(
                send(&app, ON_BOX, target, &from(origin)).await,
                StatusCode::FORBIDDEN,
                "{origin} {target:?}"
            );
        }
    }
    assert_eq!(
        send(&app, ON_BOX, CLAIM, &from(HOSTED_GCS)).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, ON_BOX, status, &from(HOSTED_GCS)).await,
        StatusCode::FORBIDDEN,
        "claiming is all it may do without a key or a PIN"
    );
    // A tunnelled request cannot borrow the exception.
    let tunnelled = [
        HERE,
        ("origin", HOSTED_GCS),
        ("cf-connecting-ip", "203.0.113.5"),
    ];
    assert_eq!(
        send(&app, ON_BOX, CLAIM, &tunnelled).await,
        StatusCode::FORBIDDEN
    );
}

/// A rebound DNS name makes a page same-origin with the node, so the name
/// itself is refused, on the public routes and with the key alike.
#[tokio::test]
async fn a_host_that_is_not_this_node_is_a_421() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path(), true, "agent: {}\n");
    for from in [ON_BOX, ON_LAN] {
        for target in [
            ("GET", "/"),
            ("GET", "/api/pairing/info"),
            ("GET", "/api/status"),
            UNPAIR,
        ] {
            for host in ["rebound.example.com:8080", "0.0.0.0:8080", "bad host"] {
                assert_eq!(
                    send(&app, from, target, &[("host", host), ("x-ados-key", KEY)]).await,
                    StatusCode::MISDIRECTED_REQUEST,
                    "{host} {target:?}"
                );
            }
        }
    }
    for headers in [&[("host", "192.168.1.20:8080")][..], &[]] {
        assert_eq!(
            send(&app, ON_LAN, ("GET", "/api/pairing/info"), headers).await,
            StatusCode::OK,
            "{headers:?}"
        );
    }
}

/// The configured tunnel delivers its public hostname from loopback. A
/// forwarding header buys nothing while no tunnel is on, or from off the node.
#[tokio::test]
async fn a_tunnel_hostname_passes_only_while_the_tunnel_is_on() {
    const ON: &str = "remote_access:\n  provider: cloudflare\n  cloudflare:\n    enabled: true\n";
    let headers = [
        ("host", "drone.example.com"),
        ("cf-connecting-ip", "203.0.113.5"),
        ("x-ados-key", KEY),
    ];
    let status = ("GET", "/api/status");
    for (config, from, want) in [
        (ON, ON_BOX, StatusCode::OK),
        (ON, ON_LAN, StatusCode::MISDIRECTED_REQUEST),
        ("agent: {}\n", ON_BOX, StatusCode::MISDIRECTED_REQUEST),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), true, config);
        assert_eq!(
            send(&app, from, status, &headers).await,
            want,
            "{config} {from:?}"
        );
    }
}

/// The reply to one request behind a PROXY v2 header naming `source` and
/// `destination`; empty when the listener closed without answering.
async fn through_proxy_header(source: [u8; 4], destination: [u8; 4]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/api/status", axum::routing::get(|| async { "ok" }));
    let (_stop, stopped) = oneshot::channel();
    let own = || vec![std::net::IpAddr::from([100, 64, 0, 1])];
    let server = tokio::spawn(serve_proxied(listener, app, own, stopped));

    let mut bytes = proxy_protocol::SIGNATURE.to_vec();
    bytes.extend_from_slice(&[0x21, 0x11, 0, 12]);
    bytes.extend_from_slice(&source);
    bytes.extend_from_slice(&destination);
    bytes.extend_from_slice(&50123u16.to_be_bytes());
    bytes.extend_from_slice(&443u16.to_be_bytes());
    bytes.extend_from_slice(b"GET /api/status HTTP/1.1\r\nConnection: close\r\n\r\n");
    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    client.write_all(&bytes).await.unwrap();
    let mut reply = Vec::new();
    // A refusal may close with the request unread, which resets the socket.
    let _ = client.read_to_end(&mut reply).await;
    server.abort();
    String::from_utf8(reply).unwrap()
}

/// Any local process can write a PROXY header, so one naming anything but a
/// tailnet client on this node's tailnet address is closed unanswered.
#[tokio::test]
async fn a_proxy_header_from_outside_the_tailnet_is_closed() {
    const OWN: [u8; 4] = [100, 64, 0, 1];
    const CLIENT: [u8; 4] = [100, 127, 255, 254];
    let served = through_proxy_header(CLIENT, OWN).await;
    assert!(served.starts_with("HTTP/1.1 200"), "{served}");
    for (source, destination) in [
        (LOOPBACK, LOOPBACK),
        (LOOPBACK, OWN),
        (LAN_PEER, OWN),
        (CLIENT, LOOPBACK),
        (CLIENT, [100, 64, 0, 2]),
    ] {
        assert_eq!(
            through_proxy_header(source, destination).await,
            "",
            "{source:?} to {destination:?}"
        );
    }
}
