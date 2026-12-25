//! The control-API client against an in-test listener, and the listener gate.

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serve exactly one canned HTTP response on a fresh loopback listener and
/// return the chosen port.
async fn serve_once(response: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            // Drain the request (read once is enough for a small GET).
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.flush().await;
            // Drop closes the connection → read_to_EOF on the client side.
        }
    });
    port
}

/// A manager whose control API is on `port`, holding a key.
fn manager_on(port: u16) -> MediamtxManager {
    MediamtxManager::new(std::path::Path::new("/tmp"))
        .with_ports(
            port,
            DEFAULT_RTSP_PORT,
            DEFAULT_WEBRTC_PORT,
            DEFAULT_HLS_PORT,
        )
        .with_api_key(KEY.api.clone())
}

#[tokio::test]
async fn path_ready_parses_true() {
    let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n\
                    {\"name\":\"main\",\"ready\":true,\"bytesReceived\":4096}";
    let port = serve_once(resp).await;
    let mgr = manager_on(port);
    assert!(mgr.path_ready("main").await);
}

#[tokio::test]
async fn path_ready_parses_false() {
    let resp = "HTTP/1.1 200 OK\r\n\r\n{\"ready\":false}";
    let port = serve_once(resp).await;
    let mgr = manager_on(port);
    assert!(!mgr.path_ready("main").await);
}

#[tokio::test]
async fn inbound_bytes_parses_counter() {
    let resp = "HTTP/1.1 200 OK\r\n\r\n{\"ready\":true,\"bytesReceived\":123456}";
    let port = serve_once(resp).await;
    let mgr = manager_on(port);
    assert_eq!(mgr.inbound_bytes("main").await, Some(123456));
}

#[tokio::test]
async fn inbound_bytes_missing_field_is_none() {
    let resp = "HTTP/1.1 200 OK\r\n\r\n{\"ready\":true}";
    let port = serve_once(resp).await;
    let mgr = manager_on(port);
    assert_eq!(mgr.inbound_bytes("main").await, None);
}

#[tokio::test]
async fn non_200_is_not_ready_and_no_bytes() {
    let resp = "HTTP/1.1 404 Not Found\r\n\r\n{\"error\":\"not found\"}";
    let port = serve_once(resp).await;
    let mgr = manager_on(port);
    assert!(!mgr.path_ready("main").await);
    assert_eq!(mgr.inbound_bytes("main").await, None);
}

#[tokio::test]
async fn connection_refused_is_graceful() {
    // Bind a listener to grab a free port, then drop it so the port is
    // (almost certainly) closed — a connect there is refused.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mgr = manager_on(port);
    assert!(!mgr.path_ready("main").await);
    assert_eq!(mgr.inbound_bytes("main").await, None);
}

#[tokio::test]
async fn wait_for_tcp_port_succeeds_on_open_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Keep the listener alive for the probe.
    let ok = wait_for_tcp_port("127.0.0.1", port, Duration::from_secs(2)).await;
    assert!(ok);
    drop(listener);
}

#[tokio::test]
async fn wait_for_tcp_port_times_out_on_closed_port() {
    // Bind an ephemeral port, then drop the listener so the port is closed.
    // Under the parallel test runner a concurrent bind can momentarily reuse
    // that just-freed port number inside the probe window, so retry on a fresh
    // port rather than flaking — five independent ports all being reused at
    // once is not a real outcome.
    for _ in 0..5 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        if !wait_for_tcp_port("127.0.0.1", port, Duration::from_millis(300)).await {
            return; // closed as expected
        }
    }
    panic!("every freed ephemeral port probed as open — port reuse, not a real reachable port");
}
