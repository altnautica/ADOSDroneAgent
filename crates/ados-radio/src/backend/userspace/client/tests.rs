//! Connection lifetime and reply matching, against a peer on an in-memory
//! stream.

use std::future::Future;
use std::time::Duration;

use ados_radio_wire::{RateKind, RX_FLAG_CRC_OK};
use bytes::Bytes;
use tokio::io::DuplexStream;

use super::*;

/// Longest any answer in these tests may take.
const PROMPT: Duration = Duration::from_secs(1);

async fn prompt<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(PROMPT, f)
        .await
        .expect("answered in time")
}

/// A client on one end of a stream whose pipe holds `pipe` bytes.
pub fn client(pipe: usize) -> (RadiodClient, Pushes, DuplexStream) {
    let (near, far) = tokio::io::duplex(pipe);
    let (rd, wr) = tokio::io::split(near);
    let (client, pushes) = RadiodClient::over(rd, wr);
    (client, pushes, far)
}

/// Answer every message on `s` with what `answer` returns for it, in order,
/// until the client goes away.
pub async fn serve(mut s: DuplexStream, mut answer: impl FnMut(Msg) -> Vec<Msg>) {
    let mut buf = Vec::new();
    while matches!(s.read_buf(&mut buf).await, Ok(n) if n > 0) {
        while let Ok((msg, used)) = decode(&buf) {
            buf.drain(..used);
            let mut out = Vec::new();
            for reply in answer(msg) {
                encode(&reply, &mut out);
            }
            if s.write_all(&out).await.is_err() {
                return;
            }
        }
    }
}

fn tx_frame() -> TxMsg {
    TxMsg {
        id: 1,
        flags: 0,
        rate_kind: RateKind::Ht,
        rate: 1,
        nss: 1,
        width_mhz: 20,
        power_offset_qdb: 0,
        channel: 0,
        mpdu: Bytes::from_static(&[0x08; 64]),
    }
}

/// Fill the transmit queue behind a writer the unread pipe has blocked.
async fn fill(client: &RadiodClient) {
    loop {
        while client.send_tx(tx_frame()) {}
        // The writer may still take a batch; once it is stuck, no slot frees.
        tokio::task::yield_now().await;
        if !client.send_tx(tx_frame()) {
            return;
        }
    }
}

fn rx_frame() -> Msg {
    Msg::Rx(RxMsg {
        id: 1,
        tsf_us: 0,
        channel: 149,
        width_mhz: 20,
        rate_kind: RateKind::Ht,
        rate: 1,
        nss: 1,
        flags: RX_FLAG_CRC_OK,
        rssi_dbm: vec![-50],
        snr_db: vec![30],
        mpdu: Bytes::from_static(&[0x08; 64]),
    })
}

/// Answers the two requests the reply-matching tests make, each with its own
/// reply type.
fn by_type(msg: Msg) -> Vec<Msg> {
    match msg {
        Msg::ListAdapters => vec![Msg::AdapterList(vec![])],
        Msg::GetTsf { id } => vec![Msg::Tsf { id, tsf_us: 7 }],
        _ => vec![],
    }
}

#[tokio::test]
async fn requests_fail_promptly_once_the_peer_is_gone() {
    let (client, _pushes, mut peer) = client(1 << 16);
    let waiting = client.request(Msg::ListAdapters);
    let hang_up = async {
        // The request is in flight when the peer goes.
        assert!(peer.read(&mut [0u8; 64]).await.unwrap() > 0);
        drop(peer);
    };
    let (answer, ()) = prompt(async { tokio::join!(waiting, hang_up) }).await;
    assert!(matches!(answer, Err(ClientError::Closed)), "{answer:?}");
    assert!(client.is_closed());

    let later = prompt(client.request(Msg::ListAdapters)).await;
    assert!(matches!(later, Err(ClientError::Closed)), "{later:?}");
}

#[tokio::test]
async fn a_failed_read_side_releases_a_request_the_writer_blocks() {
    // The peer reads nothing, so the request cannot even be queued.
    let (client, _pushes, mut peer) = client(64);
    fill(&client).await;
    let break_stream = async {
        tokio::task::yield_now().await;
        peer.write_all(&u32::MAX.to_le_bytes()).await.unwrap();
    };
    let (answer, ()) =
        prompt(async { tokio::join!(client.request(Msg::ListAdapters), break_stream) }).await;
    assert!(matches!(answer, Err(ClientError::Closed)), "{answer:?}");
    assert!(client.is_closed());
}

#[tokio::test]
async fn dropping_the_client_closes_the_socket() {
    let (client, _pushes, mut peer) = client(1 << 16);
    drop(client);
    let read = prompt(peer.read(&mut [0u8; 64])).await;
    assert_eq!(read.unwrap(), 0, "end of stream");
}

#[tokio::test]
async fn a_request_cancelled_before_it_is_queued_shifts_no_reply() {
    let (client, _pushes, peer) = client(64);
    fill(&client).await;
    let cancelled =
        tokio::time::timeout(Duration::from_millis(20), client.request(Msg::ListAdapters)).await;
    assert!(cancelled.is_err(), "the full queue holds it back");

    tokio::spawn(serve(peer, by_type));
    let reply = prompt(client.request(Msg::GetTsf { id: 1 })).await;
    assert_eq!(reply.unwrap(), Msg::Tsf { id: 1, tsf_us: 7 });
}

#[tokio::test]
async fn a_request_cancelled_in_flight_shifts_no_reply() {
    let (client, _pushes, peer) = client(1 << 16);
    let cancelled =
        tokio::time::timeout(Duration::from_millis(20), client.request(Msg::ListAdapters)).await;
    assert!(cancelled.is_err(), "nobody answers yet");

    tokio::spawn(serve(peer, by_type));
    let reply = prompt(client.request(Msg::GetTsf { id: 1 })).await;
    assert_eq!(reply.unwrap(), Msg::Tsf { id: 1, tsf_us: 7 });
}

#[tokio::test]
async fn frames_past_a_full_queue_are_counted_and_the_kept_ones_own_their_bytes() {
    let (client, mut pushes, peer) = client(1 << 16);
    tokio::spawn(serve(peer, |_| {
        let mut out = vec![rx_frame(); RX_QUEUE + 5];
        out.push(Msg::AdapterList(vec![]));
        out
    }));
    prompt(client.request(Msg::ListAdapters)).await.unwrap();
    assert_eq!(client.rx_dropped(), 5);

    let mut kept = Vec::new();
    while let Ok(f) = pushes.rx.try_recv() {
        kept.push(f);
    }
    assert_eq!(kept.len(), RX_QUEUE);
    assert!(
        kept.iter().all(|f| f.mpdu.is_unique()),
        "no frame shares a read buffer"
    );
}
