use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::*;
use ados_link_model::config::{WfbConfig, CONFIG_POINTER};

const GROUND: Situation = Situation {
    in_swarm: false,
    disarmed: true,
    phase: Some(Phase::Ground),
};

fn asked(automatic: bool) -> RadioMoveRequest {
    RadioMoveRequest {
        group: "g2".into(),
        channel: 153,
        automatic,
    }
}

/// Ask with a radio that gives `reply`; the verdict and what the radio was sent.
async fn ask(drone: &Situation, automatic: bool, reply: &str) -> (Result<(), String>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("radio-cmd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let reply = format!("{reply}\n");
    let radio = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    });
    let verdict = match start_move(&socket, drone, &asked(automatic)).await {
        Ok(_) => Ok(()),
        Err(response) => {
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert!(body["detail"].is_string());
            Err(body["error"].as_str().unwrap().to_owned())
        }
    };
    let sent = if radio.is_finished() || verdict.is_ok() {
        radio.await.unwrap()
    } else {
        radio.abort();
        radio.await.unwrap_or(Value::Null)
    };
    (verdict, sent)
}

const YES: &str = r#"{"ok":true,"channel":153}"#;

#[tokio::test]
async fn a_drone_on_the_ground_hands_the_channel_to_its_radio() {
    let (verdict, sent) = ask(&GROUND, false, YES).await;
    assert_eq!(verdict, Ok(()));
    assert_eq!(sent, json!({"op": "move", "channel": 153}));
    let no = r#"{"ok":false,"error":"hopping"}"#;
    assert_eq!(ask(&GROUND, false, no).await.0, Err("E_RADIO_BUSY".into()));
}

#[tokio::test]
async fn only_the_balance_of_the_channels_moves_a_flying_drone_and_only_in_steady_flight() {
    let flying = |phase| Situation {
        in_swarm: false,
        disarmed: false,
        phase,
    };
    let armed = Err("E_ARMED".to_owned());
    let steady = flying(Some(Phase::Steady));
    assert_eq!(ask(&steady, true, YES).await.0, Ok(()));
    assert_eq!(ask(&steady, false, YES).await, (armed.clone(), Value::Null));
    for phase in [
        Some(Phase::Takeoff),
        Some(Phase::Landing),
        Some(Phase::Returning),
        None,
    ] {
        let (verdict, sent) = ask(&flying(phase), true, YES).await;
        assert_eq!((verdict, sent), (armed.clone(), Value::Null), "{phase:?}");
    }
}

#[tokio::test]
async fn a_drone_of_a_swarm_never_leaves_its_channel() {
    let member = Situation {
        in_swarm: true,
        ..GROUND
    };
    for automatic in [false, true] {
        let (verdict, sent) = ask(&member, automatic, YES).await;
        assert_eq!((verdict, sent), (Err("E_SWARM".into()), Value::Null));
    }

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    assert!(!flies_in_a_swarm(&config));
    for (text, in_swarm) in [
        ("swarm:\n  enabled: true\n", true),
        ("swarm:\n  enabled: false\n", false),
        ("agent:\n  name: d\n", false),
        ("swarm: [", true),
    ] {
        std::fs::write(&config, text).unwrap();
        assert_eq!(flies_in_a_swarm(&config), in_swarm, "{text}");
    }
}

#[test]
fn the_channel_the_radio_settled_on_is_saved_once() {
    let dir = tempfile::tempdir().unwrap();
    let (file, config) = (dir.path().join("home.json"), dir.path().join("config.yaml"));
    let saved = || {
        let wfb = ados_config::schema::load_slice::<WfbConfig>(&config, CONFIG_POINTER).unwrap();
        (wfb.channel, wfb.fleet_channel, wfb.rendezvous_channel())
    };
    std::fs::write(&config, "video:\n  wfb:\n    channel: 157\n").unwrap();
    keep_home(&file, &config).unwrap();
    assert_eq!(saved(), (157, None, 157));

    std::fs::write(&file, r#"{"channel":153}"#).unwrap();
    keep_home(&file, &config).unwrap();
    assert_eq!(saved(), (157, Some(153), 153));
    assert!(!file.exists());
}
