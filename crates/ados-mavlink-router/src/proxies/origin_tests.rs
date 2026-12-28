//! Browser pages at the MAVLink WebSocket, driven through a real handshake on
//! loopback: a website open on the node's own computer must not reach the
//! flight controller, and the on-node cockpit must.

use super::*;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Error as WsError;

/// The status a loopback handshake carrying `headers` is answered with, on an
/// enforcing node paired under `k` or unpaired.
async fn handshake(paired: bool, headers: &[(&'static str, &str)]) -> StatusCode {
    let dir = tempfile::tempdir().unwrap();
    let pairing = dir.path().join("pairing.json");
    if paired {
        std::fs::write(&pairing, r#"{"paired": true, "api_key": "k"}"#).unwrap();
    }
    let fc = FcConnection::new(
        crate::config::MavlinkConfig::default(),
        Arc::new(tokio::sync::Mutex::new(
            crate::state::VehicleState::default(),
        )),
        Arc::new(tokio::sync::Mutex::new(
            crate::param_cache::ParamCache::new(dir.path().join("params.json")),
        )),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        handle_ws_client(fc, stream, peer, WsProxyAuth::new(true, pairing)).await;
    });
    let mut request = format!("ws://{addr}/").into_client_request().unwrap();
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let status = match tokio_tungstenite::client_async(request, tcp).await {
        Ok((_, response)) => response.status(),
        Err(WsError::Http(response)) => response.status(),
        Err(e) => panic!("no handshake answer: {e}"),
    };
    server.abort();
    status
}

#[tokio::test]
async fn a_website_on_the_nodes_own_computer_is_refused() {
    for page in [
        ("origin", "https://example.com"),
        ("origin", "null"),
        ("sec-fetch-site", "cross-site"),
    ] {
        assert_eq!(
            handshake(true, &[page]).await,
            StatusCode::UNAUTHORIZED,
            "{page:?}, paired"
        );
        assert_eq!(
            handshake(false, &[page]).await,
            StatusCode::FORBIDDEN,
            "{page:?}, unpaired"
        );
    }
}

/// The cockpit is served on another port of this computer, which a browser
/// calls same-site rather than same-origin.
#[tokio::test]
async fn the_on_node_cockpit_and_native_clients_are_served() {
    for headers in [
        &[
            ("origin", "http://127.0.0.1:8080"),
            ("sec-fetch-site", "same-site"),
        ][..],
        &[("origin", "http://localhost:8080")],
        &[],
    ] {
        for paired in [true, false] {
            assert_eq!(
                handshake(paired, headers).await,
                StatusCode::SWITCHING_PROTOCOLS,
                "{headers:?}, paired: {paired}"
            );
        }
    }
}

#[tokio::test]
async fn a_page_from_another_site_is_served_with_the_key() {
    let headers = [("origin", "https://example.com"), ("x-ados-key", "k")];
    assert_eq!(
        handshake(true, &headers).await,
        StatusCode::SWITCHING_PROTOCOLS
    );
}

/// A rebound name is refused even with the key. A forwarded handshake keeps
/// the name its proxy was reached by and is refused only for its credential.
#[tokio::test]
async fn a_host_that_is_not_this_node_is_a_421() {
    let rebound = ("host", "rebound.example.com:8765");
    assert_eq!(
        handshake(true, &[rebound, ("x-ados-key", "k")]).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    let forwarded = ("x-forwarded-for", "203.0.113.5");
    assert_eq!(
        handshake(true, &[rebound, forwarded]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        handshake(true, &[rebound, forwarded, ("x-ados-key", "k")]).await,
        StatusCode::SWITCHING_PROTOCOLS
    );
}

/// The ground station's client against this proxy: it is told apart from one
/// with another key, and the key is not needed on the handshake.
#[tokio::test]
async fn the_ground_station_and_the_drone_prove_the_key_to_each_other() {
    use ados_fleet_link::{Dial, LinkError, Peer, Station};
    let dir = tempfile::tempdir().unwrap();
    let pairing = dir.path().join("pairing.json");
    std::fs::write(&pairing, r#"{"paired": true, "api_key": "k"}"#).unwrap();
    let fc = FcConnection::new(
        crate::config::MavlinkConfig::default(),
        Arc::new(tokio::sync::Mutex::new(
            crate::state::VehicleState::default(),
        )),
        Arc::new(tokio::sync::Mutex::new(
            crate::param_cache::ParamCache::new(dir.path().join("params.json")),
        )),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let auth = WsProxyAuth::new(true, pairing);
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            tokio::spawn(handle_ws_client(fc.clone(), stream, peer, auth.clone()));
        }
    });
    let own = format!("/?device={}", ados_protocol::identity::device_id(None));
    let dial = Dial {
        path: if own.ends_with('=') { "/" } else { &own },
        max_message: 1024,
        read_buffer: 1024,
        prepare: |_| Ok(()),
        timeout: Duration::from_secs(5),
    };
    let station = Station::default();
    assert!(station.dial(&Peer::new(at, "k"), dial).await.is_ok());
    let other = station.dial(&Peer::new(at, "another"), dial).await;
    assert!(matches!(other, Err(LinkError::Stranger(401))));
}
