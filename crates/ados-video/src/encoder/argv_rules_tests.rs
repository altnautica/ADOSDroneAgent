//! What each arm's argv must carry whatever the camera: the orientation a CSI
//! camera can apply, the rate cap, the keyframe bound, the arrival stamps, and
//! which source URLs are let through to ffmpeg.

use super::*;

/// The one shell string of a `bash -c` arm.
fn script(cmd: &[String]) -> &str {
    assert_eq!(cmd[0], "bash", "{cmd:?}");
    &cmd[2]
}

fn csi_build(rotation: u32, hflip: bool, vflip: bool) -> Result<Vec<String>, EncoderError> {
    let p = params_cfg(
        EncoderKind::RpicamVid,
        1280,
        720,
        30,
        4000,
        "auto",
        rotation,
        hflip,
        vflip,
        0,
    );
    build_encoder_command(&p, "/dev/video0", RTSP_OUT, Some(&csi()), &rockchip())
}

#[test]
fn a_csi_camera_is_turned_and_flipped_by_rpicam_itself() {
    let upright = csi_build(0, false, false).unwrap();
    for flag in ["--rotation", "--hflip", "--vflip"] {
        assert!(!script(&upright).contains(flag), "{upright:?}");
    }
    let turned = csi_build(180, false, false).unwrap();
    assert!(script(&turned).contains("--rotation 180 "), "{turned:?}");
    let flipped = csi_build(0, true, true).unwrap();
    assert!(script(&flipped).contains("--hflip --vflip "), "{flipped:?}");
}

#[test]
fn a_csi_source_is_opened_by_its_index() {
    let p = params_cfg(
        EncoderKind::RpicamVid,
        1280,
        720,
        30,
        4000,
        "auto",
        0,
        false,
        false,
        0,
    );
    for (source, index) in [("csi", "0"), ("csi:1", "1"), ("/dev/video1", "1")] {
        let cmd = build_encoder_command(&p, source, RTSP_OUT, Some(&csi()), &rockchip()).unwrap();
        let want = format!("--camera {index} ");
        assert!(script(&cmd).contains(&want), "{source}: {cmd:?}");
    }
}

#[test]
fn a_quarter_turn_on_a_csi_camera_is_a_named_error() {
    for degrees in [90, 270] {
        let err = csi_build(degrees, false, false).unwrap_err();
        assert_eq!(err, EncoderError::UnsupportedRotation(degrees));
        assert!(err.to_string().contains(&degrees.to_string()));
    }
}

#[test]
fn software_h264_is_rate_capped_with_a_four_frame_buffer() {
    let usb = |fps, kbps, env: &EncoderEnv| {
        build(
            &params(EncoderKind::Ffmpeg, 1280, 720, fps, kbps),
            "/dev/video1",
            RTSP_OUT,
            &usb_mjpeg(),
            env,
            false,
        )
    };
    for (fps, kbps, bufsize) in [(30, 4000, "533k"), (15, 1500, "400k"), (60, 6000, "400k")] {
        let cmd = usb(fps, kbps, &non_rk_sw());
        assert_eq!(flag_value(&cmd, "-maxrate"), Some(format!("{kbps}k")));
        assert_eq!(flag_value(&cmd, "-bufsize").as_deref(), Some(bufsize));
    }
    // The V4L2 encoder reads neither, so its argv must not suggest a cap.
    let hw = usb(30, 4000, &non_rk_hw());
    assert_eq!(flag_value(&hw, "-c:v").as_deref(), Some("h264_v4l2m2m"));
    assert_eq!(flag_value(&hw, "-maxrate"), None);
    assert_eq!(flag_value(&hw, "-bufsize"), None);
}

#[test]
fn a_keyframe_interval_never_exceeds_one_second() {
    let gop = |fps: u32, interval: u32| {
        let p = params_cfg(
            EncoderKind::Ffmpeg,
            1280,
            720,
            fps,
            4000,
            "auto",
            0,
            false,
            false,
            interval,
        );
        flag_value(
            &build(
                &p,
                "/dev/video1",
                RTSP_OUT,
                &usb_mjpeg(),
                &non_rk_sw(),
                false,
            ),
            "-g",
        )
        .unwrap()
    };
    assert_eq!(gop(30, 5), "5", "an explicit interval is kept");
    assert_eq!(gop(30, 300), "30");
    assert_eq!(gop(10, 15), "10");
    assert_eq!(gop(1, 15), "1");
    assert_eq!(gop(1, 0), "1");
}

/// Raw H.264 on a pipe has no timestamps, so every stage that reads one stamps
/// frames on arrival.
#[test]
fn every_piped_h264_reader_stamps_on_arrival() {
    let stamped = |line: &str| {
        let readers = line.matches("-f h264 -i ").count();
        let stamps = line
            .matches("-use_wallclock_as_timestamps 1 -f h264 -i ")
            .count();
        assert!(readers > 0 && readers == stamps, "{line}");
    };
    stamped(script(&csi_build(0, false, false).unwrap()));
    stamped(script(&build(
        &params(EncoderKind::Gstreamer, 1280, 720, 30, 4000),
        "/dev/video1",
        RTSP_OUT,
        &usb_mjpeg(),
        &rk_mpp_noclient(),
        false,
    )));
    stamped(
        &build(
            &params(EncoderKind::Ffmpeg, 1280, 720, 30, 4000),
            "/dev/video1",
            RTSP_OUT,
            &usb_mjpeg(),
            &rockchip(),
            true,
        )
        .join(" "),
    );
}

#[test]
fn a_network_camera_with_a_login_and_a_query_reaches_ffmpeg_whole() {
    let source = "rtsp://admin:p%40ss!@10.0.0.9:554/Streaming/Channels/101?transport=tcp&a=b";
    let cmd = build(
        &params(EncoderKind::Ffmpeg, 1280, 720, 30, 4000),
        source,
        RTSP_OUT,
        &ip_cam(),
        &rockchip(),
        false,
    );
    assert_eq!(cmd[0], "ffmpeg", "never through a shell");
    assert_eq!(flag_value(&cmd, "-i").as_deref(), Some(source));
}

#[test]
fn a_malformed_network_source_is_refused_without_its_login() {
    for source in [
        "rtsp://admin:hunter2@10.0.0.9/live stream",
        "rtsp://admin:hunter2@10.0.0.9/live\n-f",
        "rtsp://admin:hunter2@10.0.0.9/\u{7f}",
        "rtsp://admin:hunter2@/live",
        "rtsp://admin:hunter2@:554/live",
        "gopher://admin:hunter2@10.0.0.9/live",
    ] {
        let err = validate_source(source).unwrap_err();
        assert!(
            matches!(err, EncoderError::InvalidSource { .. }),
            "{source:?}: {err:?}"
        );
        let said = format!("{err} {err:?}");
        assert!(!said.contains("hunter2"), "{said}");
    }
}

#[test]
fn a_pi_5_class_board_encodes_csi_in_software() {
    assert!(!encoder_is_hardware("rpicam-vid", true));
    assert!(encoder_is_hardware("rpicam-vid", false));
    assert!(encoder_is_hardware("ffmpeg-h264_v4l2m2m", true));
}
