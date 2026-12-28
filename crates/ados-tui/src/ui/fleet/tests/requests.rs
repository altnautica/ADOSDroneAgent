//! What each key sends to the ground station, against a fake one.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{json, Value};

use super::{app_on, fleet, keys, toasts};
use crate::app::{App, TabId};
use crate::overlay::Overlay;
use crate::showcase::fleet_doc;
use crate::ui::tests::draw;

/// A request the fake ground station received: method, path and body.
type Seen = (String, String, Value);

fn read_request(stream: &TcpStream) -> Option<Seen> {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).ok()?;
    let mut len = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line == "\r\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    let mut words = head.split(' ');
    let (method, path) = (words.next()?.to_string(), words.next()?.to_string());
    Some((
        method,
        path,
        serde_json::from_slice(&body).unwrap_or_default(),
    ))
}

const JOIN_TOKEN: &str = "abababababababababababababababababababababababababababababababab";
const JOIN_PSK: &str = "correct horse";
const STICKS_IN_USE: &str = "The controller is flying an armed drone.";

/// The fake ground station's answers to writes. Its controller is flying the
/// armed third drone.
fn answer((method, path, body): &Seen) -> (&'static str, Value) {
    let reply = match (method.as_str(), path.rsplit('/').next().unwrap_or_default()) {
        ("POST", "select") if body["device_id"] != "drone-0003" && body["confirm"] != true => {
            let error = json!({"code": "E_STICKS_IN_USE", "message": STICKS_IN_USE});
            return ("409 Conflict", json!({"detail": {"error": error}}));
        }
        ("POST", "select") => json!({ "device_id": body["device_id"] }),
        ("POST", "invite") => json!({
            "v": 1, "ssid": "ADOS-GS", "psk": JOIN_PSK, "country": "IN",
            "gs_device_id": "ground-0001", "gs_addr": "192.168.4.1",
            "gs_key": "0c".repeat(32), "token": JOIN_TOKEN, "expires_at": 1_900_000_000, "max_uses": 24
        }),
        ("POST", "focus") => {
            json!({"device_id": "", "granted": true, "tier": "main", "reason": null, "released": []})
        }
        ("POST", "move") => json!({"moved": true, "reason": null}),
        ("POST", "restart-video") => json!({"restarted": true}),
        // In focus, the tier in force is not the one that was fixed.
        ("POST", "tier") => json!({"tier": "main", "tier_pinned": true}),
        ("POST", "rebalance") => json!({"moved": ["drone-0001"], "skipped_armed": ["drone-0003"]}),
        ("PUT", _) => json!({"name": "north"}),
        ("DELETE", "drone-0001") => json!({"removed": true, "confirmed": true, "reason": null}),
        ("DELETE", "drone-0002") => {
            let error = json!({"code": "E_DRONE_NOT_HEARD", "message": "It does not answer."});
            return ("409 Conflict", json!({"detail": {"error": error}}));
        }
        ("DELETE", "drone-0002?force=true") => {
            json!({"removed": true, "confirmed": false, "reason": "it does not answer"})
        }
        _ => json!({"released": true}),
    };
    ("200 OK", reply)
}

/// A ground station that answers every write as its routes do and passes each
/// on; reads get a 404, so a test's own fleet stands.
fn station() -> (u16, Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(seen) = read_request(&stream) else {
                continue;
            };
            let (code, body) = if seen.0 == "GET" {
                ("404 Not Found", json!({}))
            } else {
                answer(&seen)
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            if seen.0 != "GET" && tx.send(seen).is_err() {
                return;
            }
        }
    });
    (port, rx)
}

fn next(rx: &Receiver<Seen>) -> Seen {
    rx.recv_timeout(Duration::from_secs(10))
        .expect("a write within 10 s")
}

const SELECT: &str = "/api/v1/ground-station/fleet/select";

/// The request that puts the station's controls on `device_id`.
fn select(device_id: Option<&str>, confirm: bool) -> Seen {
    let body = json!({"device_id": device_id, "confirm": confirm});
    ("POST".into(), SELECT.into(), body)
}

#[test]
fn controls_go_to_the_drone_being_flown_without_a_question() {
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "jjc");
    assert_eq!(next(&rx), select(Some("drone-0003"), false));
    pump_until(&mut app, |a| !toasts(a).is_empty());
    assert_eq!(toasts(&app), ["Station controls are on ados-0003"]);
    assert!(app.core.overlays.is_empty());
}

#[test]
fn sticks_in_use_are_taken_only_after_a_yes() {
    let cases = [
        (
            "c",
            Some("drone-0001"),
            "Put station controls on ados-0001 anyway?",
            "Station controls are on ados-0001",
        ),
        (
            "C",
            None,
            "Take station controls off anyway?",
            "Station controls are on no drone",
        ),
    ];
    for (key, device_id, title, said) in cases {
        let (port, rx) = station();
        let mut app = app_on(port);
        fleet(&mut app, fleet_doc::members(24));
        for answer in ["n", "y"] {
            keys(&mut app, key);
            assert_eq!(next(&rx), select(device_id, false), "key {key:?}");
            pump_until(&mut app, |a| !a.core.overlays.is_empty());
            let Some(Overlay::Confirm(c)) = app.core.overlays.last() else {
                panic!("expected a question");
            };
            assert_eq!(
                (c.title.as_str(), c.body[0].as_str()),
                (title, STICKS_IN_USE)
            );
            keys(&mut app, answer);
            assert!(app.core.overlays.is_empty());
        }
        // The "n" sent nothing, so this is the "y".
        assert_eq!(next(&rx), select(device_id, true), "key {key:?}");
        pump_until(&mut app, |a| toasts(a).iter().any(|t| t == said));
        assert!(rx.try_recv().is_err());
    }
}

/// Hand the page an answer to a request to clear the selection.
fn cleared(app: &mut App, result: Result<Value, crate::rest::RestError>) {
    use crate::app::Tab;
    use crate::worker::{Purpose, Reply};
    let purpose = Purpose::Page {
        tag: "select",
        data: json!({"device_id": null, "confirm": false}),
    };
    let route = crate::ui::fleet::ROUTE;
    let reply = Reply {
        route,
        purpose,
        result,
    };
    app.tabs.fleet.on_reply(&mut app.core, reply);
}

#[test]
fn clearing_with_one_drone_says_the_controls_stay() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(1));
    cleared(&mut app, Ok(json!({"device_id": "drone-0001"})));
    assert_eq!(
        toasts(&app),
        ["Station controls stay on ados-0001, the only drone"]
    );
}

#[test]
fn a_refusal_never_asks_over_another_question_and_other_errors_only_report() {
    let refused = |code: u16, name: &str| {
        Err(crate::rest::RestError::Status {
            code,
            body: Some(json!({"detail": {"error": {"code": name, "message": "Why."}}})),
        })
    };
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(24));
    cleared(&mut app, refused(404, "E_UNKNOWN_DEVICE"));
    assert!(app.core.overlays.is_empty());
    keys(&mut app, "e");
    cleared(&mut app, refused(409, "E_STICKS_IN_USE"));
    assert_eq!(app.core.overlays.len(), 1);
    assert!(matches!(app.core.overlays[0], Overlay::Input(_)));
    assert_eq!(toasts(&app), ["Station controls: Why."; 2]);
}

/// Run the app until `done`, as the main loop would.
fn pump_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        assert!(Instant::now() < deadline, "toasts: {:?}", toasts(app));
        app.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn each_action_sends_its_own_request() {
    const FLEET: &str = "/api/v1/ground-station/fleet";
    let member = format!("{FLEET}/members/drone-0001");
    // The first drone is on hotspot A, so the first place to move it is B.
    let cases = [
        (
            "tjj\n",
            "POST",
            format!("{FLEET}/tier"),
            json!({"device_id": "drone-0001", "tier": "low"}),
            "ados-0001 is fixed at low",
        ),
        (
            "m\n",
            "POST",
            format!("{member}/move"),
            json!({"ap_id": "b"}),
            "ados-0001 is moving",
        ),
        (
            "vy",
            "POST",
            format!("{member}/restart-video"),
            Value::Null,
            "ados-0001 restarted its video",
        ),
        (
            "e-north\n",
            "PUT",
            member.clone(),
            json!({"name": "ados-0001-north"}),
            "Renamed to north",
        ),
        (
            "By",
            "POST",
            format!("{FLEET}/rebalance"),
            Value::Null,
            "Moving 1 drone, 1 armed left in place",
        ),
        (
            "xy",
            "DELETE",
            member,
            Value::Null,
            "ados-0001 left the fleet",
        ),
    ];
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    for (typed, method, path, body, said) in cases {
        keys(&mut app, typed);
        assert_eq!(
            next(&rx),
            (method.to_string(), path, body),
            "keys {typed:?}"
        );
        pump_until(&mut app, |a| toasts(a).iter().any(|t| t == said));
    }
}

#[test]
fn automatic_hands_the_tier_back() {
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    // The fifth drone is fixed at low, which the picker opens on.
    keys(&mut app, "jjjjtkk\n");
    assert_eq!(
        next(&rx).2,
        json!({"device_id": "drone-0005", "tier": null})
    );
}

#[test]
fn a_drone_armed_while_the_question_is_open_is_left_alone() {
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "x");
    let mut doc = fleet_doc::members(24);
    doc["members"][0]["armed"] = json!(true);
    fleet(&mut app, doc);
    keys(&mut app, "y");
    assert_eq!(
        toasts(&app),
        ["ados-0001 is armed: disarm it before removing it"]
    );
    // The next write is the rename, not a removal that slipped through.
    keys(&mut app, "e\n");
    assert_eq!(next(&rx).0, "PUT");
}

#[test]
fn a_drone_that_does_not_answer_is_removed_only_after_a_second_yes() {
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "jxy");
    assert!(next(&rx).1.ends_with("/drone-0002"));
    pump_until(&mut app, |a| !a.core.overlays.is_empty());
    keys(&mut app, "y");
    assert!(next(&rx).1.ends_with("/drone-0002?force=true"));
    let said = "ados-0002 left the fleet, its slot stays reserved: it does not answer";
    pump_until(&mut app, |a| toasts(a).iter().any(|t| t == said));
}

#[test]
fn a_slot_kept_for_a_removed_drone_is_shown_and_freed_by_hand() {
    let (port, rx) = station();
    let mut app = app_on(port);
    let mut doc = fleet_doc::members(4);
    fleet(&mut app, doc.clone());
    keys(&mut app, "S");
    assert_eq!(toasts(&app), ["No slot is reserved"]);

    doc["reserved"] = json!([{"slot": 7, "device_id": "drone-0007", "name": "north",
        "reason": "The drone was not heard.", "removed_at_ms": 1}]);
    fleet(&mut app, doc);
    let text = draw(&mut app, 120, 24);
    assert!(
        text.contains("Slot 07 reserved: north removed, not confirmed"),
        "{text}"
    );
    keys(&mut app, "S\n");
    assert!(rx.try_recv().is_err(), "asked first");
    keys(&mut app, "y");
    let (method, path, _) = next(&rx);
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("DELETE", "/api/v1/ground-station/fleet/reserved/7")
    );
    pump_until(&mut app, |a| {
        toasts(a).iter().any(|t| t == "Slot 7 is free")
    });
}

#[test]
fn a_drone_the_station_is_still_moving_is_not_asked_again() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(24);
    doc["members"][0]["moving"] = json!(true);
    fleet(&mut app, doc);
    keys(&mut app, "m");
    assert!(app.core.overlays.is_empty());
    assert_eq!(
        toasts(&app),
        ["ados-0001 is still moving: wait before moving it"]
    );
}

#[test]
fn focus_is_renewed_while_the_page_shows_and_given_back_on_leaving() {
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "f");
    let (method, path, first) = next(&rx);
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("POST", "/api/v1/ground-station/fleet/focus")
    );
    assert_eq!(first["device_id"], "drone-0001");
    let ttl = first["ttl_s"].as_u64().unwrap();
    assert!((5..=120).contains(&ttl), "{first}");
    pump_until(&mut app, |a| a.tabs.fleet.focus.holds("drone-0001"));

    let now = Instant::now();
    app.tabs.fleet.focus.expire(now);
    app.pump();
    let (method, _, renewed) = next(&rx);
    assert_eq!((method.as_str(), renewed), ("POST", first.clone()));

    app.activate_tab(TabId::Overview);
    let holder = first["holder"].as_str().unwrap();
    let (method, path, _) = next(&rx);
    assert_eq!(method, "DELETE");
    assert_eq!(
        path,
        format!("/api/v1/ground-station/fleet/focus?device_id=drone-0001&holder={holder}")
    );
    assert!(!app.tabs.fleet.focus.holds("drone-0001"));
}

#[test]
fn a_refused_renewal_lets_the_drone_go() {
    use crate::app::Tab;
    use crate::worker::{Purpose, Reply};
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(24));
    app.tabs.fleet.focus.keep(Instant::now(), "drone-0001");
    let reply = Reply {
        route: crate::ui::fleet::ROUTE,
        purpose: Purpose::Page {
            tag: "focus_renew",
            data: json!({"device_id": "drone-0001"}),
        },
        result: Ok(json!({"granted": false, "reason": "another drone took its place"})),
    };
    app.tabs.fleet.on_reply(&mut app.core, reply);
    assert!(!app.tabs.fleet.focus.holds("drone-0001"));
    assert_eq!(
        toasts(&app),
        ["ados-0001 left focus: another drone took its place"]
    );
}

#[test]
fn a_join_file_is_written_where_asked_and_its_secrets_are_never_shown() {
    use ados_protocol::fleet_join::JoinFile;
    let dir = std::env::temp_dir().join(format!("ados-tui-join-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("batch.json");
    let (port, rx) = station();
    let mut app = app_on(port);
    fleet(&mut app, fleet_doc::members(2));
    keys(&mut app, "i");
    for _ in 0.."./ados-join.json".len() {
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    keys(&mut app, &format!("{}\n", path.display()));
    let (method, route, body) = next(&rx);
    assert_eq!(
        (method.as_str(), route.as_str()),
        ("POST", "/api/v1/ground-station/fleet/invite")
    );
    assert_eq!(body, json!({"hours": 24, "max_uses": 24}));
    pump_until(&mut app, |a| {
        matches!(a.core.overlays.last(), Some(Overlay::Result(_)))
    });
    assert_eq!(JoinFile::read(&path).unwrap().token, JOIN_TOKEN);
    let shown = format!("{}{:?}", draw(&mut app, 160, 50), toasts(&app));
    assert!(shown.contains("Join file written to"), "{shown}");
    assert!(shown.contains("over the Wi-Fi network ADOS-GS"), "{shown}");
    assert!(
        !shown.contains(JOIN_TOKEN) && !shown.contains(JOIN_PSK),
        "{shown}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
