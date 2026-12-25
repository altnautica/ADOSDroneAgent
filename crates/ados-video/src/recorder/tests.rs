use super::capture::segment_path;
#[cfg(unix)]
use super::capture::tend;
use super::*;
#[cfg(unix)]
use serde_json::json;
use std::path::Path;

/// A stand-in ffmpeg running `script` with `$out` set to the output path, the
/// last argument. Handed to the recorder by path, never through `PATH`, which
/// is process-global: a fake found there runs in place of the real ffmpeg of
/// any test beside this one.
#[cfg(unix)]
fn fake_ffmpeg(dir: &Path, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let fake = dir.join("fake-ffmpeg");
    std::fs::write(&fake, format!("#!/bin/sh\nfor out; do :; done\n{script}\n")).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake.to_string_lossy().into_owned()
}

/// Start a capture. A script written moments ago can refuse to exec with
/// ETXTBSY while a fork running concurrently in another test still holds the
/// write descriptor it inherited, which is retried briefly.
#[cfg(unix)]
async fn start(rec: &GroundStationRecorder, hint: &str) -> RecordingStarted {
    let mut busy_retries = 0;
    loop {
        match rec.start(Some(hint)).await {
            Ok(started) => return started,
            Err(e) if e.message.contains("Text file busy") && busy_retries < 50 => {
                busy_retries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("start succeeds: {e:?}"),
        }
    }
}

/// Wait for `path` to hold something. A freshly written script can take
/// hundreds of milliseconds to run for the first time.
#[cfg(unix)]
async fn written(path: &Path) -> bool {
    for _ in 0..200 {
        if segment_has_data(path) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[test]
fn filename_has_no_hint_when_absent() {
    let name = generate_filename(None);
    assert!(name.ends_with(".mp4"));
    // No underscore-separated hint segment.
    assert!(!name.trim_end_matches(".mp4").contains('_'));
}

#[test]
fn filename_appends_a_sanitised_hint() {
    let name = generate_filename(Some("test flight!@#"));
    assert!(name.ends_with("_testflight.mp4"), "got {name}");
}

#[test]
fn filename_keeps_dash_and_underscore_in_the_hint() {
    let name = generate_filename(Some("pipe-run_2"));
    assert!(name.ends_with("_pipe-run_2.mp4"), "got {name}");
}

#[test]
fn filename_drops_a_hint_that_sanitises_to_empty() {
    let name = generate_filename(Some("!!!"));
    assert!(name.ends_with(".mp4"));
    assert!(!name.trim_end_matches(".mp4").contains('_'));
}

#[test]
fn filename_truncates_a_long_hint_to_48_chars() {
    let long = "a".repeat(100);
    let name = generate_filename(Some(&long));
    let hint = name
        .trim_end_matches(".mp4")
        .rsplit('_')
        .next()
        .unwrap_or("");
    assert_eq!(hint.len(), 48);
}

#[test]
fn iso8601_renders_a_utc_offset_not_a_z() {
    let s = now_iso8601();
    assert!(s.ends_with("+00:00"), "got {s}");
    assert!(!s.ends_with('Z'));
}

#[test]
fn round2_rounds_to_two_decimals() {
    assert_eq!(round2(60.0), 60.0);
    assert_eq!(round2(1.2345), 1.23);
    assert_eq!(round2(1.235), 1.24);
}

#[tokio::test]
async fn an_idle_recorder_is_not_active() {
    let dir = tempfile::tempdir().unwrap();
    let rec = GroundStationRecorder::new(dir.path(), DEFAULT_RTSP_URL);
    assert!(!rec.is_active().await);
    assert_eq!(rec.current_filename().await, None);
}

#[tokio::test]
async fn stop_when_idle_is_not_active_error() {
    let dir = tempfile::tempdir().unwrap();
    let rec = GroundStationRecorder::new(dir.path(), DEFAULT_RTSP_URL);
    let err = rec.stop().await.unwrap_err();
    assert_eq!(err.code, "E_RECORDING_NOT_ACTIVE");
    assert_eq!(err.message, "no recording is currently active");
}

#[tokio::test]
async fn start_without_ffmpeg_is_ffmpeg_not_found() {
    let dir = tempfile::tempdir().unwrap();
    for absent in [
        "ados-no-such-ffmpeg".to_string(),
        dir.path().join("ffmpeg").to_string_lossy().into_owned(),
    ] {
        let rec =
            GroundStationRecorder::new(dir.path(), DEFAULT_RTSP_URL).with_ffmpeg(absent.clone());
        let err = rec.start(None).await.unwrap_err();
        assert_eq!(err.code, "E_FFMPEG_NOT_FOUND", "{absent}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn start_and_stop_full_cycle_against_a_fake_ffmpeg() {
    // The fake writes a few bytes to the output path it is handed, so the stop
    // summary reports a real size, then idles until it is terminated.
    let bindir = tempfile::tempdir().unwrap();
    let recdir = tempfile::tempdir().unwrap();
    let rec = GroundStationRecorder::new(recdir.path(), DEFAULT_RTSP_URL).with_ffmpeg(fake_ffmpeg(
        bindir.path(),
        "printf 'data' > \"$out\"\nsleep 30",
    ));

    let started = start(&rec, "cycle").await;
    // Sorted keys: the bytes the route's `json!` body had.
    let wire = serde_json::to_string(&started).unwrap();
    assert_eq!(wire, serde_json::to_value(&started).unwrap().to_string());
    let started = serde_json::to_value(started).unwrap();
    assert!(rec.is_active().await, "a capture is in flight after start");
    // The start body shape.
    let started_name = started["filename"].as_str().unwrap().to_string();
    assert!(started_name.ends_with("_cycle.mp4"));
    assert!(started["started_at"].as_str().unwrap().ends_with("+00:00"));
    assert!(started["path"]
        .as_str()
        .unwrap()
        .ends_with(&format!("/{started_name}")));

    // A second start while active is the 409.
    let busy = rec.start(None).await.unwrap_err();
    assert_eq!(busy.code, "E_RECORDING_ACTIVE");

    assert!(written(Path::new(started["path"].as_str().unwrap())).await);
    assert!(rec.is_capturing().await, "video is being written");

    let stopped = rec.stop().await.expect("stop succeeds");
    let wire = serde_json::to_string(&stopped).unwrap();
    assert_eq!(wire, serde_json::to_value(&stopped).unwrap().to_string());
    let stopped = serde_json::to_value(stopped).unwrap();
    assert!(!rec.is_active().await, "idle after stop");
    assert!(!rec.is_capturing().await);
    // The stop body shape: the four fields, the filename echoed.
    assert_eq!(stopped["filename"].as_str().unwrap(), started_name);
    assert!(stopped["stopped_at"].as_str().unwrap().ends_with("+00:00"));
    assert!(stopped["duration_seconds"].as_f64().unwrap() >= 0.0);
    assert_eq!(stopped["size_bytes"].as_u64().unwrap(), 4); // "data"
}

/// A capture whose ffmpeg is chatty on stderr must keep writing.
///
/// The fake writes far more than a pipe buffer holds to stderr BEFORE it
/// touches the output file. With stderr piped and never read, the write
/// blocks once the pipe fills and the output never appears — exactly the
/// recording that silently stops growing mid-flight.
#[cfg(unix)]
#[tokio::test]
async fn a_chatty_ffmpeg_keeps_recording() {
    let bindir = tempfile::tempdir().unwrap();
    let recdir = tempfile::tempdir().unwrap();
    let rec = GroundStationRecorder::new(recdir.path(), DEFAULT_RTSP_URL).with_ffmpeg(fake_ffmpeg(
        bindir.path(),
        "i=0; while [ $i -lt 4000 ]; do echo \"frame=$i fps=30 q=23.0 size=512kB time=00:00:01 bitrate=4000kbits/s speed=1x\" >&2; i=$((i+1)); done\n\
         printf 'data' > \"$out\"\nsleep 30",
    ));

    let started = start(&rec, "chatty").await;
    let wrote = written(Path::new(&started.path)).await;
    let _ = rec.stop().await;
    assert!(
        wrote,
        "the capture blocked on a full stderr pipe and never wrote its output"
    );
}

/// The recorder's muxer flags are a data-integrity contract, not tuning.
///
/// A plain or `+faststart` MP4 writes its `moov` atom only when the muxer
/// closes cleanly, so a ground station that loses power, is SIGKILLed or
/// fills its disk mid-capture leaves a file `ffprobe` reports as "moov
/// atom not found" — the whole flight recording, not its tail. This test
/// captures the literal argv the recorder hands ffmpeg so a future
/// simplification of the invocation cannot silently give that back.
#[cfg(unix)]
#[tokio::test]
async fn the_capture_is_muxed_as_a_fragmented_mp4() {
    let bindir = tempfile::tempdir().unwrap();
    let recdir = tempfile::tempdir().unwrap();
    // Record the argv beside the output file, then idle so the capture
    // stays "in flight" while the assertions run. The rename makes the file
    // appear whole.
    let rec = GroundStationRecorder::new(recdir.path(), DEFAULT_RTSP_URL).with_ffmpeg(fake_ffmpeg(
        bindir.path(),
        "printf '%s\\n' \"$@\" > \"$out.tmp\"\nmv \"$out.tmp\" \"$out.argv\"\nsleep 30",
    ));

    let out_path = start(&rec, "frag").await.path;
    assert!(written(Path::new(&format!("{out_path}.argv"))).await);
    let _ = rec.stop().await;

    let argv: Vec<String> = std::fs::read_to_string(format!("{out_path}.argv"))
        .expect("the fake ffmpeg recorded its argv")
        .lines()
        .map(str::to_string)
        .collect();

    let movflags = argv
        .iter()
        .position(|a| a == "-movflags")
        .expect("the recorder passes -movflags");
    assert_eq!(argv[movflags + 1], RECORDER_MOVFLAGS);
    assert!(
        argv[movflags + 1].contains("frag_keyframe")
            && argv[movflags + 1].contains("empty_moov")
            && argv[movflags + 1].contains("default_base_moof"),
        "a capture killed mid-write is only playable with all three fMP4 flags: {argv:?}"
    );
    assert!(
        !argv.iter().any(|a| a.contains("faststart")),
        "+faststart defers the moov atom to a clean exit: {argv:?}"
    );
    let flush = argv
        .iter()
        .position(|a| a == "-flush_packets")
        .expect("the recorder flushes each packet out of the AVIO buffer");
    assert_eq!(argv[flush + 1], "1");
}

#[test]
fn segments_are_numbered_beside_the_first_file() {
    let first = Path::new("/rec/2026-01-01T00-00-00_flight.mp4");
    assert_eq!(
        segment_path(first, 2),
        Path::new("/rec/2026-01-01T00-00-00_flight_part2.mp4")
    );
}

/// A capture whose ffmpeg exits while the recording is wanted continues in
/// a new segment, and stop reports every segment and the interruption.
#[cfg(unix)]
#[tokio::test]
async fn an_interrupted_capture_continues_in_a_new_segment() {
    // The first segment ends at once (an RTSP EOF); later ones keep going.
    let bindir = tempfile::tempdir().unwrap();
    let recdir = tempfile::tempdir().unwrap();
    let rec = GroundStationRecorder::new(recdir.path(), DEFAULT_RTSP_URL).with_ffmpeg(fake_ffmpeg(
        bindir.path(),
        "printf 'data' > \"$out\"\ncase \"$out\" in *_part*) sleep 30 ;; *) exit 1 ;; esac",
    ));

    let first = start(&rec, "seg").await.filename;
    let second = format!("{}_part2.mp4", first.trim_end_matches(".mp4"));
    assert!(
        written(&recdir.path().join(&second)).await,
        "a new segment starts after the capture exits"
    );
    assert!(rec.is_active().await);

    let stopped = serde_json::to_value(rec.stop().await.expect("stop succeeds")).unwrap();
    assert_eq!(stopped["filename"].as_str().unwrap(), first);
    assert_eq!(stopped["segments"], json!([first, second]));
    assert_eq!(stopped["interrupted_count"], 1);
    assert_eq!(stopped["size_bytes"].as_u64().unwrap(), 8);
    assert!(!rec.is_active().await);
}

#[cfg(unix)]
fn setup(ffmpeg: &str, free_bytes: fn(&Path) -> Option<u64>) -> CaptureSetup {
    CaptureSetup {
        rtsp_url: DEFAULT_RTSP_URL.to_string(),
        ffmpeg: ffmpeg.to_string(),
        free_bytes,
    }
}

/// A long source outage: every run exits without writing a file (`false` takes
/// any arguments and fails). The capture stays wanted on its first file name
/// instead of collecting a segment name per attempt.
#[cfg(unix)]
#[tokio::test]
async fn a_run_that_writes_nothing_uses_no_segment() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("flight.mp4");
    let setup = setup("false", |_| None);
    let mut inner = Inner::default();
    for _ in 0..5 {
        tend(&mut inner, &setup, &first);
        assert_eq!(inner.segments, std::slice::from_ref(&first));
        let run = inner.process.as_mut().expect("a run was started");
        for _ in 0..200 {
            if !run.is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!run.is_running());
    }
    assert_eq!(inner.interrupted_count, 0, "no video was cut short");
}

/// A volume that fills up while recording starts no further run until there is
/// space again.
#[cfg(unix)]
#[tokio::test]
async fn no_run_is_started_on_a_full_volume() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("flight.mp4");
    std::fs::write(&first, b"data").unwrap();
    let mut inner = Inner {
        segments: vec![first.clone()],
        ..Inner::default()
    };
    let full = setup("false", |_| Some(MIN_FREE_BYTES - 1));
    tend(&mut inner, &full, &first);
    assert!(inner.process.is_none());
    assert_eq!(inner.segments, std::slice::from_ref(&first));

    let freed = setup("false", |_| Some(MIN_FREE_BYTES));
    tend(&mut inner, &freed, &first);
    assert!(inner.process.is_some());
    assert_eq!(inner.segments, [first.clone(), segment_path(&first, 2)]);
}
