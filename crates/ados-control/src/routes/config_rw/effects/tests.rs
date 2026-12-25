use super::super::{put_config_at, ConfigUpdate};
use super::*;

/// The answer to a write of `key` whose unit commands all report `works`.
fn write(dir: &Path, key: &str, value: Value, works: bool) -> Reply {
    let update = ConfigUpdate {
        key: key.to_string(),
        value,
        fleet_id: None,
    };
    put_config_at(&dir.join("config.yaml"), dir, &update, &|_, _| works)
}

async fn body_of(reply: Reply) -> Value {
    let response = reply.into_response();
    assert_eq!(response.status(), 200, "the value is stored either way");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// A stored value whose unit command failed is not reported as applied, and
/// the answer names the command.
#[tokio::test]
async fn a_failed_command_is_named_in_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let recorded = Recorded::default();
    recorded.note("ados-no-such-program", &["stop", "ados-crsf.service"]);
    // A reset that finds nothing to reset is no failure.
    recorded.note(
        "ados-no-such-program",
        &["reset-failed", "ados-crsf.service"],
    );
    let reply = write(dir.path(), "ui.theme", json!("light"), true);
    let body = body_of(recorded.run_into(reply).await).await;
    assert_eq!(body["persisted"], json!(true));
    assert_eq!(body["applied"], json!(false));
    assert_eq!(
        body["side_effect_failures"],
        json!(["ados-no-such-program stop ados-crsf.service"])
    );
}

/// What fails while the value is written counts too: here the enable marker's
/// place is taken by a directory.
#[tokio::test]
async fn a_failed_marker_is_named_in_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("crsf-enabled")).unwrap();
    let body = body_of(write(dir.path(), "ui.theme", json!("light"), true)).await;
    assert_eq!(body["applied"], json!(false), "{body}");
    let failures = body["side_effect_failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{body}");
    assert!(failures[0].as_str().unwrap().starts_with("crsf-enabled"));
}

#[tokio::test]
async fn a_write_whose_effects_all_took_is_applied() {
    let dir = tempfile::tempdir().unwrap();
    let body = body_of(write(dir.path(), "radio.crsf.enabled", json!(true), true)).await;
    assert_eq!(body["applied"], json!(true));
    assert!(body.get("side_effect_failures").is_none());
}

#[test]
fn only_a_restart_of_this_front_waits_for_the_answer_to_leave() {
    let own = |line: &str| {
        let cmd: Vec<String> = line.split(' ').map(str::to_string).collect();
        restarts_this_process(&cmd)
    };
    assert!(own("systemctl --no-block try-restart ados-control.service"));
    assert!(own("launchctl kickstart -k gui/501/co.ados.control"));
    assert!(!own(
        "systemctl --no-block try-restart ados-mediamtx-gs.service"
    ));
    assert!(!own("launchctl kickstart -k gui/501/co.ados.supervisor"));
}
