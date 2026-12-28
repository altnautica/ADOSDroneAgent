use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ados_protocol::mediamtx_api::ApiKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::super::radio_bytes;
use super::*;

/// Poll once per interval with `(path bytes, packets delivered this interval)`.
fn run(seq: &[(Option<u64>, u64)]) -> Vec<Verdict> {
    let mut wd = StallWatchdog::new();
    let t0 = Instant::now();
    let mut delivered = 0;
    seq.iter()
        .enumerate()
        .map(|(i, (bytes, packets))| {
            delivered += packets;
            wd.observe(*bytes, delivered, t0 + POLL_INTERVAL * i as u32)
        })
        .collect()
}

#[test]
fn a_flat_counter_while_video_is_delivered_restarts_the_server() {
    // Grows once, then flat for 12 s with video arriving.
    let mut seq = vec![(Some(100), 50), (Some(200), 50)];
    seq.extend(std::iter::repeat_n((Some(200), 50), 6));
    let v = run(&seq);
    assert!(v[..7].iter().all(|v| *v == Verdict::Healthy));
    assert_eq!(v[7], Verdict::Stalled);

    // An unanswered poll in between hides nothing.
    seq[4].0 = None;
    assert_eq!(run(&seq)[7], Verdict::Stalled);
}

#[test]
fn a_flat_counter_with_nothing_delivered_is_idle() {
    let seq: Vec<_> = std::iter::repeat_n((Some(0), 0), 30).collect();
    assert!(run(&seq).iter().all(|v| *v == Verdict::Healthy));

    // A poll with nothing delivered restarts the window.
    let mut seq = vec![(Some(10), 50)];
    seq.extend(std::iter::repeat_n((Some(10), 50), 4));
    seq.push((Some(10), 0));
    seq.extend(std::iter::repeat_n((Some(10), 50), 5));
    assert!(run(&seq).iter().all(|v| *v == Verdict::Healthy));
}

/// A control API of a station whose drones are all on the hotspot, polled as the
/// service polls it but on a clock that jumps from poll to poll.
struct HotspotStation {
    answers: Arc<AtomicBool>,
    port: u16,
    dir: tempfile::TempDir,
    wd: StallWatchdog,
    now: Instant,
}

impl HotspotStation {
    async fn start(answers: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        ApiKey::new("k").store(&dir.path().join("api.key")).unwrap();
        let answers = Arc::new(AtomicBool::new(answers));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let answering = answers.clone();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(conn.read_u8().await.unwrap());
                }
                if answering.load(Ordering::SeqCst) {
                    let reply = "HTTP/1.1 200 OK\r\n\r\n{\"items\":[\
                        {\"name\":\"d01-grid\",\"ready\":true,\"bytesReceived\":9}]}";
                    conn.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });
        Self {
            answers,
            port,
            dir,
            wd: StallWatchdog::new(),
            now: Instant::now(),
        }
    }

    /// Poll every [`POLL_INTERVAL`] for `span`. How long it took to be found
    /// silent, `None` when it was healthy throughout.
    async fn silent_after(&mut self, answers: bool, span: Duration) -> Option<Duration> {
        self.answers.store(answers, Ordering::SeqCst);
        let from = self.now;
        while self.now < from + span {
            let bytes = radio_bytes(self.port, &self.dir.path().join("api.key")).await;
            assert_eq!(bytes.is_some(), answers);
            let verdict = self.wd.observe(bytes, 0, self.now);
            if verdict != Verdict::Healthy {
                assert_eq!(verdict, Verdict::Silent);
                return Some(self.now - from);
            }
            self.now += POLL_INTERVAL;
        }
        None
    }
}

const LONG: Duration = Duration::from_secs(300);

#[tokio::test]
async fn a_silent_server_is_restarted_though_no_radio_delivers() {
    let mut station = HotspotStation::start(true).await;
    assert_eq!(station.silent_after(true, LONG).await, None);
    let found = station.silent_after(false, LONG).await;
    assert_eq!(found, Some(SILENT_WINDOW));
}

#[tokio::test]
async fn one_missed_poll_does_not_count_even_after_a_long_gap() {
    let mut station = HotspotStation::start(true).await;
    for _ in 0..10 {
        assert_eq!(station.silent_after(true, POLL_INTERVAL).await, None);
        // The poll came late, as after a slow kick of old readers.
        station.now += SILENT_WINDOW * 2;
        assert_eq!(station.silent_after(false, POLL_INTERVAL).await, None);
    }
}

#[tokio::test]
async fn a_slow_start_is_waited_for_and_a_start_that_never_ends_is_not() {
    let mut station = HotspotStation::start(false).await;
    let slow = START_WINDOW - POLL_INTERVAL;
    assert_eq!(station.silent_after(false, slow).await, None);
    assert_eq!(station.silent_after(true, LONG).await, None);
    // Once it has answered, the short window holds.
    let found = station.silent_after(false, LONG).await;
    assert_eq!(found, Some(SILENT_WINDOW));

    let mut station = HotspotStation::start(false).await;
    let found = station.silent_after(false, LONG).await;
    assert_eq!(found, Some(START_WINDOW));
}
