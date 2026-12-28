//! A zero-touch join end to end: the supervisor's join task on one side, the
//! ground station's join route on the other, over a real loopback connection.
//! Only the hotspot is pretended: the drone says which address its lease gave
//! it, and the server stamps that address on the connection.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ados_control_core::pairing_store::PairingDoc;
use ados_control_gs::routes::gs_fleet_join::{
    challenge_at, join_at, JoinDesk, NetworkFacts, JOIN_BODY_LIMIT,
};
use ados_groundlink::FleetRegistry;
use ados_protocol::fleet_join::{
    JoinFile, JoinRadio, JoinState, JoinStatus, SealedJoin, JOIN_ROUTE,
};
use ados_supervisor::fleet_join::{JoinHost, JoinPaths, Joiner};
use async_trait::async_trait;
use axum::extract::rejection::JsonRejection;
use axum::extract::DefaultBodyLimit;
use axum::routing::get;
use axum::{Json, Router};

const GS: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// The radio key and fleet id a drone was given.
type Radio = Arc<Mutex<Option<JoinRadio>>>;

/// The address the drone's lease gives it now.
type Lease = Arc<Mutex<Ipv4Addr>>;

struct Drone {
    id: String,
    lease: Lease,
    endpoint: SocketAddr,
    config: PathBuf,
    radio: Radio,
}

#[async_trait]
impl JoinHost for Drone {
    fn device_id(&self) -> String {
        self.id.clone()
    }
    fn hostname(&self) -> String {
        "field-drone".into()
    }
    async fn set_hostname(&self, name: &str) {
        panic!("a chosen hostname is not replaced by {name}");
    }
    async fn save_network(&self, _file: &JoinFile) -> Result<(), String> {
        Ok(())
    }
    async fn write_config(&self, key: &str, value: serde_json::Value) -> Result<(), String> {
        if key == "video.wfb.fleet_slot" {
            let text = format!("video:\n  wfb:\n    fleet_slot: {value}\n");
            std::fs::write(&self.config, text).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    async fn apply_country(&self) {}
    fn address_toward(&self, _gs_addr: Ipv4Addr) -> Option<Ipv4Addr> {
        Some(*self.lease.lock().unwrap())
    }
    fn link_epoch(&self) -> Option<u64> {
        None
    }
    async fn link_may_drop(&self) -> bool {
        true
    }
    async fn on_fleet_network(&self) -> bool {
        true
    }
    async fn network_in_range(&self, _ssid: &str) -> bool {
        true
    }
    async fn activate_network(&self) -> Result<(), String> {
        Ok(())
    }
    async fn settle_on(&self, _bssid: &str) -> bool {
        true
    }
    async fn install_radio(&self, _gs_device_id: &str, _slot: u8, radio: &JoinRadio) -> bool {
        *self.radio.lock().unwrap() = Some(radio.clone());
        true
    }
    fn endpoint(&self, _gs_addr: Ipv4Addr) -> SocketAddr {
        self.endpoint
    }
}

struct Field {
    dir: tempfile::TempDir,
    desk: Arc<JoinDesk>,
    lease: Lease,
    /// What the last drone to join was given.
    radio: Radio,
    endpoint: SocketAddr,
}

async fn field() -> Field {
    let dir = tempfile::tempdir().unwrap();
    let desk = Arc::new(JoinDesk::new(
        dir.path().join("fleet.json"),
        dir.path().join("fleet-invite.json"),
        dir.path().join("station.key"),
        || vec![GS],
        Vec::new,
        |_| Some(JoinRadio::new(&[9; 64], 7, Some(153))),
    ));
    let lease: Lease = Arc::new(Mutex::new(Ipv4Addr::new(192, 168, 4, 21)));
    let (served, peer) = (Arc::clone(&desk), Arc::clone(&lease));
    let (asked, asker) = (Arc::clone(&desk), Arc::clone(&lease));
    let challenge = move || {
        let (desk, peer) = (Arc::clone(&asked), *asker.lock().unwrap());
        async move { challenge_at(&desk, Some(peer.into()), Some(GS.into())).await }
    };
    let join = move |body: Result<Json<SealedJoin>, JsonRejection>| {
        let (desk, peer) = (Arc::clone(&served), *peer.lock().unwrap());
        async move {
            join_at(
                &desk,
                Some(peer.into()),
                Some(GS.into()),
                |_| false,
                |_| false,
                body,
            )
            .await
        }
    };
    let app = Router::new()
        .route(JOIN_ROUTE, get(challenge).post(join))
        .layer(DefaultBodyLimit::max(JOIN_BODY_LIMIT));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Field {
        dir,
        desk,
        lease,
        radio: Radio::default(),
        endpoint,
    }
}

impl Field {
    /// A join file; `now_ms` is when it is minted.
    fn mint(&self, max_uses: u8, now_ms: u64) -> JoinFile {
        let facts = NetworkFacts {
            ssid: "ADOS-GS-FIELD".into(),
            psk: "correct horse".into(),
            country: "IN".into(),
            gs_device_id: "ground-0001".into(),
            gs_addr: GS,
        };
        self.desk.mint(facts, 24, max_uses, now_ms).unwrap()
    }

    fn paths(&self, id: &str) -> JoinPaths {
        let at = |name: &str| self.dir.path().join(id).join(name);
        std::fs::create_dir_all(at("")).unwrap();
        JoinPaths {
            boot: at("ados-join.json"),
            pending: at("fleet-join.json"),
            key: at("fleet-join.key"),
            relay_secret: at("relay-peer-secret"),
            membership: at("fleet-membership.json"),
            pairing: at("pairing.json"),
            config: at("config.yaml"),
            status: at("status.json"),
        }
    }

    /// The drone `id` as it comes up: its files are what it left behind.
    fn boot(&self, id: &str) -> Joiner<Drone> {
        let paths = self.paths(id);
        let host = Drone {
            id: id.into(),
            lease: Arc::clone(&self.lease),
            endpoint: self.endpoint,
            config: paths.config.clone(),
            radio: Arc::clone(&self.radio),
        };
        let mut joiner = Joiner::new(paths, host);
        joiner.take_boot_file();
        joiner
    }

    fn registry(&self) -> FleetRegistry {
        FleetRegistry::load(&self.dir.path().join("fleet.json"))
    }

    fn lease(&self, host: u8) {
        *self.lease.lock().unwrap() = Ipv4Addr::new(192, 168, 4, host);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn standing(status: Option<JoinStatus>) -> (JoinState, Option<u8>) {
    let status = status.unwrap();
    (status.state, status.slot)
}

#[tokio::test(flavor = "multi_thread")]
async fn one_file_on_two_cards_brings_both_drones_into_the_fleet() {
    let field = field().await;
    let file = field.mint(24, now_ms());
    for (n, id) in ["drone-0001", "drone-0002"].into_iter().enumerate() {
        file.store(&field.paths(id).boot).unwrap();
        field.lease(21 + n as u8);
        let slot = n as u8 + 1;
        let joined = field.boot(id).step().await;
        assert_eq!(standing(joined), (JoinState::Joined, Some(slot)));
        let radio = field.radio.lock().unwrap().take().unwrap();
        assert_eq!((radio.key(), radio.fleet_id), (Some([9; 64]), 7));
        assert_eq!(radio.channel, Some(153));
        let paths = field.paths(id);
        assert_eq!(
            ados_config::fleet_slot::local_slot_from(&paths.config),
            Ok(Some(slot))
        );
        assert!(!paths.boot.exists() && !paths.pending.exists());
    }

    let registry = field.registry();
    let entries: Vec<_> = registry.slots().collect();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        // The ground station calls the drone with the key the drone is paired on.
        let paired = PairingDoc::read(&field.paths(&entry.device_id).pairing).unwrap();
        let lan = entry.lan.as_ref().unwrap();
        assert_eq!(paired.api_key.as_deref(), Some(lan.api_key.as_str()));
        assert_eq!(lan.addr.octets()[3], 20 + entry.slot);
        assert_eq!(entry.name.as_deref(), Some("field-drone"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_drone_is_told_why_and_a_new_file_lets_it_in() {
    let field = field().await;
    let day_ms = 24 * 3_600_000;
    let expired = field.mint(24, now_ms() - 2 * day_ms);
    expired.store(&field.paths("drone-0001").boot).unwrap();
    let refused = field.boot("drone-0001").step().await.unwrap();
    assert_eq!(refused.state, JoinState::Refused);
    assert!(refused.reason.unwrap().contains("expired"));
    assert!(
        field.paths("drone-0001").pending.exists(),
        "it keeps asking"
    );
    assert!(field.registry().is_empty());
    assert_eq!(*field.radio.lock().unwrap(), None);

    let fresh = field.mint(24, now_ms());
    fresh.store(&field.paths("drone-0001").boot).unwrap();
    let joined = field.boot("drone-0001").step().await;
    assert_eq!(standing(joined), (JoinState::Joined, Some(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_lease_registers_itself_after_the_token_expired() {
    let field = field().await;
    let file = field.mint(1, now_ms());
    file.store(&field.paths("drone-0001").boot).unwrap();
    field.boot("drone-0001").step().await;
    // The invite is gone altogether, and the drone comes back elsewhere.
    std::fs::remove_file(field.dir.path().join("fleet-invite.json")).unwrap();
    field.lease(77);
    let joined = field.boot("drone-0001").step().await;
    assert_eq!(standing(joined), (JoinState::Joined, Some(1)));
    let registry = field.registry();
    let entry = registry.slots().next().unwrap();
    assert_eq!(
        entry.lan.as_ref().unwrap().addr,
        Ipv4Addr::new(192, 168, 4, 77)
    );
}

/// The same board with a new card: its keys are gone and the file is what it
/// has. The refusal names the one thing to do, and that is enough.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_installed_afresh_joins_once_the_old_drone_is_removed() {
    let field = field().await;
    let file = field.mint(1, now_ms());
    file.store(&field.paths("drone-0001").boot).unwrap();
    field.boot("drone-0001").step().await;

    std::fs::remove_dir_all(field.dir.path().join("drone-0001")).unwrap();
    file.store(&field.paths("drone-0001").boot).unwrap();
    let mut fresh = field.boot("drone-0001");
    let refused = fresh.step().await.unwrap();
    assert_eq!(refused.state, JoinState::Refused);
    let reason = refused.reason.unwrap();
    assert!(
        reason.contains("ados fleet remove drone-0001 --force"),
        "{reason}"
    );

    let path = field.dir.path().join("fleet.json");
    let mut registry = field.registry();
    assert!(registry.reserve("drone-0001", "It was not heard.", None));
    registry.persist(&path).unwrap();
    assert_eq!(
        standing(fresh.step().await),
        (JoinState::Joined, Some(1)),
        "by itself, with the file it has"
    );
}
