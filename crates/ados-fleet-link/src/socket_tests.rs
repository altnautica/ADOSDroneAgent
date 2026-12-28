//! What somebody between a station and a drone can do to their WebSocket once he
//! has passed an honest handshake on.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::station::Socket;
use crate::{refuse, Dial, Gate, LinkError, Peer, Station};

const KEY: &str = "the drone's key";
const SOON: Duration = Duration::from_secs(5);

/// A drone whose sockets come out of the receiver as they are opened.
async fn drone() -> (SocketAddr, mpsc::UnboundedReceiver<Socket>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (tx, opened) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate::default());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (stream, line) = LinkStream::drone(tcp);
            #[allow(clippy::result_large_err)]
            let check = |req: &Request, mut res: Response| -> Checked {
                let path = req.uri().path_and_query().unwrap().as_str();
                match gate.check(KEY, req.method(), path, req.headers()) {
                    Ok(admission) if admission.switch(&gate, &line, res.headers_mut()) => Ok(res),
                    Ok(_) => Err(refuse(None, None)),
                    Err(challenge) => Err(refuse(challenge, None)),
                }
            };
            if let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, check).await {
                let _ = tx.send(ws);
            }
        }
    });
    (at, opened)
}

type Checked = std::result::Result<Response, ErrorResponse>;

const DIAL: Dial<'static> = Dial {
    path: "/stream?a=1",
    max_message: 1 << 20,
    read_buffer: 4096,
    prepare: |_| Ok(()),
    timeout: SOON,
};

/// A twin of the hotspot. It passes everything on as it comes, and hands out both
/// ends of the connections it carries once their handshake is through.
struct Twin {
    at: SocketAddr,
    carried: mpsc::UnboundedReceiver<(TcpStream, TcpStream)>,
}

async fn twin(drone: SocketAddr) -> Twin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (tx, carried) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut station, _)) = listener.accept().await {
            let mut drone = TcpStream::connect(drone).await.unwrap();
            pass_head(&mut station, &mut drone).await;
            let head = pass_head(&mut drone, &mut station).await;
            if head.starts_with(SWITCHING) {
                let _ = tx.send((station, drone));
            }
        }
    });
    Twin { at, carried }
}

async fn pass_head(from: &mut TcpStream, to: &mut TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    while !head.ends_with(HEAD_END) {
        head.push(from.read_u8().await.unwrap());
    }
    to.write_all(&head).await.unwrap();
    head
}

/// The next record on the way, whole.
async fn record(from: &mut TcpStream) -> Vec<u8> {
    let size = timeout(SOON, from.read_u32()).await.unwrap().unwrap();
    let mut record = size.to_be_bytes().to_vec();
    record.resize(SIZE_LEN + size as usize + TAG_LEN, 0);
    from.read_exact(&mut record[SIZE_LEN..]).await.unwrap();
    record
}

/// A socket through a twin that has taken `count` messages `m0`, `m1`, ... off
/// it, all sent by the station or all by the drone.
struct Held {
    /// The end they were meant for.
    to: Socket,
    _from: Socket,
    /// The twin's connection to that end, and to the other.
    wire: TcpStream,
    _other: TcpStream,
    records: Vec<Vec<u8>>,
}

async fn held(up: bool, count: usize) -> Held {
    let (at, mut opened) = drone().await;
    let mut twin = twin(at).await;
    held_on(&Station::default(), &mut twin, &mut opened, up, count).await
}

async fn held_on(
    station: &Station,
    twin: &mut Twin,
    opened: &mut mpsc::UnboundedReceiver<Socket>,
    up: bool,
    count: usize,
) -> Held {
    let ours = station.dial(&Peer::new(twin.at, KEY), DIAL).await.unwrap();
    let theirs = opened.recv().await.unwrap();
    let (to_station, to_drone) = twin.carried.recv().await.unwrap();
    let (mut from, to, mut other, wire) = match up {
        true => (ours, theirs, to_station, to_drone),
        false => (theirs, ours, to_drone, to_station),
    };
    let mut records = Vec::new();
    for n in 0..count {
        from.send(Message::text(format!("m{n}"))).await.unwrap();
        records.push(record(&mut other).await);
    }
    Held {
        to,
        _from: from,
        wire,
        _other: other,
        records,
    }
}

impl Held {
    /// Send `bytes` to the end they are meant for; what it takes until it ends
    /// the connection.
    async fn taken(mut self, bytes: &[&[u8]]) -> Vec<String> {
        self.wire.write_all(&bytes.concat()).await.unwrap();
        let mut taken = Vec::new();
        loop {
            match timeout(SOON, self.to.next())
                .await
                .expect("it ends at once")
            {
                Some(Ok(message)) => taken.push(message.into_text().unwrap().to_string()),
                Some(Err(_)) => break,
                None => panic!("ended without a reason"),
            }
        }
        // Nor does it say anything more itself.
        assert!(self.to.send(Message::text("more")).await.is_err());
        taken
    }
}

#[tokio::test]
async fn an_honest_twin_changes_nothing() {
    for up in [true, false] {
        let mut held = held(up, 3).await;
        for (n, record) in held.records.iter().enumerate() {
            held.wire.write_all(record).await.unwrap();
            let got = held.to.next().await.unwrap().unwrap();
            assert_eq!(got.into_text().unwrap(), format!("m{n}"));
        }
    }
}

#[tokio::test]
async fn whatever_a_twin_does_to_the_messages_ends_the_connection() {
    // As a WebSocket message of its own, masked and not, and in a record.
    let bare = b"\x81\x02hi".as_slice();
    let masked = b"\x81\x82\0\0\0\0hi".as_slice();
    let boxed = [&4u32.to_be_bytes(), bare, &[0; TAG_LEN]].concat();
    for up in [true, false] {
        for injected in [bare, masked, &boxed] {
            let held = held(up, 1).await;
            // A length no record has, or too few bytes for the one it claims.
            let filler = vec![0; MAX_PIECE + TAG_LEN];
            let first = held.records[0].clone();
            let got = held.taken(&[&first, injected, &filler]).await;
            assert_eq!(got, ["m0"], "up: {up}, injected {injected:?}");
        }
        let filler = vec![0; 256];
        for byte in 0..held(up, 1).await.records[0].len() {
            let held = held(up, 1).await;
            let mut changed = held.records[0].clone();
            changed[byte] ^= 1;
            // A length that was made larger is found out once that much came.
            let long = vec![0; 1 << 17];
            let rest = if byte < SIZE_LEN { &long } else { &filler };
            let got = held.taken(&[&changed, rest]).await;
            assert!(got.is_empty(), "up: {up}, byte {byte}: {got:?}");
        }

        let sent = held(up, 3).await;
        let [a, b, c] = &sent.records.clone()[..] else {
            panic!()
        };
        assert_eq!(sent.taken(&[a, a]).await, ["m0"], "repeated");
        // The records of one socket mean nothing on the next, so each case has
        // its own.
        for (order, taken) in [
            (&[1, 0, 2][..], &[][..]),
            (&[0, 2], &["m0"]),
            (&[1, 2], &[]),
            (&[0, 1, 1], &["m0", "m1"]),
        ] {
            let held = held(up, 3).await;
            let records: Vec<Vec<u8>> = order.iter().map(|n| held.records[*n].clone()).collect();
            let parts: Vec<&[u8]> = records.iter().map(Vec::as_slice).collect();
            assert_eq!(held.taken(&parts).await, taken, "up: {up}, {order:?}");
        }
        assert_ne!(b, c);
    }
}

#[tokio::test]
async fn nothing_is_taken_from_another_socket_or_the_other_direction() {
    let (at, mut opened) = drone().await;
    let mut twin = twin(at).await;
    let station = Station::default();
    for up in [true, false] {
        let one = held_on(&station, &mut twin, &mut opened, up, 1).await;
        let two = held_on(&station, &mut twin, &mut opened, up, 1).await;
        let first = one.records[0].clone();
        assert!(two.taken(&[&first]).await.is_empty(), "up: {up}");
        let back = held_on(&station, &mut twin, &mut opened, !up, 1).await;
        assert!(back.taken(&[&first]).await.is_empty(), "up: {up}");
        assert_eq!(one.taken(&[&first, &first]).await, ["m0"]);
    }
}

/// What a twin sends along with the handshake itself, in the same packet, is
/// read before anybody could sign.
#[tokio::test]
async fn nothing_slips_in_with_the_handshake() {
    let (at, mut opened) = drone().await;
    let station = Station::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let twin = Peer::new(listener.local_addr().unwrap(), KEY);
    let bare = b"\x81\x02hi";

    let along = |up: bool| {
        let listener = &listener;
        async move {
            loop {
                let (mut station, _) = listener.accept().await.unwrap();
                let mut drone = TcpStream::connect(at).await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(HEAD_END) {
                    request.push(station.read_u8().await.unwrap());
                }
                if up {
                    // One that ends like a head as well.
                    request.extend_from_slice(b"\x81\x84\0\0\0\0\r\n\r\n");
                }
                drone.write_all(&request).await.unwrap();
                let mut answer = Vec::new();
                while !answer.ends_with(HEAD_END) {
                    match drone.read_u8().await {
                        Ok(byte) => answer.push(byte),
                        // It gave up on the request.
                        Err(_) => return None,
                    }
                }
                let through = answer.starts_with(SWITCHING);
                if through && !up {
                    answer.extend_from_slice(bare);
                }
                station.write_all(&answer).await.unwrap();
                if through {
                    return Some((station, drone));
                }
            }
        }
    };
    // Towards the station: it opens the socket and then takes nothing.
    let (ours, _wires) = tokio::join!(station.dial(&twin, DIAL), along(false));
    let mut ours = ours.unwrap();
    let _theirs = opened.recv().await.unwrap();
    let mut wires = _wires.unwrap();
    wires.0.write_all(&vec![0; MAX_PIECE + 64]).await.unwrap();
    let got = timeout(SOON, ours.next()).await.unwrap();
    assert!(matches!(got, Some(Err(_))), "{got:?}");

    // Towards the drone: it opens none.
    let dial = Dial {
        timeout: Duration::from_millis(500),
        ..DIAL
    };
    let (ours, _) = tokio::join!(station.dial(&twin, dial), along(true));
    assert!(ours.is_err());
    assert!(opened.try_recv().is_err());
}

#[tokio::test]
async fn a_request_that_did_not_come_alone_cannot_be_signed() {
    use tokio::io::duplex;
    let keys = || Keys {
        up: LinkKey::derive("up"),
        down: LinkKey::derive("down"),
    };
    let head = b"GET / HTTP/1.1\r\n\r\n".as_slice();
    // Also when what came along ends like a head, or comes later.
    for (parts, signed) in [
        (vec![head], true),
        (vec![b"GET / HTTP/1.1\r\n", b"\r\n"], true),
        (vec![b"GET / HTTP/1.1\r"], false),
        (vec![b"GET / HTTP/1.1\r\n\r\nx\r\n\r\n"], false),
        (vec![head, head], false),
    ] {
        let (mut far, near) = duplex(1024);
        let (mut stream, line) = LinkStream::drone(near);
        for part in &parts {
            far.write_all(part).await.unwrap();
            let mut got = vec![0; part.len()];
            stream.read_exact(&mut got).await.unwrap();
            assert_eq!(got, *part);
        }
        assert_eq!(line.arm_drone(keys()), signed, "{parts:?}");
    }
}

/// A drone that proves its 101 but would not sign what follows.
#[tokio::test]
async fn the_station_wants_the_drones_nonce() {
    let (_far, near) = tokio::io::duplex(1024);
    let (_stream, line) = LinkStream::station(near);
    let station = Station::default();
    let peer = Peer::new("127.0.0.1:1".parse().unwrap(), KEY);
    let gate = Gate::default();
    let get = http::Method::GET;
    let mut headers = http::HeaderMap::new();
    let stamp = |headers: &mut http::HeaderMap| {
        station
            .stamp(&peer, &get, "/", None, crate::Act::Do, headers)
            .unwrap()
    };
    stamp(&mut headers);
    let challenge = gate.check(KEY, &get, "/", &headers).err().unwrap();
    assert!(station.take_challenge(&peer, refuse(challenge, ()).headers()));
    let sent = stamp(&mut headers);
    let admission = gate.check(KEY, &get, "/", &headers).ok().unwrap();
    let mut answer = http::Response::new(http_body_util::Empty::<bytes::Bytes>::new());
    *answer.status_mut() = http::StatusCode::SWITCHING_PROTOCOLS;
    let answer = admission.prove(&gate, &get, answer);
    let opened = station.open(&peer, &sent, Some(&line), answer);
    assert!(matches!(opened, Err(LinkError::Unsigned)));
}

/// The cost of the signing itself, both ends of it.
#[test]
#[ignore = "a measurement"]
fn cost_per_message() {
    let n = 200_000u32;
    for (what, size) in [
        ("one MAVLink frame", 45),
        ("a full MAVLink write", 512),
        ("a pilot stick frame", 200),
        ("a pilot state", 1500),
        ("a detection batch", 4000),
    ] {
        let key = LinkKey::derive("k");
        let (mut out, mut into) = (Records::new(key.clone()), Records::new(key));
        let data = vec![7u8; size];
        let (mut wire, mut plain) = (BytesMut::new(), BytesMut::new());
        let start = std::time::Instant::now();
        for _ in 0..n {
            out.seal(&data, &mut wire);
        }
        let sealed = start.elapsed() / n;
        let start = std::time::Instant::now();
        for _ in 0..n {
            assert!(into.open(&mut wire, &mut plain).unwrap());
        }
        let opened = start.elapsed() / n;
        println!("{what}, {size} bytes: sign {sealed:?}, check {opened:?}");
    }
}
