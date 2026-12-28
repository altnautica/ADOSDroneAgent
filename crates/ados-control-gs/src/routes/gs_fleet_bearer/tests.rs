use super::*;
use serde_json::json;

/// One drone and what the router says of it, with a clock the test moves.
struct Bench {
    board: Board,
    start: Instant,
    ms: u64,
    router: Option<RouterLink>,
    answered: Option<Duration>,
    on_radio: bool,
    /// Every published change: the second and the link.
    changes: Vec<(f64, Bearer)>,
}

const ID: &str = "drone-0001";

fn heard(wifi_silent_ms: u64, wifi_clean_ms: u64, radio_silent_ms: u64) -> RouterLink {
    RouterLink {
        carrier: Bearer::Wifi,
        connected: true,
        wifi_silent_ms: Some(wifi_silent_ms),
        wifi_clean_ms,
        radio_silent_ms: Some(radio_silent_ms),
    }
}

impl Bench {
    fn new() -> Self {
        Self {
            board: Board::default(),
            start: Instant::now(),
            ms: 0,
            router: Some(heard(50, 60_000, 100)),
            answered: Some(Duration::ZERO),
            on_radio: true,
            changes: Vec::new(),
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ms)
    }

    fn run(&mut self, seconds: u64) {
        for _ in 0..seconds * 5 {
            let reading = Reading {
                router: self.router,
                answered: self.answered,
                on_radio: self.on_radio,
            };
            let before = self.board.bearer(ID);
            self.board.decide(self.now(), ID, &reading);
            let bearer = self.board.bearer(ID);
            if bearer != before {
                self.changes.push((self.ms as f64 / 1000.0, bearer));
            }
            self.ms += 200;
        }
    }

    fn changes(&mut self) -> Vec<(f64, Bearer)> {
        std::mem::take(&mut self.changes)
    }

    fn note(&self) -> String {
        self.board.note(ID, true).unwrap_or_default()
    }
}

use Bearer::{None as Lost, Rtl, Wifi};

#[test]
fn a_loss_is_followed_at_once_and_the_return_waits() {
    let mut b = Bench::new();
    b.run(30);
    assert_eq!((b.changes(), b.note()), (vec![(0.0, Wifi)], String::new()));
    b.router = Some(heard(600, 0, 100));
    b.run(1);
    assert_eq!(b.changes(), [(30.0, Rtl)]);
    assert!(b.note().starts_with("Wi-Fi is lost."));
    // Back at once: twenty seconds since the move, not sooner.
    b.router = Some(heard(50, 60_000, 100));
    b.run(15);
    assert_eq!(b.changes(), []);
    assert!(b.note().starts_with("Wi-Fi is back."));
    b.run(15);
    assert_eq!(b.changes(), [(50.0, Wifi)]);
}

#[test]
fn a_drone_the_radio_does_not_hear_stays_and_the_note_says_so() {
    let mut b = Bench::new();
    let silent = RouterLink {
        radio_silent_ms: None,
        ..heard(50, 60_000, 0)
    };
    (b.router, b.on_radio) = (Some(silent), false);
    b.run(1);
    assert!(b.note().starts_with("No backup"), "{}", b.note());
    b.changes();
    b.router = Some(RouterLink {
        wifi_silent_ms: Some(2000),
        ..silent
    });
    b.run(5);
    // Its agent still answered a request a moment ago.
    assert_eq!(b.changes(), []);
    assert!(b.note().contains("does not hear this drone"));
    b.answered = Some(Duration::from_secs(6));
    b.run(1);
    assert_eq!(b.changes(), [(6.0, Lost)]);
    // The first link to hear it again has it.
    b.router = Some(heard(2000, 0, 100));
    b.run(1);
    assert_eq!(b.changes(), [(7.0, Rtl)]);
}

#[test]
fn the_router_leaving_a_link_counts_as_a_loss_too_short_to_be_read() {
    let mut b = Bench::new();
    b.run(10);
    b.changes();
    let left = RouterLink {
        carrier: Rtl,
        ..heard(50, 300, 100)
    };
    b.router = Some(left);
    b.run(25);
    assert_eq!(b.changes(), [(10.0, Rtl)], "the router has not gone back");
    // The way back is decided here, and the router follows a moment later.
    b.router = Some(RouterLink {
        wifi_clean_ms: 12_000,
        ..left
    });
    b.run(4);
    assert_eq!(b.changes(), [(35.0, Wifi)]);
    b.router = Some(heard(50, 16_000, 100));
    b.run(30);
    assert_eq!(b.changes(), []);
}

#[test]
fn a_restart_during_a_fallback_keeps_the_drone_on_the_radio() {
    let mut b = Bench::new();
    // This service is new; the router flies the drone on the radio, and Wi-Fi
    // has just come back.
    b.router = Some(RouterLink {
        carrier: Rtl,
        ..heard(50, 1000, 100)
    });
    b.run(1);
    assert_eq!(b.changes(), [(0.0, Rtl)]);
    b.router = Some(RouterLink {
        carrier: Rtl,
        ..heard(50, 15_000, 100)
    });
    b.run(20);
    assert_eq!(b.changes(), [(20.0, Wifi)]);
    // The router follows, and nothing moves again.
    b.router = Some(heard(50, 40_000, 100));
    b.run(30);
    assert_eq!(b.changes(), []);
}

#[test]
fn a_drone_the_router_never_heard_goes_by_its_answers() {
    let mut b = Bench::new();
    b.router = Some(RouterLink::default());
    b.run(5);
    assert_eq!(b.changes(), [(0.0, Wifi)]);
    b.answered = Some(Duration::from_secs(5));
    b.run(1);
    assert_eq!(b.changes(), [(5.0, Rtl)]);
    b.answered = Some(Duration::ZERO);
    b.run(30);
    assert_eq!(b.changes(), [(25.0, Wifi)]);
    // A radio-only drone was never anywhere else.
    let mut b = Bench::new();
    (b.router, b.answered) = (None, None);
    b.run(5);
    assert_eq!((b.changes(), b.note()), (vec![(0.0, Rtl)], String::new()));
}

#[test]
fn a_drone_moved_to_make_room_stays_until_it_is_let_back() {
    let mut b = Bench::new();
    b.run(1);
    b.changes();
    b.board.park(ID, "a");
    b.run(60);
    assert_eq!(b.changes(), [(1.0, Rtl)]);
    assert!(b.note().contains("hotspot a"));
    assert!(
        b.board.answers_on_wifi(ID),
        "requests still take the hotspot"
    );
    b.board.unpark(ID);
    b.run(1);
    assert_eq!(b.changes(), [(61.0, Wifi)]);

    // The radio goes while it is parked: Wi-Fi has it, and it is not sent back.
    b.board.park(ID, "a");
    b.run(1);
    b.router = Some(heard(50, 60_000, 3000));
    b.run(1);
    b.router = Some(heard(50, 60_000, 100));
    b.run(60);
    assert_eq!(b.changes(), [(62.0, Rtl), (63.0, Wifi)]);
    assert!(!b.board.is_parked(ID));
}

#[test]
fn the_routers_links_are_read_from_its_snapshot() {
    let snapshot = json!({"fleet_lan": {"links": [
        {"slot": 1, "device_id": ID, "connected": true, "carrier": "rtl", "system_id": 1,
         "wifi_silent_ms": 20, "wifi_clean_ms": 900, "radio_silent_ms": null},
        {"slot": 2, "connected": true},
    ]}});
    let links = router_links(&snapshot);
    assert_eq!(links.len(), 1);
    let want = RouterLink {
        carrier: Rtl,
        connected: true,
        wifi_silent_ms: Some(20),
        wifi_clean_ms: 900,
        radio_silent_ms: None,
    };
    assert_eq!(links[ID], want);
    assert!(router_links(&json!({})).is_empty());
}
