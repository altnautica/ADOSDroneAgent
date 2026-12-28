use super::*;
use tokio::net::UdpSocket as TestSocket;

/// The frames of a datagram that is for `drone-0001`.
fn for_the_drone(datagram: &[u8]) -> Vec<u8> {
    let (channel, payload) = aux_mux::decode(datagram).expect("a valid aux datagram");
    assert_eq!(channel, AuxChannel::ToDrone);
    let (to, channel, frames) = aux_mux::from_drone_payload(payload).unwrap();
    assert_eq!(to, DroneAddress::new(1, "drone-0001"));
    assert_eq!(channel, AuxChannel::Mavlink);
    frames.to_vec()
}

/// A MAVLink v2 frame carrying `payload_len` bytes.
fn mav2(payload_len: u8, seq: u8) -> Vec<u8> {
    let mut f = vec![0xFD, payload_len, 0, 0, seq, 1, 1, 0, 0, 0];
    f.extend(std::iter::repeat_n(0xAB, payload_len as usize));
    f.extend_from_slice(&[0x00, 0x00]); // checksum
    f
}

#[test]
fn a_chunk_that_fits_is_passed_through_whole() {
    let c = mav2(10, 1);
    let empty: &[u8] = &[];
    assert_eq!(
        split_oversize(&c, AUX_MAX_PAYLOAD),
        (vec![c.as_slice()], empty)
    );
}

#[test]
fn an_oversize_chunk_is_split_on_frame_boundaries_rather_than_dropped() {
    // A mission or parameter burst arrives as one TCP read and used to be
    // handed to the encoder whole, rejected, and dropped with a warning and
    // no counter — a silent loss of exactly the traffic an operator is most
    // likely to be watching at the time.
    let mut chunk = Vec::new();
    let mut expected = 0usize;
    while chunk.len() <= AUX_MAX_PAYLOAD {
        chunk.extend_from_slice(&mav2(200, expected as u8));
        expected += 1;
    }
    let (pieces, remainder) = split_oversize(&chunk, AUX_MAX_PAYLOAD);
    assert!(remainder.is_empty());
    assert_eq!(pieces.len(), expected, "every frame must survive the split");
    for p in &pieces {
        assert!(
            p.len() <= AUX_MAX_PAYLOAD,
            "a piece still cannot be encoded"
        );
        assert_eq!(p[0], 0xFD, "each piece starts on a frame boundary");
    }
}

#[test]
fn an_oversize_chunk_carries_its_partial_tail_instead_of_losing_it() {
    let mut chunk = Vec::new();
    while chunk.len() <= AUX_MAX_PAYLOAD {
        chunk.extend_from_slice(&mav2(200, 0));
    }
    let next = mav2(200, 1);
    let tail = &next[..20];
    chunk.extend_from_slice(tail);
    let partial = AtomicU64::new(0);
    let pieces = pieces_to_send(&chunk, AUX_MAX_PAYLOAD, &partial);
    assert_eq!(pieces.last().copied(), Some(tail), "the tail is carried");
    assert_eq!(partial.load(Ordering::Relaxed), 0);
}

#[test]
fn a_tail_too_large_for_one_datagram_is_dropped_and_counted() {
    let mut chunk = mav2(10, 0);
    chunk.extend(std::iter::repeat_n(0x00u8, AUX_MAX_PAYLOAD + 10));
    let partial = AtomicU64::new(0);
    let pieces = pieces_to_send(&chunk, AUX_MAX_PAYLOAD, &partial);
    assert_eq!(pieces, vec![&chunk[..mav2(10, 0).len()]]);
    assert_eq!(partial.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_full_queue_reports_the_drop() {
    let (sender, _rx) = AuxUplinkSender::detached(2);
    assert!(sender.send(b"a", None));
    assert!(sender.send(b"b", None));
    assert!(
        !sender.send(b"c", None),
        "a full queue must report the drop"
    );
    assert_eq!(sender.queue_full_dropped(), 1);
}

#[test]
fn an_unparseable_oversize_chunk_is_passed_through_rather_than_guessed_at() {
    // Cutting at an arbitrary offset would deliver two halves that each
    // fail CRC on the far side and read as line noise. An honest encoder
    // rejection is better than a fabricated boundary.
    let chunk = vec![0x00u8; AUX_MAX_PAYLOAD + 50];
    let (pieces, remainder) = split_oversize(&chunk, AUX_MAX_PAYLOAD);
    assert_eq!(pieces.len(), 1);
    assert!(remainder.is_empty());
}

/// `start_paused` drives virtual time, so a steady stream can be simulated
/// faster than the batch window without the test sleeping for real.
#[tokio::test(start_paused = true)]
async fn a_steady_stream_still_flushes_on_the_window() {
    // The regression: the window was rebuilt on every loop iteration, so
    // each arriving frame reset it. A client sending faster than the window
    // never let it elapse and nothing went out until the batch happened to
    // reach the payload ceiling — seconds of added command latency on a
    // control link, clearing only when the client went quiet.
    let listener = TestSocket::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sender = spawn(port, FleetLan::one_for_test());

    // Send steadily at half the batch window for well over one window.
    for i in 0..12u8 {
        sender.send(&mav2(4, i), None);
        tokio::time::sleep(BATCH_WINDOW / 2).await;
    }

    // Something must already have gone out: the window elapsed several
    // times over, and the batch is nowhere near the payload ceiling.
    let mut buf = [0u8; 4096];
    let got = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        listener.recv_from(&mut buf),
    )
    .await;
    assert!(
        got.is_ok(),
        "a steady stream never flushed; the batch window is being reset by \
             every arrival instead of running from the first frame"
    );
}

/// A frame of message `id` with an 8-byte payload.
fn message(id: u32) -> Vec<u8> {
    let mut f = mav2(8, 0);
    f[7..10].copy_from_slice(&id.to_le_bytes()[..3]);
    f
}

/// The next datagram's MAVLink bytes, without letting the paused clock move:
/// it only advances while the runtime is idle, and this keeps it busy.
async fn without_waiting(listener: &TestSocket) -> Option<Vec<u8>> {
    let mut buf = [0u8; 4096];
    for _ in 0..20_000 {
        if let Ok(n) = listener.try_recv(&mut buf) {
            return Some(for_the_drone(&buf[..n]));
        }
        tokio::task::yield_now().await;
    }
    None
}

#[tokio::test(start_paused = true)]
async fn sticks_modes_and_commands_go_at_once_with_what_was_waiting() {
    for id in [11, 69, 70, 75, 76] {
        let listener = TestSocket::bind("127.0.0.1:0").await.unwrap();
        let sender = spawn(
            listener.local_addr().unwrap().port(),
            FleetLan::one_for_test(),
        );
        let start = tokio::time::Instant::now();
        let param_read = message(20);
        sender.send(&param_read, None);
        assert_eq!(
            without_waiting(&listener).await,
            None,
            "bulk traffic waits for the window"
        );
        sender.send(&message(id), None);
        let mut both = param_read;
        both.extend(message(id));
        assert_eq!(without_waiting(&listener).await, Some(both), "message {id}");
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}

#[tokio::test]
async fn a_sent_frame_arrives_framed_on_the_target_port() {
    let listener = TestSocket::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let sender = spawn(port, FleetLan::one_for_test());
    sender.send(b"\xfdhello-frame-bytes", None);

    let mut buf = [0u8; 256];
    let (n, _) = tokio::time::timeout(Duration::from_millis(500), listener.recv_from(&mut buf))
        .await
        .expect("no datagram arrived within the batch window")
        .unwrap();

    assert_eq!(for_the_drone(&buf[..n]), b"\xfdhello-frame-bytes");
}

#[tokio::test]
async fn several_quick_frames_batch_into_one_datagram() {
    let listener = TestSocket::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let sender = spawn(port, FleetLan::one_for_test());
    sender.send(b"AAA", None);
    sender.send(b"BBB", None);
    sender.send(b"CCC", None);

    let mut buf = [0u8; 256];
    let (n, _) = tokio::time::timeout(Duration::from_millis(500), listener.recv_from(&mut buf))
        .await
        .expect("no datagram arrived")
        .unwrap();

    assert_eq!(for_the_drone(&buf[..n]), b"AAABBBCCC");

    // Only one datagram — the three frames shared one batch window rather
    // than each triggering its own radio transmission.
    let none_more =
        tokio::time::timeout(Duration::from_millis(80), listener.recv_from(&mut buf)).await;
    assert!(none_more.is_err(), "expected no second datagram");
}
