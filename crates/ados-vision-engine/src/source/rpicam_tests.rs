//! The source against a stand-in `rpicam-vid`: a shell script that records its
//! arguments and writes frames the way each test needs.

use super::*;
use std::path::Path;

const W: u32 = 64;
const H: u32 = 2;
/// `W * H * 3 / 2`.
const FRAME: usize = 192;

fn settings() -> RpicamSettings {
    RpicamSettings {
        camera: 0,
        width: W,
        height: H,
        fps: 30,
        exposure_us: None,
        gain: None,
        rotation: 0,
        hflip: false,
        vflip: false,
    }
}

/// A source whose program is a script running `body` in `dir`.
fn source(dir: &Path, body: &str, settings: RpicamSettings) -> RpicamSource {
    let program = dir.join("rpicam-vid");
    let text = format!("#!/bin/sh\ncd '{}'\n{body}\n", dir.display());
    let written = dir.join("body");
    std::fs::write(&written, text).unwrap();
    // The executable is written by another process: a write handle of ours,
    // inherited by a child another test forks, would make it "text file busy".
    let copied = std::process::Command::new("install")
        .args(["-m", "755"])
        .args([&written, &program])
        .status();
    assert!(copied.unwrap().success());
    RpicamSource {
        program: program.to_string_lossy().into_owned(),
        ..RpicamSource::new("main", settings)
    }
}

/// A shell command that writes `n` bytes of `c`.
fn put(n: usize, c: char) -> String {
    format!("printf '%{n}s' '' | tr ' ' '{c}'")
}

#[tokio::test]
async fn frames_arrive_whole_across_partial_writes() {
    let dir = tempfile::tempdir().unwrap();
    // Two frames in three writes, none of them on the frame boundary.
    let body = [
        put(100, 'a'),
        "sleep 0.05".into(),
        put(FRAME - 100, 'a') + "; " + &put(50, 'b'),
        "sleep 0.05".into(),
        put(FRAME - 50, 'b'),
        "sleep 30".into(),
    ]
    .join("\n");
    let mut src = source(dir.path(), &body, settings());
    let before = mono_ns();
    for c in *b"ab" {
        let f = src.next_frame().await.unwrap();
        assert_eq!((f.width, f.height, f.format), (W, H, FrameFormat::Yuv420p));
        assert_eq!(f.data.len(), FRAME);
        let (luma, chroma) = f.data.split_at(128);
        // Brought to the frame bus's limited range.
        assert!(luma.iter().all(|v| *v == crate::yuv::luma_to_limited(c)));
        assert!(chroma
            .iter()
            .all(|v| *v == crate::yuv::chroma_to_limited(c)));
        assert!(f.timing.ts_ns >= before && f.timing.ts_ns <= mono_ns());
        assert_eq!(f.timing.ts_sensor_ns, None);
        src.recycler().give(f.data);
    }
    assert_eq!(src.pool.allocations(), 1);
}

#[tokio::test]
async fn the_end_of_the_stream_is_an_error_with_the_last_messages() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!(
        "{}\necho '[0:01:02.345] [99]  INFO Camera started' >&2\n\
         echo '[0:01:02.345] [99] ERROR Camera link down' >&2\n\
         echo 'ERROR: *** no cameras available ***' >&2",
        put(FRAME + 7, 'a')
    );
    let mut src = source(dir.path(), &body, settings());
    src.next_frame().await.unwrap();
    let e = src.next_frame().await.unwrap_err().to_string();
    assert_eq!(
        e,
        "rpicam-vid ended: ERROR Camera link down; ERROR: *** no cameras available ***"
    );
    // The next call opens the camera again, on a frame boundary.
    let f = src.next_frame().await.unwrap();
    assert!(f.data[..128]
        .iter()
        .all(|v| *v == crate::yuv::luma_to_limited(b'a')));
}

#[tokio::test]
async fn a_silent_camera_is_an_error_after_three_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("{}\nsleep 30", put(FRAME + 10, 'a'));
    let mut src = source(dir.path(), &body, settings());
    src.next_frame().await.unwrap();
    let started = std::time::Instant::now();
    let error = src.next_frame().await.unwrap_err().to_string();
    let took = started.elapsed();
    assert!(
        took >= FRAME_SILENCE && took < FRAME_SILENCE * 2,
        "{took:?}"
    );
    let camera = "main".to_string();
    assert!(ados_protocol::vision_status::SourceError { camera, error }.is_silence());
}

#[tokio::test]
async fn a_program_that_is_not_installed_is_named() {
    let mut src = RpicamSource {
        program: "/nonexistent/rpicam-vid".into(),
        ..RpicamSource::new("main", settings())
    };
    let e = src.next_frame().await.unwrap_err().to_string();
    assert_eq!(e, "/nonexistent/rpicam-vid did not start");
}

#[tokio::test]
async fn the_entry_reaches_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("echo \"$*\" > args\n{}\nsleep 30", put(FRAME, 'a'));
    let s = RpicamSettings {
        camera: 1,
        exposure_us: Some(4000),
        gain: Some(2.5),
        rotation: 180,
        hflip: true,
        vflip: true,
        ..settings()
    };
    let mut src = source(dir.path(), &body, s);
    src.next_frame().await.unwrap();
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert_eq!(
        args.trim(),
        "--codec yuv420 --width 64 --height 2 --framerate 30 --timeout 0 --nopreview \
         --verbose=0 --flush --camera 1 --shutter 4000 --gain 2.5 --rotation 180 --hflip \
         --vflip -o -"
    );
}

#[cfg(target_os = "linux")]
mod group {
    use super::*;

    /// Whether `pid` is a live process (a zombie is not).
    fn alive(pid: &str) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| !s.rsplit(')').next().unwrap_or("").starts_with(" Z"))
    }

    /// A capture that streams one frame, its two PIDs (leader and a child it
    /// forked) taken from the files the script wrote.
    async fn streaming(dir: &Path) -> (RpicamSource, [String; 2]) {
        let body = format!(
            "echo $$ > leader\nsleep 30 &\necho $! > member\n{}\nwait",
            put(FRAME, 'a')
        );
        let mut src = source(dir, &body, settings());
        src.next_frame().await.unwrap();
        let pids = ["leader", "member"].map(|f| {
            let pid = std::fs::read_to_string(dir.join(f)).unwrap();
            pid.trim().to_string()
        });
        assert!(pids.iter().all(|p| alive(p)));
        (src, pids)
    }

    async fn all_dead(pids: &[String]) {
        for _ in 0..100 {
            if !pids.iter().any(|p| alive(p)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("a member of the capture group outlived it");
    }

    #[tokio::test]
    async fn dropping_the_source_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let (src, pids) = streaming(dir.path()).await;
        drop(src);
        all_dead(&pids).await;
    }

    #[tokio::test]
    async fn a_read_cancelled_mid_frame_ends_the_capture() {
        let dir = tempfile::tempdir().unwrap();
        let (mut src, pids) = streaming(dir.path()).await;
        let cut = tokio::time::timeout(Duration::from_millis(50), src.next_frame()).await;
        assert!(cut.is_err());
        all_dead(&pids).await;
    }

    #[tokio::test]
    async fn an_error_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let (mut src, pids) = streaming(dir.path()).await;
        assert!(src.next_frame().await.is_err());
        all_dead(&pids).await;
    }
}
