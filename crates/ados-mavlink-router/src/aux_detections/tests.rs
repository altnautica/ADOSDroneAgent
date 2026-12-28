use super::*;
use std::collections::BTreeMap;

use ados_protocol::aux_mux;
use ados_protocol::detections_radio::{RadioDecoder, MIN_SEND_INTERVAL};
use ados_protocol::framebus::{BoundingBox, Detection, VISION_DETECTION_VERSION};
use ados_protocol::ipc::IpcBroadcast;
use ados_protocol::vision_status::{CameraDemandStatus, DemandLeaseStatus, DetectionDemandStatus};
use tokio::net::UdpSocket;

use crate::aux_tee::{RateShaper, ShaperConfig};

fn detection(track: u64, x: f32) -> Detection {
    Detection {
        bbox: Some(BoundingBox {
            x,
            y: 100.0,
            width: 100.0,
            height: 100.0,
        }),
        class_label: "person".into(),
        confidence: 0.9,
        track_id: Some(track),
        assoc_confidence: None,
        lock_state: None,
        attributes: None,
        mask: None,
        keypoints: None,
        depth: None,
        world_pos: None,
        track_state: None,
        appearance_id: None,
    }
}

fn batch(camera_id: &str, ts_ms: i64, detections: Vec<Detection>) -> DetectionBatch {
    DetectionBatch {
        v: VISION_DETECTION_VERSION,
        model_id: "det".into(),
        camera_id: camera_id.into(),
        frame_id: 1,
        ts_ms,
        ts_sensor_ms: None,
        camera_pose: None,
        frame_width: 1000,
        frame_height: 1000,
        crop_window: None,
        detections,
    }
}

fn tracks(b: &DetectionBatch) -> Vec<u64> {
    b.detections.iter().filter_map(|d| d.track_id).collect()
}

// ---- the schedule ----

#[test]
fn a_camera_sends_its_newest_batch_five_times_a_second_at_most() {
    let start = Instant::now();
    let mut s = Schedule::default();
    let mut sent = Vec::new();
    // Thirty batches a second for two seconds.
    for i in 0..60u64 {
        let at = start + Duration::from_millis(i * 1000 / 30);
        s.offer(batch("main", 0, vec![detection(i, 0.0)]), at, 0);
        sent.extend(s.take_due(at).iter().map(|b| (at, tracks(b)[0], i)));
    }
    assert!((9..=10).contains(&sent.len()), "{} batches", sent.len());
    for pair in sent.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= MIN_SEND_INTERVAL);
    }
    assert!(sent.iter().all(|(_, track, newest)| track == newest));
}

#[test]
fn a_waiting_batch_is_replaced_never_queued_and_cameras_do_not_share_a_turn() {
    let start = Instant::now();
    let mut s = Schedule::default();
    s.offer(batch("main", 0, vec![detection(1, 0.0)]), start, 0);
    assert_eq!(s.take_due(start).len(), 1);
    assert_eq!(s.next_due(), None, "nothing waits");

    s.offer(batch("main", 0, vec![detection(2, 0.0)]), start, 0);
    s.offer(batch("main", 0, vec![detection(3, 0.0)]), start, 0);
    s.offer(batch("belly", 0, vec![detection(4, 0.0)]), start, 0);
    let first = s.take_due(start);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].camera_id, "belly");

    let due = s.next_due().unwrap();
    assert_eq!(due, start + MIN_SEND_INTERVAL);
    let second = s.take_due(due);
    assert_eq!(second.len(), 1);
    assert_eq!(tracks(&second[0]), [3]);
    assert!(s.take_due(due + MIN_SEND_INTERVAL).is_empty());
}

#[test]
fn a_replayed_old_batch_is_not_sent_as_current() {
    let now = Instant::now();
    let mut s = Schedule::default();
    s.offer(batch("main", 1_000, vec![detection(1, 0.0)]), now, 2_001);
    assert!(s.take_due(now).is_empty());
    s.offer(batch("main", 1_000, vec![detection(1, 0.0)]), now, 2_000);
    assert_eq!(s.take_due(now).len(), 1);
}

#[test]
fn a_crop_pass_keeps_the_boxes_outside_its_window_for_a_second() {
    let window = BoundingBox {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 400.0,
    };
    let crop = |ts| DetectionBatch {
        crop_window: Some(window),
        ..batch("main", ts, vec![detection(1, 50.0)])
    };
    let mut now = Instant::now();
    let mut s = Schedule::default();
    // Track 1 and 2 lie inside the window, 3 outside.
    let whole = vec![detection(1, 0.0), detection(2, 200.0), detection(3, 700.0)];
    s.offer(batch("main", 0, whole), now, 0);
    assert_eq!(tracks(&s.take_due(now)[0]), [1, 2, 3]);

    now += MIN_SEND_INTERVAL;
    s.offer(crop(1_000), now, 1_000);
    let sent = s.take_due(now);
    assert_eq!(tracks(&sent[0]), [1, 3], "2 is gone from the window");
    assert_eq!(sent[0].detections[0].bbox.unwrap().x, 50.0);
    assert!(sent[0].crop_window.is_none());

    now += MIN_SEND_INTERVAL;
    s.offer(crop(1_001), now, 1_001);
    assert_eq!(tracks(&s.take_due(now)[0]), [1]);
}

// ---- the running task ----

/// The engine's status file with one lease on `main`.
fn write_status(path: &Path, owner: Option<&str>) {
    let leases = owner
        .map(|owner| DemandLeaseStatus {
            owner: owner.into(),
            remaining_ms: 5_000,
        })
        .into_iter()
        .collect();
    let status = VisionStatus {
        detection: Some(DetectionDemandStatus {
            mode: "always".into(),
            cameras: BTreeMap::from([(
                "main".into(),
                CameraDemandStatus {
                    detecting: true,
                    leases,
                    ..CameraDemandStatus::default()
                },
            )]),
        }),
        ..VisionStatus::default()
    };
    ados_protocol::sidecar::write_json_atomic(path, &status, 0o644).unwrap();
}

struct Bench {
    engine: IpcBroadcast,
    radio: UdpSocket,
    status: PathBuf,
    cancel: Shutdown,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

/// The task under test between a stand-in engine and a stand-in radio.
async fn bench(owner: Option<&str>, shaper: ShaperConfig) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("vision-detections.sock");
    let status = dir.path().join("vision-status.json");
    let (engine, _) = IpcBroadcast::bind(&sock, 64, true, None).await.unwrap();
    write_status(&status, owner);
    let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let out = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    out.connect(radio.local_addr().unwrap()).await.unwrap();
    let cancel = Shutdown::new();
    let task = tokio::spawn(run(
        DetectionsLane {
            detections_sock: sock,
            vision_status: status.clone(),
            egress: Arc::new(AuxEgress::connected_for_test(out)),
            shaper: RateShaper::shared(shaper),
        },
        cancel.clone(),
    ));
    Bench {
        engine,
        radio,
        status,
        cancel,
        task,
        _dir: dir,
    }
}

impl Bench {
    /// Publish at 20 Hz for `span` and return what went on air meanwhile.
    async fn publish_for(&self, span: Duration) -> Vec<Vec<u8>> {
        let until = Instant::now() + span;
        let mut buf = [0u8; 2048];
        let mut on_air = Vec::new();
        while Instant::now() < until {
            let body = batch("main", now_ms(), vec![detection(7, 0.0)])
                .to_msgpack()
                .unwrap();
            let frame = ados_protocol::frame::encode_frame(&body, STATE_V2_MAX_FRAME).unwrap();
            self.engine.broadcast(frame.into()).await;
            let tick = tokio::time::Instant::now() + Duration::from_millis(50);
            while let Ok(Ok(n)) = tokio::time::timeout_at(tick, self.radio.recv(&mut buf)).await {
                on_air.push(buf[..n].to_vec());
            }
        }
        on_air
    }

    async fn stop(self) {
        self.cancel.trigger();
        tokio::time::timeout(Duration::from_secs(2), self.task)
            .await
            .expect("the task ends promptly")
            .unwrap();
    }
}

#[tokio::test]
async fn a_ground_radio_lease_puts_named_boxes_on_the_lane_and_its_end_stops_them() {
    let b = bench(Some(GROUND_RADIO_OWNER), ShaperConfig::default()).await;
    let on_air = b.publish_for(Duration::from_millis(900)).await;

    let mut ground = RadioDecoder::new();
    let batches: Vec<DetectionBatch> = on_air
        .iter()
        .filter_map(|d| {
            let (channel, payload) = aux_mux::decode(d).unwrap();
            assert_eq!(channel, AuxChannel::Detections);
            ground.accept(payload).unwrap()
        })
        .collect();
    assert!((2..=5).contains(&batches.len()), "{}", batches.len());
    // The tables went first, so even the first batch is named.
    assert!(batches.iter().all(|b| b.camera_id == "main"
        && b.model_id == "det"
        && b.detections[0].class_label == "person"
        && b.detections[0].track_id == Some(7)));

    write_status(&b.status, None);
    b.publish_for(DEMAND_POLL + Duration::from_millis(300))
        .await;
    assert!(b.publish_for(Duration::from_millis(400)).await.is_empty());
    assert_eq!(b.engine.client_count().await, 0, "the engine is let go");
    b.stop().await;
}

#[tokio::test]
async fn nothing_is_sent_or_read_without_a_ground_radio_lease() {
    for owner in [None, Some("operator")] {
        let b = bench(owner, ShaperConfig::default()).await;
        assert!(b.publish_for(Duration::from_millis(500)).await.is_empty());
        assert_eq!(b.engine.client_count().await, 0);
        b.stop().await;
    }
}

#[tokio::test]
async fn boxes_are_dropped_when_telemetry_has_spent_the_budget() {
    // The bucket starts full but holds less than one datagram above the line
    // boxes may not cross.
    let tight = ShaperConfig {
        budget_bytes_per_sec: 0.0,
        burst_bytes: 100.0,
        bulk_reserve_bytes: 80.0,
    };
    let b = bench(Some(GROUND_RADIO_OWNER), tight).await;
    assert!(b.publish_for(Duration::from_millis(500)).await.is_empty());
    b.stop().await;
}

#[tokio::test]
async fn a_status_file_the_engine_stopped_writing_wants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vision-status.json");
    assert!(wanted_cameras(&path).is_empty());
    write_status(&path, Some(GROUND_RADIO_OWNER));
    assert_eq!(wanted_cameras(&path), BTreeSet::from(["main".to_string()]));
    let old = SystemTime::now() - Duration::from_secs(11);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(wanted_cameras(&path).is_empty());
}
