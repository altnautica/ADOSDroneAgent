use super::*;
use ados_protocol::state::{encode_v1, encode_v2};
use serde_json::json;
#[cfg(unix)]
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn armed_from_state_reads_both_wire_forms_fail_closed() {
    // v2 (length-prefixed msgpack), the form the producer actually emits.
    let mut armed_v2 = std::io::Cursor::new(encode_v2(&json!({"armed": true})).unwrap());
    assert_eq!(armed_from_state(&mut armed_v2).await, Some(true));

    let mut disarmed_v2 =
        std::io::Cursor::new(encode_v2(&json!({"armed": false, "mode": "GUIDED"})).unwrap());
    assert_eq!(armed_from_state(&mut disarmed_v2).await, Some(false));

    // v1 (newline JSON), the legacy form, still read via the auto-detect.
    let mut armed_v1 = std::io::Cursor::new(encode_v1(&json!({"armed": true})).unwrap());
    assert_eq!(armed_from_state(&mut armed_v1).await, Some(true));

    // Fail-closed: an empty reader (clean EOF) yields None.
    let mut empty = std::io::Cursor::new(Vec::<u8>::new());
    assert_eq!(armed_from_state(&mut empty).await, None);

    // Fail-closed: a snapshot with no `armed` field yields None.
    let mut no_field = std::io::Cursor::new(encode_v2(&json!({"mode": "STABILIZE"})).unwrap());
    assert_eq!(armed_from_state(&mut no_field).await, None);
}

#[cfg(unix)]
#[tokio::test]
async fn read_fc_armed_at_reads_a_fake_state_socket() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("state.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let frame = encode_v2(&json!({"armed": false})).unwrap();
        conn.write_all(&frame).await.unwrap();
    });
    assert_eq!(read_fc_armed_at(&sock).await, Some(false));
    server.await.unwrap();
}

/// Whether a repair may run on a `profile` node whose router says `state`.
#[cfg(unix)]
async fn may_repair(profile: &str, state: serde_json::Value) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("state.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let _ = conn.write_all(&encode_v2(&state).unwrap()).await;
    });
    wifi_repair_may_run_on(profile, &sock).await
}

#[cfg(unix)]
#[tokio::test]
async fn a_drone_repairs_its_wifi_only_while_it_cannot_be_flying() {
    let link = |open: bool, alive: bool, armed: bool| json!({"transport_open": open, "mavlink_alive": alive, "armed": armed});
    // `armed` keeps its last value once the autopilot falls silent, and an MSP
    // flight controller never sets it.
    let msp = |armed: serde_json::Value| {
        let mut state = link(true, false, false);
        state["fc_variant"] = json!("betaflight");
        state["fc_msp_armed"] = armed;
        state
    };
    let mut inav = msp(json!(null));
    inav["armed"] = json!(true);
    for (what, state, may) in [
        ("disarmed", link(true, true, false), true),
        ("armed", link(true, true, true), false),
        (
            "silent since it was disarmed",
            link(true, false, false),
            false,
        ),
        ("armed over MSP", msp(json!(true)), false),
        ("disarmed over MSP", msp(json!(false)), true),
        ("MSP without a poller", msp(json!(null)), true),
        ("iNav armed on its MAVLink port", inav, false),
        ("no flight controller", link(false, false, false), true),
    ] {
        assert_eq!(may_repair("drone", state.clone()).await, may, "{what}");
        for other in ["ground-station", "workstation"] {
            assert!(may_repair(other, state.clone()).await, "{other}: {what}");
        }
    }
    let nobody = Path::new("/nonexistent/state.sock");
    assert!(!wifi_repair_may_run_on("drone", nobody).await);
    assert!(wifi_repair_may_run_on("ground-station", nobody).await);
}

#[tokio::test]
async fn read_fc_armed_at_is_none_without_a_socket() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        read_fc_armed_at(&dir.path().join("absent.sock")).await,
        None
    );
}
