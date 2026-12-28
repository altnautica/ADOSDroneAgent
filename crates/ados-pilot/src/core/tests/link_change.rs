//! A ground station moves an operator's frames to its other link: half a second
//! of nothing, then the same surface goes on, its heartbeat twice and a frame of
//! before the change late. The vehicle brakes to a hold as in any such silence and
//! flies the sticks again once they were centred; the link does not count as lost
//! and the surface as no other one.

use ados_protocol::pilot::{Input, Owner, Request};

use super::harness::World;
use crate::modes::copter;

const SID: &str = "5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";
const AHEAD: [f32; 4] = [0.0, 0.5, 0.0, 0.0];

fn send(w: &mut World, r: Request) {
    w.p.on_request_from(r, Some(SID), w.now);
    w.collect();
}

fn stick(w: &mut World, seq: u32, axes: [f32; 4]) {
    let input = Input {
        src: "mc".into(),
        session: 7,
        seq,
        t_ms: w.now,
        axes,
        buttons: 0,
    };
    send(w, Request::Input(input));
}

#[test]
fn a_change_of_link_is_a_hold_and_the_same_surface_goes_on() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.action("take_control");
    let hb = || Request::Hb { src: "mc".into() };
    send(&mut w, hb());
    // Centred until the sticks are handed over, then ahead.
    for seq in 1..=60 {
        stick(&mut w, seq, if seq < 40 { [0.0; 4] } else { AHEAD });
        w.run(20);
    }
    let owner = w.p.sessions.owner.clone();
    assert_eq!(w.p.sessions.effective_axes(), AHEAD);
    let mode = w.mode;

    w.run(600);
    // The first frames over the other link; one written before the change comes
    // out of the first link after them.
    send(&mut w, hb());
    stick(&mut w, 91, AHEAD);
    stick(&mut w, 61, [0.0, -1.0, 0.0, 0.0]);
    send(&mut w, hb());
    assert_eq!(w.p.sessions.last_seq(), Some(91));
    assert_eq!(w.p.sessions.axes, AHEAD, "the late frame is not flown");
    assert_eq!(
        w.p.sessions.effective_axes(),
        [0.0; 4],
        "held until centred"
    );
    for seq in 92..=700 {
        stick(&mut w, seq, if seq < 130 { [0.0; 4] } else { AHEAD });
        if seq % 50 == 0 {
            send(&mut w, hb());
            send(&mut w, hb());
        }
        w.run(20);
    }
    // Twelve seconds on, past the time a lost link is given.
    assert_eq!(w.p.sessions.effective_axes(), AHEAD);
    assert_eq!(w.p.sessions.owner, owner);
    assert_eq!((w.p.owner(), w.mode), (Owner::Pilot, mode));
    assert!(!w.p.link_lost(w.now));
}
