use super::*;
use ados_groundlink::aux_peers::SlotSystemId;
use serde_json::json;

fn device(slot: u8) -> String {
    format!("drone-{slot:04}")
}

#[test]
fn the_latest_word_on_any_link_is_a_drones_id() {
    let slots: Vec<FleetSlot> = (1..=4)
        .map(|slot| FleetSlot {
            slot,
            device_id: device(slot),
            ..Default::default()
        })
        .collect();
    let said = |system_id, at_ms| Telemetry {
        armed: None,
        battery_pct: None,
        phase: None,
        system_id: Some(system_id),
        system_id_note: None,
        at_ms,
    };
    // Drone 1 answered eight seconds ago and has taken its number since; drone 3
    // has been quiet for longer than its id is shown.
    let telemetry = HashMap::from([(device(1), said(9, 92_000)), (device(3), said(3, 80_000))]);
    let mut radio = RadioFacts::default();
    let mut on_radio = |slot, fc_system_id| {
        let heard = SlotSystemId {
            fc_system_id,
            conflict: false,
            age: Duration::from_secs(1),
        };
        radio.system_ids.insert(slot, heard);
    };
    on_radio(2, 1);
    on_radio(4, 7);
    // A removed drone that still talks.
    on_radio(5, 7);
    let snapshot = json!({"fleet_lan": {"links": [
        {"slot": 1, "device_id": device(1), "system_id": 1, "system_id_age_ms": 200},
    ]}});
    let ids = identities(&Sources {
        slots: &slots,
        telemetry: &telemetry,
        radio: &radio,
        snapshot: Some(&snapshot),
        now_ms: 100_000,
    });
    let of = |slot| (ids[&device(slot)].system_id, ids[&device(slot)].shared);
    assert_eq!(of(1), (Some(1), true));
    assert_eq!(of(2), (Some(1), true));
    assert_eq!(of(3), (None, false));
    assert_eq!(of(4), (Some(7), true));
}
