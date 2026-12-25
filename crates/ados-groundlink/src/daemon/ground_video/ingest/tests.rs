use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A deadline no healthy step comes near.
const GIVE_UP: Duration = Duration::from_secs(10);

/// Read one RTSP request: its head, and its body when it declares one.
async fn read_request(conn: &mut TcpStream) -> String {
    let mut text = Vec::new();
    while !text.ends_with(b"\r\n\r\n") {
        text.push(conn.read_u8().await.unwrap());
    }
    let head = String::from_utf8(text).unwrap();
    let body = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .map_or(0, |n| n.parse::<usize>().unwrap());
    let mut rest = vec![0; body];
    conn.read_exact(&mut rest).await.unwrap();
    head + &String::from_utf8(rest).unwrap()
}

/// Accept one publisher and take it to the recording state, returning the
/// connection and the three requests.
async fn accept_publisher(server: &TcpListener) -> (TcpStream, Vec<String>) {
    let (mut conn, _) = server.accept().await.unwrap();
    let mut requests = Vec::new();
    for cseq in 1..=3 {
        requests.push(read_request(&mut conn).await);
        conn.write_all(
            format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: abc;timeout=60\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    }
    (conn, requests)
}

/// The next interleaved frame, or `None` once the publisher has closed.
async fn next_frame(conn: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = [0u8; 4];
    conn.read_exact(&mut head).await.ok()?;
    assert_eq!(head[..2], [b'$', 0]);
    let mut rtp = vec![0; usize::from(u16::from_be_bytes([head[2], head[3]]))];
    conn.read_exact(&mut rtp).await.ok()?;
    Some(rtp)
}

/// A running ingest, the server it publishes to and a socket feeding it.
async fn bench(idle_after: Duration) -> (TcpListener, UdpSocket, DeliveredPackets, Shutdown) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let listen = probe.local_addr().unwrap();
    drop(probe);
    let delivered = DeliveredPackets::default();
    let shutdown = Shutdown::new();
    let ingest = Ingest {
        listen,
        rtsp: server.local_addr().unwrap(),
        path: "main",
        idle_after,
        retry_after: Duration::from_millis(20),
    };
    tokio::spawn(ingest.run(delivered.clone(), shutdown.clone()));
    let feed = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    feed.connect(listen).await.unwrap();
    // The ingest is up once a packet is counted.
    while delivered.get() == 0 {
        let _ = feed.send(b"warm-up").await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (server, feed, delivered, shutdown)
}

#[tokio::test]
async fn video_that_returns_after_an_outage_is_published_from_its_first_packet() {
    tokio::time::timeout(GIVE_UP, async {
        let (server, feed, _delivered, shutdown) = bench(Duration::from_millis(150)).await;
        let (mut first, requests) = accept_publisher(&server).await;
        assert!(requests[0].starts_with("ANNOUNCE rtsp://127.0.0.1:"));
        assert!(requests[0].contains("a=rtpmap:96 H264/90000"));
        assert!(requests[0].contains("packetization-mode=1"));
        assert!(requests[1].contains("/main/streamid=0 RTSP/1.0"));
        assert!(requests[1].contains("RTP/AVP/TCP;unicast;interleaved=0-1"));
        assert!(requests[2].starts_with("RECORD "));
        assert!(requests[2].contains("Session: abc\r\n"));

        // The outage: the publication ends, so the path stops reading ready.
        while next_frame(&mut first).await.is_some() {}

        // The first packet back opens a session and is the first one in it.
        feed.send(b"keyframe").await.unwrap();
        feed.send(b"next").await.unwrap();
        let (mut second, _) = accept_publisher(&server).await;
        assert_eq!(next_frame(&mut second).await.unwrap(), b"keyframe");
        assert_eq!(next_frame(&mut second).await.unwrap(), b"next");
        shutdown.trigger();
    })
    .await
    .expect("the ingest stalled");
}

#[tokio::test]
async fn a_media_server_restart_is_followed_by_a_new_session() {
    tokio::time::timeout(GIVE_UP, async {
        let (server, feed, delivered, shutdown) = bench(GIVE_UP).await;
        let (first, _) = accept_publisher(&server).await;
        drop(first);
        let before = delivered.get();
        let feeder = tokio::spawn(async move {
            loop {
                let _ = feed.send(b"video").await;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let (mut second, _) = accept_publisher(&server).await;
        while next_frame(&mut second).await.unwrap() != b"video" {}
        // Packets were counted while nobody was publishing them.
        assert!(delivered.get() > before);
        feeder.abort();
        shutdown.trigger();
    })
    .await
    .expect("the ingest never reconnected");
}
