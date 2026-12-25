//! The return height a swarm gives the vehicle's slot goes onto the FC on the
//! ground, and the FC's own comes back when the vehicle leaves the swarm.

use ados_protocol::mavlink::ardupilotmega::MavType;

use super::safety::param_sets;
use super::Sim;
use crate::setup::fake_fc::ap_copter_params;

/// A copter whose own return height is 15 m, kept in centimetres.
fn copter() -> Sim {
    let mut p = ap_copter_params();
    p.insert("RTL_ALT".into(), 1500.0);
    Sim::new(MavType::MAV_TYPE_QUADROTOR, p)
}

fn on_fc(s: &Sim) -> f32 {
    s.fc.params["RTL_ALT"]
}

#[test]
fn a_member_returns_at_its_slots_height_until_it_leaves() {
    let mut s = copter();
    let uid = s.e.uid.clone().unwrap();
    s.fc.inputs.return_layer_m = Some(30.0);
    s.until(|s| on_fc(s) == 3000.0, 10_000);
    let filed = s.e.store.load(&uid).put_back.get("RTL_ALT").copied();
    assert_eq!(filed, Some(1500.0), "the FC's own is on disk");
    s.run(500);
    let need = s.e.setup_needed(s.now).map(|n| n.msg);
    let named = need.is_some_and(|m| m.contains("RTL_ALT") || m.contains("put back"));
    assert!(!named, "a member's height blocks nothing");
    let saved = s.e.params().to_param_file("");
    let own = saved.contains("RTL_ALT,1500");
    assert!(own, "a backup keeps the FC's own");

    s.fc.inputs.return_layer_m = Some(36.0);
    s.until(|s| on_fc(s) == 3600.0, 10_000);
    s.fc.inputs.return_layer_m = None;
    s.until(|s| on_fc(s) == 1500.0, 10_000);
    s.run(500);
    assert!(s.e.params().journal().is_empty());
}

#[test]
fn a_return_height_is_never_written_in_flight() {
    let mut s = copter();
    s.fc.armed = true;
    s.run(2_000);
    let mark = s.fc.sent.len();
    s.fc.inputs.return_layer_m = Some(30.0);
    s.run(5_000);
    assert_eq!(param_sets(&s, mark, "RTL_ALT"), Vec::<f32>::new());
    s.fc.armed = false;
    s.until(|s| on_fc(s) == 3000.0, 10_000);
}
