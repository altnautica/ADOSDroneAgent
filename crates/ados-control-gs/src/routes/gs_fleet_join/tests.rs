//! Admission against a registry and an invite on disk.

use std::net::Ipv4Addr;

use ados_link_model::join_seal::{relay_proof, seal_request};
use ados_protocol::fleet_join::{
    public_key, JoinAnswer, JoinReply, JoinRequest, E_FLEET_FULL, E_JOIN_TOKEN,
};
use tempfile::TempDir;

use super::*;

mod hostile;
mod router;

const NOW_MS: u64 = 1_800_000_000_000;
const HOUR_MS: u64 = 3_600_000;
const GS: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// The drone half of the fleet key this station holds.
const RADIO_KEY: [u8; 64] = [0x5a; 64];

struct Bench {
    dir: TempDir,
    desk: JoinDesk,
    /// Whether every drone is heard on the radio and may be in the air.
    flying: std::cell::Cell<bool>,
}

fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let desk = JoinDesk::new(
        dir.path().join("fleet.json"),
        dir.path().join("fleet-invite.json"),
        dir.path().join("secrets/station.key"),
        || vec![GS],
        || vec!["02:00:00:00:00:0a".into(), "02:00:00:00:00:0b".into()],
        |_| Some(JoinRadio::new(&RADIO_KEY, 7, None)),
    );
    Bench {
        dir,
        desk,
        flying: false.into(),
    }
}

impl Bench {
    fn mint(&self, max_uses: u8) -> JoinFile {
        let facts = NetworkFacts {
            ssid: "ADOS-GS-FIELD".into(),
            psk: "correct horse".into(),
            country: "IN".into(),
            gs_device_id: "ground-0001".into(),
            gs_addr: GS,
        };
        self.desk.mint(facts, 24, max_uses, NOW_MS).unwrap()
    }

    fn admit_at(&self, host: u8, request: &JoinRequest, now: u64) -> Result<JoinAnswer, Refusal> {
        self.admit_while(host, request, &|_| false, now)
    }

    fn admit_while(
        &self,
        host: u8,
        request: &JoinRequest,
        live: &dyn Fn(&str) -> bool,
        now: u64,
    ) -> Result<JoinAnswer, Refusal> {
        let addr = Ipv4Addr::new(192, 168, 4, host);
        self.desk
            .admit((addr, GS), request, &|_| false, live, &|_| false, now)
    }

    /// The whole exchange as `host` has it: `asked` gets the challenge.
    fn exchange(
        &self,
        host: u8,
        file: &JoinFile,
        asked: impl FnOnce(&str) -> JoinRequest,
        now: u64,
    ) -> (u16, JoinReply) {
        let addr = Ipv4Addr::new(192, 168, 4, host);
        let (peer, local) = (Some(addr.into()), Some(GS.into()));
        let given = match self.desk.challenge(peer, local, now) {
            Ok(given) => given.challenge,
            Err(refusal) => {
                return (
                    refusal.status().as_u16(),
                    JoinReply::Refused(refusal.body()),
                )
            }
        };
        let request = JoinRequest {
            addr,
            ..asked(&given)
        };
        let (message, answer) = seal_request(&key_of(file), &given, &request).unwrap();
        match self.desk.answer(
            peer,
            local,
            &message,
            &|_| false,
            &|_| self.flying.get(),
            now,
        ) {
            Ok((status, sealed)) => (status.as_u16(), answer.open(&sealed).unwrap()),
            Err(refusal) => (
                refusal.status().as_u16(),
                JoinReply::Refused(refusal.body()),
            ),
        }
    }

    fn registry(&self) -> FleetRegistry {
        FleetRegistry::load(self.desk.registry_path())
    }

    /// Take `id` out of the fleet as an operator does.
    fn remove(&self, id: &str) -> bool {
        let mut registry = self.registry();
        let removed = registry.release(id);
        registry.persist(self.desk.registry_path()).unwrap();
        removed
    }

    fn view(&self) -> InviteView {
        invite_view(Invite::load(self.desk.invite_path()), NOW_MS)
    }

    fn addr_of(&self, id: &str) -> Option<Ipv4Addr> {
        let registry = self.registry();
        let entry = registry.slots().find(|s| s.device_id == id)?;
        entry.lan.as_ref().map(|lan| lan.addr)
    }
}

fn key_of(file: &JoinFile) -> [u8; 32] {
    public_key(&file.gs_key).unwrap()
}

fn request(n: usize, token: &str) -> JoinRequest {
    JoinRequest {
        device_id: format!("drone-{n:04}"),
        name: format!("ados-{n:04}"),
        api_key: format!("ados_key_of_drone_{n:04}"),
        token: token.into(),
        registered_key: None,
        addr: Ipv4Addr::UNSPECIFIED,
        relay_proof: None,
    }
}

fn refused(outcome: Result<JoinAnswer, Refusal>) -> (u16, String) {
    let refusal = outcome.unwrap_err();
    (refusal.status().as_u16(), refusal.body().error)
}

#[test]
fn a_new_drone_gets_a_slot_a_radio_and_its_own_address() {
    let b = bench();
    let file = b.mint(24);
    let first = b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let second = b.admit_at(22, &request(2, &file.token), NOW_MS).unwrap();
    assert_eq!((first.slot, second.slot), (1, 2));
    assert_eq!(first.bssid.as_deref(), Some("02:00:00:00:00:0a"));
    assert_eq!(second.bssid.as_deref(), Some("02:00:00:00:00:0b"));
    assert_eq!(
        b.addr_of("drone-0002"),
        Some(Ipv4Addr::new(192, 168, 4, 22))
    );

    let view = b.view();
    assert!(view.active);
    assert_eq!((view.uses, view.max_uses), (2, 24));
    assert_eq!(view.joined[1].name, "ados-0002");
}

#[test]
fn only_an_admitted_drone_is_given_the_radio_key() {
    let b = bench();
    let file = b.mint(24);
    let asked = request(1, &file.token);
    let given = |answer: JoinAnswer| {
        let radio = answer.radio.expect("this station holds a key");
        (radio.key(), radio.fleet_id)
    };
    let ours = (Some(RADIO_KEY), 7);
    assert_eq!(given(b.admit_at(21, &asked, NOW_MS).unwrap()), ours);
    // A member asks again with its stored key alone.
    assert_eq!(
        given(b.admit_at(21, &request(1, ""), NOW_MS).unwrap()),
        ours
    );

    let wire = serde_json::to_string(&b.admit_at(21, &asked, NOW_MS).unwrap()).unwrap();
    let key = JoinRadio::new(&RADIO_KEY, 7, None);
    let key = serde_json::to_value(&key).unwrap()["key_b64"].clone();
    let key = key.as_str().unwrap();
    assert!(wire.contains(key));
    for (host, asked) in [
        (22, request(2, &"0".repeat(64))),
        (23, request(1, &file.token)),
    ] {
        let mut asked = asked;
        asked.api_key = "ados_key_of_a_stranger".into();
        let refusal = b.admit_at(host, &asked, NOW_MS).unwrap_err();
        let shown = format!("{refusal:?} {:?}", refusal.body());
        assert!(!shown.contains(key), "{shown}");
    }
}

#[test]
fn no_answer_and_no_debug_line_holds_the_token_or_a_key() {
    let b = bench();
    let file = b.mint(24);
    let asked = request(1, &file.token);
    let answer = b.admit_at(21, &asked, NOW_MS).unwrap();
    let refusal = b
        .admit_at(22, &request(2, &"0".repeat(64)), NOW_MS)
        .unwrap_err();
    let shown = [
        serde_json::to_string(&answer).unwrap(),
        serde_json::to_string(&b.view()).unwrap(),
        serde_json::to_string(&refusal.body()).unwrap(),
        format!("{asked:?} {refusal:?} {:?}", b.registry().slots().next()),
    ];
    for text in shown {
        assert!(!text.contains(&file.token), "{text}");
        assert!(!text.contains(&asked.api_key), "{text}");
    }
}

#[test]
fn an_expired_or_replaced_token_is_refused() {
    let b = bench();
    let old = b.mint(24);
    let late = NOW_MS + 24 * HOUR_MS;
    let first = request(1, &old.token);
    assert_eq!(
        refused(b.admit_at(21, &first, late)),
        (401, E_JOIN_TOKEN.into())
    );
    let new = b.mint(24);
    assert_eq!(
        refused(b.admit_at(21, &first, NOW_MS)),
        (401, E_JOIN_TOKEN.into())
    );
    assert!(b.registry().is_empty(), "a refused drone leaves nothing");
    assert!(b.admit_at(21, &request(1, &new.token), NOW_MS).is_ok());
}

#[test]
fn the_25th_new_drone_is_refused_but_a_known_one_still_rejoins() {
    let b = bench();
    let file = b.mint(24);
    for n in 1..=24 {
        assert!(b
            .admit_at(20 + n as u8, &request(n, &file.token), NOW_MS)
            .is_ok());
    }
    // A slot is free again, so only the invite's own limit stands in the way.
    assert!(b.remove("drone-0024"));
    assert_eq!(
        refused(b.admit_at(99, &request(25, &file.token), NOW_MS)),
        (401, E_JOIN_TOKEN.into())
    );
    assert!(!b.view().active);
    let again = b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    assert_eq!(again.slot, 1);
    assert_eq!(b.view().uses, 24);
}

#[test]
fn a_full_fleet_refuses_a_new_drone_and_counts_no_use() {
    let b = bench();
    let mut registry = FleetRegistry::default();
    for n in 1..=24 {
        registry.allocate(&format!("radio-{n:04}")).unwrap();
    }
    registry.persist(b.desk.registry_path()).unwrap();
    let file = b.mint(24);
    assert_eq!(
        refused(b.admit_at(21, &request(1, &file.token), NOW_MS)),
        (409, E_FLEET_FULL.into())
    );
    assert_eq!(b.view().uses, 0);
}

#[test]
fn a_slot_reserved_for_a_removed_drone_is_given_to_that_drone_only() {
    let b = bench();
    let mut registry = FleetRegistry::default();
    for n in 1..=24 {
        registry.allocate(&format!("drone-{n:04}")).unwrap();
    }
    assert!(registry.reserve("drone-0005", "It was not heard.", None));
    registry.persist(b.desk.registry_path()).unwrap();
    let file = b.mint(24);

    let refusal = b
        .admit_at(21, &request(25, &file.token), NOW_MS)
        .unwrap_err();
    assert_eq!(refusal.body().error, E_FLEET_FULL);
    assert_eq!(refusal.body().detail, registry.full_message());
    assert!(refusal.body().detail.contains("Reserved"));

    // The removed one is a new drone to the fleet: the file is enough.
    let back = b.admit_at(22, &request(5, &file.token), NOW_MS).unwrap();
    assert_eq!(back.slot, 5);
}

#[test]
fn a_known_drone_keeps_its_slot_and_takes_no_second_use() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    b.admit_at(22, &request(2, &file.token), NOW_MS).unwrap();
    let again = b.admit_at(23, &request(1, &file.token), NOW_MS).unwrap();
    assert_eq!(again.slot, 1);
    assert_eq!(b.view().uses, 2);
    assert_eq!(b.registry().len(), 2);
}

#[test]
fn a_registered_key_moves_the_address_long_after_the_token_expired() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let later = NOW_MS + 1000 * HOUR_MS;

    assert_eq!(b.admit_at(57, &request(1, ""), later).unwrap().slot, 1);
    assert_eq!(
        b.addr_of("drone-0001"),
        Some(Ipv4Addr::new(192, 168, 4, 57))
    );

    // Its key was rotated since: the old one vouches for the new one, once.
    let mut rotated = request(1, "");
    rotated.api_key = "ados_key_after_rotation".into();
    let unproven = rotated.clone();
    assert_eq!(refused(b.admit_at(57, &unproven, later)).0, 409);
    rotated.registered_key = Some(request(1, "").api_key);
    assert!(b.admit_at(57, &rotated, later).is_ok());
    assert_eq!(refused(b.admit_at(57, &request(1, ""), later)).0, 409);
}

#[test]
fn a_removed_drone_needs_a_new_join_file() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    assert!(b.remove("drone-0001"));
    assert!(!b.remove("drone-0001"), "already gone");
    assert_eq!(refused(b.admit_at(21, &request(1, ""), NOW_MS)).0, 401);
}

#[test]
fn unusable_fields_are_refused_by_name() {
    let b = bench();
    let file = b.mint(24);
    let refused_field = |edit: fn(&mut JoinRequest)| {
        let mut r = request(1, &file.token);
        edit(&mut r);
        b.admit_at(21, &r, NOW_MS).unwrap_err()
    };
    assert_eq!(
        refused_field(|r| r.device_id = "x".into()),
        Refusal::Field("device_id")
    );
    assert_eq!(
        refused_field(|r| r.api_key = "short".into()),
        Refusal::Field("api_key")
    );
    assert_eq!(
        refused_field(|r| r.api_key = "ados_key\r\nX-Evil: yes".into()),
        Refusal::Field("api_key")
    );
    assert_eq!(
        refused_field(|r| r.name = "a\nb".into()),
        Refusal::Field("name")
    );
}

#[test]
fn an_operators_name_survives_a_rejoin() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    assert!(rename(&b.desk, "drone-0001", "North".into()).unwrap());
    assert!(!rename(&b.desk, "drone-0009", "South".into()).unwrap());
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let registry = b.registry();
    assert_eq!(
        registry.slots().next().unwrap().name.as_deref(),
        Some("North")
    );
}

#[test]
fn a_copied_card_does_not_take_the_slot_of_a_connected_drone() {
    let b = bench();
    let file = b.mint(24);
    let original = request(1, &file.token);
    b.admit_at(21, &original, NOW_MS).unwrap();
    // The copy carries the original's key and token.
    let connected = |id: &str| id == "drone-0001";
    let refusal = b
        .admit_while(22, &original, &connected, NOW_MS)
        .unwrap_err();
    assert_eq!(refusal, Refusal::InUse(Ipv4Addr::new(192, 168, 4, 21)));
    assert_eq!(refusal.status().as_u16(), 409);
    assert!(refusal.body().detail.contains("SD card"));
    let held = Some(Ipv4Addr::new(192, 168, 4, 21));
    assert_eq!(b.addr_of("drone-0001"), held);

    // The original asking again from its own address is no copy.
    assert!(b.admit_while(21, &original, &connected, NOW_MS).is_ok());
    // Once the old address is silent, the drone has simply moved.
    assert_eq!(b.admit_at(22, &original, NOW_MS).unwrap().slot, 1);
    let moved = Some(Ipv4Addr::new(192, 168, 4, 22));
    assert_eq!(b.addr_of("drone-0001"), moved);
}

#[test]
fn a_drone_is_told_the_channel_of_its_group_unless_it_is_on_its_way() {
    use ados_protocol::radio_groups::RadioGroupStatus;
    let group = |id: &str, channel| RadioGroupStatus {
        id: id.into(),
        channel,
        ..Default::default()
    };
    let on = |g: Option<&str>| FleetSlot {
        slot: 2,
        group: g.map(str::to_owned),
        ..Default::default()
    };
    let mut groups = RadioGroupsDoc {
        groups: vec![group("g1", 149)],
        ..Default::default()
    };
    assert_eq!(channel_for(&on(None), None, 157), None);
    assert_eq!(channel_for(&on(Some("g2")), Some(&groups), 157), Some(157));

    groups.groups.push(group("g2", 153));
    assert_eq!(channel_for(&on(None), Some(&groups), 157), Some(149));
    assert_eq!(channel_for(&on(Some("g2")), Some(&groups), 157), Some(153));
    assert_eq!(channel_for(&on(Some("g4")), Some(&groups), 157), Some(149));

    let mut open = GroupMove {
        slot: 2,
        state: MoveState::Arrived,
        ..Default::default()
    };
    groups.moves = vec![open.clone()];
    assert_eq!(channel_for(&on(None), Some(&groups), 157), None);
    open.state = MoveState::Returned;
    groups.moves = vec![open];
    assert_eq!(channel_for(&on(None), Some(&groups), 157), Some(149));
}
