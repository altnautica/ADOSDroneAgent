use super::*;

fn fit(dir: &Path, body: Value) -> PathBuf {
    let path = dir.join("touch.calib");
    std::fs::write(&path, body.to_string()).unwrap();
    path
}

#[test]
fn a_fit_counts_for_a_request_only_when_it_is_newer() {
    let dir = tempfile::tempdir().unwrap();
    let good = json!({"version": 1, "calibrated": true, "matrix": [1, 0, 0, 0, 1, 0]});
    let path = fit(dir.path(), good);
    let view = calibration_view(&path, false, None);
    assert!(view.calibrated);
    let saved_at = view.calib_mtime_ms.unwrap();
    let after = calibration_view(&path, true, Some(("a".into(), saved_at + 1)));
    assert!(!after.calibrated && after.requested);
    assert_eq!(after.request_id.as_deref(), Some("a"));
    let before = calibration_view(&path, false, Some(("a".into(), saved_at - 1)));
    assert!(before.calibrated);
}

#[test]
fn a_skip_marker_or_a_foreign_file_is_no_fit() {
    let dir = tempfile::tempdir().unwrap();
    for body in [
        json!({"version": 1, "calibrated": false}),
        json!({"version": 2, "calibrated": true, "matrix": [1, 0, 0, 0, 1, 0]}),
        json!({"version": 1, "calibrated": true, "matrix": [1, 0]}),
        json!([]),
    ] {
        assert!(!has_fit(&fit(dir.path(), body.clone())), "{body}");
    }
    assert!(!has_fit(&dir.path().join("absent")));
}

#[test]
fn the_calibration_flag_is_what_the_display_service_reads() {
    let dir = tempfile::tempdir().unwrap();
    let flag = request_calibration(&dir.path().join("run")).unwrap();
    assert_eq!(flag, dir.path().join("run/recalibrate.flag"));
    assert_eq!(std::fs::read_to_string(flag).unwrap(), "1\n");
}

#[test]
fn the_rendered_frame_is_served_while_it_is_recent() {
    let dir = tempfile::tempdir().unwrap();
    let none = Framebuffers {
        dev: dir.path().join("dev"),
        graphics: dir.path().join("graphics"),
    };
    let conf = dir.path().join("display.conf");
    assert!(frame(dir.path(), &conf, &none).is_none());
    std::fs::write(dir.path().join("lcd-snapshot.png"), b"frame").unwrap();
    let png = frame(dir.path(), &conf, &none).unwrap();
    assert_eq!(&png[..], b"frame");
}

#[test]
fn a_stale_frame_is_not_served_as_the_panel() {
    let dir = tempfile::tempdir().unwrap();
    let none = Framebuffers {
        dev: dir.path().join("dev"),
        graphics: dir.path().join("graphics"),
    };
    let path = dir.path().join("lcd-snapshot.png");
    std::fs::write(&path, b"frame").unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(old).unwrap();
    assert!(frame(dir.path(), &dir.path().join("display.conf"), &none).is_none());
}

#[test]
fn a_page_request_needs_a_running_display_that_has_the_page() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path();
    let status =
        |r: Result<Json<PageRequested>, Response>| r.map_or_else(|e| e.status().as_u16(), |_| 200);
    assert_eq!(status(request_page(run, "home", true)), 503);
    let state = json!({"active_page_id": "home", "modal_stack": [], "route_ids": ["home", "link"]});
    std::fs::write(run.join(LCD_STATE_JSON), state.to_string()).unwrap();
    assert_eq!(status(request_page(run, "home", false)), 503);
    assert_eq!(status(request_page(run, "nope", true)), 400);
    assert!(!run.join(LCD_PAGE_REQUEST_JSON).exists());
    assert_eq!(status(request_page(run, "link", true)), 200);
    let queued = std::fs::read(run.join(LCD_PAGE_REQUEST_JSON)).unwrap();
    let queued: Value = serde_json::from_slice(&queued).unwrap();
    assert_eq!(queued["page"], "link");
    assert!(queued["requested_at_ms"].as_i64().unwrap() > 0);
}

#[test]
fn display_conf_skips_comments_and_blank_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display.conf");
    assert!(display_conf(&path).is_none());
    std::fs::write(&path, "# panel\n\ndisplay_id = waveshare35a\nrotation=90\n").unwrap();
    let conf = display_conf(&path).unwrap();
    assert_eq!(conf["display_id"], "waveshare35a");
    assert_eq!(conf["rotation"], "90");
}
