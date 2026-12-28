//! Config writes judged by what they do: a write that stops or restarts a
//! link-carrying unit is refused while armed, whichever key it names.

use std::cell::RefCell;

use ados_config::schema;
use ados_config::side_effects;

use super::*;

/// A drone whose optional lanes all run, markers in place, so every lane's
/// keys have an effect.
const LANES_ON: &str = "\
agent:
  profile: drone
radio:
  crsf:
    enabled: true
    mode: mavlink
  tunnel:
    enabled: true
lora:
  enabled: true
network:
  hotspot:
    enabled: true
";
const MARKERS: [&str; 4] = [
    "crsf-enabled",
    "tunnel-enabled",
    "lora-enabled",
    "hotspot-enabled",
];

fn put_markers(dir: &std::path::Path) {
    for marker in MARKERS {
        std::fs::write(dir.join(marker), b"").unwrap();
    }
}

async fn put_config(armed: bool, body: &Value) -> (StatusCode, usize) {
    let (dir, state) = state_for_profile("drone");
    std::fs::write(dir.path().join("config.yaml"), LANES_ON).unwrap();
    put_markers(dir.path());
    state.state.set_snapshot_for_test(json!({ "armed": armed }));
    let hits = Arc::new(AtomicUsize::new(0));
    let router = guarded_router(state, Arc::clone(&hits));
    let (status, _) = send(router, "PUT", "/api/config", &body.to_string()).await;
    (status, hits.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_write_that_drops_a_link_is_refused_armed_and_allowed_disarmed() {
    // Under launchd the media server is no job, so sharing drops nothing.
    let sharing_drops = !cfg!(target_os = "macos");
    for (key, value, drops) in [
        ("radio.crsf.enabled", json!(false), true),
        ("radio.crsf.enabled", json!("off"), true),
        ("radio.crsf.device", json!("/dev/ttyACM1"), true),
        ("radio.crsf.packet_rate_hz", json!(250), true),
        ("radio.crsf.mavlink_command_enabled", json!(true), true),
        ("network.hotspot.enabled", json!(false), true),
        ("network.hotspot.ssid", json!("ADOS-field"), true),
        ("host.share_on_lan", json!(true), sharing_drops),
        // These take effect at a restart; the key list holds them.
        ("video.wfb.mcs_index", json!(3), true),
        ("video.wfb.channel", json!(161), true),
        ("network.regulatory.region", json!("DE"), true),
        ("network.regulatory.mode", json!("region"), true),
        // An effect on a unit that carries no link, and none at all.
        ("radio.tunnel.enabled", json!(false), false),
        ("ui.theme", json!("light"), false),
        // The value it already has.
        ("radio.crsf.enabled", json!(true), false),
    ] {
        let one = json!({ "key": key, "value": value });
        let several = json!({ "changes": [
            { "key": "agent.name", "value": "field-1" },
            { "key": key, "value": value },
        ]});
        for body in [one, several] {
            let armed = if drops {
                (StatusCode::CONFLICT, 0)
            } else {
                (StatusCode::OK, 1)
            };
            assert_eq!(put_config(true, &body).await, armed, "armed: {body}");
            let disarmed = put_config(false, &body).await;
            assert_eq!(disarmed, (StatusCode::OK, 1), "disarmed: {body}");
            let mut forced = body.clone();
            forced["force"] = json!(true);
            let passed = put_config(true, &forced).await;
            assert_eq!(passed, (StatusCode::OK, 1), "forced: {body}");
        }
    }
}

/// Another value the field at `node` takes, or `None` for a list or a map.
fn another(node: &Value, current: &Value) -> Option<Value> {
    let number = current.as_i64().unwrap_or(0);
    let mut candidates = vec![
        json!(current != &json!(true)),
        json!(number + 1),
        json!(number - 1),
        json!("a"),
        json!("serial:/dev/ttyACM9"),
    ];
    let choices = schema::resolve(node).get("enum").and_then(Value::as_array);
    candidates.extend(choices.into_iter().flatten().cloned());
    candidates
        .into_iter()
        .find(|value| value != current && schema::validate(node, value).is_ok())
}

/// Every dotted key of the schema that holds a single value.
fn leaves(node: &'static Value, at: &str, out: &mut Vec<(String, &'static Value)>) {
    match schema::properties(node) {
        Some(props) => {
            for (key, prop) in props {
                let dotted = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                leaves(prop, &dotted, out);
            }
        }
        None => out.push((at.to_string(), node)),
    }
}

/// The unit commands the write of `key` really issues.
fn commands(key: &str, value: &Value) -> Vec<String> {
    let etc = tempfile::tempdir().unwrap();
    put_markers(etc.path());
    let old: Value = serde_norway::from_str(LANES_ON).unwrap();
    let mut new = old.clone();
    let slot = key.split('.').fold(&mut new, |node, part| &mut node[part]);
    *slot = value.clone();
    let issued = RefCell::new(Vec::new());
    side_effects::apply(&old, &new, etc.path(), &|_, args| {
        issued.borrow_mut().push(args.join(" "));
        true
    });
    issued.into_inner()
}

/// No key of the whole config slips past: whatever restarts a link unit when
/// it is written is refused while armed.
#[test]
fn every_key_whose_effect_drops_a_link_is_guarded() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    std::fs::write(&config, LANES_ON).unwrap();
    put_markers(dir.path());
    let effective = schema::effective(&config).unwrap();
    let mut keys = Vec::new();
    leaves(schema::parsed(), "", &mut keys);

    let mut dropping = Vec::new();
    for (key, node) in keys {
        let pointer = format!("/{}", key.replace('.', "/"));
        let current = effective.pointer(&pointer).unwrap_or(&Value::Null);
        let Some(value) = another(node, current) else {
            continue;
        };
        let drops = commands(&key, &value).iter().any(|line| {
            let unit = line.rsplit(' ').next().unwrap_or_default();
            restart_drops_link(unit)
        });
        if drops {
            let body = json!({ "key": key, "value": value });
            assert!(
                config_body_is_guarded(&body) || drops_a_link(&config, &body),
                "{body} restarts a link unit and is not guarded"
            );
            dropping.push(key);
        }
    }
    for key in ["radio.crsf.band", "network.hotspot.password"] {
        assert!(dropping.iter().any(|k| k == key), "{key}: {dropping:?}");
    }
}

/// A guarded key the config does not have guards nothing.
#[test]
fn every_guarded_key_is_a_config_field() {
    for key in GUARDED_CONFIG_KEYS.iter().chain(GUARDED_CONFIG_ENABLES) {
        assert!(schema::field(key.split('.')).is_some(), "{key}");
    }
}

/// The config route stores no hotspot radio, so the interlock has nothing to
/// refuse: armed or not, the answer names the guarded route that does.
#[tokio::test]
async fn hotspot_radios_are_refused_by_the_config_route_armed_or_not() {
    let body = json!({
        "key": "network.hotspot.radios",
        "value": [{ "id": "a", "channel": 149 }],
    });
    for armed in [true, false] {
        let (dir, state) = state_for_profile("ground_station");
        state
            .state
            .set_snapshot_for_test(gs_state(Some((true, armed))));
        let config = dir.path().join("config.yaml");
        let before = std::fs::read_to_string(&config).unwrap();
        let router = crate::routes::build_router(crate::front::FrontState::new(state), false);
        let (status, answer) = send(router, "PUT", "/api/config", &body.to_string()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "armed: {armed}");
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains("/api/v1/ground-station/network/ap"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
    }
}
