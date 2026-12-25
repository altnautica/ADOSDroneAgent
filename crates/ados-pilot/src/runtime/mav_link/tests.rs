use ados_protocol::mavlink::ardupilotmega::{MavCmd, COMMAND_LONG_DATA};
use ados_protocol::pilot::ActionReq;
use tokio::net::UnixListener;
use tokio::time::timeout;

use super::*;

const LIMIT: Duration = Duration::from_secs(10);

fn command(param1: f32) -> MavMessage {
    MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
        command: MavCmd::MAV_CMD_DO_SET_MODE,
        param1,
        ..Default::default()
    })
}

/// The next record the pilot wrote, without its length prefix.
async fn record(s: &mut tokio::net::UnixStream) -> Vec<u8> {
    let body = ados_protocol::ipc::read_length_prefixed(s, 4096, false);
    timeout(LIMIT, body).await.unwrap().unwrap().unwrap()
}

/// Accepts the pilot and reads its declaration.
async fn accept(l: &UnixListener) -> tokio::net::UnixStream {
    let (mut s, _) = timeout(LIMIT, l.accept()).await.unwrap().unwrap();
    let decl = record(&mut s).await;
    assert!(
        mavlink::parse_any(&decl).is_err(),
        "the declaration comes before any frame"
    );
    s
}

async fn param1(s: &mut tokio::net::UnixStream) -> f32 {
    match mavlink::parse_any(&record(s).await).unwrap().1 {
        MavMessage::COMMAND_LONG(c) => c.param1,
        m => panic!("unexpected {m:?}"),
    }
}

#[tokio::test]
async fn frames_queued_while_the_router_is_away_are_never_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mavlink.sock");
    let (tx, out_rx) = mpsc::channel(64);
    let (up_tx, mut up) = watch::channel(false);
    let (frames, _) = broadcast::channel(8);
    let (versions, _) = broadcast::channel(8);
    // Queued before the router ever answered.
    tx.send(command(1.0)).await.unwrap();
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(mavlink_link(
        path.clone(),
        out_rx,
        None,
        frames,
        versions,
        up_tx,
    ));
    let mut router = accept(&listener).await;
    timeout(LIMIT, up.wait_for(|u| *u)).await.unwrap().unwrap();
    tx.send(command(2.0)).await.unwrap();
    assert_eq!(param1(&mut router).await, 2.0);

    // The router dies. The link notices without having to write.
    drop(router);
    drop(listener);
    std::fs::remove_file(&path).unwrap();
    timeout(LIMIT, up.wait_for(|u| !*u)).await.unwrap().unwrap();
    // More than the queue holds: it is emptied while the router is away.
    for _ in 0..200 {
        timeout(LIMIT, tx.send(command(3.0)))
            .await
            .expect("the queue drains while disconnected")
            .unwrap();
    }
    let listener = UnixListener::bind(&path).unwrap();
    let mut router = accept(&listener).await;
    timeout(LIMIT, up.wait_for(|u| *u)).await.unwrap().unwrap();
    tx.send(command(4.0)).await.unwrap();
    assert_eq!(param1(&mut router).await, 4.0, "no stale command first");
}

#[test]
fn actions_are_refused_with_no_fc_while_the_router_is_away() {
    let action = |name: &str| {
        Request::Action(ActionReq {
            name: name.into(),
            src: "gcs".into(),
            args: None,
            id: Some("7".into()),
        })
    };
    for name in ["land", "rth", "kill", "launch", "arm", "goto", "vtol:fw"] {
        let Some(Reply::Action(r)) = refuse_unlinked(&action(name)) else {
            panic!("{name} not refused");
        };
        assert_eq!(
            (r.name.as_str(), r.id.as_deref(), r.ok, r.err.as_deref()),
            (name, Some("7"), false, Some("no_fc"))
        );
    }
    let goto = Request::Goto {
        n: 1.0,
        e: 0.0,
        d: -2.0,
        yaw: None,
    };
    assert_eq!(refuse_unlinked(&goto), Some(Reply::None));
    // Settings, and what the pilot tracks itself, do not need the FC.
    assert_eq!(refuse_unlinked(&action("avoid:stop")), None);
    let release = Request::LeaseRelease { lease_id: 1 };
    assert_eq!(refuse_unlinked(&release), None);
}
